//! An element kept in locals over a loop. In `for j in i + 1..n` the body
//! reads and writes `b[i]` and `b[j]`, never the same: `b[i]` is read once
//! before the loop, written once after it, and lives in registers between.
//!
//! ```text
//! B: v = b[i]; w = b[j]; ..; b[i] = x; ..; b[j] = y; j = j + 1
//!    if j < n then B else X
//!
//! P: c = b[i]; goto B
//! B: v = c; w = b[j]; ..; c = x; ..; b[j] = y; j = j + 1
//!    if j < n then B else E
//! E: b[i] = c; goto X
//! ```
//!
//! Only a loop of one block, which nothing leaves but its end and where
//! nothing may see memory: no call, no poll, nothing that can fail.

use crate::opt::alias::{self, PartRef};
use crate::{MirFunction, MirTy, Operand, RValue, Statement, Target, Terminator};
use nabic_core::{HashMap, HashSet};
use nabic_ir_common::{FunctionId, LocalId, PrimOp, PrimTy};

/// A block, a statement of it, and the local that copies into.
type Copied = (usize, usize, LocalId);

pub fn run(f: &mut MirFunction, t: &Target, ro: &HashSet<FunctionId>) -> bool {
    let mut changed = false;
    let n = f.blocks.len();
    for b in 0..n {
        while let Some(k) = find(f, b, t, ro) {
            rewrite(f, b, &k);
            changed = true;
        }
    }
    changed
}

/// `n = a + b; ..; l = n`, where `l` is not read between and every later
/// reader of `n` may read `l`: computed into `l`. Two locals that live
/// past the loop otherwise take a register each, and a copy a round.
pub fn onto(f: &mut MirFunction) -> bool {
    let idx = crate::opt::index(f);
    let preds = crate::opt::preds(f, &idx);
    let mut pinned = crate::opt::pinned(f);
    for s in f.blocks.iter().flat_map(|b| &b.stmts) {
        if let Statement::StorageDead(l) = s {
            pinned.insert(*l);
        }
    }
    let mut ty: HashMap<LocalId, (MirTy, bool)> = HashMap::default();
    for l in &f.locals {
        ty.insert(l.id, (l.ty.clone(), l.name.is_some()));
    }
    // Where each is set, and how many places read it.
    let mut sets: HashMap<LocalId, usize> = HashMap::default();
    let mut reads: HashMap<LocalId, usize> = HashMap::default();
    f.params
        .iter()
        .for_each(|p| *sets.entry(*p).or_default() += 2);
    for bb in &mut f.blocks {
        let mut read = |o: &mut Operand| {
            if let Operand::Copy(l) = o {
                *reads.entry(*l).or_default() += 1;
            }
        };
        for s in &mut bb.stmts {
            crate::opt::stmt_ops_mut(s, &mut read);
            if let Statement::Assign { target, .. } = s {
                *sets.entry(*target).or_default() += 1;
            }
        }
        crate::opt::term_ops_mut(&mut bb.terminator, &mut read);
        (bb.params.iter()).for_each(|p| *sets.entry(*p).or_default() += 2);
    }
    // By `n`: its copies.
    let mut copies: Vec<(LocalId, Vec<Copied>)> = Vec::new();
    for (b, bb) in f.blocks.iter().enumerate() {
        for (at, s) in bb.stmts.iter().enumerate() {
            let Statement::Assign {
                target: l,
                rvalue: RValue::Use(Operand::Copy(n)),
            } = s
            else {
                continue;
            };
            let same = match (ty.get(l), ty.get(n)) {
                (Some((MirTy::Prim(p), _)), Some((MirTy::Prim(q), false))) => p == q,
                _ => false,
            };
            if l == n || !same || pinned.contains(l) || pinned.contains(n) {
                continue;
            }
            match copies.iter_mut().find(|c| c.0 == *n) {
                Some(c) => c.1.push((b, at, *l)),
                None => copies.push((*n, vec![(b, at, *l)])),
            }
        }
    }
    let mut took: HashSet<LocalId> = HashSet::default();
    for (n, at) in copies {
        // Each way it is made has its copy, and no reader is left over.
        if sets.get(&n) != Some(&at.len()) || took.contains(&n) {
            continue;
        }
        let Some(webs) = at
            .iter()
            .map(|&(b, at, l)| web(f, (&idx, &preds), (b, at), n, l))
            .collect::<Option<Vec<Web>>>()
        else {
            continue;
        };
        let found: usize = webs.iter().map(|w| w.found).sum();
        let mut places: Vec<(usize, usize)> = webs.iter().map(|w| (w.b, w.made)).collect();
        places.sort_unstable();
        places.dedup();
        if reads.get(&n) != Some(&found) || places.len() != webs.len() {
            continue;
        }
        for w in &webs {
            put(f, w, n);
            took.insert(w.l);
        }
        took.insert(n);
    }
    if took.is_empty() {
        return false;
    }
    // The copies are `l = l` now.
    for bb in &mut f.blocks {
        bb.stmts.retain(|s| {
            !matches!(s, Statement::Assign { target, rvalue: RValue::Use(Operand::Copy(x)) } if target == x)
        });
    }
    true
}

/// `n` made by statement `made` of block `b` to be copied to `l`, and the
/// blocks after that read it: how many statements of each, and whether
/// its end too.
struct Web {
    b: usize,
    made: usize,
    l: LocalId,
    after: Vec<(usize, usize, bool)>,
    /// The readers.
    found: usize,
}

fn web(
    f: &mut MirFunction,
    (idx, preds): (&HashMap<u32, usize>, &[Vec<usize>]),
    (b, at): (usize, usize),
    n: LocalId,
    l: LocalId,
) -> Option<Web> {
    let sets =
        |s: &Statement, x: LocalId| matches!(s, Statement::Assign { target, .. } if *target == x);
    let ends = |t: &mut Terminator| {
        let mut k = 0;
        crate::opt::term_ops_mut(t, &mut |o| k += usize::from(*o == Operand::Copy(n)));
        k
    };
    let bb = &mut f.blocks[b];
    let made = bb.stmts[..at].iter().rposition(|s| sets(s, n))?;
    if bb.stmts[made + 1..at].iter_mut().any(|s| touches(s, l))
        || bb.stmts[at + 1..].iter().any(|s| sets(s, l) || sets(s, n))
    {
        return None;
    }
    let mut found: usize = (bb.stmts[made + 1..].iter_mut()).map(|s| count(s, n)).sum();
    found += ends(&mut bb.terminator);
    let mut after: Vec<(usize, usize, bool)> = Vec::new();
    for s in crate::opt::succs(&bb.terminator.clone()) {
        let k = *idx.get(&s.0)?;
        if k == b || k == 0 || preds[k].iter().any(|&p| p != b) || after.iter().any(|a| a.0 == k) {
            continue;
        }
        let bb = &mut f.blocks[k];
        // The one that sets either anew still reads the old.
        let end = bb.stmts.iter().position(|s| sets(s, l) || sets(s, n));
        let upto = end.map_or(bb.stmts.len(), |e| e + 1);
        found += (bb.stmts[..upto].iter_mut())
            .map(|s| count(s, n))
            .sum::<usize>();
        if end.is_none() {
            found += ends(&mut bb.terminator);
        }
        after.push((k, upto, end.is_none()));
    }
    Some(Web {
        b,
        made,
        l,
        after,
        found,
    })
}

/// `w.l` for `n`.
fn put(f: &mut MirFunction, w: &Web, n: LocalId) {
    let mut put = |o: &mut Operand| {
        if *o == Operand::Copy(n) {
            *o = Operand::Copy(w.l);
        }
    };
    for &(k, end, last) in &w.after {
        let bb = &mut f.blocks[k];
        for s in &mut bb.stmts[..end] {
            crate::opt::stmt_ops_mut(s, &mut put);
        }
        if last {
            crate::opt::term_ops_mut(&mut bb.terminator, &mut put);
        }
    }
    let bb = &mut f.blocks[w.b];
    for s in &mut bb.stmts[w.made + 1..] {
        crate::opt::stmt_ops_mut(s, &mut put);
    }
    crate::opt::term_ops_mut(&mut bb.terminator, &mut put);
    if let Statement::Assign { target, .. } = &mut bb.stmts[w.made] {
        *target = w.l;
    }
}

/// How many operands of `s` are `x`.
fn count(s: &mut Statement, x: LocalId) -> usize {
    let mut n = 0;
    crate::opt::stmt_ops_mut(s, &mut |o| n += usize::from(*o == Operand::Copy(x)));
    n
}

/// Whether `s` reads, sets or ends `x`.
fn touches(s: &mut Statement, x: LocalId) -> bool {
    count(s, x) > 0
        || matches!(s, Statement::Assign { target: l, .. } | Statement::StorageDead(l) if *l == x)
}

/// Element `i` of `buf`, a `ty`, and whether the loop writes it.
struct Kept {
    buf: LocalId,
    i: LocalId,
    ty: MirTy,
    written: bool,
}

fn find(f: &MirFunction, b: usize, t: &Target, ro: &HashSet<FunctionId>) -> Option<Kept> {
    let bb = &f.blocks[b];
    let id = bb.id;
    let Terminator::If {
        then_bb,
        else_bb,
        then_args,
        else_args,
        ..
    } = &bb.terminator
    else {
        return None;
    };
    if (*then_bb == id) == (*else_bb == id)
        || !then_args.is_empty()
        || !else_args.is_empty()
        || !bb.params.is_empty()
    {
        return None;
    }
    // Every access, and the locals set.
    let mut set: HashMap<LocalId, usize> = HashMap::default();
    let mut elems: Vec<(LocalId, LocalId, &MirTy, bool)> = Vec::new();
    for s in &bb.stmts {
        match s {
            Statement::Loc(..) => {}
            Statement::Assign { target, rvalue } => {
                *set.entry(*target).or_default() += 1;
                match rvalue {
                    RValue::BufLoad {
                        buf: Operand::Copy(a),
                        index: Operand::Copy(i),
                        elem_ty,
                    } => elems.push((*a, *i, elem_ty, false)),
                    r if alias::load(r).is_some() => {}
                    r if crate::opt::pure(r, t.pointer_width) => {}
                    _ => return None,
                }
            }
            Statement::BufStore {
                buf: Operand::Copy(a),
                index: Operand::Copy(i),
                elem_ty,
                ..
            } => elems.push((*a, *i, elem_ty, true)),
            _ => return None,
        }
    }
    if elems.iter().all(|e| !e.3) {
        return None;
    }
    let fresh = alias::fresh(f);
    let pinned = crate::opt::pinned(f);
    let mut asked: Vec<(LocalId, LocalId)> = Vec::new();
    for &(buf, i, ty, _) in &elems {
        if asked.contains(&(buf, i)) || set.contains_key(&buf) || set.contains_key(&i) {
            continue;
        }
        asked.push((buf, i));
        if pinned.contains(&buf) || pinned.contains(&i) || t.has_gc_ref(ty) {
            continue;
        }
        let same = |e: &(LocalId, LocalId, &MirTy, bool)| e.0 == buf && e.1 == i && e.2 == ty;
        let written = elems.iter().any(|e| same(e) && e.3);
        let (ob, oi) = (Operand::Copy(buf), Operand::Copy(i));
        let me = alias::View {
            base: &ob,
            ty,
            part: PartRef::Elem(&oi),
        };
        let apart = bb.stmts.iter().all(|s| {
            // What a write of it may change, and what may change it.
            let other = match s {
                Statement::Assign { rvalue, .. } => match alias::load(rvalue) {
                    Some(v) if written => v,
                    _ => return true,
                },
                Statement::BufStore { .. } => match alias::effect(s, ro) {
                    alias::Eff::Write(a) => {
                        return meets(f, b, &a.view(), &me, &set, &fresh, &pinned);
                    }
                    _ => return false,
                },
                _ => return true,
            };
            meets(f, b, &other, &me, &set, &fresh, &pinned)
        });
        if apart {
            return Some(Kept {
                buf,
                i,
                ty: ty.clone(),
                written,
            });
        }
    }
    None
}

/// Whether the access `a` in block `b` is `me` itself or never touches it.
fn meets(
    f: &MirFunction,
    b: usize,
    a: &alias::View<'_>,
    me: &alias::View<'_>,
    set: &HashMap<LocalId, usize>,
    fresh: &HashSet<LocalId>,
    pinned: &HashSet<LocalId>,
) -> bool {
    if !alias::may_alias(a, me, fresh) {
        return true;
    }
    let (PartRef::Elem(Operand::Copy(j)), PartRef::Elem(Operand::Copy(i))) = (a.part, me.part)
    else {
        return false;
    };
    a.base == me.base
        && a.ty == me.ty
        && (i == j || (set.get(j) == Some(&1) && !pinned.contains(j) && above(f, b, *j, *i)))
}

/// Whether `j` is above `i` in every run of loop block `b`: set to `i + 1`
/// on each way there, and stepped by one since, each time after it was an
/// index (so the step does not wrap around).
fn above(f: &MirFunction, b: usize, j: LocalId, i: LocalId) -> bool {
    let idx = crate::opt::index(f);
    let preds = crate::opt::preds(f, &idx);
    // After a block: whether `j` is above `i`, from whether it is before.
    let through = |k: usize, mut up: bool| {
        let mut read = false;
        for s in &f.blocks[k].stmts {
            if let Statement::Assign { target, .. } = s {
                if *target == j {
                    up = match step(s) {
                        Some(x) if x == i => true,
                        Some(x) if x == j => up && read,
                        _ => false,
                    };
                } else if *target == i {
                    up = false;
                }
            }
            read |= indexes(s, j);
        }
        up
    };
    // Every way back from `b` has to come from `j = i + 1`.
    let mut state: Vec<Option<bool>> = vec![None; f.blocks.len()];
    let mut work = vec![b];
    state[b] = Some(true);
    // Optimistic: `true` until a way in shows otherwise.
    let order: Vec<usize> = {
        while let Some(k) = work.pop() {
            for &p in &preds[k] {
                if state[p].is_none() {
                    state[p] = Some(true);
                    work.push(p);
                }
            }
        }
        (0..f.blocks.len())
            .filter(|&k| state[k].is_some())
            .collect()
    };
    loop {
        let mut changed = false;
        for &k in &order {
            let up = k != 0
                && !preds[k].is_empty()
                && preds[k]
                    .iter()
                    .all(|&p| state[p].is_none() || through(p, state[p] == Some(true)));
            if state[k] == Some(true) && !up {
                state[k] = Some(false);
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    state[b] == Some(true) && f.blocks[b].stmts.iter().any(|s| indexes(s, i))
}

/// `x` of `x + 1`, as `usize`.
fn step(s: &Statement) -> Option<LocalId> {
    match s {
        Statement::Assign {
            rvalue:
                RValue::BinOp {
                    op: PrimOp::Add | PrimOp::WrappingAdd,
                    op_ty: MirTy::Prim(PrimTy::Usize),
                    lhs: Operand::Copy(x),
                    rhs: Operand::Const(c),
                },
            ..
        } if crate::opt::int_val(c, PrimTy::Usize, 64) == Some(1) => Some(*x),
        _ => None,
    }
}

/// Whether `s` reads or writes an element at `j`.
fn indexes(s: &Statement, j: LocalId) -> bool {
    match s {
        Statement::Assign {
            rvalue: RValue::BufLoad { index, .. },
            ..
        }
        | Statement::BufStore { index, .. } => *index == Operand::Copy(j),
        _ => false,
    }
}

fn rewrite(f: &mut MirFunction, b: usize, k: &Kept) {
    let c = crate::opt::fresh_local(f, k.ty.clone());
    let (buf, index) = (Operand::Copy(k.buf), Operand::Copy(k.i));
    let same = untouched(&f.blocks[b].stmts, &buf, &index, &k.ty);
    let id = f.blocks[b].id;
    for s in &mut f.blocks[b].stmts {
        let mine = |x: &Operand, y: &Operand| *x == buf && *y == index;
        let new = match s {
            Statement::Assign {
                target,
                rvalue: RValue::BufLoad {
                    buf: x, index: y, ..
                },
            } if mine(x, y) => (*target, Operand::Copy(c)),
            Statement::BufStore {
                buf: x,
                index: y,
                value,
                ..
            } if mine(x, y) => (c, value.clone()),
            _ => continue,
        };
        *s = Statement::Assign {
            target: new.0,
            rvalue: RValue::Use(new.1),
        };
    }
    let goto = |target| Terminator::Goto {
        target,
        args: Vec::new(),
    };
    let first = crate::opt::fresh_block(f);
    for (i, x) in f.blocks.iter_mut().enumerate() {
        if i == b {
            continue;
        }
        for t in crate::opt::succs_mut(&mut x.terminator) {
            if *t == id {
                *t = first;
            }
        }
    }
    let mut before = crate::opt::empty_block(first, goto(id));
    before.stmts.push(Statement::Assign {
        target: c,
        rvalue: RValue::BufLoad {
            buf: buf.clone(),
            index: index.clone(),
            elem_ty: k.ty.clone(),
        },
    });
    f.blocks.push(before);
    if k.written {
        let last = crate::opt::fresh_block(f);
        let mut out = id;
        for t in crate::opt::succs_mut(&mut f.blocks[b].terminator) {
            if *t != id {
                out = *t;
                *t = last;
            }
        }
        let mut after = crate::opt::empty_block(last, goto(out));
        let value = if let MirTy::Struct(_, fields) = &k.ty
            && same.iter().any(|&x| x)
        {
            // What the loop never changes, as it is in memory: nothing to
            // write there.
            let old = crate::opt::fresh_local(f, k.ty.clone());
            after.stmts.push(Statement::Assign {
                target: old,
                rvalue: RValue::BufLoad {
                    buf: buf.clone(),
                    index: index.clone(),
                    elem_ty: k.ty.clone(),
                },
            });
            let mut all = Vec::new();
            for (n, ty) in fields.iter().enumerate() {
                let x = crate::opt::fresh_local(f, ty.clone());
                after.stmts.push(Statement::Assign {
                    target: x,
                    rvalue: RValue::FieldRead {
                        target: Operand::Copy(if same[n] { old } else { c }),
                        index: n as u32,
                        field_ty: ty.clone(),
                    },
                });
                all.push(Operand::Copy(x));
            }
            let new = crate::opt::fresh_local(f, k.ty.clone());
            after.stmts.push(Statement::Assign {
                target: new,
                rvalue: RValue::StructInit {
                    ty: k.ty.clone(),
                    fields: all,
                },
            });
            Operand::Copy(new)
        } else {
            Operand::Copy(c)
        };
        after.stmts.push(Statement::BufStore {
            buf,
            index,
            value,
            elem_ty: k.ty.clone(),
        });
        f.blocks.push(after);
    }
}

/// The fields of `buf[index]`, a struct `ty`, every store of it in `ss`
/// takes from a read of the same element in `ss`.
fn untouched(ss: &[Statement], buf: &Operand, index: &Operand, ty: &MirTy) -> Vec<bool> {
    let MirTy::Struct(_, fields) = ty else {
        return Vec::new();
    };
    // Each local set once here: what to.
    let mut set: HashMap<LocalId, Option<&RValue>> = HashMap::default();
    for s in ss {
        if let Statement::Assign { target, rvalue } = s {
            set.entry(*target)
                .and_modify(|x| *x = None)
                .or_insert(Some(rvalue));
        }
    }
    let of = |o: &Operand| match o {
        Operand::Copy(l) => set.get(l).copied().flatten(),
        Operand::Const(_) => None,
    };
    let mut same = vec![true; fields.len()];
    for s in ss {
        let Statement::BufStore {
            buf: x,
            index: y,
            value,
            ..
        } = s
        else {
            continue;
        };
        if x != buf || y != index {
            continue;
        }
        let Some(RValue::StructInit { fields: new, .. }) = of(value) else {
            return vec![false; fields.len()];
        };
        for (n, v) in new.iter().enumerate() {
            same[n] &= matches!(of(v), Some(RValue::FieldRead { target, index: m, .. })
                if *m == n as u32
                    && matches!(of(target), Some(RValue::BufLoad { buf: x, index: y, .. })
                        if x == buf && y == index));
        }
    }
    same
}
