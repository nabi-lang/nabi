//! Two integers compared twice: an ordering made by branches
//! (`a.cmp(b)`) and asked one thing. Either the second question covers
//! the first (`implied`), or whether the two differ is asked first and
//! the rest is a value (`sided`).

use crate::{BasicBlock, MirFunction, MirTy, Operand, RValue, Statement, Terminator};
use nabic_core::HashSet;
use nabic_ir_common::{BlockId, ConstVal, LocalId, PrimOp, PrimTy};

pub fn run(f: &mut MirFunction) -> bool {
    implied(f) | sided(f)
}

/// The orders of two integers for which `op` holds, as bits: less,
/// equal, greater.
const fn orders(op: PrimOp) -> Option<u8> {
    Some(match op {
        PrimOp::Lt => 0b001,
        PrimOp::Le => 0b011,
        PrimOp::Eq => 0b010,
        PrimOp::Ne => 0b101,
        PrimOp::Ge => 0b110,
        PrimOp::Gt => 0b100,
        _ => return None,
    })
}

/// A block's statements but the source positions.
fn code(b: &BasicBlock) -> impl Iterator<Item = (usize, &Statement)> {
    (b.stmts.iter().enumerate()).filter(|(_, s)| !matches!(s, Statement::Loc(..)))
}

fn find(f: &MirFunction, id: BlockId) -> Option<usize> {
    f.blocks.iter().position(|b| b.id == id)
}

/// Whether one jump leads to block `id`.
fn one_in(f: &MirFunction, id: BlockId) -> bool {
    let to = (f.blocks.iter()).flat_map(|b| crate::opt::succs(&b.terminator));
    to.filter(|s| *s == id).count() == 1
}

/// A block that sets one local to a constant and goes on.
struct Arm<'a> {
    /// The statement's place.
    at: (usize, usize),
    to: LocalId,
    value: &'a ConstVal,
    next: (BlockId, &'a [Operand]),
}

impl<'a> Arm<'a> {
    fn of(f: &'a MirFunction, id: BlockId) -> Option<Self> {
        let i = find(f, id)?;
        let b = &f.blocks[i];
        let mut it = code(b);
        let (Some((k, Statement::Assign { target, rvalue })), None) = (it.next(), it.next()) else {
            return None;
        };
        let (RValue::Use(Operand::Const(value)), Terminator::Goto { target: t, args }) =
            (rvalue, &b.terminator)
        else {
            return None;
        };
        b.params.is_empty().then_some(Arm {
            at: (i, k),
            to: *target,
            value,
            next: (*t, args),
        })
    }

    /// Whether the two do the same.
    fn same(&self, o: &Arm<'_>) -> bool {
        self.to == o.to && self.value == o.value && self.next == o.next
    }
}

/// A block's branch on a comparison made in it, its operands unchanged
/// since: the comparison and its place.
fn asks(b: &BasicBlock, held: &HashSet<LocalId>) -> Option<(usize, Asked)> {
    let Terminator::If {
        cond: Operand::Copy(c),
        ..
    } = &b.terminator
    else {
        return None;
    };
    let sets = |s: &Statement, l: LocalId| crate::liveness::stmt_uses(s).1 == Some(l);
    let at = b.stmts.iter().rposition(|s| sets(s, *c))?;
    let first = Asked::of(&b.stmts[at])?;
    let still = |o: &Operand| match o {
        Operand::Const(_) => true,
        Operand::Copy(l) => !held.contains(l) && !b.stmts[at..].iter().any(|s| sets(s, *l)),
    };
    (!held.contains(c) && still(&first.lhs) && still(&first.rhs)).then_some((at, first))
}

/// A branch on how two integers compare before a second question about
/// the same two (`a.cmp(b).is_gt()`: `if a < b { false } else { a > b }`),
/// where the first answers the second as the second would itself: only
/// the second is asked.
fn implied(f: &mut MirFunction) -> bool {
    let mut held: Option<HashSet<LocalId>> = None;
    let mut to: Vec<(usize, BlockId)> = Vec::new();
    for (i, b) in f.blocks.iter().enumerate() {
        let Terminator::If {
            then_bb,
            then_args,
            else_bb,
            else_args,
            ..
        } = &b.terminator
        else {
            continue;
        };
        let held = held.get_or_insert_with(|| crate::opt::held(f));
        let Some((_, first)) = asks(b, held) else {
            continue;
        };
        // The second question on one side, the side decided on the other.
        for (next, n_args, side, s_args, known) in [
            (else_bb, else_args, then_bb, then_args, first.holds),
            (then_bb, then_args, else_bb, else_args, 0b111 & !first.holds),
        ] {
            if next != side
                && n_args.is_empty()
                && *next != b.id
                && covers(f, held, &first, known, (*side, s_args), *next)
            {
                to.push((i, *next));
                break;
            }
        }
    }
    for (i, target) in &to {
        f.blocks[*i].terminator = Terminator::Goto {
            target: *target,
            args: Vec::new(),
        };
    }
    !to.is_empty()
}

/// Whether block `next`, asking about the operands of `first` again,
/// would go the way of `side` itself when one of the orders `known` holds.
fn covers(
    f: &MirFunction,
    held: &HashSet<LocalId>,
    first: &Asked,
    known: u8,
    (side, s_args): (BlockId, &[Operand]),
    next: BlockId,
) -> bool {
    let Some(nb) = find(f, next).map(|n| &f.blocks[n]) else {
        return false;
    };
    let mut it = code(nb).map(|(_, s)| s);
    let (Some(second), copy, None) = (it.next(), it.next(), it.next()) else {
        return false;
    };
    let Some(second) = Asked::of(second) else {
        return false;
    };
    let Some(holds) = first.seen(&second) else {
        return false;
    };
    let answer = known & !holds == 0;
    let v = second.to;
    // The answer itself, or a copy of it (`w = v`).
    let w = match copy {
        None => v,
        Some(Statement::Assign {
            target,
            rvalue: RValue::Use(Operand::Copy(s)),
        }) if *s == v => *target,
        _ => return false,
    };
    // `v` is set on the way of `side` too now.
    if !(answer || known & holds == 0)
        || !nb.params.is_empty()
        || held.contains(&v)
        || held.contains(&w)
        || !set_once(f, v) && w != v
        || !one_in(f, next)
    {
        return false;
    }
    let constant = Operand::Const(ConstVal::Bool(answer));
    match &nb.terminator {
        Terminator::If {
            cond: Operand::Copy(c),
            then_bb,
            then_args,
            else_bb,
            else_args,
        } if *c == v && w == v => {
            let (t, a) = if answer {
                (then_bb, then_args)
            } else {
                (else_bb, else_args)
            };
            let alike = || match (Arm::of(f, *t), Arm::of(f, side)) {
                (Some(x), Some(y)) => a.is_empty() && s_args.is_empty() && x.same(&y),
                _ => false,
            };
            read_once(f, v) && (*t == side && a == s_args || alike())
        }
        // The answer passed on, in both.
        Terminator::Goto { target, args } if *target == side => {
            let same = |(a, o): (&Operand, &Operand)| {
                if *a == Operand::Copy(v) {
                    *o == constant
                } else {
                    a == o && *a != Operand::Copy(w)
                }
            };
            w == v
                && set_once(f, v)
                && args.len() == s_args.len()
                && args.iter().zip(s_args).all(same)
        }
        Terminator::Goto { target, args } => {
            s_args.is_empty()
                && Arm::of(f, side).is_some_and(|s| {
                    s.to == w
                        && *s.value == ConstVal::Bool(answer)
                        && s.next == (*target, args.as_slice())
                })
        }
        _ => false,
    }
}

/// Whether one statement sets `l`, and no block takes it.
fn set_once(f: &MirFunction, l: LocalId) -> bool {
    let sets = |b: &BasicBlock| {
        let s = (b.stmts.iter()).filter(|s| crate::liveness::stmt_uses(s).1 == Some(l));
        s.count() + usize::from(b.params.contains(&l))
    };
    f.blocks.iter().map(sets).sum::<usize>() == 1
}

/// `if a < b { v = true } else if a > b { v = false } else { .. }` asks
/// first whether the two differ, which is easier to guess, and then sets
/// `v = a < b` with no branch: pairs and texts compared part by part,
/// asked one thing.
fn sided(f: &mut MirFunction) -> bool {
    let mut held: Option<HashSet<LocalId>> = None;
    let mut plans: Vec<Sided> = Vec::new();
    for (i, b) in f.blocks.iter().enumerate() {
        let Terminator::If {
            then_bb,
            then_args,
            else_bb,
            else_args,
            ..
        } = &b.terminator
        else {
            continue;
        };
        let held = held.get_or_insert_with(|| crate::opt::held(f));
        let Some((at, first)) = asks(b, held) else {
            continue;
        };
        for (side, next, n_args, known) in [
            ((*then_bb, then_args), *else_bb, else_args, first.holds),
            (
                (*else_bb, else_args),
                *then_bb,
                then_args,
                0b111 & !first.holds,
            ),
        ] {
            if (known == 0b001 || known == 0b100)
                && n_args.is_empty()
                && side.0 != next
                && next != b.id
                && let Some(p) = Sided::new(f, (i, at), &first, known, side, next)
                && !plans.iter().any(|q| q.at == p.next || q.next == p.at)
            {
                plans.push(p);
                break;
            }
        }
    }
    let changed = !plans.is_empty();
    for p in plans {
        p.apply(f);
    }
    changed
}

/// A comparison of two integers kept in a local.
struct Asked {
    to: LocalId,
    /// The orders it holds for (`orders`).
    holds: u8,
    lhs: Operand,
    rhs: Operand,
    ty: MirTy,
}

impl Asked {
    fn of(s: &Statement) -> Option<Self> {
        let Statement::Assign {
            target,
            rvalue:
                RValue::BinOp {
                    op,
                    op_ty: ty @ MirTy::Prim(p),
                    lhs,
                    rhs,
                },
        } = s
        else {
            return None;
        };
        (p.is_int() || *p == PrimTy::Char).then_some(Self {
            to: *target,
            holds: orders(*op)?,
            lhs: lhs.clone(),
            rhs: rhs.clone(),
            ty: ty.clone(),
        })
    }

    /// The orders `o` holds for, of this one's `lhs` against its `rhs`.
    fn seen(&self, o: &Self) -> Option<u8> {
        if o.ty != self.ty {
            None
        } else if o.lhs == self.lhs && o.rhs == self.rhs {
            Some(o.holds)
        } else if o.lhs == self.rhs && o.rhs == self.lhs {
            Some((o.holds & 0b010) | (o.holds >> 2 & 1) | (o.holds << 2 & 0b100))
        } else {
            None
        }
    }
}

/// What `sided` found: the block asking first and the one asking second
/// (indexes), and how the answer is passed on.
struct Sided {
    at: usize,
    next: usize,
    /// The first comparison, by its place in `at`.
    stmt: usize,
    /// The operator of the answer.
    op: PrimOp,
    /// What takes the answer: a statement setting it (its block and
    /// place), or an argument of the jump.
    set: Result<(usize, usize), usize>,
    side: (BlockId, Vec<Operand>),
    equal: (BlockId, Vec<Operand>),
}

impl Sided {
    fn new(
        f: &MirFunction,
        (at, stmt): (usize, usize),
        first: &Asked,
        known: u8,
        side: (BlockId, &Vec<Operand>),
        next: BlockId,
    ) -> Option<Self> {
        let n = find(f, next)?;
        let nb = &f.blocks[n];
        let mut it = code(nb);
        let (Some((_, second)), None) = (it.next(), it.next()) else {
            return None;
        };
        let second = Asked::of(second)?;
        let holds = first.seen(&second)?;
        let Terminator::If {
            cond: Operand::Copy(c),
            then_bb,
            then_args,
            else_bb,
            else_args,
        } = &nb.terminator
        else {
            return None;
        };
        // The order left goes one way, the equal the other.
        let (to, equal) = match holds & !known {
            0b010 => ((*else_bb, else_args), (*then_bb, then_args)),
            0b001 | 0b100 => ((*then_bb, then_args), (*else_bb, else_args)),
            _ => return None,
        };
        let once = |l: LocalId| read_once(f, l) && set_once(f, l);
        let plain = *c == second.to && nb.params.is_empty() && one_in(f, next);
        if !plain || !once(first.to) || !once(second.to) {
            return None;
        }
        // All three ways setting it is left to `implied`: one comparison.
        let (set, yes) = if side.0 == to.0 {
            let mut differ = (side.1.iter().zip(to.1).enumerate()).filter(|(_, (a, b))| a != b);
            let (
                Some((k, (Operand::Const(ConstVal::Bool(a)), Operand::Const(ConstVal::Bool(_))))),
                None,
            ) = (differ.next(), differ.next())
            else {
                return None;
            };
            if equal.0 == side.0 && matches!(equal.1[k], Operand::Const(_)) {
                return None;
            }
            (Err(k), *a)
        } else {
            let (x, y) = (Arm::of(f, side.0)?, Arm::of(f, to.0)?);
            let (ConstVal::Bool(a), ConstVal::Bool(b)) = (x.value, y.value) else {
                return None;
            };
            let all = || Arm::of(f, equal.0).is_some_and(|z| z.to == x.to);
            if x.to != y.to || a == b || x.next != y.next || !one_in(f, side.0) || all() {
                return None;
            }
            (Ok(x.at), *a)
        };
        Some(Self {
            at,
            next: n,
            stmt,
            op: if (known == 0b001) == yes {
                PrimOp::Lt
            } else {
                PrimOp::Gt
            },
            set,
            side: (side.0, side.1.clone()),
            equal: (equal.0, equal.1.clone()),
        })
    }

    fn apply(mut self, f: &mut MirFunction) {
        let Statement::Assign {
            rvalue:
                RValue::BinOp {
                    op,
                    op_ty,
                    lhs,
                    rhs,
                },
            target,
        } = &mut f.blocks[self.at].stmts[self.stmt]
        else {
            return;
        };
        let cond = Operand::Copy(*target);
        let answer = RValue::BinOp {
            op: self.op,
            op_ty: op_ty.clone(),
            lhs: lhs.clone(),
            rhs: rhs.clone(),
        };
        *op = PrimOp::Ne;
        match self.set {
            Ok((b, k)) => {
                if let Statement::Assign { rvalue, .. } = &mut f.blocks[b].stmts[k] {
                    *rvalue = answer;
                }
            }
            Err(k) => {
                let l = crate::opt::fresh_local(f, MirTy::Prim(PrimTy::Bool));
                f.blocks[self.at].stmts.push(Statement::Assign {
                    target: l,
                    rvalue: answer,
                });
                self.side.1[k] = Operand::Copy(l);
            }
        }
        f.blocks[self.at].terminator = Terminator::If {
            cond,
            then_bb: self.side.0,
            then_args: self.side.1,
            else_bb: self.equal.0,
            else_args: self.equal.1,
        };
    }
}

/// Whether `l` is read in one place and set in one.
fn read_once(f: &MirFunction, l: LocalId) -> bool {
    let (mut reads, mut sets) = (0, 0);
    for b in &f.blocks {
        for s in &b.stmts {
            crate::stmt_reads(s, &mut |r| reads += usize::from(r == l));
            sets += usize::from(crate::liveness::stmt_uses(s).1 == Some(l));
        }
        crate::term_reads(&b.terminator, &mut |r| reads += usize::from(r == l));
    }
    reads == 1 && sets == 1
}
