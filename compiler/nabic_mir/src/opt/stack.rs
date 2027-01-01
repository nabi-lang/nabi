//! Allocations that need no heap, at `-O2` and up, after every other
//! pass (`escape` has scalarized what it could).
//!
//! Sinking: an allocation (and the values built of it, such as the
//! `any` holding a box) used on some ways out of its block only moves
//! into the successors that lead to a use: the other ways allocate
//! nothing. A successor taking a copy has the block as its only
//! predecessor, so no copy runs more often than the original did.
//!
//! Promotion: an object whose reference never outlives the frame moves
//! into it. The reference may be copied, passed along edges, read and
//! written through, and handed to a function shown not to keep it
//! (`summary::kept`); stored anywhere, returned, captured, boxed into an
//! `any`, called through a function value or passed to a function
//! without a body here, it stays on the heap.
//!
//! The collector never scans a frame object: a root or a field holding
//! its address is ignored, as any word outside the heap is. So only
//! objects whose payload holds no GC reference move, and a store of one
//! into a frame object (through a type-erased view) keeps it on the
//! heap. Its header is a heap object's (type `PLAIN_TYPE_ID`, no flags,
//! its size), so code reading the header reads what it would.
//!
//! One frame slot serves every run of an allocation in a loop: none of
//! the locals that may hold the reference is live where the allocation
//! runs, so the previous object is dead by then.

use crate::summary::Scratch;
use crate::{MirFunction, MirTy, Operand, RValue, Statement, Target, Terminator};
use nabic_core::{HashMap, HashSet};
use nabic_ir_common::{ConstVal, FnRole, FunctionId, Linkage, LocalId, PrimTy};
use nabir_abi::gc::{HEADER_SIZE, MIN_OBJECT_SIZE, PLAIN_TYPE_ID};

/// Bytes of one frame object at most, header included.
const MAX_OBJECT: u32 = 256;
/// Bytes of a frame's objects at most: a recursion through the function
/// (not calling itself directly) holds this much more per level.
const MAX_FRAME: u32 = 512;
/// Statements sinking may copy into successors in one function.
const MAX_COPIES: usize = 64;

/// What the callees of promoted references do with their parameters:
/// `(keeps_none, returns)` (`summary::kept`).
pub(crate) type Kept = HashMap<FunctionId, (u64, u64)>;

/// Whether the body of `f` is the one its calls run, so what it keeps
/// may be read from it: not C, and an `any` dispatcher only in a
/// program, whose dispatcher is the complete one (as the inliner takes
/// it); `library`: a library build.
pub(crate) fn analyzable(f: &MirFunction, library: bool) -> bool {
    !f.blocks.is_empty()
        && matches!(f.facts.linkage, Linkage::Defined | Linkage::Prebuilt)
        && (f.facts.role == FnRole::Plain
            || (f.facts.role == FnRole::AnyDispatcher
                && !library
                && f.facts.linkage == Linkage::Defined))
        && f.pins.is_empty()
}

/// Whether `f` makes an object promotion may move.
pub(crate) fn has_candidate(f: &MirFunction, t: &Target) -> bool {
    f.blocks
        .iter()
        .flat_map(|b| &b.stmts)
        .any(|s| matches!(s, Statement::Assign { rvalue, .. } if shape(rvalue, t).is_some()))
}

/// Sink and promote the allocations of `f`; whether anything changed.
pub(crate) fn run(f: &mut MirFunction, t: &Target, kept: &Kept) -> bool {
    if !f.pins.is_empty()
        || f.blocks
            .iter()
            .any(|b| matches!(b.terminator, Terminator::Suspend { .. }))
    {
        return false;
    }
    let pw = t.pointer_width;
    let a = sink(f, pw);
    a | promote(f, t, kept)
}

/// An allocation sinking may move: one that cannot fail but for want of
/// memory.
fn alloc(rv: &RValue, pw: u32) -> bool {
    matches!(rv, RValue::HeapBox { .. } | RValue::BufAlloc { .. }) && crate::opt::removable(rv, pw)
}

/// Move allocations, and the pure values built of them, from their
/// block into the successors that lead to a use.
fn sink(f: &mut MirFunction, pw: u32) -> bool {
    if !f
        .blocks
        .iter()
        .flat_map(|b| &b.stmts)
        .any(|s| matches!(s, Statement::Assign { target: _, rvalue } if alloc(rvalue, pw)))
    {
        return false;
    }
    let defs = crate::opt::escape::single_defs(f);
    let pinned = crate::opt::pinned(f);
    // The allocations and what is built of them, by local.
    let mut chain: HashSet<LocalId> = HashSet::default();
    loop {
        let more: Vec<LocalId> = defs
            .iter()
            .filter(|(l, rv)| {
                !chain.contains(*l)
                    && !pinned.contains(*l)
                    && (alloc(rv, pw) || (crate::opt::pure(rv, pw) && reads_any(rv, &chain)))
            })
            .map(|(l, _)| *l)
            .collect();
        if more.is_empty() {
            break;
        }
        chain.extend(more);
    }
    if chain.is_empty() {
        return false;
    }
    // And the pure values only they read (the value a box holds): those
    // follow them down. `None`: a reader that is no chain member's
    // assignment.
    let mut readers: HashMap<LocalId, Vec<Option<LocalId>>> = HashMap::default();
    for b in &f.blocks {
        for s in &b.stmts {
            let by = match s {
                Statement::Assign { target, .. } => Some(*target),
                _ => None,
            };
            crate::stmt_reads(s, &mut |u| readers.entry(u).or_default().push(by));
        }
        crate::term_reads(&b.terminator, &mut |u| {
            readers.entry(u).or_default().push(None);
        });
    }
    loop {
        let more: Vec<LocalId> = defs
            .iter()
            .filter(|(l, rv)| {
                !chain.contains(*l)
                    && !pinned.contains(*l)
                    && crate::opt::pure(rv, pw)
                    && readers
                        .get(*l)
                        .is_some_and(|rs| rs.iter().all(|r| r.is_some_and(|r| chain.contains(&r))))
            })
            .map(|(l, _)| *l)
            .collect();
        if more.is_empty() {
            break;
        }
        chain.extend(more);
    }
    let idx = crate::opt::index(f);
    let preds = crate::opt::preds(f, &idx);
    let succ: Vec<Vec<usize>> = f
        .blocks
        .iter()
        .map(|b| {
            crate::opt::succs(&b.terminator)
                .iter()
                .filter_map(|s| idx.get(&s.0).copied())
                .collect()
        })
        .collect();
    let mut copies = 0usize;
    let mut changed = false;
    // A copy lands at the top of a successor, where it may sink again:
    // a few rounds follow a chain down.
    for _ in 0..8 {
        let mut moved = false;
        for bi in 0..f.blocks.len() {
            let mut si = f.blocks[bi].stmts.len();
            while si > 0 {
                si -= 1;
                let Some(to) = sinks_to(f, &succ, &preds, &chain, bi, si) else {
                    continue;
                };
                if copies + to.len() > MAX_COPIES {
                    return changed;
                }
                copies += to.len();
                let s = f.blocks[bi].stmts.remove(si);
                for &t in &to {
                    f.blocks[t].stmts.insert(0, s.clone());
                }
                moved = true;
                changed = true;
            }
        }
        if !moved {
            break;
        }
    }
    changed
}

/// Whether `rv` reads a local of `ls`.
fn reads_any(rv: &RValue, ls: &HashSet<LocalId>) -> bool {
    let mut hit = false;
    crate::opt::rvalue_ops(rv, &mut |o| {
        hit |= matches!(o, Operand::Copy(l) if ls.contains(l));
    });
    hit
}

/// The successors (indices) statement `si` of block `bi` may move into,
/// if it may: a chain member read after it only beyond the block, by
/// successors that have this block as their only predecessor and see
/// its operands as it does.
fn sinks_to(
    f: &MirFunction,
    succ: &[Vec<usize>],
    preds: &[Vec<usize>],
    chain: &HashSet<LocalId>,
    bi: usize,
    si: usize,
) -> Option<Vec<usize>> {
    let b = &f.blocks[bi];
    let Statement::Assign { target: d, rvalue } = &b.stmts[si] else {
        return None;
    };
    if !chain.contains(d) || succ[bi].is_empty() {
        return None;
    }
    let mut ops: Vec<LocalId> = Vec::new();
    crate::opt::rvalue_ops(rvalue, &mut |o| {
        if let Operand::Copy(l) = o {
            ops.push(*l);
        }
    });
    // Nothing later in the block reads `d`, ends an operand's scope or
    // assigns an operand.
    for s in &b.stmts[si + 1..] {
        let mut read = false;
        crate::stmt_reads(s, &mut |u| read |= u == *d);
        if read {
            return None;
        }
        match s {
            Statement::StorageDead(l) if ops.contains(l) || l == d => return None,
            Statement::Assign { target, .. } if ops.contains(target) => return None,
            Statement::ArrayWrite { array, .. } if ops.contains(array) => return None,
            _ => {}
        }
    }
    let mut read = false;
    crate::term_reads(&b.terminator, &mut |u| read |= u == *d);
    if read {
        return None;
    }
    // The blocks reading `d`.
    let mut users: HashSet<usize> = HashSet::default();
    for (i, blk) in f.blocks.iter().enumerate() {
        let mut hit = blk.params.contains(d);
        for s in &blk.stmts {
            crate::stmt_reads(s, &mut |u| hit |= u == *d);
        }
        crate::term_reads(&blk.terminator, &mut |u| hit |= u == *d);
        if hit {
            users.insert(i);
        }
    }
    let mut to = Vec::new();
    for &t in &succ[bi] {
        if to.contains(&t) || !reaches(succ, t, bi, &users) {
            continue;
        }
        let tb = &f.blocks[t];
        if t == bi || preds[t].len() != 1 || tb.params.iter().any(|p| p == d || ops.contains(p)) {
            return None;
        }
        to.push(t);
    }
    // No successor needs it: dead, left to cleanup.
    (!to.is_empty()).then_some(to)
}

/// Whether a block of `users` is reachable from `from` without passing
/// through block `stop`.
fn reaches(succ: &[Vec<usize>], from: usize, stop: usize, users: &HashSet<usize>) -> bool {
    let mut seen = vec![false; succ.len()];
    let mut work = vec![from];
    seen[from] = true;
    while let Some(b) = work.pop() {
        if users.contains(&b) {
            return true;
        }
        for &n in &succ[b] {
            if n != stop && !seen[n] {
                seen[n] = true;
                work.push(n);
            }
        }
    }
    false
}

/// A frame object's payload: the type of the value a box holds, or the
/// length in words of a zeroed buffer.
#[derive(Clone, Debug)]
enum Shape {
    Box(Operand, MirTy),
    Buf(u32),
}

/// The shape of the object `rv` makes, if promotion may move it: a box
/// of a value that is no word of an `any` (that is no allocation) or a
/// buffer of constant length, holding no GC reference, aligned to at
/// most a word, and no bigger than `MAX_OBJECT`.
fn shape(rv: &RValue, t: &Target) -> Option<Shape> {
    let (s, payload, align) = match rv {
        RValue::HeapBox { value, ty } => {
            if t.any_inline(ty) || t.has_gc_ref(ty) || t.explicit_layout(ty) {
                return None;
            }
            let (size, align) = t.size_align(ty);
            (Shape::Box(value.clone(), ty.clone()), size, align)
        }
        RValue::BufAlloc {
            elem_ty,
            len: Operand::Const(c),
        } => {
            if t.has_gc_ref(elem_ty) || t.explicit_layout(elem_ty) {
                return None;
            }
            let n = crate::opt::int_val(c, PrimTy::Usize, t.pointer_width)?;
            let (size, align) = t.size_align(elem_ty);
            let bytes = u32::try_from(n).ok()?.checked_mul(size)?;
            if n <= 0 || bytes == 0 {
                return None;
            }
            (Shape::Buf(bytes.div_ceil(8)), bytes, align)
        }
        _ => return None,
    };
    (align <= 8 && total(payload) <= MAX_OBJECT).then_some(s)
}

/// An object's size with a `payload` of so many bytes: as the heap
/// rounds it.
const fn total(payload: u32) -> u32 {
    let n = (HEADER_SIZE + payload).next_multiple_of(8);
    if n < MIN_OBJECT_SIZE {
        MIN_OBJECT_SIZE
    } else {
        n
    }
}

/// Move the objects of `f` no reference to which outlives the frame
/// into it.
fn promote(f: &mut MirFunction, t: &Target, kept: &Kept) -> bool {
    // A deep recursion would hold every level's objects on the stack.
    let recursive = f.blocks.iter().flat_map(|b| &b.stmts).any(|s| {
        matches!(s, Statement::Assign { rvalue: RValue::Call { callee, .. }, .. } if *callee == f.id)
    });
    if recursive {
        return false;
    }
    let defs = crate::opt::escape::single_defs(f);
    let pinned = crate::opt::pinned(f);
    let mut objs: Vec<(LocalId, Shape)> = defs
        .iter()
        .filter(|(l, _)| !pinned.contains(*l))
        .filter_map(|(l, rv)| Some((*l, shape(rv, t)?)))
        .collect();
    if objs.is_empty() {
        return false;
    }
    objs.sort_by_key(|(l, _)| l.0);
    objs.truncate(64);
    let seeds: Vec<(LocalId, u64)> = (objs.iter().enumerate())
        .map(|(i, (l, _))| (*l, 1u64 << i))
        .collect();
    let callee = |c: FunctionId| kept.get(&c).copied().unwrap_or((0, 0));
    let mut sc = Scratch::default();
    let (esc, ret) = sc.run(f, &seeds, &callee, Some(t));
    let mut room = MAX_FRAME;
    let mut changed = false;
    for (i, (r, shape)) in objs.into_iter().enumerate() {
        let bit = 1u64 << i;
        if (esc | ret) & bit != 0 {
            continue;
        }
        let group: HashSet<LocalId> = (f.locals.iter())
            .map(|d| d.id)
            .filter(|l| sc.holds(*l) & bit != 0)
            .collect();
        if group.iter().any(|l| f.params.contains(l)) {
            continue;
        }
        let Some((bi, si)) = site(f, r) else {
            continue;
        };
        if live_before(f, &group, bi, si) {
            continue;
        }
        let Some(slot_ty) = slot(t, &shape) else {
            continue;
        };
        let size = t.size_align(&slot_ty).0;
        if size > room {
            continue;
        }
        room -= size;
        let s = crate::opt::fresh_local(f, slot_ty.clone());
        let mut fields = vec![
            Operand::Const(ConstVal::UInt {
                value: u128::from(PLAIN_TYPE_ID),
                ty: PrimTy::U32,
            }),
            Operand::Const(ConstVal::UInt {
                value: 0,
                ty: PrimTy::U32,
            }),
            word(u64::from(size)),
        ];
        match &shape {
            Shape::Box(v, _) => fields.push(v.clone()),
            Shape::Buf(words) => fields.extend((0..*words).map(|_| word(0))),
        }
        let stmts = &mut f.blocks[bi].stmts;
        stmts[si] = Statement::Assign {
            target: r,
            rvalue: RValue::AddrOf(s),
        };
        stmts.insert(
            si,
            Statement::Assign {
                target: s,
                rvalue: RValue::StructInit {
                    ty: slot_ty,
                    fields,
                },
            },
        );
        changed = true;
    }
    changed
}

const U64: MirTy = MirTy::Prim(PrimTy::U64);

const fn word(v: u64) -> Operand {
    Operand::Const(ConstVal::UInt {
        value: v as u128,
        ty: PrimTy::U64,
    })
}

/// The frame slot of an object of `shape`: the header's `type_id`,
/// `gc_flags` and `gc_word`, then the payload at `HEADER_SIZE` (a
/// buffer's as zero words), padded to `MIN_OBJECT_SIZE`; `None` when
/// the layout puts it elsewhere.
fn slot(t: &Target, shape: &Shape) -> Option<MirTy> {
    let mut fs = vec![MirTy::Prim(PrimTy::U32), MirTy::Prim(PrimTy::U32), U64];
    match shape {
        Shape::Box(_, ty) => fs.push(ty.clone()),
        Shape::Buf(words) => fs.extend((0..*words).map(|_| U64)),
    }
    let ty = MirTy::Tuple(fs);
    let (size, align) = t.size_align(&ty);
    let ok = t.field_offsets(&ty).get(3) == Some(&HEADER_SIZE)
        && align == 8
        && size == total(size - HEADER_SIZE);
    ok.then_some(ty)
}

/// Where `r` is assigned: block and statement index.
fn site(f: &MirFunction, r: LocalId) -> Option<(usize, usize)> {
    f.blocks.iter().enumerate().find_map(|(bi, b)| {
        b.stmts
            .iter()
            .position(|s| matches!(s, Statement::Assign { target, .. } if *target == r))
            .map(|si| (bi, si))
    })
}

/// Whether a local of `group` is live right before statement `si` of
/// block `bi`: a reference to the object an earlier run made may still
/// be read.
fn live_before(f: &MirFunction, group: &HashSet<LocalId>, bi: usize, si: usize) -> bool {
    let b = &f.blocks[bi];
    let out = crate::live_out_of(f, |l| group.contains(&l), |id| id == b.id);
    let mut live: HashSet<LocalId> = out.get(&b.id.0).into_iter().flatten().copied().collect();
    crate::term_reads(&b.terminator, &mut |u| {
        if group.contains(&u) {
            live.insert(u);
        }
    });
    for s in b.stmts[si..].iter().rev() {
        let (uses, def) = crate::stmt_uses(s);
        if let Some(d) = def {
            live.remove(&d);
        }
        live.extend(uses.into_iter().filter(|u| group.contains(u)));
    }
    !live.is_empty()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{BasicBlock, LocalDecl, MirModule};
    use nabic_ir_common::{Abi, BlockId, FnFacts, PrimOp};

    const I64: MirTy = MirTy::Prim(PrimTy::I64);
    const BOOL: MirTy = MirTy::Prim(PrimTy::Bool);

    fn pair() -> MirTy {
        MirTy::Tuple(vec![I64, I64])
    }

    const fn c(l: u32) -> Operand {
        Operand::Copy(LocalId(l))
    }

    const fn int(v: i128) -> Operand {
        Operand::Const(ConstVal::Int {
            value: v,
            ty: PrimTy::I64,
        })
    }

    const fn index(v: u128) -> Operand {
        Operand::Const(ConstVal::UInt {
            value: v,
            ty: PrimTy::Usize,
        })
    }

    const fn asg(t: u32, rvalue: RValue) -> Statement {
        Statement::Assign {
            target: LocalId(t),
            rvalue,
        }
    }

    const fn call(callee: u32, args: Vec<Operand>, ret_ty: MirTy) -> RValue {
        RValue::Call {
            callee: FunctionId(callee),
            args,
            ret_ty,
        }
    }

    const fn block(id: u32, stmts: Vec<Statement>, terminator: Terminator) -> BasicBlock {
        BasicBlock {
            id: BlockId(id),
            params: Vec::new(),
            stmts,
            terminator,
        }
    }

    const fn goto(to: u32) -> Terminator {
        Terminator::Goto {
            target: BlockId(to),
            args: Vec::new(),
        }
    }

    const fn branch(cond: u32, then_bb: u32, else_bb: u32) -> Terminator {
        Terminator::If {
            cond: c(cond),
            then_bb: BlockId(then_bb),
            then_args: Vec::new(),
            else_bb: BlockId(else_bb),
            else_args: Vec::new(),
        }
    }

    fn boxed(value: Operand) -> RValue {
        RValue::HeapBox { value, ty: pair() }
    }

    const fn lt(a: Operand, b: Operand) -> RValue {
        RValue::BinOp {
            op: PrimOp::Lt,
            op_ty: I64,
            lhs: a,
            rhs: b,
        }
    }

    /// Function `id` of locals `tys`, the first `params` of them its
    /// parameters.
    fn func(id: u32, params: usize, tys: Vec<MirTy>, blocks: Vec<BasicBlock>) -> MirFunction {
        MirFunction {
            id: FunctionId(id),
            def_id: None,
            name: format!("f{id}"),
            params: (0..params as u32).map(LocalId).collect(),
            param_tys: tys[..params].to_vec(),
            locals: (tys.into_iter().enumerate())
                .map(|(i, ty)| LocalDecl {
                    id: LocalId(i as u32),
                    name: None,
                    ty,
                })
                .collect(),
            blocks,
            ret_ty: I64,
            span: nabic_diagnostic::Span::default(),
            facts: FnFacts::default(),
            strips: Vec::new(),
            handed: Vec::new(),
            pins: Vec::new(),
            dbg: crate::FnDbg::default(),
        }
    }

    /// The callees: 1 reads its object, 2 keeps it in a static, 3 has
    /// no body, 4 hands it back, 5 stores a GC reference into it.
    fn callees() -> Vec<MirFunction> {
        let p = vec![MirTy::GcRef, I64];
        let read = RValue::HeapField {
            ptr: c(0),
            ty: pair(),
            index: 0,
        };
        let read = func(
            1,
            1,
            p.clone(),
            vec![block(0, vec![asg(1, read)], Terminator::Return(Some(c(1))))],
        );
        let store = Statement::StaticStore {
            name: "KEPT".into(),
            value: c(0),
            ty: MirTy::GcRef,
        };
        let keep = func(
            2,
            1,
            p.clone(),
            vec![block(0, vec![store], Terminator::Return(Some(int(0))))],
        );
        let mut unknown = func(3, 1, p.clone(), Vec::new());
        unknown.facts.linkage = Linkage::Extern;
        let mut back = func(
            4,
            1,
            p,
            vec![block(0, Vec::new(), Terminator::Return(Some(c(0))))],
        );
        back.ret_ty = MirTy::GcRef;
        let poke = Statement::BufStore {
            buf: c(0),
            index: index(0),
            value: c(1),
            elem_ty: MirTy::GcRef,
        };
        let poke = func(
            5,
            2,
            vec![MirTy::GcRef, MirTy::GcRef],
            vec![block(0, vec![poke], Terminator::Return(Some(int(0))))],
        );
        vec![read, keep, unknown, back, poke]
    }

    /// Promotion in function 0 of `fs` beside `callees`: whether `_1`
    /// moved into the frame.
    fn run_main(main: MirFunction) -> bool {
        let mut fs = vec![main];
        fs.extend(callees());
        let mut m = MirModule {
            functions: fs,
            target: Target::builtin("x86_64-unknown-linux-gnu"),
            ..MirModule::default()
        };
        let which: HashSet<FunctionId> = (m.functions.iter())
            .filter(|f| analyzable(f, false))
            .map(|f| f.id)
            .collect();
        let kept = crate::summary::kept(&m, &which);
        let t = m.target.clone();
        run(&mut m.functions[0], &t, &kept);
        let f = &m.functions[0];
        let moved = f.blocks.iter().flat_map(|b| &b.stmts).any(|s| {
            matches!(
                s,
                Statement::Assign {
                    target: LocalId(1),
                    rvalue: RValue::AddrOf(_)
                }
            )
        });
        if moved {
            // The slot: the header, then the payload.
            let slot = f.locals.last().map(|d| d.ty.clone());
            let want = MirTy::Tuple(vec![
                MirTy::Prim(PrimTy::U32),
                MirTy::Prim(PrimTy::U32),
                U64,
                pair(),
            ]);
            assert_eq!(slot, Some(want));
        }
        moved
    }

    /// `main(_0: i64)`: `_1 = heap_box (_0, _0)`, then `body` with locals
    /// `_2..` of `more`, returning `ret`; whether `_1` moved.
    fn promoted(more: Vec<MirTy>, body: Vec<Statement>, ret: Operand) -> bool {
        let mut tys = vec![I64, MirTy::GcRef];
        tys.extend(more);
        let v = tys.len() as u32;
        tys.push(pair());
        let mut stmts = vec![
            asg(
                v,
                RValue::StructInit {
                    ty: pair(),
                    fields: vec![c(0), c(0)],
                },
            ),
            asg(1, boxed(c(v))),
        ];
        stmts.extend(body);
        let main = func(
            0,
            1,
            tys,
            vec![block(0, stmts, Terminator::Return(Some(ret)))],
        );
        run_main(main)
    }

    #[test]
    fn promotes_what_stays_in_the_frame() {
        // Read here, copied, and read by a callee that keeps nothing.
        let field = RValue::HeapField {
            ptr: c(1),
            ty: pair(),
            index: 1,
        };
        assert!(promoted(
            vec![I64, MirTy::GcRef, I64],
            vec![
                asg(2, field),
                asg(3, RValue::Use(c(1))),
                asg(4, call(1, vec![c(3)], I64)),
            ],
            c(4),
        ));
        // Handed back by a callee and read.
        assert!(promoted(
            vec![MirTy::GcRef, I64],
            vec![
                asg(2, call(4, vec![c(1)], MirTy::GcRef)),
                asg(3, call(1, vec![c(2)], I64)),
            ],
            c(3),
        ));
    }

    #[test]
    fn keeps_on_the_heap_what_escapes() {
        // Returned.
        assert!(!promoted(Vec::new(), Vec::new(), c(1)));
        // Returned after a callee handed it back.
        assert!(!promoted(
            vec![MirTy::GcRef],
            vec![asg(2, call(4, vec![c(1)], MirTy::GcRef))],
            c(2),
        ));
        // Stored into another heap object.
        let buf = RValue::BufAlloc {
            elem_ty: MirTy::GcRef,
            len: index(1),
        };
        let store = Statement::BufStore {
            buf: c(2),
            index: index(0),
            value: c(1),
            elem_ty: MirTy::GcRef,
        };
        assert!(!promoted(
            vec![MirTy::GcRef],
            vec![asg(2, buf), store],
            int(0)
        ));
        // Kept by a callee.
        assert!(!promoted(
            vec![I64],
            vec![asg(2, call(2, vec![c(1)], I64))],
            c(2)
        ));
        // Passed to a function without a body here.
        assert!(!promoted(
            vec![I64],
            vec![asg(2, call(3, vec![c(1)], I64))],
            c(2)
        ));
        // A callee stores a GC reference into it, which the collector
        // would not see there.
        assert!(!promoted(
            vec![I64],
            vec![asg(2, call(5, vec![c(1), c(1)], I64))],
            c(2),
        ));
    }

    #[test]
    fn keeps_on_the_heap_what_is_captured_boxed_or_spawned() {
        let env = MirTy::Tuple(vec![MirTy::GcRef]);
        let code = MirTy::Fn(vec![MirTy::GcRef], Box::new(I64));
        let fat = MirTy::Tuple(vec![code.clone(), MirTy::GcRef]);
        // A closure capturing it: its environment, a heap box, holds the
        // reference.
        let capture = vec![
            asg(
                2,
                RValue::StructInit {
                    ty: env.clone(),
                    fields: vec![c(1)],
                },
            ),
            asg(
                3,
                RValue::HeapBox {
                    value: c(2),
                    ty: env.clone(),
                },
            ),
        ];
        let tys = vec![env, MirTy::GcRef];
        assert!(!promoted(tys.clone(), capture.clone(), int(0)));
        // A task spawned on that closure, by a runtime call.
        let mut spawn = capture;
        spawn.extend([
            asg(
                4,
                RValue::FnAddr {
                    callee: FunctionId(1),
                    fn_ty: code.clone(),
                },
            ),
            asg(
                5,
                RValue::StructInit {
                    ty: fat.clone(),
                    fields: vec![c(4), c(3)],
                },
            ),
            asg(6, call(3, vec![c(5)], I64)),
        ]);
        let mut more = tys;
        more.extend([code.clone(), fat, I64]);
        assert!(!promoted(more, spawn, c(6)));
        // Boxed into an `any`: its payload is a heap copy of a value
        // holding the reference.
        let any = crate::any_ty();
        let tag = Operand::Const(ConstVal::Int {
            value: 7,
            ty: PrimTy::I32,
        });
        let wrap = RValue::StructInit {
            ty: any.clone(),
            fields: vec![tag, c(1)],
        };
        let rebox = RValue::HeapBox {
            value: c(2),
            ty: any.clone(),
        };
        assert!(!promoted(
            vec![any, MirTy::GcRef],
            vec![asg(2, wrap), asg(3, rebox)],
            int(0),
        ));
        // Called through a function value: its code is unknown.
        let fnv = RValue::FnAddr {
            callee: FunctionId(1),
            fn_ty: code.clone(),
        };
        let indirect = RValue::CallIndirect {
            callee: c(2),
            args: vec![c(1)],
            arg_tys: vec![MirTy::GcRef],
            ret_ty: I64,
            abi: Abi::Nabi,
        };
        assert!(!promoted(
            vec![code, I64],
            vec![asg(2, fnv), asg(3, indirect)],
            c(3),
        ));
    }

    /// `main`: a loop making box `_1` each round and reading it; block 2
    /// keeps the last one in `_3`, which the next round reads after
    /// making its own when `carry`.
    fn loop_main(carry: bool) -> MirFunction {
        let read = call(1, vec![c(1)], I64);
        let last = call(1, vec![if carry { c(3) } else { c(1) }], I64);
        func(
            0,
            1,
            vec![I64, MirTy::GcRef, pair(), MirTy::GcRef, I64, BOOL],
            vec![
                block(0, vec![asg(3, boxed(c(2)))], goto(1)),
                block(
                    1,
                    vec![
                        asg(
                            2,
                            RValue::StructInit {
                                ty: pair(),
                                fields: vec![c(0), c(0)],
                            },
                        ),
                        asg(1, boxed(c(2))),
                        asg(4, read),
                        asg(4, last),
                        asg(5, lt(c(4), int(10))),
                    ],
                    branch(5, 2, 3),
                ),
                block(2, vec![asg(3, RValue::Use(c(1)))], goto(1)),
                block(3, Vec::new(), Terminator::Return(Some(c(4)))),
            ],
        )
    }

    #[test]
    fn reuses_a_slot_only_once_the_last_object_is_dead() {
        assert!(run_main(loop_main(false)));
        assert!(!run_main(loop_main(true)));
    }

    #[test]
    fn keeps_big_objects_and_gc_payloads_on_the_heap() {
        let t = Target::builtin("x86_64-unknown-linux-gnu");
        let of = |ty: MirTy| RValue::HeapBox { value: int(0), ty };
        assert!(shape(&of(pair()), &t).is_some());
        // Past `MAX_OBJECT`.
        assert!(shape(&of(MirTy::Array(Box::new(I64), 64)), &t).is_none());
        // Holding a GC reference.
        assert!(shape(&of(MirTy::Tuple(vec![I64, MirTy::GcRef])), &t).is_none());
        assert!(shape(&of(MirTy::Prim(PrimTy::Str)), &t).is_none());
        // The word of an `any`: no allocation.
        assert!(shape(&of(I64), &t).is_none());
        let buf = |elem_ty: MirTy, n: u128| RValue::BufAlloc {
            elem_ty,
            len: index(n),
        };
        assert!(matches!(
            shape(&buf(MirTy::Prim(PrimTy::U8), 3), &t),
            Some(Shape::Buf(1))
        ));
        assert!(shape(&buf(MirTy::Prim(PrimTy::U8), 0), &t).is_none());
        assert!(shape(&buf(I64, 64), &t).is_none());
        assert!(shape(&buf(MirTy::GcRef, 1), &t).is_none());
        let small = slot(&t, &Shape::Buf(1)).map(|s| t.size_align(&s));
        assert_eq!(small, Some((24, 8)));
    }

    /// bb0: `_1 = box; _2 = (7, _1); if _0 < 0`, bb1 passes `_2.1` to a
    /// callee, bb2 returns 0.
    fn branchy() -> MirFunction {
        let any = MirTy::Tuple(vec![MirTy::Prim(PrimTy::I32), MirTy::GcRef]);
        let tag = Operand::Const(ConstVal::Int {
            value: 7,
            ty: PrimTy::I32,
        });
        let wrap = RValue::StructInit {
            ty: any.clone(),
            fields: vec![tag, c(1)],
        };
        let field = RValue::FieldRead {
            target: c(2),
            index: 1,
            field_ty: MirTy::GcRef,
        };
        func(
            0,
            1,
            vec![I64, MirTy::GcRef, any, I64, BOOL, MirTy::GcRef],
            vec![
                block(
                    0,
                    vec![
                        asg(1, boxed(int(5))),
                        asg(2, wrap),
                        asg(4, lt(c(0), int(0))),
                    ],
                    branch(4, 1, 2),
                ),
                block(
                    1,
                    vec![asg(5, field), asg(3, call(2, vec![c(5)], I64))],
                    Terminator::Return(Some(c(3))),
                ),
                block(2, Vec::new(), Terminator::Return(Some(int(0)))),
            ],
        )
    }

    #[test]
    fn sinks_into_the_ways_that_use_it() {
        let mut f = branchy();
        assert!(sink(&mut f, 64));
        assert_eq!(f.blocks[0].stmts.len(), 1);
        assert!(matches!(
            f.blocks[1].stmts[..2],
            [
                Statement::Assign {
                    target: LocalId(1),
                    rvalue: RValue::HeapBox { .. }
                },
                Statement::Assign {
                    target: LocalId(2),
                    ..
                }
            ]
        ));
        assert!(f.blocks[2].stmts.is_empty());
        // A successor with another predecessor takes no copy.
        let mut g = branchy();
        g.blocks.push(block(3, Vec::new(), goto(1)));
        assert!(!sink(&mut g, 64));
        // Nor one past a read in the block.
        let mut h = branchy();
        h.blocks[0].terminator = Terminator::Return(Some(int(0)));
        h.blocks[0].stmts.push(asg(3, call(1, vec![c(1)], I64)));
        assert!(!sink(&mut h, 64));
    }
}
