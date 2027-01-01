//! Values over [`BIG`] bytes, arrays over [`ARRAY`], passed by address and changed in place.
//!
//! HIR passes a `ref` parameter in and out by value: the callee returns
//! it, the caller assigns it back. Of a big one that is two copies a
//! call, whatever the callee touches. So here a function takes a big
//! parameter as the address of the caller's place: a `ref` one is read
//! and written there and leaves the result; one by value is read there,
//! or copied on entry by a body that writes it. Inside a big value,
//! reads and writes go to the bytes named, not through copies of the
//! structs around them.
//!
//! What a function takes this way ([`Sig`]) follows from its HIR
//! signature alone, so a caller of a prebuilt function agrees. Function
//! values keep passing by value: their wrappers call the function
//! (`finish_fn_values`). Closure and coroutine bodies, called through
//! values only, do too.
//!
//! The caller hands out an address only for the call, of a local of its
//! own or of what it was handed: nothing else reaches those bytes
//! meanwhile. Where that would not hold (the same local twice in one
//! call, a later argument writing what the callee reads), the argument
//! is a copy. So it is in a coroutine, whose locals live in its frame
//! between uses.

#[allow(clippy::wildcard_imports)]
use crate::lower::*;
use touch::{Places, Touch};

/// Bytes a parameter may have and still go by value.
pub const BIG: u32 = 256;

/// Bytes of an array alike: indexed by a variable it is in memory anyway,
/// and by value would be copied there by the caller and again here.
const ARRAY: u32 = 16;

fn big(t: &MirTy, target: &Target) -> bool {
    let most = if matches!(t, MirTy::Array(..)) {
        ARRAY
    } else {
        BIG
    };
    target.size_align(t).0 > most
}

/// Bytes an element of a big local may have and still be changed in a copy.
const ELEM: u32 = 64;

/// How a parameter is passed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pass {
    Value,
    /// By address, only read.
    In,
    /// By address, written: field `.0` of HIR's packed result.
    Ref(u32),
}

/// The result of a function that never returns, `ref` values packed
/// behind it or not.
fn never(ret: &HirTy) -> bool {
    match ret {
        HirTy::Tuple(ts) => ts.first() == Some(&HirTy::Never),
        t => *t == HirTy::Never,
    }
}

/// The signature of a function taking a big parameter.
pub struct Sig {
    pub pass: Vec<Pass>,
    /// The parameters' own types.
    pub tys: Vec<MirTy>,
    /// HIR's packed result; `one`: it is a single `ref` value itself.
    pub full: MirTy,
    pub one: bool,
    /// What is really returned: `full` but for the big `ref` values.
    pub ret: MirTy,
    /// What the body does with each parameter, everything if not known.
    pub touch: Vec<Touch>,
}

impl Sig {
    fn new(f: &HirFunction, module: &HirModule, target: &Target) -> Option<Self> {
        let plain = f.facts.abi == Abi::Nabi
            && f.facts.linkage != Linkage::Extern
            && f.facts.role == FnRole::Plain
            && f.facts.simd.is_none()
            // Called through an `extern` declaration, which knows no more.
            && f.facts.export_name.is_none()
            // A caller with nothing to do after the call roots nothing
            // for it: the callee's copy is all the collector sees.
            && !never(&f.ret_ty)
            && !f.is_async
            && !f.is_generator;
        let maybe = |t: &HirTy| !matches!(t, HirTy::Prim(_) | HirTy::Unit | HirTy::Fn(..));
        if !plain || !f.params.iter().any(|p| maybe(&p.ty)) {
            return None;
        }
        let tys: Vec<MirTy> = f
            .params
            .iter()
            .map(|p| lower_ty(&p.ty, module, target))
            .collect();
        let big = |t: &MirTy| big(t, target);
        if !tys.iter().any(big) {
            return None;
        }
        // Where the packed result holds each `ref` parameter
        // (`mono::ref_packed`): none in a deferred one, a future of cells.
        let refs: Vec<usize> = (0..f.params.len())
            .filter(|&i| f.params[i].by_ref)
            .collect();
        let one = refs.len() == 1 && f.ret_ty == f.params[refs[0]].ty;
        let slots: Vec<(usize, u32)> = match &f.ret_ty {
            _ if one => vec![(refs[0], 0)],
            HirTy::Tuple(ts) if !refs.is_empty() && ts.len() >= refs.len() => {
                let lead = ts.len() - refs.len();
                let at: Vec<_> = refs.iter().zip(lead..).map(|(&i, k)| (i, k)).collect();
                if lead > 1 || at.iter().any(|&(i, k)| ts[k] != f.params[i].ty) {
                    Vec::new()
                } else {
                    at.into_iter().map(|(i, k)| (i, k as u32)).collect()
                }
            }
            _ => Vec::new(),
        };
        let pass: Vec<Pass> = tys
            .iter()
            .enumerate()
            .map(|(i, t)| match slots.iter().find(|s| s.0 == i) {
                _ if !big(t) => Pass::Value,
                Some(&(_, k)) => Pass::Ref(k),
                None => Pass::In,
            })
            .collect();
        let full = lower_ty(&f.ret_ty, module, target);
        let mut sig = Self {
            pass,
            tys,
            full,
            one,
            ret: MirTy::Unit,
            touch: vec![Touch::all(); f.params.len()],
        };
        sig.ret = match &sig.full {
            _ if !sig.writes() => sig.full.clone(),
            _ if one => MirTy::Unit,
            MirTy::Tuple(ts) => {
                let mut kept: Vec<MirTy> = (0..)
                    .zip(ts)
                    .filter(|(k, _)| !sig.is_ref(*k))
                    .map(|(_, t)| t.clone())
                    .collect();
                match kept.len() {
                    0 => MirTy::Unit,
                    1 => kept.remove(0),
                    _ => MirTy::Tuple(kept),
                }
            }
            t => t.clone(),
        };
        Some(sig)
    }

    /// Whether it writes a parameter in place.
    pub fn writes(&self) -> bool {
        self.pass.iter().any(|p| matches!(p, Pass::Ref(_)))
    }

    /// Whether field `k` of `full` is a parameter written in place.
    fn is_ref(&self, k: u32) -> bool {
        self.pass.contains(&Pass::Ref(k))
    }

    /// The fields of `full` that are returned.
    fn kept(&self) -> Vec<u32> {
        let n = match &self.full {
            _ if self.one => 1,
            MirTy::Tuple(ts) => ts.len() as u32,
            _ => 0,
        };
        (0..n).filter(|k| !self.is_ref(*k)).collect()
    }

    /// The MIR parameter types.
    pub fn params(&self) -> Vec<MirTy> {
        self.pass
            .iter()
            .zip(&self.tys)
            .map(|(p, t)| {
                if *p == Pass::Value {
                    t.clone()
                } else {
                    usize_ty()
                }
            })
            .collect()
    }
}

/// The functions of `module` taking a big parameter.
pub fn sigs(module: &HirModule, target: &Target) -> HashMap<FunctionId, Sig> {
    let mut out: HashMap<FunctionId, Sig> = module
        .functions
        .iter()
        .filter_map(|f| Some((f.id, Sig::new(f, module, target)?)))
        .collect();
    if out.is_empty() {
        return out;
    }
    for b in module.functions.iter().filter_map(|f| f.body.as_ref()) {
        nabic_hir::each_block(b, &mut |e| {
            if let HirExprKind::ClosureValue { fn_id: id, .. }
            | HirExprKind::CoroNew { body_fn: id, .. } = &e.kind
            {
                out.remove(id);
            }
        });
    }
    touch::fill(module, &mut out);
    out
}

pub const fn usize_ty() -> MirTy {
    MirTy::Prim(PrimTy::Usize)
}

fn word(v: u32) -> Operand {
    Operand::Const(ConstVal::UInt {
        value: v.into(),
        ty: PrimTy::Usize,
    })
}

/// A local and the fields to follow in it.
pub type Path = (LocalId, Vec<u32>);

/// The result of a call that wrote parameters in place, standing for the
/// local HIR gives the packed one.
pub struct Back {
    callee: FunctionId,
    ret: Operand,
    refs: Vec<Written>,
}

/// A parameter a call wrote: its field of the packed result, where it
/// is, and the place that is, if a place of this function's.
struct Written {
    field: u32,
    addr: Operand,
    ty: MirTy,
    place: Option<Path>,
}

/// The place `e` names by fields alone.
pub fn path(e: &HirExpr) -> Option<Path> {
    match &e.kind {
        HirExprKind::Local(l) => Some((*l, Vec::new())),
        HirExprKind::FieldRead {
            target,
            field_index: i,
            ..
        }
        | HirExprKind::TupleField {
            target, index: i, ..
        } if !matches!(target.ty, HirTy::Throws { .. }) => {
            let (l, mut p) = path(target)?;
            p.push(*i);
            Some((l, p))
        }
        _ => None,
    }
}

/// The place `e` a call may write (`mono::writable_place`): fields only,
/// no tuple's.
pub fn out_path(e: &HirExpr) -> Option<Path> {
    match &e.kind {
        HirExprKind::Local(_) => path(e),
        HirExprKind::FieldRead { target, .. } => out_path(target).and_then(|_| path(e)),
        _ => None,
    }
}

pub fn overlap(a: &Path, b: &Path) -> bool {
    let n = a.1.len().min(b.1.len());
    a.0 == b.0 && a.1[..n] == b.1[..n]
}

/// What `local = value` writes: `local` rebuilt with one field replaced
/// (however deep) writes that field.
pub fn written(local: LocalId, value: &HirExpr) -> (Path, &HirExpr) {
    let mut at = (local, Vec::new());
    let mut v = value;
    while let HirExprKind::WithField {
        target,
        field_index,
        value,
        ..
    } = &v.kind
        && path(target).as_ref() == Some(&at)
    {
        at.1.push(*field_index);
        v = value;
    }
    (at, v)
}

/// Whether some statement `s` in `b` or in a block below it has `f(s)`.
fn any_stmt(b: &HirBlock, f: &mut impl FnMut(&HirStmt) -> bool) -> bool {
    let mut found = b.stmts.iter().any(&mut *f);
    nabic_hir::each_block(b, &mut |e| found |= own_stmts(e, f));
    found
}

fn own_stmts(e: &HirExpr, f: &mut impl FnMut(&HirStmt) -> bool) -> bool {
    match &e.kind {
        HirExprKind::Block(b)
        | HirExprKind::While { body: b, .. }
        | HirExprKind::Loop { body: b, .. }
        | HirExprKind::If { then_block: b, .. } => b.stmts.iter().any(f),
        _ => false,
    }
}

/// Whether `s` writes some of `p`.
pub fn stmt_writes(s: &HirStmt, p: &Path) -> bool {
    match s {
        HirStmt::Assign { local, value } => overlap(&written(*local, value).0, p),
        HirStmt::ArrayAssign {
            array_local, path, ..
        } => overlap(&(*array_local, path.clone()), p),
        _ => false,
    }
}

/// Whether evaluating `e` may write some of `p`.
pub fn writes(e: &HirExpr, p: &Path) -> bool {
    let mut found = false;
    nabic_hir::each_expr(e, &mut |e| {
        found |= own_stmts(e, &mut |s| stmt_writes(s, p))
            || matches!(&e.kind, HirExprKind::AddrOf { place } if root(place) == Some(p.0));
    });
    found
}

/// The local place `e` is in.
pub fn root(e: &HirExpr) -> Option<LocalId> {
    match &e.kind {
        HirExprKind::Local(l) => Some(*l),
        HirExprKind::FieldRead { target: t, .. } => root(t),
        HirExprKind::TupleField { target: t, .. } if !matches!(t.ty, HirTy::Throws { .. }) => {
            root(t)
        }
        HirExprKind::ArrayIndex { array, .. } => root(array),
        _ => None,
    }
}

/// Whether `body` writes parameter `l`, or takes its address.
fn body_writes(body: &HirBlock, l: LocalId) -> bool {
    let p = (l, Vec::new());
    let mut found = any_stmt(body, &mut |s| stmt_writes(s, &p));
    nabic_hir::each_block(body, &mut |e| {
        found |= matches!(&e.kind, HirExprKind::AddrOf { place } if root(place) == Some(l));
    });
    found
}

impl FnBuilder<'_> {
    pub(crate) fn is_big(&self, t: &MirTy) -> bool {
        big(t, self.target)
    }

    /// Take the parameters as `sig` passes them; the MIR parameters.
    pub(crate) fn big_params(&mut self, f: &HirFunction, sig: &Sig) -> Vec<LocalId> {
        let mut entry = Vec::new();
        let mut out = Vec::new();
        for ((p, pass), ty) in f.params.iter().zip(&sig.pass).zip(&sig.tys) {
            if *pass == Pass::Value {
                out.push(p.local);
                continue;
            }
            let a = self.fresh_local(usize_ty());
            out.push(a);
            let Some(body) = &f.body else { continue };
            if *pass == Pass::In && body_writes(body, p.local) {
                entry.push(Statement::Assign {
                    target: p.local,
                    rvalue: RValue::RawLoad {
                        addr: Operand::Copy(a),
                        ty: ty.clone(),
                        volatile: false,
                    },
                });
                continue;
            }
            self.locals[a.0 as usize].name = self.locals[p.local.0 as usize].name.take();
            self.at.insert(p.local, a);
        }
        if f.body.is_some() {
            for s in entry {
                self.push_stmt(s);
            }
        }
        out
    }

    /// The locals standing for what is elsewhere hold nothing.
    pub(crate) fn forget_big(&mut self) {
        if self.at.is_empty() && self.back.is_empty() {
            return;
        }
        let gone = |l: &LocalId| self.at.contains_key(l) || self.back.contains_key(l);
        for l in self.locals.iter_mut().filter(|l| gone(&l.id)) {
            l.ty = MirTy::Unit;
        }
        for b in &mut self.blocks {
            (b.stmts).retain(|s| !matches!(s, Statement::StorageDead(l) if gone(l)));
        }
    }

    /// The type of `at` in local `at.0`.
    /// [`written`], but no deeper than what has an address.
    fn stored<'e>(&self, local: LocalId, value: &'e HirExpr) -> (Path, &'e HirExpr) {
        let (mut at, mut v) = (value, None);
        let mut depth = 0;
        while let HirExprKind::WithField { target, value, .. } = &at.kind {
            if self.bits_of(&target.ty).is_some() {
                v = Some(at);
                break;
            }
            (at, depth) = (value, depth + 1);
        }
        let (mut path, x) = written(local, value);
        match v {
            Some(v) if path.1.len() > depth => {
                path.1.truncate(depth);
                (path, v)
            }
            _ => (path, x),
        }
    }

    fn path_ty(&self, at: &Path) -> MirTy {
        let mut ty = &self.locals[at.0.0 as usize].ty;
        for k in &at.1 {
            if let MirTy::Struct(_, ps) | MirTy::Tuple(ps) = ty {
                ty = &ps[*k as usize];
            }
        }
        ty.clone()
    }

    fn path_offset(&self, at: &Path) -> u32 {
        let mut ty = &self.locals[at.0.0 as usize].ty;
        let mut off = 0;
        for k in &at.1 {
            if let MirTy::Struct(_, ps) | MirTy::Tuple(ps) = ty {
                off += self.target.field_offsets(ty)[*k as usize];
                ty = &ps[*k as usize];
            }
        }
        off
    }

    pub(crate) fn set(&mut self, ty: MirTy, rvalue: RValue) -> Operand {
        let l = self.fresh_local(ty);
        self.push_stmt(Statement::Assign { target: l, rvalue });
        Operand::Copy(l)
    }

    fn bin(&mut self, op: PrimOp, lhs: Operand, rhs: Operand) -> Operand {
        self.set(
            usize_ty(),
            RValue::BinOp {
                op,
                op_ty: usize_ty(),
                lhs,
                rhs,
            },
        )
    }

    fn plus(&mut self, base: Operand, off: u32) -> Operand {
        if off == 0 {
            base
        } else {
            self.bin(PrimOp::WrappingAdd, base, word(off))
        }
    }

    fn load(&mut self, addr: Operand, ty: MirTy) -> Operand {
        if ty == MirTy::Unit {
            return Operand::Const(ConstVal::Unit);
        }
        let rvalue = RValue::RawLoad {
            addr,
            ty: ty.clone(),
            volatile: false,
        };
        self.set(ty, rvalue)
    }

    fn put(&mut self, addr: Operand, value: Operand, ty: MirTy) {
        if ty != MirTy::Unit {
            self.push_stmt(Statement::RawStore {
                addr,
                value,
                ty,
                volatile: false,
            });
        }
    }

    /// Where local `l` starts.
    fn start(&mut self, l: LocalId) -> Operand {
        match self.at.get(&l) {
            Some(a) => Operand::Copy(*a),
            None => self.set(usize_ty(), RValue::AddrOf(l)),
        }
    }

    /// The address of element `index` of the `len` `elem`s at `base`,
    /// checked.
    fn elem_at(
        &mut self,
        base: Operand,
        (index, index_ty): (Operand, &MirTy),
        elem: &MirTy,
        len: u32,
    ) -> Operand {
        let i = self.cast_to(index, index_ty, &usize_ty());
        let i = self.bin(PrimOp::Index, i, word(len));
        let size = self.target.size_align(elem).0;
        let off = self.bin(PrimOp::WrappingMul, i, word(size));
        self.bin(PrimOp::WrappingAdd, base, off)
    }

    /// The place `e` (`root(e)` is some local) as a base and an offset;
    /// element indices are evaluated and checked.
    fn place(&mut self, e: &HirExpr) -> (Operand, u32) {
        match &e.kind {
            HirExprKind::FieldRead {
                target,
                field_index: i,
                ..
            }
            | HirExprKind::TupleField {
                target, index: i, ..
            } => {
                let (b, off) = self.place(target);
                let at = self.target.field_offsets(&self.ty(&target.ty))[*i as usize];
                (b, off + at)
            }
            HirExprKind::ArrayIndex {
                array,
                index,
                elem_ty,
            } => {
                let (b, off) = self.place(array);
                let i = self.lower_expr_to_operand(index);
                self.push_loc(e.span);
                let (ity, elem) = (self.ty(&index.ty), self.ty(elem_ty));
                let len = match self.ty(&array.ty) {
                    MirTy::Array(_, n) => n,
                    _ => 0,
                };
                (self.elem_at(b, (i, &ity), &elem, len), off)
            }
            HirExprKind::Local(l) => (self.start(*l), 0),
            _ => unreachable!("not a place"),
        }
    }

    pub(crate) fn place_addr(&mut self, e: &HirExpr) -> Operand {
        let (b, off) = self.place(e);
        self.plus(b, off)
    }

    /// `e`'s local, if `e` is a place this function has the bytes of.
    fn place_root(&self, e: &HirExpr) -> Option<LocalId> {
        root(e).filter(|l| !self.back.contains_key(l) && !self.in_bits(e))
    }

    /// Whether a place on the way to `e` (not `e`, not its local) is big:
    /// reading `e` through it would copy it.
    fn through_big(&self, e: &HirExpr) -> bool {
        let (HirExprKind::FieldRead { target: up, .. }
        | HirExprKind::TupleField { target: up, .. }
        | HirExprKind::ArrayIndex { array: up, .. }) = &e.kind
        else {
            return false;
        };
        !matches!(up.kind, HirExprKind::Local(_))
            && (self.is_big(&self.ty(&up.ty)) || self.through_big(up))
    }

    /// The big locals of `body` whose address it uses: passed to a call,
    /// or to reach into a big value inside them. The others stay values,
    /// which the optimizer can take apart.
    pub(crate) fn placed_in(&self, body: &HirBlock) -> HashSet<LocalId> {
        let mut out = HashSet::default();
        any_stmt(body, &mut |s| {
            let l = match s {
                HirStmt::Assign { local, value } => {
                    let at = written(*local, value).0;
                    let up = |n: usize| self.path_ty(&(at.0, at.1[..n].to_vec()));
                    (1..at.1.len())
                        .any(|n| self.is_big(&up(n)))
                        .then_some(*local)
                }
                // An element HIR copies out to change.
                HirStmt::Let { local, init } if self.temps[local.0 as usize] => {
                    let wide = self.target.size_align(&self.ty(&init.ty)).0 > ELEM;
                    root(init).filter(|_| wide && path(init).is_none())
                }
                _ => None,
            };
            out.extend(l);
            false
        });
        nabic_hir::each_block(body, &mut |e| match &e.kind {
            HirExprKind::Call { callee, args } => {
                if let Some(sig) = self.sigs.get(callee) {
                    let by = args.iter().zip(&sig.pass).filter(|a| *a.1 != Pass::Value);
                    out.extend(by.filter_map(|(a, _)| root(a)));
                }
            }
            HirExprKind::FieldRead { .. }
            | HirExprKind::TupleField { .. }
            | HirExprKind::ArrayIndex { .. }
                if self.through_big(e) =>
            {
                out.extend(root(e));
            }
            _ => {}
        });
        out.retain(|l| self.is_big(&self.locals[l.0 as usize].ty));
        out
    }

    /// Read `e` where it lies, if it is in a big value.
    pub(crate) fn big_read(&mut self, e: &HirExpr) -> Option<Operand> {
        if !self.has_big {
            return None;
        }
        match &e.kind {
            HirExprKind::Local(l) => {
                if let Some(a) = self.at.get(l) {
                    let (a, ty) = (*a, self.locals[l.0 as usize].ty.clone());
                    return Some(self.load(Operand::Copy(a), ty));
                }
                let b = self.back.get(l)?;
                let (callee, ret) = (b.callee, b.ret.clone());
                let sig = &self.sigs[&callee];
                let (full, one) = (sig.full.clone(), sig.one);
                let refs = b
                    .refs
                    .iter()
                    .map(|w| (w.field, w.addr.clone(), w.ty.clone()));
                let refs: Vec<_> = refs.collect();
                return Some(if one {
                    let (_, a, ty) = refs.into_iter().next()?;
                    self.load(a, ty)
                } else {
                    self.packed(callee, &ret, refs, full)
                });
            }
            HirExprKind::TupleField { target, index, .. }
                if let HirExprKind::Local(t) = &target.kind
                    && let Some(b) = self.back.get(t) =>
            {
                let (callee, ret) = (b.callee, b.ret.clone());
                if let Some(w) = b.refs.iter().find(|w| w.field == *index) {
                    let (a, ty) = (w.addr.clone(), w.ty.clone());
                    return Some(self.load(a, ty));
                }
                return Some(self.kept_field(callee, &ret, *index));
            }
            HirExprKind::FieldRead { .. }
            | HirExprKind::TupleField { .. }
            | HirExprKind::ArrayIndex { .. } => {}
            _ => return None,
        }
        let l = self.place_root(e)?;
        if !self.at.contains_key(&l) {
            // An element of an array field has a form of its own.
            let elem =
                matches!(&e.kind, HirExprKind::ArrayIndex { array, .. } if path(array).is_some());
            if elem || !self.placed.contains(&l) || !self.through_big(e) {
                return None;
            }
        }
        let a = self.place_addr(e);
        let ty = self.ty(&e.ty);
        Some(self.load(a, ty))
    }

    /// Field `k` of the packed result of `callee`, out of what it
    /// returned.
    fn kept_field(&mut self, callee: FunctionId, ret: &Operand, k: u32) -> Operand {
        let sig = &self.sigs[&callee];
        let kept = sig.kept();
        if kept.len() == 1 {
            return ret.clone();
        }
        let at = kept.iter().position(|x| *x == k).expect("a returned field");
        let MirTy::Tuple(ts) = &sig.ret else {
            unreachable!("several fields are a tuple")
        };
        let ty = ts[at].clone();
        self.set(
            ty.clone(),
            RValue::FieldRead {
                target: ret.clone(),
                index: at as u32,
                field_ty: ty,
            },
        )
    }

    /// The packed result HIR sees, built whole.
    fn packed(
        &mut self,
        callee: FunctionId,
        ret: &Operand,
        refs: Vec<(u32, Operand, MirTy)>,
        full: MirTy,
    ) -> Operand {
        let n = match &full {
            MirTy::Tuple(ts) => ts.len() as u32,
            _ => 0,
        };
        let fields = (0..n)
            .map(|k| match refs.iter().find(|r| r.0 == k) {
                Some((_, a, ty)) => self.load(a.clone(), ty.clone()),
                None => self.kept_field(callee, ret, k),
            })
            .collect();
        self.set(full.clone(), RValue::StructInit { ty: full, fields })
    }

    /// `e`'s value in memory of its own, and where.
    fn spill(&mut self, e: &HirExpr, ty: &MirTy) -> Operand {
        let v = self.lower_expr_to_operand(e);
        let l = self.set(ty.clone(), RValue::Use(v));
        let Operand::Copy(l) = l else { unreachable!() };
        self.set(usize_ty(), RValue::AddrOf(l))
    }

    /// Call `callee`, which has a [`Sig`]: what it returned, and the
    /// parameters it wrote.
    fn big_call(&mut self, callee: FunctionId, args: &[HirExpr]) -> Back {
        let sigs = self.sigs;
        let sig = &sigs[&callee];
        let of = |i: usize| -> Option<Path> {
            out_path(&args[i]).filter(|p| !self.back.contains_key(&p.0))
        };
        let outs: Vec<(usize, Path)> = (0..args.len())
            .filter(|&i| matches!(sig.pass[i], Pass::Ref(_)))
            .filter_map(|i| Some((i, of(i)?)))
            .collect();
        let clash = |i: usize, p: &Path| outs.iter().any(|(j, q)| *j != i && overlap(p, q));
        let mut ops = Vec::with_capacity(args.len());
        let mut refs = Vec::new();
        for (i, a) in args.iter().enumerate() {
            let ty = &sig.tys[i];
            match sig.pass[i] {
                Pass::Value => ops.push(self.operand_at(args, i)),
                Pass::In => {
                    let here = self.place_root(a).is_some_and(|l| {
                        // In an element: anything in the local counts.
                        let (p, reads) = match path(a) {
                            Some(p) => (p.clone(), sig.touch[i].reads.under(&p.1)),
                            None => ((l, Vec::new()), Places::All),
                        };
                        let hits = |b| touch::of(b, l, sigs).writes.meets(&reads);
                        !clash(i, &p) && !args[i + 1..].iter().any(|b| writes(b, &p) && hits(b))
                    });
                    ops.push(if here {
                        self.place_addr(a)
                    } else {
                        self.spill(a, ty)
                    });
                }
                Pass::Ref(field) => {
                    let place = outs.iter().find(|o| o.0 == i).map(|o| o.1.clone());
                    let place = place.filter(|p| !self.coro && !clash(i, p));
                    let addr = if place.is_some() {
                        self.place_addr(a)
                    } else {
                        self.spill(a, ty)
                    };
                    ops.push(addr.clone());
                    refs.push(Written {
                        field,
                        addr,
                        ty: ty.clone(),
                        place,
                    });
                }
            }
        }
        let ret = self.set(
            sig.ret.clone(),
            RValue::Call {
                callee,
                args: ops,
                ret_ty: sig.ret.clone(),
            },
        );
        Back { callee, ret, refs }
    }

    /// `callee(args)` as HIR sees it, if it takes a big parameter.
    pub(crate) fn big_value(&mut self, callee: FunctionId, args: &[HirExpr]) -> Option<Operand> {
        let sigs = self.sigs;
        let sig = sigs.get(&callee)?;
        let b = self.big_call(callee, args);
        if !sig.writes() {
            return Some(b.ret);
        }
        let mut refs = b.refs.into_iter().map(|w| (w.field, w.addr, w.ty));
        if sig.one {
            let (_, a, ty) = refs.next()?;
            return Some(self.load(a, ty));
        }
        let refs = refs.collect();
        Some(self.packed(callee, &b.ret, refs, sig.full.clone()))
    }

    /// `let local = init`, a call writing parameters in place: `local`
    /// stands for its packed result.
    pub(crate) fn big_let(&mut self, local: LocalId, init: &HirExpr) -> bool {
        let HirExprKind::Call { callee, args } = &init.kind else {
            return false;
        };
        if !self.sigs.get(callee).is_some_and(Sig::writes) {
            return false;
        }
        let b = self.big_call(*callee, args);
        self.back.insert(local, b);
        true
    }

    /// `local = value` where only part of a big value changes, or what a
    /// call wrote in place comes back.
    pub(crate) fn big_assign(&mut self, local: LocalId, value: &HirExpr) -> bool {
        if !self.has_big {
            return false;
        }
        let (at, v) = self.stored(local, value);
        let from = match &v.kind {
            HirExprKind::Local(t) => self.back.get(t).map(|b| (b, 0)),
            HirExprKind::TupleField { target, index, .. } => match &target.kind {
                HirExprKind::Local(t) => self.back.get(t).map(|b| (b, *index)),
                _ => None,
            },
            _ => None,
        };
        if let Some((b, k)) = from
            && (b.refs.iter()).any(|w| w.field == k && w.place.as_ref() == Some(&at))
        {
            return true;
        }
        if !self.at.contains_key(&local)
            && (self.coro || at.1.is_empty() || !self.placed.contains(&local))
        {
            return false;
        }
        let ty = self.path_ty(&at);
        let v = self.lower_expr_to_operand(v);
        let base = self.start(local);
        let a = self.plus(base, self.path_offset(&at));
        self.put(a, v, ty);
        true
    }

    /// `at[index] = value` in a parameter written in place.
    pub(crate) fn big_store(
        &mut self,
        (local, fields): (LocalId, &[u32]),
        index: &HirExpr,
        value: &HirExpr,
        elem: &HirTy,
    ) -> bool {
        if !self.at.contains_key(&local) {
            return false;
        }
        let at = (local, fields.to_vec());
        let i = self.lower_expr_to_operand(index);
        let v = self.lower_expr_to_operand(value);
        let (ity, elem) = (self.ty(&index.ty), self.ty(elem));
        let len = match self.path_ty(&at) {
            MirTy::Array(_, n) => n,
            _ => 0,
        };
        let base = self.start(local);
        let e = self.elem_at(base, (i, &ity), &elem, len);
        let a = self.plus(e, self.path_offset(&at));
        self.put(a, v, elem);
        true
    }

    /// The value `e` this function returns, as its [`Sig`] does: the
    /// parameters it hands back are stored in place.
    pub(crate) fn big_return(&mut self, e: &HirExpr) -> Operand {
        let Some(own) = self.own.filter(|s| s.sig.writes()) else {
            return self.lower_expr_to_operand(e);
        };
        let sig = own.sig;
        let param = |k: u32| {
            let i = sig.pass.iter().position(|p| *p == Pass::Ref(k))?;
            Some(own.params[i].local)
        };
        match &e.kind {
            HirExprKind::Block(b) if b.label.is_none() => {
                for k in 0..b.stmts.len() {
                    self.block_stmt(b, k);
                }
                return match &b.trailing {
                    Some(t) => self.big_return(t),
                    None => Operand::Const(ConstVal::Unit),
                };
            }
            HirExprKind::Local(l) if sig.one && param(0) == Some(*l) => {
                return Operand::Const(ConstVal::Unit);
            }
            _ => {}
        }
        // The fields: `None`, the parameter itself, already in place.
        let fields: Vec<Option<Operand>> = match &e.kind {
            HirExprKind::Tuple { fields } if !sig.one => (0..)
                .zip(fields)
                .map(|(k, x)| match x.kind {
                    HirExprKind::Local(l) if param(k) == Some(l) => None,
                    _ => Some(self.lower_expr_to_operand(x)),
                })
                .collect(),
            _ => {
                let v = self.lower_expr_to_operand(e);
                match &sig.full {
                    _ if sig.one => vec![Some(v)],
                    MirTy::Tuple(ts) if matches!(v, Operand::Copy(_)) => (0..)
                        .zip(ts)
                        .map(|(k, t)| {
                            Some(self.set(
                                t.clone(),
                                RValue::FieldRead {
                                    target: v.clone(),
                                    index: k,
                                    field_ty: t.clone(),
                                },
                            ))
                        })
                        .collect(),
                    // It never returns.
                    _ => return Operand::Const(ConstVal::Unit),
                }
            }
        };
        let mut kept = Vec::new();
        for (k, v) in (0..).zip(fields) {
            let Some(p) = param(k) else {
                kept.extend(v);
                continue;
            };
            if let Some(v) = v {
                let ty = self.locals[p.0 as usize].ty.clone();
                let a = self.start(p);
                self.put(a, v, ty);
            }
        }
        match kept.len() {
            0 => Operand::Const(ConstVal::Unit),
            1 => kept.remove(0),
            _ => self.set(
                sig.ret.clone(),
                RValue::StructInit {
                    ty: sig.ret.clone(),
                    fields: kept,
                },
            ),
        }
    }
}

/// The function being lowered: its parameters and how they come.
#[derive(Clone, Copy)]
pub struct Own<'a> {
    pub sig: &'a Sig,
    pub params: &'a [nabic_hir::HirParam],
}

/// The body of `f`'s value wrapper (`finish_fn_values`) where `f` takes
/// big parameters: `args` are its own, by value; what it returns is the
/// packed result.
pub fn wrapper_body(
    f: FunctionId,
    sig: &Sig,
    args: &[LocalId],
    locals: &mut Vec<LocalDecl>,
) -> (Vec<Statement>, Option<Operand>) {
    let mut stmts = Vec::new();
    let mut set = |stmts: &mut Vec<Statement>, ty: MirTy, rvalue: RValue| {
        let id = LocalId(u32::try_from(locals.len()).expect("too many locals"));
        locals.push(LocalDecl { id, name: None, ty });
        stmts.push(Statement::Assign { target: id, rvalue });
        Operand::Copy(id)
    };
    let ops = args
        .iter()
        .zip(&sig.pass)
        .map(|(l, p)| match p {
            Pass::Value => Operand::Copy(*l),
            _ => set(&mut stmts, usize_ty(), RValue::AddrOf(*l)),
        })
        .collect();
    let ret = set(
        &mut stmts,
        sig.ret.clone(),
        RValue::Call {
            callee: f,
            args: ops,
            ret_ty: sig.ret.clone(),
        },
    );
    if !sig.writes() {
        return (stmts, (sig.ret != MirTy::Unit).then_some(ret));
    }
    let arg = |k: u32| {
        let i = sig.pass.iter().position(|p| *p == Pass::Ref(k))?;
        Some(Operand::Copy(args[i]))
    };
    if sig.one {
        return (stmts, arg(0));
    }
    let MirTy::Tuple(ts) = &sig.full else {
        unreachable!("a packed result is a tuple")
    };
    let kept = sig.kept();
    let fields = (0..)
        .zip(ts)
        .map(|(k, t)| match arg(k) {
            Some(a) => a,
            None if kept.len() == 1 => ret.clone(),
            None => {
                let index = kept.iter().position(|x| *x == k).expect("returned") as u32;
                let rvalue = RValue::FieldRead {
                    target: ret.clone(),
                    index,
                    field_ty: t.clone(),
                };
                set(&mut stmts, t.clone(), rvalue)
            }
        })
        .collect();
    let all = set(
        &mut stmts,
        sig.full.clone(),
        RValue::StructInit {
            ty: sig.full.clone(),
            fields,
        },
    );
    (stmts, Some(all))
}
