//! One test for a product and a sum. `n * 10 + d`, as every number is
//! read, checks twice: the product, then the sum. With `d` at most `D`
//! neither can overflow while `n <= (MAX - D) / 10`; one test tells, and
//! past it the statements run as they were.
//!
//! ```text
//! B: t = n * 10; x = d as u64; n = t + x; goto E
//!
//! B: c = n <= (MAX - D) / 10; if c then F else S
//! F: t = n *% 10; x = d as u64; n = t +% x; goto R
//! S: t = n * 10;  x = d as u64; n = t + x;  goto R
//! R: goto E
//! ```

use crate::{BasicBlock, LocalDecl, MirFunction, MirTy, Operand, RValue, Statement, Terminator};
use nabic_ir_common::{LocalId, PrimOp, PrimTy};

/// Statements copied, from the product to the sum, at most.
const SPAN: usize = 8;

pub fn run(f: &mut MirFunction, pw: u32) -> bool {
    let uses = crate::opt::use_counts(f);
    let pinned = crate::opt::pinned(f);
    // Only where it runs often.
    let mut hot = vec![false; f.blocks.len()];
    let idx = crate::opt::index(f);
    for (l, hs) in crate::rotate::back_edges(f) {
        for h in hs {
            for b in crate::rotate::loop_body(f, h, &[l]) {
                hot[idx[&b]] = true;
            }
        }
    }
    let mut changed = false;
    for (b, _) in hot.iter().enumerate().filter(|(_, hot)| **hot) {
        if let Some(p) = pair(f, b, pw, &uses, &pinned) {
            split(f, b, &p, pw);
            changed = true;
        }
    }
    changed
}

/// Statements `mul` and `add` of a block; neither overflows while `n`, as
/// a `ty` without sign, is at most `most`.
struct Pair {
    mul: usize,
    add: usize,
    n: LocalId,
    ty: PrimTy,
    most: i128,
}

fn pair(
    f: &MirFunction,
    b: usize,
    pw: u32,
    uses: &[u32],
    pinned: &nabic_core::HashSet<LocalId>,
) -> Option<Pair> {
    let ss = &f.blocks[b].stmts;
    for (i, s) in ss.iter().enumerate() {
        let Statement::Assign {
            target: t,
            rvalue:
                RValue::BinOp {
                    op: PrimOp::Mul,
                    op_ty: MirTy::Prim(ty),
                    lhs: Operand::Copy(n),
                    rhs: Operand::Const(c),
                },
        } = s
        else {
            continue;
        };
        if !ty.is_int() || ty.bit_width(pw) > 64 || uses[t.0 as usize] != 1 || pinned.contains(n) {
            continue;
        }
        let Some(c) = crate::opt::int_val(c, *ty, pw).filter(|c| *c > 1) else {
            continue;
        };
        let Some((j, x)) = ss
            .iter()
            .enumerate()
            .skip(i + 1)
            .take(SPAN)
            .find_map(|(j, s)| {
                let Statement::Assign {
                    rvalue:
                        RValue::BinOp {
                            op: PrimOp::Add | PrimOp::Sub,
                            op_ty: MirTy::Prim(q),
                            lhs,
                            rhs,
                        },
                    ..
                } = s
                else {
                    return None;
                };
                if q != ty {
                    return None;
                }
                let of_t = |o: &Operand| matches!(o, Operand::Copy(l) if l == t);
                if of_t(lhs) {
                    Some((j, rhs.clone()))
                } else if of_t(rhs)
                    && matches!(
                        s,
                        Statement::Assign {
                            rvalue: RValue::BinOp {
                                op: PrimOp::Add,
                                ..
                            },
                            ..
                        }
                    )
                {
                    Some((j, lhs.clone()))
                } else {
                    None
                }
            })
        else {
            continue;
        };
        let sub = matches!(
            &ss[j],
            Statement::Assign {
                rvalue: RValue::BinOp {
                    op: PrimOp::Sub,
                    ..
                },
                ..
            }
        );
        // Below zero is as near as `d` for a type without sign.
        if sub && !ty.is_signed_int() {
            continue;
        }
        let Some(d) = below(&ss[..j], &x, *ty, pw) else {
            continue;
        };
        let (_, hi) = crate::opt::int_range(*ty, pw)?;
        let most = (hi - d) / c;
        if most > 0 {
            return Some(Pair {
                mul: i,
                add: j,
                n: *n,
                ty: *ty,
                most,
            });
        }
    }
    None
}

/// What `x`, a `ty` set in `ss`, is at most, never below zero: a constant,
/// or widened from a type without sign.
fn below(ss: &[Statement], x: &Operand, ty: PrimTy, pw: u32) -> Option<i128> {
    let l = match x {
        Operand::Const(c) => return crate::opt::int_val(c, ty, pw).filter(|c| *c >= 0),
        Operand::Copy(l) => *l,
    };
    let set = ss.iter().rev().find_map(|s| match s {
        Statement::Assign { target, rvalue } if *target == l => Some(rvalue),
        _ => None,
    })?;
    let RValue::Cast {
        from_ty: MirTy::Prim(p),
        ..
    } = set
    else {
        return None;
    };
    (p.is_unsigned_int() && p.bit_width(pw) < ty.bit_width(pw))
        .then(|| crate::opt::int_range(*p, pw).map(|r| r.1))
        .flatten()
}

fn split(f: &mut MirFunction, b: usize, p: &Pair, pw: u32) {
    let local = |f: &mut MirFunction, ty: PrimTy| {
        let id = LocalId(u32::try_from(f.locals.len()).expect("a local"));
        f.locals.push(LocalDecl {
            id,
            name: None,
            ty: MirTy::Prim(ty),
        });
        id
    };
    let (fast, slow) = (crate::opt::fresh_block(f), {
        let a = crate::opt::fresh_block(f);
        nabic_ir_common::BlockId(a.0 + 1)
    });
    let rest = nabic_ir_common::BlockId(slow.0 + 1);
    let bb = &mut f.blocks[b];
    let tail = bb.stmts.split_off(p.add + 1);
    let old = bb.stmts.split_off(p.mul);
    // The source place in force after the split.
    let at: Vec<Statement> = bb
        .stmts
        .iter()
        .chain(&old)
        .rev()
        .find(|s| matches!(s, Statement::Loc(..)))
        .cloned()
        .into_iter()
        .collect();
    let first: Vec<Statement> = bb
        .stmts
        .iter()
        .rev()
        .find(|s| matches!(s, Statement::Loc(..)))
        .cloned()
        .into_iter()
        .collect();
    let goto = Terminator::Goto {
        target: rest,
        args: Vec::new(),
    };
    let end = std::mem::replace(&mut bb.terminator, goto.clone());
    let mut new = old.clone();
    // `n * 10` as `n * 5 * 2`, the doubling done by the sum.
    let twice = if let Statement::Assign {
        target,
        rvalue:
            RValue::BinOp {
                op: PrimOp::Mul,
                rhs: Operand::Const(c),
                ..
            },
    } = &new[0]
        && let Some(v) = crate::opt::int_val(c, p.ty, pw)
        && let Some((x, y)) = [3, 5, 9]
            .into_iter()
            .find_map(|x| (v % x == 0 && [2, 4, 8].contains(&(v / x))).then(|| (x, v / x)))
    {
        Some((*target, x, y))
    } else {
        None
    };
    for i in [0, p.add - p.mul] {
        if let Statement::Assign {
            rvalue: RValue::BinOp { op, .. },
            ..
        } = &mut new[i]
        {
            *op = match op {
                PrimOp::Mul => PrimOp::WrappingMul,
                PrimOp::Sub => PrimOp::WrappingSub,
                _ => PrimOp::WrappingAdd,
            };
        }
    }
    if let Some((t, x, y)) = twice {
        let u = local(f, p.ty);
        let times = |target: LocalId, of: Operand, by: i128| Statement::Assign {
            target,
            rvalue: RValue::BinOp {
                op: PrimOp::WrappingMul,
                op_ty: MirTy::Prim(p.ty),
                lhs: of,
                rhs: Operand::Const(crate::opt::int_const(by, p.ty)),
            },
        };
        let at = p.add - p.mul;
        new.insert(at, times(t, Operand::Copy(u), y));
        new[0] = times(u, Operand::Copy(p.n), x);
    }
    let uty = match p.ty {
        PrimTy::I8 => PrimTy::U8,
        PrimTy::I16 => PrimTy::U16,
        PrimTy::I32 => PrimTy::U32,
        PrimTy::I64 => PrimTy::U64,
        PrimTy::Isize => PrimTy::Usize,
        t => t,
    };
    let mut n = Operand::Copy(p.n);
    if uty != p.ty {
        let u = local(f, uty);
        f.blocks[b].stmts.push(Statement::Assign {
            target: u,
            rvalue: RValue::Cast {
                source: n,
                from_ty: MirTy::Prim(p.ty),
                to_ty: MirTy::Prim(uty),
            },
        });
        n = Operand::Copy(u);
    }
    let c = local(f, PrimTy::Bool);
    f.blocks[b].stmts.push(Statement::Assign {
        target: c,
        rvalue: RValue::BinOp {
            op: PrimOp::Le,
            op_ty: MirTy::Prim(uty),
            lhs: n,
            rhs: Operand::Const(crate::opt::int_const(p.most, uty)),
        },
    });
    f.blocks[b].terminator = Terminator::If {
        cond: Operand::Copy(c),
        then_bb: fast,
        then_args: Vec::new(),
        else_bb: slow,
        else_args: Vec::new(),
    };
    let with = |a: &[Statement], b: Vec<Statement>| a.iter().cloned().chain(b).collect::<Vec<_>>();
    for (id, stmts, terminator) in [
        (fast, with(&first, new), goto.clone()),
        (slow, with(&first, old), goto),
        (rest, with(&at, tail), end),
    ] {
        f.blocks.push(BasicBlock {
            id,
            params: Vec::new(),
            stmts,
            terminator,
        });
    }
}
