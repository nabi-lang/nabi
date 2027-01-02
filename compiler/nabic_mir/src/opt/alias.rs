//! Which loads a store may change.
//!
//! An access names its object (the base operand), the type of the
//! object's elements and the part it touches: field `k` of element 0
//! (`HeapField`, `HeapStore`), element 0 whole (`HeapLoad`) or element
//! `i` (`BufLoad`, `BufStore`). An object is allocated with one element
//! type and every access names that type, so accesses of different
//! types touch different objects. Byte buffers and unions are the
//! exception: a `GcBuf<u8>` may be a type-erased view of any object
//! (`transmute_unchecked`), but a list's head; a union any of its
//! variants.
//!
//! A fresh object (a local assigned once from an allocation and used
//! only as the base of accesses) is reached through that local alone:
//! no other base and no call touches it.
//!
//! Raw memory (`RawLoad`, `RawStore`) is bytes at an address: one may
//! be any object's but a fresh one's (nothing takes a fresh object's
//! address), so types tell nothing there. Two raw accesses overlap
//! unless their addresses are one base plus constants whose byte ranges
//! do not meet (`apart`). A volatile access is kept as written: it may
//! touch anything.
//!
//! Calls, statics and atomics may touch anything; a call to
//! a function that writes nothing its caller can see (`readonly`, from
//! its body or its summary) touches nothing. One that also reads no
//! state but memory and makes no object (`pure`) gives equal results
//! for equal arguments while memory is unchanged. A safepoint (poll,
//! allocation) changes no value a load reads: the collector never moves an object a root reaches, and
//! codegen roots every GC reference live across a safepoint, so a
//! reference loaded into a local keeps matching the field it came from
//! while it lives. Codegen derives element addresses per access, after
//! any safepoint.

use crate::{MirFunction, MirModule, MirTy, Operand, RValue, Statement, Terminator};
use nabic_core::{HashMap, HashSet};
use nabic_ir_common::{Abi, FnRole, FunctionId, Linkage, LocalId, PrimOp, PrimTy, Summary};

/// The part of an object an access touches.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Part {
    /// Field `k` of element 0.
    Field(u32),
    /// Element `i`.
    Elem(Operand),
    /// The bytes at address `base` (raw memory).
    Raw,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Acc {
    pub base: Operand,
    pub ty: MirTy,
    pub part: Part,
}

/// An access by reference, to compare without copying types.
#[derive(Clone, Copy)]
pub struct View<'a> {
    pub base: &'a Operand,
    pub ty: &'a MirTy,
    pub part: PartRef<'a>,
}

/// `Part` by reference, and element 0 whole.
#[derive(Clone, Copy)]
pub enum PartRef<'a> {
    Field(u32),
    Whole,
    Elem(&'a Operand),
    Raw,
}

impl Acc {
    pub const fn view(&self) -> View<'_> {
        View {
            base: &self.base,
            ty: &self.ty,
            part: match &self.part {
                Part::Field(k) => PartRef::Field(*k),
                Part::Elem(i) => PartRef::Elem(i),
                Part::Raw => PartRef::Raw,
            },
        }
    }

    pub fn reads(&self, l: LocalId) -> bool {
        let is = |o: &Operand| matches!(o, Operand::Copy(x) if *x == l);
        is(&self.base) || matches!(&self.part, Part::Elem(i) if is(i))
    }
}

/// What a statement may do to memory.
#[derive(Clone, Debug, PartialEq)]
pub enum Eff {
    None,
    Write(Acc),
    /// Anything, and it may read anything too.
    Any,
}

/// The memory `rv` reads, if a plain load.
pub const fn load(rv: &RValue) -> Option<View<'_>> {
    Some(match rv {
        RValue::HeapField { ptr, ty, index } => View {
            base: ptr,
            ty,
            part: PartRef::Field(*index),
        },
        RValue::HeapLoad { ptr, ty } => View {
            base: ptr,
            ty,
            part: PartRef::Whole,
        },
        RValue::BufLoad {
            buf,
            index,
            elem_ty,
        } => View {
            base: buf,
            ty: elem_ty,
            part: PartRef::Elem(index),
        },
        RValue::RawLoad {
            addr,
            ty,
            volatile: false,
        } => View {
            base: addr,
            ty,
            part: PartRef::Raw,
        },
        _ => return None,
    })
}

/// What `s` may write; `ro`: the `readonly` functions.
pub fn effect(s: &Statement, ro: &HashSet<FunctionId>) -> Eff {
    match s {
        Statement::Assign { rvalue, .. } => match rvalue {
            RValue::Call { callee, .. } if ro.contains(callee) => Eff::None,
            RValue::Call { .. }
            | RValue::CallIndirect { .. }
            | RValue::BufAtomic { .. }
            | RValue::StaticLoad { .. }
            | RValue::StaticAddr(_)
            | RValue::RawLoad { volatile: true, .. } => Eff::Any,
            _ => Eff::None,
        },
        Statement::BufStore {
            buf,
            index,
            elem_ty,
            ..
        } => Eff::Write(Acc {
            base: buf.clone(),
            ty: elem_ty.clone(),
            part: Part::Elem(index.clone()),
        }),
        Statement::HeapStore { ptr, ty, index, .. } => Eff::Write(Acc {
            base: ptr.clone(),
            ty: ty.clone(),
            part: Part::Field(*index),
        }),
        Statement::RawStore {
            addr,
            ty,
            volatile: false,
            ..
        } => Eff::Write(Acc {
            base: addr.clone(),
            ty: ty.clone(),
            part: Part::Raw,
        }),
        Statement::RawStore { .. } | Statement::StaticStore { .. } => Eff::Any,
        Statement::ArrayWrite { .. } | Statement::StorageDead(_) | Statement::Loc(..) => Eff::None,
    }
}

/// A type whose objects other types may view.
fn erased(t: &MirTy) -> bool {
    match t {
        MirTy::Prim(PrimTy::U8 | PrimTy::I8) | MirTy::Union(..) => true,
        MirTy::Tuple(fs) | MirTy::Struct(_, fs) => fs.iter().any(erased),
        MirTy::Array(e, _) => erased(e),
        _ => false,
    }
}

/// `a` is a field of a list's head (`core::collections::list::ListHead`)
/// and `b` a byte element: only the list's own code reaches the head,
/// never as bytes.
fn head(a: &View<'_>, b: &View<'_>) -> bool {
    const USIZE: MirTy = MirTy::Prim(PrimTy::Usize);
    matches!(a.part, PartRef::Field(_))
        && matches!(b.part, PartRef::Elem(_))
        && matches!(b.ty, MirTy::Prim(PrimTy::U8 | PrimTy::I8))
        && matches!(a.ty, MirTy::Struct(_, fs) if *fs == [USIZE, USIZE, MirTy::GcRef, USIZE])
}

fn konst(o: &Operand) -> Option<i128> {
    match o {
        Operand::Const(c) => crate::opt::int_val(c, PrimTy::Usize, 64),
        Operand::Copy(_) => None,
    }
}

/// Whether accesses `a` and `b` may overlap; `fresh`: the fresh objects
/// (`fresh`, `reach`).
pub fn may_alias(a: &View<'_>, b: &View<'_>, fresh: &HashSet<LocalId>) -> bool {
    let raw = |v: &View<'_>| matches!(v.part, PartRef::Raw);
    if raw(a) || raw(b) {
        // No pointer reaches a fresh object; raw bytes may be any other.
        // Nor does one into a local any object (`reach`).
        let own = |v: &View<'_>| matches!(v.base, Operand::Copy(x) if fresh.contains(x));
        return !(own(a) && !raw(a) || own(b) && !raw(b) || raw(a) != raw(b) && (own(a) || own(b)));
    }
    if let (Operand::Copy(x), Operand::Copy(y)) = (a.base, b.base)
        && x != y
        && (fresh.contains(x) || fresh.contains(y))
    {
        return false;
    }
    if a.ty != b.ty {
        let heads = head(a, b) || head(b, a);
        return !heads && (erased(a.ty) || erased(b.ty));
    }
    // Same element type: the parts tell.
    let other = |i: &Operand| konst(i).is_some_and(|k| k != 0);
    match (a.part, b.part) {
        (PartRef::Field(i), PartRef::Field(j)) => i == j,
        (PartRef::Field(_) | PartRef::Whole, PartRef::Elem(i))
        | (PartRef::Elem(i), PartRef::Field(_) | PartRef::Whole) => !other(i),
        (PartRef::Elem(i), PartRef::Elem(j)) => match (konst(i), konst(j)) {
            (Some(p), Some(q)) => p == q,
            _ => true,
        },
        _ => true,
    }
}

/// The bytes a raw access of a `ty` covers, when known without a layout.
fn raw_size(ty: &MirTy, pw: u32) -> Option<i128> {
    Some(match ty {
        MirTy::Prim(PrimTy::I8 | PrimTy::U8 | PrimTy::Bool | PrimTy::CChar) => 1,
        MirTy::Prim(PrimTy::I16 | PrimTy::U16) => 2,
        MirTy::Prim(PrimTy::I32 | PrimTy::U32 | PrimTy::F32 | PrimTy::Char) => 4,
        MirTy::Prim(PrimTy::I64 | PrimTy::U64 | PrimTy::F64) => 8,
        MirTy::Prim(PrimTy::Isize | PrimTy::Usize) => i128::from(pw / 8),
        // A pointer struct is its address.
        MirTy::Struct(_, fs) | MirTy::Tuple(fs) if fs.len() == 1 => raw_size(&fs[0], pw)?,
        _ => return None,
    })
}

/// Whether raw accesses `a` and `b` share no byte: `at` gives each
/// address as a base and a constant offset, both bases are the same
/// value, and the byte ranges do not meet (modulo the address space).
pub fn apart(
    a: &View<'_>,
    b: &View<'_>,
    pw: u32,
    at: impl Fn(&Operand) -> (Operand, i128),
) -> bool {
    if !matches!((a.part, b.part), (PartRef::Raw, PartRef::Raw)) {
        return false;
    }
    let (Some(sa), Some(sb)) = (raw_size(a.ty, pw), raw_size(b.ty, pw)) else {
        return false;
    };
    let ((ra, oa), (rb, ob)) = (at(a.base), at(b.base));
    if ra != rb {
        return false;
    }
    // `b` starts `d` bytes after `a`, `d` taken in [-2^(pw-1), 2^(pw-1)).
    let m = 1i128 << pw;
    let half = m >> 1;
    let d = (ob - oa).rem_euclid(m);
    let d = if d >= half { d - m } else { d };
    d >= sa || d <= -sb
}

/// Whether effect `e` may change what `a` reads.
pub fn clobbers(e: &Eff, a: &View<'_>, fresh: &HashSet<LocalId>) -> bool {
    match e {
        Eff::None => false,
        Eff::Any => {
            matches!(a.part, PartRef::Raw)
                || !matches!(a.base, Operand::Copy(x) if fresh.contains(x))
        }
        Eff::Write(w) => may_alias(&w.view(), a, fresh),
    }
}

/// `fresh`, and the locals that hold an address in a local of `f` or in
/// what its caller handed it: raw memory in no object.
pub fn reach(f: &MirFunction) -> HashSet<LocalId> {
    let mut sets: HashMap<LocalId, u32> = HashMap::default();
    let mut from: Vec<(LocalId, Option<LocalId>)> = Vec::new();
    for b in &f.blocks {
        for s in &b.stmts {
            let Statement::Assign { target, rvalue } = s else {
                continue;
            };
            *sets.entry(*target).or_default() += 1;
            match rvalue {
                RValue::AddrOf(_) => from.push((*target, None)),
                RValue::Use(Operand::Copy(l))
                | RValue::BinOp {
                    op: PrimOp::WrappingAdd,
                    lhs: Operand::Copy(l),
                    ..
                } => from.push((*target, Some(*l))),
                _ => {}
            }
        }
    }
    let mut places: HashSet<LocalId> = (f.handed.iter().copied())
        .filter(|l| !sets.contains_key(l))
        .collect();
    from.retain(|(l, _)| sets[l] == 1);
    while let Some(k) = from
        .iter()
        .position(|(_, of)| of.is_none_or(|l| places.contains(&l)))
    {
        places.insert(from.swap_remove(k).0);
    }
    places.extend(fresh(f));
    places
}

/// Fresh objects of `f`: locals assigned once, from an allocation, and
/// read only as the base of an access.
pub fn fresh(f: &MirFunction) -> HashSet<LocalId> {
    let allocs = |rv: &RValue| {
        matches!(
            rv,
            RValue::BufAlloc { .. } | RValue::HeapAlloc { .. } | RValue::HeapBox { .. }
        )
    };
    let any = f
        .blocks
        .iter()
        .flat_map(|b| &b.stmts)
        .any(|s| matches!(s, Statement::Assign { rvalue, .. } if allocs(rvalue)));
    if !any {
        return HashSet::default();
    }
    let n = f.locals.len();
    let mut alloc = vec![0u32; n];
    let mut bad = vec![false; n];
    for l in crate::opt::held(f)
        .into_iter()
        .chain(f.params.iter().copied())
    {
        bad[l.0 as usize] = true;
    }
    let base = |o: &Operand, ok: &mut Vec<LocalId>| {
        if let Operand::Copy(x) = o {
            ok.push(*x);
        }
    };
    // Locals read as a base only, per statement.
    let mut ok: Vec<LocalId> = Vec::new();
    for b in &f.blocks {
        for p in &b.params {
            bad[p.0 as usize] = true;
        }
        for s in &b.stmts {
            ok.clear();
            match s {
                Statement::Assign { target, rvalue } => {
                    if allocs(rvalue) {
                        alloc[target.0 as usize] += 1;
                    } else {
                        bad[target.0 as usize] = true;
                    }
                    match rvalue {
                        RValue::HeapField { ptr, .. } | RValue::HeapLoad { ptr, .. } => {
                            base(ptr, &mut ok);
                        }
                        RValue::BufLoad { buf, .. } => base(buf, &mut ok),
                        _ => {}
                    }
                }
                Statement::BufStore { buf, .. } => base(buf, &mut ok),
                Statement::HeapStore { ptr, .. } => base(ptr, &mut ok),
                Statement::ArrayWrite { array, .. } => {
                    bad[array.0 as usize] = true;
                }
                _ => {}
            }
            // Every other read (a value, an index, an argument) escapes.
            crate::stmt_reads(s, &mut |x| {
                if let Some(i) = ok.iter().position(|y| *y == x) {
                    ok.swap_remove(i);
                } else {
                    bad[x.0 as usize] = true;
                }
            });
        }
        crate::term_reads(&b.terminator, &mut |u| bad[u.0 as usize] = true);
    }
    (0..n)
        .filter(|&i| alloc[i] == 1 && !bad[i])
        .map(|i| LocalId(i as u32))
        .collect()
}

/// Functions whose calls write no memory a caller reads: they store only
/// into objects they allocated and call only such functions. What runs
/// on a way to a panic (a block ending `unreachable`) is left out: the
/// caller never goes on from there. A function another body may replace
/// (an `any` dispatcher of a prebuilt library) is never one, one with no
/// body here only when its summary says so. The greatest fixed point: a
/// cycle of such functions is.
pub fn readonly(m: &MirModule) -> HashSet<FunctionId> {
    let lazy: HashSet<&str> = m
        .statics
        .iter()
        .filter(|s| s.init_fn.is_some())
        .map(|s| s.name.as_str())
        .collect();
    // Per candidate: the functions it calls; `None`: it writes.
    let mut calls: HashMap<FunctionId, Vec<FunctionId>> = HashMap::default();
    for f in &m.functions {
        let body = !f.blocks.is_empty()
            && matches!(f.facts.linkage, Linkage::Defined | Linkage::Prebuilt)
            && f.facts.role != FnRole::AnyDispatcher;
        let cs = body.then(|| local_writes(f, &lazy)).flatten().or_else(|| {
            (f.facts.summary.has(Summary::READONLY) && f.facts.role != FnRole::AnyDispatcher)
                .then(Vec::new)
        });
        if let Some(cs) = cs {
            calls.insert(f.id, cs);
        }
    }
    closed(calls)
}

/// The candidates of `calls` (each with the functions it calls) that
/// call candidates only: the greatest fixed point.
fn closed(mut calls: HashMap<FunctionId, Vec<FunctionId>>) -> HashSet<FunctionId> {
    loop {
        let gone: Vec<FunctionId> = calls
            .iter()
            .filter(|(_, cs)| cs.iter().any(|c| !calls.contains_key(c)))
            .map(|(f, _)| *f)
            .collect();
        if gone.is_empty() {
            break;
        }
        for f in gone {
            calls.remove(&f);
        }
    }
    calls.into_keys().collect()
}

/// The functions `f` calls if it writes nothing else a caller reads
/// (`readonly`), else `None`.
fn local_writes(f: &MirFunction, lazy: &HashSet<&str>) -> Option<Vec<FunctionId>> {
    // Objects allocated here: locals assigned once, from an allocation.
    let mut defs: HashMap<LocalId, (u32, bool)> = HashMap::default();
    for p in &f.params {
        defs.insert(*p, (2, false));
    }
    for b in &f.blocks {
        for p in &b.params {
            defs.insert(*p, (2, false));
        }
        for s in &b.stmts {
            if let Statement::Assign { target, rvalue } = s {
                let alloc = matches!(
                    rvalue,
                    RValue::BufAlloc { .. } | RValue::HeapAlloc { .. } | RValue::HeapBox { .. }
                );
                let d = defs.entry(*target).or_insert((0, true));
                d.0 += 1;
                d.1 &= alloc;
            }
        }
    }
    let own = |o: &Operand| match o {
        Operand::Copy(l) => defs.get(l).is_some_and(|&(n, a)| n == 1 && a),
        Operand::Const(_) => false,
    };
    let mut calls = Vec::new();
    for b in &f.blocks {
        match b.terminator {
            Terminator::Unreachable => continue,
            Terminator::Suspend { .. } => return None,
            _ => {}
        }
        for s in &b.stmts {
            let ok = match s {
                Statement::Assign { rvalue, .. } => match rvalue {
                    RValue::Call { callee, .. } => {
                        calls.push(*callee);
                        true
                    }
                    RValue::StaticLoad { name, .. } => !lazy.contains(name.as_str()),
                    RValue::CallIndirect { .. }
                    | RValue::BufAtomic { .. }
                    | RValue::StaticAddr(_)
                    | RValue::RawLoad { volatile: true, .. } => false,
                    _ => true,
                },
                Statement::BufStore { buf: p, .. } | Statement::HeapStore { ptr: p, .. } => own(p),
                Statement::RawStore { .. } | Statement::StaticStore { .. } => false,
                Statement::ArrayWrite { .. } | Statement::StorageDead(_) | Statement::Loc(..) => {
                    true
                }
            };
            if !ok {
                return None;
            }
        }
    }
    Some(calls)
}

/// What the passes know of the functions a body calls.
pub struct Calls {
    /// `readonly`.
    pub ro: HashSet<FunctionId>,
    /// `pure`.
    pub pure: HashSet<FunctionId>,
}

impl Calls {
    pub fn of(m: &MirModule) -> Self {
        let ro = readonly(m);
        let pure = pure(m, &ro);
        Self { ro, pure }
    }
}

/// Functions of `ro` (`readonly`) whose result is a function of their
/// arguments and of the memory they read alone: on every way that
/// returns they allocate nothing (each object a call makes is another),
/// take no address, read no raw memory and no static that may change or
/// start, and call only such functions (the runtime's: `summary::pure`,
/// no clock or thread state). A call of one with the arguments of an
/// earlier call, no write between, has its result: had the earlier one
/// trapped, panicked or never returned, the later one would not run.
pub fn pure(m: &MirModule, ro: &HashSet<FunctionId>) -> HashSet<FunctionId> {
    let fixed: HashSet<&str> = m
        .statics
        .iter()
        .filter(|s| !s.is_mut && !s.is_extern && s.init_fn.is_none() && s.c.is_none())
        .map(|s| s.name.as_str())
        .collect();
    let mut calls: HashMap<FunctionId, Vec<FunctionId>> = HashMap::default();
    for f in m.functions.iter().filter(|f| ro.contains(&f.id)) {
        let cs = if f.blocks.is_empty() {
            let rt = f.facts.linkage == Linkage::Extern
                && f.facts.abi == Abi::Nabi
                && f.facts.link_name.is_none()
                && f.facts.wasm_import.is_none()
                && crate::summary::pure(&f.name);
            rt.then(Vec::new)
        } else if matches!(f.facts.linkage, Linkage::Defined | Linkage::Prebuilt)
            && f.facts.role == FnRole::Plain
            && f.pins.is_empty()
        {
            pure_calls(f, &fixed)
        } else {
            None
        };
        if let Some(cs) = cs {
            calls.insert(f.id, cs);
        }
    }
    closed(calls)
}

/// The functions `f` calls if the rest of its body is pure (`pure`;
/// `fixed`: the statics that never change), else `None`.
fn pure_calls(f: &MirFunction, fixed: &HashSet<&str>) -> Option<Vec<FunctionId>> {
    let mut calls = Vec::new();
    for b in &f.blocks {
        match b.terminator {
            Terminator::Unreachable => continue,
            Terminator::Suspend { .. } => return None,
            _ => {}
        }
        for s in &b.stmts {
            let ok = match s {
                Statement::Assign { rvalue, .. } => match rvalue {
                    RValue::Call { callee, .. } => {
                        calls.push(*callee);
                        true
                    }
                    RValue::StaticLoad { name, .. } => fixed.contains(name.as_str()),
                    RValue::Use(_)
                    | RValue::BinOp { .. }
                    | RValue::UnaryOp { .. }
                    | RValue::StructInit { .. }
                    | RValue::FieldRead { .. }
                    | RValue::Cast { .. }
                    | RValue::Bitcast { .. }
                    | RValue::Select { .. }
                    | RValue::WithField { .. }
                    | RValue::ArrayInit { .. }
                    | RValue::ArrayIndex { .. }
                    | RValue::FnAddr { .. }
                    | RValue::SizeOf { .. }
                    | RValue::BufLoad { .. }
                    | RValue::HeapLoad { .. }
                    | RValue::HeapField { .. } => true,
                    _ => false,
                },
                Statement::ArrayWrite { .. } | Statement::StorageDead(_) | Statement::Loc(..) => {
                    true
                }
                _ => false,
            };
            if !ok {
                return None;
            }
        }
    }
    Some(calls)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{BasicBlock, LocalDecl};
    use nabic_ir_common::{BlockId, ConstVal, FnFacts, PrimOp};

    const I64: MirTy = MirTy::Prim(PrimTy::I64);

    /// Function `id`: `_1 = rv; more; return _1`, of parameter `_0`.
    fn func(id: u32, rv: RValue, more: Vec<Statement>) -> MirFunction {
        let mut stmts = vec![Statement::Assign {
            target: LocalId(1),
            rvalue: rv,
        }];
        stmts.extend(more);
        MirFunction {
            id: FunctionId(id),
            def_id: None,
            name: format!("f{id}"),
            params: vec![LocalId(0)],
            locals: [MirTy::GcRef, I64]
                .into_iter()
                .enumerate()
                .map(|(i, ty)| LocalDecl {
                    id: LocalId(i as u32),
                    name: None,
                    ty,
                })
                .collect(),
            blocks: vec![BasicBlock {
                id: BlockId(0),
                params: Vec::new(),
                stmts,
                terminator: Terminator::Return(Some(Operand::Copy(LocalId(1)))),
            }],
            param_tys: vec![MirTy::GcRef],
            ret_ty: I64,
            span: nabic_diagnostic::Span::default(),
            facts: FnFacts::default(),
            strips: Vec::new(),
            handed: Vec::new(),
            pins: Vec::new(),
            dbg: crate::FnDbg::default(),
        }
    }

    const fn call(callee: u32) -> RValue {
        RValue::Call {
            callee: FunctionId(callee),
            args: Vec::new(),
            ret_ty: I64,
        }
    }

    /// A runtime declaration.
    fn runtime(id: u32, name: &str) -> MirFunction {
        let mut f = func(id, RValue::Use(Operand::Const(ConstVal::Unit)), Vec::new());
        f.name = name.into();
        f.blocks.clear();
        f.facts.linkage = Linkage::Extern;
        f
    }

    #[test]
    fn pure_functions() {
        let field = MirTy::Tuple(vec![I64]);
        let load = RValue::HeapField {
            ptr: Operand::Copy(LocalId(0)),
            ty: field.clone(),
            index: 0,
        };
        let sum = RValue::BinOp {
            op: PrimOp::Add,
            op_ty: I64,
            lhs: Operand::Const(ConstVal::Int {
                value: 1,
                ty: PrimTy::I64,
            }),
            rhs: Operand::Const(ConstVal::Int {
                value: 2,
                ty: PrimTy::I64,
            }),
        };
        let store = Statement::HeapStore {
            ptr: Operand::Copy(LocalId(0)),
            ty: field,
            index: 0,
            value: Operand::Copy(LocalId(1)),
        };
        let mut m = MirModule {
            functions: vec![
                // A load and arithmetic.
                func(0, load, vec![]),
                // Calls of pure ones, two of them a cycle.
                func(1, call(0), vec![]),
                func(2, call(3), vec![]),
                func(3, call(2), vec![]),
                // An allocation: each call's is another object.
                func(4, RValue::HeapAlloc { ty: I64 }, vec![]),
                // A clock, and what calls it.
                runtime(5, "nabi_time_now_ns"),
                func(6, call(5), vec![]),
                // Math.
                runtime(7, "nabi_f64_sin"),
                func(8, call(7), vec![]),
                // A store.
                func(9, sum, vec![store]),
            ],
            ..MirModule::default()
        };
        crate::summary::set_runtime(&mut m);
        let k = Calls::of(&m);
        let mut pure: Vec<u32> = k.pure.iter().map(|f| f.0).collect();
        pure.sort_unstable();
        assert_eq!(pure, [0, 1, 2, 3, 7, 8]);
        assert!(k.ro.contains(&FunctionId(4)) && k.ro.contains(&FunctionId(6)));
        assert!(!k.ro.contains(&FunctionId(9)));
    }
}
