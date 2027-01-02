//! Loop-invariant code motion. A pure, non-trapping computation in a loop
//! (`opt::pure`: no load, no call, no checked arithmetic that could
//! panic) whose operands the loop never assigns, into a local assigned
//! only there, moves to a preheader in front of the loop: computed once
//! instead of every iteration.
//!
//! So does a load of a field of a GC object (a list's length, its
//! buffer) the loop cannot change: nothing in it may write the field
//! (`alias`), and the object is one the code in front of the loop or
//! the loop header already reads, so the early read is of a live
//! object. A field of an argument also counts when only bounds checks
//! stand between the header and its read (`checked_bases`). An element
//! load (the row of `a[i][k]`) moves from the header only, where nothing
//! but loads and pure code comes before it: past a branch, a bounds
//! check may guard it.
//!
//! Checked integer arithmetic moves when the header runs it before
//! anything else that could trap or be seen: every entry to the loop
//! would panic there first thing. Its place in the source moves with it.
//!
//! A raw load (`bare::ptr`, not volatile) moves when the loop writes
//! no memory at all but fresh objects (raw bytes may be any other
//! object's, or an addressed local's) and the header runs it before
//! anything that could trap: every entry to the loop reads the same
//! address first thing, so the early read is one the loop made.

use crate::opt::alias::{self, Eff};
use crate::{MirFunction, MirTy, Operand, RValue, Statement, Terminator};
use nabic_core::{HashMap, HashSet};
use nabic_ir_common::{FunctionId, LocalId, PrimOp, PrimTy};

/// `ro`: the functions whose calls write nothing (`alias::readonly`).
pub fn hoist(f: &mut MirFunction, pw: u32, ro: &HashSet<FunctionId>) -> bool {
    hoist_from(f, pw, ro, 2)
}

/// `hoist`, moves of any kind out of at most `loops` loops.
pub fn hoist_from(f: &mut MirFunction, pw: u32, ro: &HashSet<FunctionId>, loops: u32) -> bool {
    let idx = crate::opt::index(f);
    if !crate::opt::cyclic(f, &idx, &crate::opt::rpo(f, &idx)) {
        return false;
    }
    let mut changed = false;
    // Each round may make room for an outer loop's move.
    for _ in 0..loops {
        if !round(f, pw, ro, false) {
            break;
        }
        changed = true;
    }
    // Then the field loads of innermost loops (a list's length and
    // buffer), which counted and vector loops need out, however many
    // loops came first.
    for _ in 0..64 {
        if !round(f, pw, ro, true) {
            break;
        }
        changed = true;
    }
    changed
}

/// Moves what one loop may out of it (`inner`: only field loads and what
/// the header computes, of an innermost loop); whether it did.
fn round(f: &mut MirFunction, pw: u32, ro: &HashSet<FunctionId>, inner: bool) -> bool {
    let idx = crate::opt::index(f);
    let preds = crate::opt::preds(f, &idx);
    let dom = crate::opt::Dom::new(f, &idx, &preds);
    // Back edges `b -> h` with `h` dominating `b`, by header.
    let mut loops: HashMap<usize, Vec<usize>> = HashMap::default();
    for (b, bb) in f.blocks.iter().enumerate() {
        for s in crate::opt::succs(&bb.terminator) {
            let h = idx[&s.0];
            if dom.dominates(h, b) {
                loops.entry(h).or_default().push(b);
            }
        }
    }
    let mut headers: Vec<usize> = loops.keys().copied().collect();
    headers.sort_unstable();
    for &h in &headers {
        if h == 0 || !f.blocks[h].params.is_empty() {
            continue;
        }
        let body = body(&preds, h, &loops[&h]);
        if inner && headers.iter().any(|x| *x != h && body.contains(x)) {
            continue;
        }
        let safe = safe_bases(f, &dom, h, &idx);
        if let Some(moved) = invariants(f, h, &body, &safe, pw, ro, inner) {
            let ids: HashSet<u32> = body.iter().map(|&b| f.blocks[b].id.0).collect();
            place(f, h, &ids, moved);
            return true;
        }
    }
    false
}

/// Locals holding a live GC object whenever the loop of header `h` is
/// entered.
pub fn safe_bases(
    f: &MirFunction,
    dom: &crate::opt::Dom,
    h: usize,
    idx: &HashMap<u32, usize>,
) -> HashSet<LocalId> {
    let mut safe = live_bases(f, dom, h);
    safe.extend(checked_bases(f, h, idx));
    safe
}

/// The blocks of the natural loop of header `h` with latches `ls`.
fn body(preds: &[Vec<usize>], h: usize, ls: &[usize]) -> HashSet<usize> {
    let mut body: HashSet<usize> = HashSet::from_iter([h]);
    let mut work: Vec<usize> = ls.to_vec();
    while let Some(b) = work.pop() {
        if body.insert(b) {
            work.extend(preds[b].iter().copied());
        }
    }
    body
}

/// The base local of a GC object access.
const fn base(s: &Statement) -> Option<LocalId> {
    match s {
        Statement::Assign {
            rvalue:
                RValue::HeapField {
                    ptr: Operand::Copy(l),
                    ..
                }
                | RValue::HeapLoad {
                    ptr: Operand::Copy(l),
                    ..
                }
                | RValue::BufLoad {
                    buf: Operand::Copy(l),
                    ..
                },
            ..
        }
        | Statement::BufStore {
            buf: Operand::Copy(l),
            ..
        }
        | Statement::HeapStore {
            ptr: Operand::Copy(l),
            ..
        } => Some(*l),
        _ => None,
    }
}

/// Locals holding a live GC object whenever loop header `h` is entered:
/// an access through one runs in `h` (before the loop could leave), or
/// in a block dominating `h` with the local assigned once.
fn live_bases(f: &MirFunction, dom: &crate::opt::Dom, h: usize) -> HashSet<LocalId> {
    let mut defs: HashMap<LocalId, usize> = HashMap::default();
    for p in &f.params {
        *defs.entry(*p).or_default() += 1;
    }
    for b in &f.blocks {
        for p in &b.params {
            *defs.entry(*p).or_default() += 2;
        }
        for s in &b.stmts {
            if let Some(l) = crate::liveness::stmt_uses(s).1 {
                *defs.entry(l).or_default() += 1;
            }
            if let Statement::ArrayWrite { array, .. } | Statement::StorageDead(array) = s {
                *defs.entry(*array).or_default() += 2;
            }
        }
    }
    let mut out = alias::fresh(f);
    for (bi, b) in f.blocks.iter().enumerate() {
        let here = bi == h;
        if !(here || dom.reachable(bi) && dom.dominates(bi, h)) {
            continue;
        }
        for s in &b.stmts {
            if let Some(l) = base(s)
                && (here || defs.get(&l) == Some(&1))
            {
                out.insert(l);
            }
        }
    }
    out
}

/// More such locals: fields of arguments and of call results (a list's
/// handle), and new objects, that every entry to the loop at `h` reads
/// or panics on a bounds check first. Neither alone would do: an argument
/// may be the payload of a `none`, and what a check guards may be
/// anything; but no bounds check tells a `none`.
fn checked_bases(f: &MirFunction, h: usize, idx: &HashMap<u32, usize>) -> Vec<LocalId> {
    // Each local's one assignment; `None`: several.
    let mut defs: HashMap<LocalId, Option<&RValue>> = HashMap::default();
    for p in &f.params {
        defs.insert(*p, None);
    }
    for b in &f.blocks {
        for p in &b.params {
            defs.insert(*p, None);
        }
        for s in &b.stmts {
            match s {
                Statement::Assign { target, rvalue } => {
                    (defs.entry(*target))
                        .and_modify(|d| *d = None)
                        .or_insert(Some(rvalue));
                }
                Statement::ArrayWrite { array: l, .. } | Statement::StorageDead(l) => {
                    defs.insert(*l, None);
                }
                _ => {}
            }
        }
    }
    let one = |l: &LocalId| defs.get(l).copied().flatten();
    let given = |l: &LocalId| match one(l) {
        Some(RValue::FieldRead {
            target: Operand::Copy(a),
            ..
        }) => f.params.contains(a) || matches!(one(a), Some(RValue::Call { .. })),
        Some(RValue::BufAlloc { .. } | RValue::HeapAlloc { .. }) => true,
        _ => false,
    };
    let panics = |b: usize| matches!(f.blocks[b].terminator, Terminator::Unreachable);
    let mut out = Vec::new();
    let mut seen = HashSet::default();
    let mut at = h;
    while seen.insert(at) {
        let b = &f.blocks[at];
        for s in &b.stmts {
            if let Some(l) = base(s)
                && given(&l)
            {
                out.push(l);
            }
        }
        at = match &b.terminator {
            Terminator::Goto { target, .. } => idx[&target.0],
            Terminator::If {
                cond: Operand::Copy(c),
                then_bb,
                else_bb,
                ..
            } if b.stmts.iter().any(|s| {
                matches!(s, Statement::Assign {
                    target,
                    rvalue: RValue::BinOp {
                        op: PrimOp::Lt | PrimOp::Le | PrimOp::Gt | PrimOp::Ge,
                        op_ty: MirTy::Prim(PrimTy::Usize),
                        ..
                    },
                } if target == c)
            }) =>
            {
                match (idx[&then_bb.0], idx[&else_bb.0]) {
                    (t, e) if panics(t) => e,
                    (t, e) if panics(e) => t,
                    _ => break,
                }
            }
            _ => break,
        };
    }
    out
}

/// Takes the invariant statements out of the loop `body` (header `h`),
/// in order; loads only through `safe` bases, and outside the header only
/// loads with `loads`.
fn invariants(
    f: &mut MirFunction,
    h: usize,
    body: &HashSet<usize>,
    safe: &HashSet<LocalId>,
    pw: u32,
    ro: &HashSet<FunctionId>,
    loads: bool,
) -> Option<Vec<Statement>> {
    // A pin's assignments stay put; what reads one may move.
    let pinned = crate::opt::pinned(f);
    let memory = crate::opt::memory(f);
    let addressed = crate::addressed(f);
    let fresh = alias::reach(f);
    // What the loop may write; `None`: anything. A write of an addressed
    // local is one of memory.
    let mut effs: Option<Vec<Eff>> = Some(Vec::new());
    for &bi in body {
        for s in &f.blocks[bi].stmts {
            let set = match s {
                Statement::Assign { target: l, .. }
                | Statement::ArrayWrite { array: l, .. }
                | Statement::StorageDead(l) => addressed.contains(l),
                _ => false,
            };
            match (alias::effect(s, ro), &mut effs) {
                (_, None) => {}
                (_, e) if set => *e = None,
                (Eff::None, _) => {}
                (Eff::Any, e) => *e = None,
                (e, Some(v)) => v.push(e),
            }
        }
    }
    let invariant_load = |rv: &RValue| {
        let Some(a) = alias::load(rv) else {
            return false;
        };
        (matches!(rv, RValue::RawLoad { .. } | RValue::BufLoad { .. })
            || matches!(rv, RValue::HeapField { .. } | RValue::HeapLoad { .. })
                && matches!(&a.base, Operand::Copy(x) if safe.contains(x)))
            && effs
                .as_ref()
                .is_some_and(|v| !v.iter().any(|e| alias::clobbers(e, &a, &fresh)))
    };
    // Locals assigned in the loop, and how often in the function.
    let mut set_in: HashSet<LocalId> = HashSet::default();
    let mut defs: HashMap<LocalId, usize> = HashMap::default();
    let mut defs_in: HashMap<LocalId, usize> = HashMap::default();
    let mut ended: HashSet<LocalId> = HashSet::default();
    for (bi, b) in f.blocks.iter().enumerate() {
        let inside = body.contains(&bi);
        for p in &b.params {
            *defs.entry(*p).or_default() += 2;
            if inside {
                set_in.insert(*p);
                *defs_in.entry(*p).or_default() += 2;
            }
        }
        for s in &b.stmts {
            let l = match s {
                Statement::Assign { target, .. } => *target,
                Statement::ArrayWrite { array, .. } => *array,
                Statement::StorageDead(l) => {
                    ended.insert(*l);
                    *l
                }
                _ => continue,
            };
            *defs.entry(l).or_default() += 1;
            if inside {
                set_in.insert(l);
                *defs_in.entry(l).or_default() += 1;
            }
        }
    }
    for p in &f.params {
        *defs.entry(*p).or_default() += 2;
    }
    // `t`, assigned elsewhere too (a copy of the loop): this assignment is
    // the loop's only one, and every entry to the loop runs it before any
    // read of `t`.
    let only_here = |f: &MirFunction, bi: usize, i: usize, t: LocalId| {
        bi == h
            && defs_in.get(&t) == Some(&1)
            && !f.params.contains(&t)
            && f.blocks[h].stmts[..i].iter().all(|s| {
                let mut read = false;
                crate::stmt_reads(s, &mut |l| read |= l == t);
                !read
            })
    };
    let mut blocks: Vec<usize> = body.iter().copied().collect();
    blocks.sort_unstable();
    let mut moved = Vec::new();
    loop {
        let mut more = false;
        for &bi in &blocks {
            let mut i = 0;
            while i < f.blocks[bi].stmts.len() {
                let s = &f.blocks[bi].stmts[i];
                let Statement::Assign { target, rvalue } = s else {
                    i += 1;
                    continue;
                };
                let t = *target;
                let mut ops = Vec::new();
                crate::coro::rvalue_operands(rvalue, &mut ops);
                // A raw load runs first thing on every entry: in the
                // header, after nothing that could trap.
                let raw = || {
                    bi == h
                        && invariant_load(rvalue)
                        && f.blocks[h].stmts[..i].iter().all(|s| match s {
                            Statement::Assign { rvalue, .. } => crate::opt::pure(rvalue, pw),
                            _ => crate::opt::marker(s),
                        })
                };
                let element = || {
                    bi == h
                        && invariant_load(rvalue)
                        && f.blocks[h].stmts[..i].iter().all(|s| match s {
                            Statement::Assign { target, rvalue } => {
                                !addressed.contains(target)
                                    && (crate::opt::pure(rvalue, pw)
                                        || matches!(
                                            rvalue,
                                            RValue::HeapField { .. }
                                                | RValue::HeapLoad { .. }
                                                | RValue::BufLoad { .. }
                                        ))
                            }
                            _ => crate::opt::marker(s),
                        })
                };
                // Checked arithmetic, first thing on every entry.
                let first = matches!(rvalue, RValue::BinOp {
                    op: PrimOp::Add | PrimOp::Sub | PrimOp::Mul,
                    op_ty: MirTy::Prim(p),
                    ..
                } if p.is_int())
                    && bi == h
                    && f.blocks[h].stmts[..i].iter().all(|s| match s {
                        Statement::Assign { target, rvalue } => {
                            !addressed.contains(target) && crate::opt::removable(rvalue, pw)
                        }
                        _ => crate::opt::marker(s),
                    });
                let load = match rvalue {
                    RValue::RawLoad { .. } => raw(),
                    RValue::BufLoad { .. } => element(),
                    _ => invariant_load(rvalue),
                };
                let fits = !matches!(rvalue, RValue::Use(_))
                    && (((!loads || bi == h) && crate::opt::pure(rvalue, pw)) || load || first)
                    && (defs.get(&t) == Some(&1) || only_here(f, bi, i, t))
                    && !pinned.contains(&t)
                    && !ended.contains(&t)
                    && ops.iter().all(|o| match o {
                        Operand::Const(_) => true,
                        Operand::Copy(l) => !set_in.contains(l) && !memory.contains(l),
                    });
                if fits {
                    if first && let Some(at) = place_of(&f.blocks[bi].stmts[..i]) {
                        moved.push(at);
                    }
                    moved.push(f.blocks[bi].stmts.remove(i));
                    set_in.remove(&t);
                    more = true;
                } else {
                    i += 1;
                }
            }
        }
        if !more {
            break;
        }
    }
    (!moved.is_empty()).then_some(moved)
}

/// The source place in force after `stmts`.
fn place_of(stmts: &[Statement]) -> Option<Statement> {
    let at = stmts.iter().rev().find(|s| matches!(s, Statement::Loc(..)));
    at.cloned()
}

/// Puts `moved` in front of loop header `h` (body ids `ids`): at the end
/// of its only outside predecessor when that one only jumps to it, else
/// in a new block the outside edges go through.
fn place(f: &mut MirFunction, h: usize, ids: &HashSet<u32>, moved: Vec<Statement>) {
    let hid = f.blocks[h].id;
    let outside: Vec<usize> = f
        .blocks
        .iter()
        .enumerate()
        .filter(|(_, b)| !ids.contains(&b.id.0) && crate::opt::succs(&b.terminator).contains(&hid))
        .map(|(i, _)| i)
        .collect();
    if let [p] = outside[..]
        && matches!(&f.blocks[p].terminator, Terminator::Goto { target, args } if *target == hid && args.is_empty())
    {
        f.blocks[p].stmts.extend(moved);
        return;
    }
    let pre = crate::opt::fresh_block(f);
    for &p in &outside {
        for s in crate::opt::succs_mut(&mut f.blocks[p].terminator) {
            if *s == hid {
                *s = pre;
            }
        }
    }
    let mut b = crate::opt::empty_block(
        pre,
        Terminator::Goto {
            target: hid,
            args: Vec::new(),
        },
    );
    b.stmts = moved;
    f.blocks.insert(h, b);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{BasicBlock, LocalDecl};
    use nabic_ir_common::{BlockId, ConstVal};

    const I64: MirTy = MirTy::Prim(PrimTy::I64);
    const USZ: MirTy = MirTy::Prim(PrimTy::Usize);
    const BOOL: MirTy = MirTy::Prim(PrimTy::Bool);

    const fn x(l: u32) -> Operand {
        Operand::Copy(LocalId(l))
    }

    const fn int(v: i128) -> Operand {
        Operand::Const(ConstVal::Int {
            value: v,
            ty: PrimTy::I64,
        })
    }

    const fn set(t: u32, rvalue: RValue) -> Statement {
        Statement::Assign {
            target: LocalId(t),
            rvalue,
        }
    }

    const fn load(volatile: bool) -> RValue {
        RValue::RawLoad {
            addr: x(0),
            ty: I64,
            volatile,
        }
    }

    const fn add(t: u32, a: Operand, b: Operand) -> Statement {
        set(
            t,
            RValue::BinOp {
                op: PrimOp::WrappingAdd,
                op_ty: I64,
                lhs: a,
                rhs: b,
            },
        )
    }

    const fn block(id: u32, stmts: Vec<Statement>, terminator: Terminator) -> BasicBlock {
        BasicBlock {
            id: BlockId(id),
            params: Vec::new(),
            stmts,
            terminator,
        }
    }

    const fn goto(t: u32) -> Terminator {
        Terminator::Goto {
            target: BlockId(t),
            args: Vec::new(),
        }
    }

    /// `_0` an address, `_1` the sum, `_2` the count, `_3` the test, `_4`
    /// the load, `_5` scratch: `loop { head; _4 = *_0; _1 += _4; body;
    /// _2 -= 1; if _2 > 0 continue }`, the load in the header unless
    /// `in_body` (behind a test).
    fn summing(
        head: Vec<Statement>,
        body: Vec<Statement>,
        volatile: bool,
        in_body: bool,
    ) -> MirFunction {
        let tys = [USZ, I64, I64, BOOL, I64, I64, MirTy::GcRef];
        let mut h = head;
        let mut b = Vec::new();
        if in_body {
            b.push(set(4, load(volatile)));
        } else {
            h.push(set(4, load(volatile)));
        }
        b.push(add(1, x(1), x(4)));
        b.extend(body);
        b.push(add(2, x(2), int(-1)));
        b.push(set(
            3,
            RValue::BinOp {
                op: PrimOp::Gt,
                op_ty: I64,
                lhs: x(2),
                rhs: int(0),
            },
        ));
        let test = |c: u32, t: u32, e: u32| Terminator::If {
            cond: x(c),
            then_bb: BlockId(t),
            then_args: Vec::new(),
            else_bb: BlockId(e),
            else_args: Vec::new(),
        };
        let blocks = vec![
            block(0, vec![set(1, RValue::Use(int(0)))], goto(1)),
            block(1, h, goto(2)),
            block(2, b, test(3, 1, 3)),
            block(3, vec![], Terminator::Return(Some(x(1)))),
        ];
        let mut f = MirFunction {
            id: FunctionId(0),
            def_id: None,
            name: "f".into(),
            params: vec![LocalId(0), LocalId(2), LocalId(6)],
            locals: tys
                .iter()
                .enumerate()
                .map(|(i, t)| LocalDecl {
                    id: LocalId(i as u32),
                    name: None,
                    ty: t.clone(),
                })
                .collect(),
            blocks,
            param_tys: vec![USZ, I64, MirTy::GcRef],
            ret_ty: I64,
            span: nabic_diagnostic::Span::default(),
            facts: nabic_ir_common::FnFacts::default(),
            strips: Vec::new(),
            handed: Vec::new(),
            pins: Vec::new(),
            dbg: crate::FnDbg::default(),
        };
        if in_body {
            // The body runs only when the header's test holds.
            f.blocks[1].terminator = test(5, 2, 3);
            f.blocks[1]
                .stmts
                .insert(0, set(5, RValue::Use(Operand::Const(ConstVal::Bool(true)))));
        }
        f
    }

    /// Raw loads left in the loop (blocks 1 and 2).
    fn in_loop(f: &MirFunction) -> usize {
        f.blocks
            .iter()
            .filter(|b| b.id.0 == 1 || b.id.0 == 2)
            .flat_map(|b| &b.stmts)
            .filter(|s| {
                matches!(
                    s,
                    Statement::Assign {
                        rvalue: RValue::RawLoad { .. },
                        ..
                    }
                )
            })
            .count()
    }

    fn hoisted(mut f: MirFunction, ro: &[u32]) -> MirFunction {
        let ro: HashSet<FunctionId> = ro.iter().map(|&i| FunctionId(i)).collect();
        hoist(&mut f, 64, &ro);
        f
    }

    #[test]
    fn a_raw_load_of_a_loop_that_writes_nothing_moves_out() {
        assert_eq!(
            in_loop(&hoisted(summing(vec![], vec![], false, false), &[])),
            0
        );
    }

    #[test]
    fn a_volatile_raw_load_stays() {
        assert_eq!(
            in_loop(&hoisted(summing(vec![], vec![], true, false), &[])),
            1
        );
    }

    #[test]
    fn a_raw_load_of_a_loop_that_stores_stays() {
        // Through another address: it may be this one.
        let store = Statement::RawStore {
            addr: x(5),
            value: int(1),
            ty: I64,
            volatile: false,
        };
        let f = hoisted(summing(vec![], vec![store], false, false), &[]);
        assert_eq!(in_loop(&f), 1);
        // Into a GC object: raw bytes may be its.
        let store = Statement::BufStore {
            buf: x(6),
            index: Operand::Const(ConstVal::UInt {
                value: 0,
                ty: PrimTy::Usize,
            }),
            value: int(1),
            elem_ty: I64,
        };
        let f = hoisted(summing(vec![], vec![store], false, false), &[]);
        assert_eq!(in_loop(&f), 1);
    }

    #[test]
    fn a_raw_load_of_a_loop_that_calls_stays() {
        let call = || {
            set(
                5,
                RValue::Call {
                    callee: FunctionId(1),
                    args: Vec::new(),
                    ret_ty: I64,
                },
            )
        };
        assert_eq!(
            in_loop(&hoisted(summing(vec![], vec![call()], false, false), &[])),
            1
        );
        // One writing nothing does not stop it.
        assert_eq!(
            in_loop(&hoisted(summing(vec![], vec![call()], false, false), &[1])),
            0
        );
    }

    #[test]
    fn a_raw_load_of_a_loop_with_an_atomic_stays() {
        let atomic = set(
            5,
            RValue::BufAtomic {
                op: "add",
                buf: x(6),
                index: Operand::Const(ConstVal::UInt {
                    value: 0,
                    ty: PrimTy::Usize,
                }),
                args: vec![int(1)],
                elem_ty: I64,
                order: ["seqcst", "seqcst"],
            },
        );
        assert_eq!(
            in_loop(&hoisted(summing(vec![], vec![atomic], false, false), &[])),
            1
        );
    }

    #[test]
    fn a_raw_load_the_loop_may_skip_stays() {
        assert_eq!(
            in_loop(&hoisted(summing(vec![], vec![], false, true), &[])),
            1
        );
    }

    #[test]
    fn a_raw_load_after_what_may_trap_stays() {
        // A checked division before it: the trap comes first.
        let div = set(
            5,
            RValue::BinOp {
                op: PrimOp::Div,
                op_ty: I64,
                lhs: int(1),
                rhs: x(2),
            },
        );
        assert_eq!(
            in_loop(&hoisted(summing(vec![div], vec![], false, false), &[])),
            1
        );
    }
}
