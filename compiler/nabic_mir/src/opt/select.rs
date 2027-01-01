//! Short branches that only pick a value, taken away: both sides work
//! out what they pass on and a `select` takes one of them. A branch the
//! data decides is mispredicted often; and a loop body without branches
//! is one block, which can be written out (`flat`) or made vectors of.
//!
//! ```text
//! A: c = x < 0; if c then J(0) else B      A: c = x < 0
//! B: t = x as usize; goto J(t)                t = x as usize
//! J(p):                                       s = select(c, 0, t); goto J(s)
//! ```

use crate::{LocalDecl, MirFunction, MirTy, Operand, RValue, Statement, Terminator};
use nabic_core::HashMap;
use nabic_ir_common::{BlockId, LocalId, PrimOp, PrimTy};

/// Statements of a side worked out for nothing at times, and the values
/// picked, at most.
const SIDE: usize = 4;
const PICKS: usize = 2;

/// Whether the code generator has the instruction.
pub fn has(arch: &str) -> bool {
    matches!(arch, "x86_64" | "aarch64")
}

pub fn run(f: &mut MirFunction, pw: u32) -> bool {
    let mut changed = false;
    // A side may be a branch taken away the round before.
    while round(f, pw) {
        changed = true;
    }
    changed
}

/// One way out of a branch: what runs on it, where it goes, what it
/// passes.
type Side = (Option<usize>, BlockId, Vec<Operand>);

fn round(f: &mut MirFunction, pw: u32) -> bool {
    let idx = crate::opt::index(f);
    let preds = crate::opt::preds(f, &idx);
    let held = crate::opt::held(f);
    let mut gone: Vec<usize> = Vec::new();
    for b in 0..f.blocks.len() {
        let Terminator::If {
            cond: cond @ Operand::Copy(_),
            then_bb,
            then_args,
            else_bb,
            else_args,
        } = &f.blocks[b].terminator
        else {
            continue;
        };
        if gone.contains(&b) {
            continue;
        }
        let side = |to: BlockId, args: &[Operand]| -> Side {
            let t = idx[&to.0];
            let tb = &f.blocks[t];
            if t != b
                && preds[t].len() == 1
                && tb.params.is_empty()
                && let Terminator::Goto { target, args } = &tb.terminator
                && tb
                    .stmts
                    .iter()
                    .filter(|s| !matches!(s, Statement::Loc(..)))
                    .count()
                    <= SIDE
                && tb.stmts.iter().all(|s| cheap(f, s, pw))
            {
                return (Some(t), *target, args.clone());
            }
            (None, to, args.to_vec())
        };
        let (x, y) = (side(*then_bb, then_args), side(*else_bb, else_args));
        // One side may be the way to the join itself.
        if x.1 != y.1 || x.2.len() != y.2.len() || x.1 == f.blocks[b].id {
            continue;
        }
        if [x.0, y.0].into_iter().flatten().any(|t| gone.contains(&t)) {
            continue;
        }
        let ps = &f.blocks[idx[&x.1.0]].params;
        let picks: Vec<usize> = (0..x.2.len()).filter(|&i| x.2[i] != y.2[i]).collect();
        let fits = |i: &usize| {
            matches!(f.locals[ps[*i].0 as usize].ty, MirTy::Prim(p)
                if p == PrimTy::Bool || p.is_int() && p.bit_width(pw) <= 64)
        };
        if picks.is_empty()
            || picks.len() > PICKS
            || !picks.iter().all(fits)
            || matches!(cond, Operand::Copy(c) if held.contains(c))
        {
            continue;
        }
        // What a side sets, nothing after the join may read.
        let (cond, ps) = (cond.clone(), ps.clone());
        if ![&x, &y]
            .into_iter()
            .all(|s| s.0.is_none_or(|t| closed(f, t)))
        {
            continue;
        }
        let mut args: Vec<Vec<Operand>> = Vec::new();
        for (t, _, a) in [&x, &y] {
            let mut a = a.clone();
            let mut now: HashMap<LocalId, LocalId> = HashMap::default();
            let stmts = t.map_or_else(Vec::new, |t| f.blocks[t].stmts.clone());
            for mut s in stmts {
                crate::opt::rename_reads(&mut s, |l| now.get(&l).copied());
                if let Statement::Assign { target, .. } = &mut s {
                    let n = fresh(f, *target);
                    now.insert(*target, n);
                    *target = n;
                }
                f.blocks[b].stmts.push(s);
            }
            for o in &mut a {
                if let Operand::Copy(l) = o
                    && let Some(n) = now.get(l)
                {
                    *l = *n;
                }
            }
            args.push(a);
            gone.extend(*t);
        }
        let mut to = args[1].clone();
        for i in picks {
            let t = fresh(f, ps[i]);
            let ty = f.locals[ps[i].0 as usize].ty.clone();
            f.blocks[b].stmts.push(Statement::Assign {
                target: t,
                rvalue: RValue::Select {
                    cond: cond.clone(),
                    ty,
                    then: args[0][i].clone(),
                    other: args[1][i].clone(),
                },
            });
            to[i] = Operand::Copy(t);
        }
        f.blocks[b].terminator = Terminator::Goto {
            target: x.1,
            args: to,
        };
        gone.push(b);
    }
    if gone.is_empty() {
        return false;
    }
    crate::opt::cfg::run(f, pw);
    true
}

/// A statement a side may run for nothing: one cheap instruction, which
/// cannot fail.
fn cheap(f: &MirFunction, s: &Statement, pw: u32) -> bool {
    let int = |t: &MirTy| matches!(t, MirTy::Prim(p) if *p == PrimTy::Bool || p.is_int() && p.bit_width(pw) <= 64);
    let Statement::Assign { target, rvalue } = s else {
        return matches!(s, Statement::Loc(..));
    };
    int(&f.locals[target.0 as usize].ty)
        && crate::opt::pure(rvalue, pw)
        && match rvalue {
            RValue::Use(_) | RValue::Select { .. } => true,
            RValue::Cast { from_ty, .. } => int(from_ty),
            RValue::UnaryOp { op, op_ty, .. } => {
                int(op_ty) && matches!(op, PrimOp::Neg | PrimOp::Not | PrimOp::LogicalNot)
            }
            RValue::BinOp { op, op_ty, .. } => {
                int(op_ty)
                    && !matches!(
                        op,
                        PrimOp::Mul
                            | PrimOp::WrappingMul
                            | PrimOp::Div
                            | PrimOp::Rem
                            | PrimOp::Mod
                            | PrimOp::Index
                    )
            }
            _ => false,
        }
}

/// Nothing outside block `t` reads a local it assigns.
fn closed(f: &MirFunction, t: usize) -> bool {
    let set: Vec<LocalId> = f.blocks[t]
        .stmts
        .iter()
        .filter_map(|s| match s {
            Statement::Assign { target, .. } => Some(*target),
            _ => None,
        })
        .collect();
    if set.is_empty() {
        return true;
    }
    !f.blocks.iter().enumerate().any(|(b, bb)| {
        b != t
            && (bb.stmts.iter().any(|s| {
                let (uses, _) = crate::liveness::stmt_uses(s);
                uses.iter().any(|l| set.contains(l))
            }) || crate::liveness::term_uses(&bb.terminator)
                .iter()
                .any(|l| set.contains(l)))
    })
}

fn fresh(f: &mut MirFunction, like: LocalId) -> LocalId {
    let id = LocalId(u32::try_from(f.locals.len()).expect("a local"));
    let ty = f.locals[like.0 as usize].ty.clone();
    f.locals.push(LocalDecl { id, name: None, ty });
    id
}
