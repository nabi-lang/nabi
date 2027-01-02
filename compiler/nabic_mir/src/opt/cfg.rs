//! Control-flow cleanup: constant branches become jumps, jumps through
//! empty blocks go straight on, a block whose only predecessor jumps to
//! it joins that predecessor, and unreachable blocks go.

use crate::{BasicBlock, MirFunction, MirTy, Operand, RValue, Statement, Terminator};
use nabic_core::{HashMap, HashSet};
use nabic_ir_common::{ConstVal, LocalId, PrimOp, PrimTy};

pub fn run(f: &mut MirFunction, pw: u32) -> bool {
    let mut changed = gone(f);
    changed |= tests(f, pw);
    changed |= set_tests(f, pw);
    changed |= diamonds(f);
    changed |= branches(f);
    changed |= crate::opt::order::run(f);
    changed |= chosen(f, pw);
    changed |= thread(f);
    changed |= entered(f);
    changed |= unreachable(f);
    changed |= merge(f);
    changed |= copied(f);
    changed
}

/// The end of a local nothing else names: optimized away.
fn gone(f: &mut MirFunction) -> bool {
    let mut named = vec![false; f.locals.len()];
    let mut dead = false;
    for p in &f.params {
        named[p.0 as usize] = true;
    }
    for b in &f.blocks {
        for p in &b.params {
            named[p.0 as usize] = true;
        }
        for s in &b.stmts {
            if matches!(s, Statement::StorageDead(_)) {
                dead = true;
                continue;
            }
            crate::stmt_reads(s, &mut |l| named[l.0 as usize] = true);
            if let Some(l) = crate::liveness::stmt_uses(s).1 {
                named[l.0 as usize] = true;
            }
        }
        crate::term_reads(&b.terminator, &mut |l| named[l.0 as usize] = true);
    }
    if !dead {
        return false;
    }
    for l in crate::opt::held(f) {
        named[l.0 as usize] = true;
    }
    let mut changed = false;
    for b in &mut f.blocks {
        let n = b.stmts.len();
        b.stmts
            .retain(|s| !matches!(s, Statement::StorageDead(l) if !named[l.0 as usize]));
        changed |= b.stmts.len() != n;
    }
    changed
}

/// A block parameter that every edge gives a constant and that is read
/// by one comparison with a constant carries the comparison's answer
/// instead: an ordering made by branches (`a.cmp(b)`) and asked one
/// thing (`is_lt()`) becomes the branches' own condition (`branches`).
fn tests(f: &mut MirFunction, pw: u32) -> bool {
    let constant = |o: &Operand| matches!(o, Operand::Const(_));
    // By parameter: where it is, and whether every edge gives a constant.
    let mut given: HashMap<LocalId, (u32, usize)> = HashMap::default();
    for b in &f.blocks {
        for (k, p) in b.params.iter().enumerate() {
            if f.locals[p.0 as usize].name.is_none() {
                given.insert(*p, (b.id.0, k));
            }
        }
    }
    if given.is_empty() {
        return false;
    }
    let mut edges: HashMap<(u32, usize), bool> = HashMap::default();
    for b in &f.blocks {
        crate::opt::edges(&b.terminator, |to, args| {
            for (k, a) in args.iter().enumerate() {
                *edges.entry((to.0, k)).or_insert(true) &= constant(a);
            }
        });
    }
    given.retain(|_, at| edges.get(at) == Some(&true));
    if given.is_empty() {
        return false;
    }
    // Read once, by a comparison; assigned nowhere else.
    let held = crate::opt::pinned(f);
    let mut reads: HashMap<LocalId, usize> = HashMap::default();
    let mut asked: Vec<(LocalId, usize, usize, PrimOp, MirTy, ConstVal)> = Vec::new();
    for (bi, b) in f.blocks.iter().enumerate() {
        for (si, s) in b.stmts.iter().enumerate() {
            crate::stmt_reads(s, &mut |l| *reads.entry(l).or_default() += 1);
            if let Some(l) = crate::liveness::stmt_uses(s).1 {
                given.remove(&l);
            }
            if let Statement::Assign {
                rvalue:
                    RValue::BinOp {
                        op,
                        op_ty,
                        lhs: Operand::Copy(l),
                        rhs: Operand::Const(c),
                    },
                ..
            } = s
                && given.contains_key(l)
            {
                asked.push((*l, bi, si, *op, op_ty.clone(), c.clone()));
            }
        }
        crate::term_reads(&b.terminator, &mut |l| *reads.entry(l).or_default() += 1);
    }
    let mut changed = false;
    for (l, bi, si, op, ty, c) in asked {
        let Some(&(to, k)) = given.get(&l) else {
            continue;
        };
        if reads.get(&l) != Some(&1) || held.contains(&l) {
            continue;
        }
        let answer = |o: &Operand| match o {
            Operand::Const(x) => crate::opt::thread::binop(op, &ty, x, &c, pw),
            Operand::Copy(_) => None,
        };
        let mut all = true;
        for b in &f.blocks {
            crate::opt::edges(&b.terminator, |t, args| {
                all &= t.0 != to || answer(&args[k]).is_some();
            });
        }
        if !all {
            continue;
        }
        for b in &mut f.blocks {
            crate::opt::edges_mut(&mut b.terminator, |t, args| {
                if t.0 == to
                    && let Some(v) = answer(&args[k])
                {
                    args[k] = Operand::Const(v);
                }
            });
        }
        f.locals[l.0 as usize].ty = MirTy::Prim(PrimTy::Bool);
        if let Statement::Assign { rvalue, .. } = &mut f.blocks[bi].stmts[si] {
            *rvalue = RValue::Use(Operand::Copy(l));
        }
        changed = true;
    }
    changed
}

/// [`tests`] of a local assigned constants only.
fn set_tests(f: &mut MirFunction, pw: u32) -> bool {
    // Each such local's constants, all integers.
    let mut set: HashMap<LocalId, Option<Vec<ConstVal>>> = HashMap::default();
    for p in f
        .params
        .iter()
        .chain(f.blocks.iter().flat_map(|b| &b.params))
    {
        set.insert(*p, None);
    }
    for s in f.blocks.iter().flat_map(|b| &b.stmts) {
        let (l, c) = match s {
            Statement::Assign {
                target,
                rvalue:
                    RValue::Use(Operand::Const(c @ (ConstVal::Int { .. } | ConstVal::UInt { .. }))),
            } => (*target, Some(c)),
            Statement::StorageDead(_) => continue,
            _ => match crate::liveness::stmt_uses(s).1 {
                Some(l) => (l, None),
                None => continue,
            },
        };
        let e = set.entry(l).or_insert_with(|| Some(Vec::new()));
        match (c, &mut *e) {
            (Some(c), Some(v)) => v.push(c.clone()),
            _ => *e = None,
        }
    }
    set.retain(|l, v| {
        v.as_ref().is_some_and(|v| v.len() > 1) && f.locals[l.0 as usize].name.is_none()
    });
    if set.is_empty() {
        return false;
    }
    let held = crate::opt::pinned(f);
    let mut reads: HashMap<LocalId, usize> = HashMap::default();
    let mut asked: HashMap<LocalId, (PrimOp, MirTy, ConstVal)> = HashMap::default();
    for b in &f.blocks {
        for s in &b.stmts {
            crate::stmt_reads(s, &mut |l| *reads.entry(l).or_default() += 1);
            if let Statement::Assign {
                rvalue:
                    RValue::BinOp {
                        op,
                        op_ty,
                        lhs: Operand::Copy(l),
                        rhs: Operand::Const(c),
                    },
                ..
            } = s
                && set.contains_key(l)
            {
                asked.insert(*l, (*op, op_ty.clone(), c.clone()));
            }
        }
        crate::term_reads(&b.terminator, &mut |l| *reads.entry(l).or_default() += 1);
    }
    let answer = |(op, ty, c): &(PrimOp, MirTy, ConstVal), x: &ConstVal| {
        crate::opt::thread::binop(*op, ty, x, c, pw)
    };
    asked.retain(|l, t| {
        reads.get(l) == Some(&1)
            && !held.contains(l)
            && (set[l].iter().flatten()).all(|x| answer(t, x).is_some())
    });
    if asked.is_empty() {
        return false;
    }
    for s in f.blocks.iter_mut().flat_map(|b| &mut b.stmts) {
        let Statement::Assign { target, rvalue } = s else {
            continue;
        };
        match rvalue {
            RValue::Use(Operand::Const(x)) => {
                if let Some(v) = asked.get(target).and_then(|t| answer(t, x)) {
                    *x = v;
                }
            }
            RValue::BinOp {
                lhs: Operand::Copy(l),
                ..
            } if asked.contains_key(l) => *rvalue = RValue::Use(Operand::Copy(*l)),
            _ => {}
        }
    }
    for l in asked.keys() {
        f.locals[l.0 as usize].ty = MirTy::Prim(PrimTy::Bool);
    }
    true
}

/// `if c { l = true } else { l = false }`, both going on to one place, is
/// `l = c` (`l = !c` the other way round); the same constant on both
/// ways, `l = k`.
fn diamonds(f: &mut MirFunction) -> bool {
    type Set = (LocalId, ConstVal, nabic_ir_common::BlockId, Vec<Operand>);
    let arms: HashMap<u32, Set> = (f.blocks.iter())
        .filter(|b| b.params.is_empty())
        .filter_map(|b| {
            let mut sets = b.stmts.iter().filter(|s| !matches!(s, Statement::Loc(..)));
            let (Some(Statement::Assign { target, rvalue }), None) = (sets.next(), sets.next())
            else {
                return None;
            };
            let (RValue::Use(Operand::Const(c)), Terminator::Goto { target: to, args }) =
                (rvalue, &b.terminator)
            else {
                return None;
            };
            Some((b.id.0, (*target, c.clone(), *to, args.clone())))
        })
        .collect();
    if arms.len() < 2 {
        return false;
    }
    let strips = f.strips.clone();
    let mut changed = false;
    for b in &mut f.blocks {
        let Terminator::If {
            cond,
            then_bb,
            then_args,
            else_bb,
            else_args,
        } = &b.terminator
        else {
            continue;
        };
        if !(then_args.is_empty() && else_args.is_empty())
            || strips.contains(&then_bb.0)
            || strips.contains(&else_bb.0)
        {
            continue;
        }
        let (Some((l, x, to, args)), Some((l2, y, to2, args2))) =
            (arms.get(&then_bb.0), arms.get(&else_bb.0))
        else {
            continue;
        };
        if l != l2 || to != to2 || args != args2 {
            continue;
        }
        let rvalue = match (x, y) {
            _ if x == y => RValue::Use(Operand::Const(x.clone())),
            (ConstVal::Bool(true), ConstVal::Bool(false)) => RValue::Use(cond.clone()),
            (ConstVal::Bool(false), ConstVal::Bool(true)) => RValue::UnaryOp {
                op: PrimOp::LogicalNot,
                op_ty: MirTy::Prim(PrimTy::Bool),
                operand: cond.clone(),
            },
            _ => continue,
        };
        b.stmts.push(Statement::Assign { target: *l, rvalue });
        b.terminator = Terminator::Goto {
            target: *to,
            args: args.clone(),
        };
        changed = true;
    }
    changed
}

/// `if true` / `if false`, and `if c` to one place, with the same values
/// or with what `c` tells (`if c then J(true) else J(false)` is `J(c)`).
fn branches(f: &mut MirFunction) -> bool {
    let mut changed = false;
    for b in &mut f.blocks {
        let Terminator::If {
            cond,
            then_bb,
            then_args,
            else_bb,
            else_args,
        } = &b.terminator
        else {
            continue;
        };
        let to = match cond {
            Operand::Const(ConstVal::Bool(true)) => Some((*then_bb, then_args.clone())),
            Operand::Const(ConstVal::Bool(false)) => Some((*else_bb, else_args.clone())),
            _ if then_bb == else_bb => (then_args.iter().zip(else_args))
                .map(|(t, e)| match (t, e) {
                    _ if t == e => Some(t.clone()),
                    (
                        Operand::Const(ConstVal::Bool(true)),
                        Operand::Const(ConstVal::Bool(false)),
                    ) => Some(cond.clone()),
                    _ => None,
                })
                .collect::<Option<Vec<_>>>()
                .map(|args| (*then_bb, args)),
            _ => None,
        };
        if let Some((target, args)) = to {
            b.terminator = Terminator::Goto { target, args };
            changed = true;
        }
    }
    changed
}

/// `if c then J(1) else J(0)` is `J(c as T)`: no branch to guess. The
/// other way round (`false` and `true` as well), of `!c`.
fn chosen(f: &mut MirFunction, pw: u32) -> bool {
    // `(on true, on false)` as a type and whether `c` is negated.
    let pick = |f: &MirFunction, p: LocalId, t: &Operand, e: &Operand| {
        let (Operand::Const(t), Operand::Const(e)) = (t, e) else {
            return None;
        };
        let MirTy::Prim(p) = f.locals[p.0 as usize].ty else {
            return None;
        };
        match (t, e) {
            (ConstVal::Bool(t), ConstVal::Bool(e)) if t != e => return Some((p, *e)),
            _ if !(p.is_signed_int() || p.is_unsigned_int()) || p.bit_width(pw) > 64 => {
                return None;
            }
            _ => {}
        }
        match (
            crate::opt::int_val(t, p, pw)?,
            crate::opt::int_val(e, p, pw)?,
        ) {
            (1, 0) => Some((p, false)),
            (0, 1) => Some((p, true)),
            _ => None,
        }
    };
    let mut idx: Option<HashMap<u32, usize>> = None;
    let mut changed = false;
    for bi in 0..f.blocks.len() {
        let Terminator::If {
            cond: cond @ Operand::Copy(_),
            then_bb,
            then_args,
            else_bb,
            else_args,
        } = &f.blocks[bi].terminator
        else {
            continue;
        };
        if then_bb != else_bb || then_args.is_empty() {
            continue;
        }
        let idx = idx.get_or_insert_with(|| crate::opt::index(f));
        let Some(&to) = idx.get(&then_bb.0) else {
            continue;
        };
        let picks: Option<Vec<_>> = (f.blocks[to].params.iter())
            .zip(then_args.iter().zip(else_args))
            .map(|(p, (t, e))| {
                if t == e {
                    Some(None)
                } else {
                    pick(f, *p, t, e).map(Some)
                }
            })
            .collect();
        let Some(picks) = picks else {
            continue;
        };
        let (cond, target, mut args) = (cond.clone(), *then_bb, then_args.clone());
        let set = |f: &mut MirFunction, ty: PrimTy, rvalue: RValue| {
            let l = crate::opt::fresh_local(f, MirTy::Prim(ty));
            f.blocks[bi]
                .stmts
                .push(Statement::Assign { target: l, rvalue });
            Operand::Copy(l)
        };
        let mut not: Option<Operand> = None;
        for (a, p) in args.iter_mut().zip(picks) {
            let Some((ty, negated)) = p else {
                continue;
            };
            let c = if negated {
                not.get_or_insert_with(|| {
                    let rv = RValue::UnaryOp {
                        op: PrimOp::LogicalNot,
                        op_ty: MirTy::Prim(PrimTy::Bool),
                        operand: cond.clone(),
                    };
                    set(f, PrimTy::Bool, rv)
                })
                .clone()
            } else {
                cond.clone()
            };
            *a = if ty == PrimTy::Bool {
                c
            } else {
                let rv = RValue::Cast {
                    source: c,
                    from_ty: MirTy::Prim(PrimTy::Bool),
                    to_ty: MirTy::Prim(ty),
                };
                set(f, ty, rv)
            };
        }
        f.blocks[bi].terminator = Terminator::Goto { target, args };
        changed = true;
    }
    changed
}

/// A block of no statements (debug positions aside) and no parameters.
fn empty(b: &BasicBlock) -> bool {
    b.params.is_empty() && b.stmts.iter().all(|s| matches!(s, Statement::Loc(..)))
}

/// Edges into an empty block that only jumps on go to its target; a jump
/// to an empty block that returns returns.
fn thread(f: &mut MirFunction) -> bool {
    let entry = f.blocks[0].id;
    let strips: HashSet<u32> = f.strips.iter().copied().collect();
    // Empty block -> where it goes.
    let hop: HashMap<u32, (nabic_ir_common::BlockId, Vec<Operand>)> = f
        .blocks
        .iter()
        .filter(|b| b.id != entry && empty(b) && !strips.contains(&b.id.0))
        .filter_map(|b| match &b.terminator {
            Terminator::Goto { target, args } if *target != b.id => {
                Some((b.id.0, (*target, args.clone())))
            }
            _ => None,
        })
        .collect();
    // Blocks that only end the function, by id, with their parameters.
    let ends: HashMap<u32, (Vec<LocalId>, Terminator)> = f
        .blocks
        .iter()
        .filter(|b| b.id != entry && b.stmts.iter().all(|s| matches!(s, Statement::Loc(..))))
        .filter_map(|b| match &b.terminator {
            t @ (Terminator::Return(_) | Terminator::Unreachable) => {
                Some((b.id.0, (b.params.clone(), t.clone())))
            }
            _ => None,
        })
        .collect();
    let mut changed = false;
    for b in &mut f.blocks {
        match &mut b.terminator {
            Terminator::Goto { target, args } => {
                for _ in 0..8 {
                    match hop.get(&target.0) {
                        Some((t, a)) if args.is_empty() && *t != b.id => {
                            *target = *t;
                            args.clone_from(a);
                            changed = true;
                        }
                        _ => break,
                    }
                }
                if let Some((ps, t)) = ends.get(&target.0).filter(|(ps, _)| ps.len() == args.len())
                {
                    // A parameter returned is the argument passed.
                    let mut t = t.clone();
                    crate::opt::term_ops_mut(&mut t, &mut |o| {
                        if let Operand::Copy(l) = o
                            && let Some(k) = ps.iter().position(|p| p == l)
                        {
                            *o = args[k].clone();
                        }
                    });
                    b.terminator = t;
                    changed = true;
                }
            }
            Terminator::If {
                then_bb,
                then_args,
                else_bb,
                else_args,
                ..
            } => {
                for (target, args) in [(then_bb, then_args), (else_bb, else_args)] {
                    for _ in 0..8 {
                        match hop.get(&target.0) {
                            Some((t, a)) if args.is_empty() => {
                                *target = *t;
                                args.clone_from(a);
                                changed = true;
                            }
                            _ => break,
                        }
                    }
                }
            }
            _ => {}
        }
    }
    changed
}

/// Whether every jump to block `h` sets a local that `h` copies to a
/// constant on its way.
fn constant_in(f: &MirFunction, h: u32) -> bool {
    let Some(hb) = f.blocks.iter().find(|b| b.id.0 == h) else {
        return false;
    };
    let from: Vec<LocalId> = (hb.stmts.iter())
        .filter_map(|s| match s {
            Statement::Assign {
                rvalue: RValue::Use(Operand::Copy(l)),
                ..
            } => Some(*l),
            _ => None,
        })
        .collect();
    let into = |b: &&BasicBlock| crate::opt::succs(&b.terminator).iter().any(|s| s.0 == h);
    !from.is_empty()
        && f.blocks.iter().filter(into).all(|b| {
            b.stmts.iter().any(|s| {
                matches!(s, Statement::Assign {
                    target,
                    rvalue: RValue::Use(Operand::Const(_)),
                } if from.contains(target))
            })
        })
}

/// A loop around another that only copies values on the way into it (an
/// iterator's `next()` that skips items, called again for the next one)
/// is that loop: the copies go to the jumps in. So do those of any block
/// whose every jump in has just set what is copied to a constant.
fn entered(f: &mut MirFunction) -> bool {
    const COPIES: usize = 4;
    let entry = f.blocks[0].id;
    let only_copies = |b: &BasicBlock| {
        let mut n = 0;
        b.stmts.iter().all(|s| match s {
            Statement::Assign {
                rvalue: RValue::Use(_),
                ..
            } => {
                n += 1;
                n <= COPIES
            }
            Statement::Loc(..) | Statement::StorageDead(_) => true,
            _ => false,
        })
    };
    let found: Vec<(u32, nabic_ir_common::BlockId)> = f
        .blocks
        .iter()
        .filter(|b| b.id != entry && b.params.is_empty() && !f.strips.contains(&b.id.0))
        .filter(|b| !empty(b) && only_copies(b))
        .filter_map(|b| match &b.terminator {
            Terminator::Goto { target, args } if args.is_empty() && *target != b.id => {
                Some((b.id.0, *target))
            }
            _ => None,
        })
        .collect();
    if found.is_empty() {
        return false;
    }
    let heads: HashSet<u32> = crate::rotate::back_edges(f)
        .into_values()
        .flatten()
        .collect();
    let mut changed = false;
    for (h, to) in found {
        let nested = heads.contains(&h) && heads.contains(&to.0);
        if !nested && (heads.contains(&h) || !constant_in(f, h)) {
            continue;
        }
        let jumps = |b: &BasicBlock| {
            !crate::opt::succs(&b.terminator).iter().any(|s| s.0 == h)
                || matches!(&b.terminator, Terminator::Goto { .. })
        };
        if !f.blocks.iter().all(jumps) {
            continue;
        }
        let Some(stmts) = f
            .blocks
            .iter()
            .find(|b| b.id.0 == h)
            .map(|b| b.stmts.clone())
        else {
            continue;
        };
        for b in f.blocks.iter_mut().filter(|b| b.id.0 != h) {
            if let Terminator::Goto { target, .. } = &mut b.terminator
                && target.0 == h
            {
                *target = to;
                b.stmts.extend(stmts.iter().cloned());
                changed = true;
            }
        }
    }
    changed
}

/// `x = y` in a block whose only predecessor did the same last, neither
/// changed since.
fn copied(f: &mut MirFunction) -> bool {
    let held = crate::opt::pinned(f);
    let mut from: HashMap<u32, Option<usize>> = HashMap::default();
    for (i, b) in f.blocks.iter().enumerate() {
        for s in crate::opt::succs(&b.terminator) {
            from.entry(s.0).and_modify(|p| *p = None).or_insert(Some(i));
        }
    }
    let copy = |s: &Statement| match s {
        Statement::Assign {
            target,
            rvalue: RValue::Use(Operand::Copy(y)),
        } => Some((*target, *y)),
        _ => None,
    };
    let sets = |s: &Statement, l: LocalId| match s {
        Statement::StorageDead(d) => *d == l,
        s => crate::liveness::stmt_uses(s).1 == Some(l),
    };
    let mut gone: Vec<(usize, usize)> = Vec::new();
    for (i, b) in f.blocks.iter().enumerate().skip(1) {
        let Some(&Some(p)) = from.get(&b.id.0) else {
            continue;
        };
        for (k, s) in b.stmts.iter().enumerate() {
            let Some((x, y)) = copy(s).filter(|(x, y)| !held.contains(x) && !held.contains(y))
            else {
                continue;
            };
            let before = f.blocks[p].stmts.iter().chain(&b.stmts[..k]);
            let last = before.rev().find(|s| sets(s, x) || sets(s, y));
            if p != i
                && !b.params.contains(&x)
                && !b.params.contains(&y)
                && last.and_then(copy) == Some((x, y))
            {
                gone.push((i, k));
            }
        }
    }
    for (i, k) in gone.iter().rev() {
        f.blocks[*i].stmts.remove(*k);
    }
    !gone.is_empty()
}

/// Drops blocks the entry does not reach.
fn unreachable(f: &mut MirFunction) -> bool {
    let idx = crate::opt::index(f);
    let live: HashSet<usize> = crate::opt::rpo(f, &idx).into_iter().collect();
    if live.len() == f.blocks.len() {
        return false;
    }
    let mut i = 0;
    f.blocks.retain(|_| {
        i += 1;
        live.contains(&(i - 1))
    });
    let ids: HashSet<u32> = f.blocks.iter().map(|b| b.id.0).collect();
    f.strips.retain(|h| ids.contains(h));
    true
}

/// `b: .. goto c` where `b` is `c`'s only predecessor: `c` joins `b`.
fn merge(f: &mut MirFunction) -> bool {
    let entry = f.blocks[0].id;
    let strips: HashSet<u32> = f.strips.iter().copied().collect();
    let mut npreds: HashMap<u32, usize> = HashMap::default();
    for b in &f.blocks {
        for s in crate::opt::succs(&b.terminator) {
            *npreds.entry(s.0).or_default() += 1;
        }
    }
    let idx = crate::opt::index(f);
    let mut gone: HashSet<u32> = HashSet::default();
    let mut changed = false;
    for i in 0..f.blocks.len() {
        if gone.contains(&f.blocks[i].id.0) {
            continue;
        }
        while let Terminator::Goto { target, .. } = &f.blocks[i].terminator {
            let c = *target;
            if c == f.blocks[i].id
                || c == entry
                || npreds.get(&c.0) != Some(&1)
                || strips.contains(&c.0)
                || gone.contains(&c.0)
            {
                break;
            }
            let j = idx[&c.0];
            let cb = std::mem::replace(
                &mut f.blocks[j],
                crate::opt::empty_block(c, Terminator::Unreachable),
            );
            gone.insert(c.0);
            let Terminator::Goto { args, .. } =
                std::mem::replace(&mut f.blocks[i].terminator, Terminator::Unreachable)
            else {
                unreachable!()
            };
            let params: Vec<LocalId> = cb.params.clone();
            let clash = args
                .iter()
                .any(|a| matches!(a, Operand::Copy(l) if params.contains(l)));
            let mut pre = Vec::new();
            if clash {
                let tmps: Vec<LocalId> = params
                    .iter()
                    .map(|p| {
                        let ty = f.locals[p.0 as usize].ty.clone();
                        crate::opt::fresh_local(f, ty)
                    })
                    .collect();
                for (t, a) in tmps.iter().zip(&args) {
                    pre.push(Statement::Assign {
                        target: *t,
                        rvalue: RValue::Use(a.clone()),
                    });
                }
                for (p, t) in params.iter().zip(&tmps) {
                    pre.push(Statement::Assign {
                        target: *p,
                        rvalue: RValue::Use(Operand::Copy(*t)),
                    });
                }
            } else {
                for (p, a) in params.iter().zip(args) {
                    pre.push(Statement::Assign {
                        target: *p,
                        rvalue: RValue::Use(a),
                    });
                }
            }
            let b = &mut f.blocks[i];
            b.stmts.extend(pre);
            b.stmts.extend(cb.stmts);
            b.terminator = cb.terminator;
            changed = true;
        }
    }
    if changed {
        f.blocks.retain(|b| !gone.contains(&b.id.0));
    }
    changed
}
