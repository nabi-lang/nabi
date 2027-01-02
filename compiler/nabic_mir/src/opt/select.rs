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
//!
//! The value may be passed on in a local both sides set, too.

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
        if picks.len() > PICKS
            || !picks.iter().all(fits)
            || matches!(cond, Operand::Copy(c) if held.contains(c))
        {
            continue;
        }
        // What one side sets and the code after the join reads, the
        // other must set as well.
        let (cond, ps) = (cond.clone(), ps.clone());
        let out = |s: &Side| s.0.map_or_else(Vec::new, |t| read_after(f, t));
        let outs = out(&x);
        if outs != out(&y)
            || picks.is_empty() && outs.is_empty()
            || picks.len() + outs.len() > PICKS
            || outs
                .iter()
                .any(|l| held.contains(l) || cond == Operand::Copy(*l))
        {
            continue;
        }
        let mut args: Vec<Vec<Operand>> = Vec::new();
        let mut set: Vec<HashMap<LocalId, LocalId>> = Vec::new();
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
            set.push(now);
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
        for l in outs {
            let ty = f.locals[l.0 as usize].ty.clone();
            f.blocks[b].stmts.push(Statement::Assign {
                target: l,
                rvalue: RValue::Select {
                    cond: cond.clone(),
                    ty,
                    then: Operand::Copy(set[0][&l]),
                    other: Operand::Copy(set[1][&l]),
                },
            });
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

/// The locals block `t` assigns that another block reads, in order.
fn read_after(f: &MirFunction, t: usize) -> Vec<LocalId> {
    let mut set: Vec<LocalId> = f.blocks[t]
        .stmts
        .iter()
        .filter_map(|s| match s {
            Statement::Assign { target, .. } => Some(*target),
            _ => None,
        })
        .collect();
    set.sort_unstable();
    set.dedup();
    if set.is_empty() {
        return set;
    }
    let mut read: Vec<LocalId> = Vec::new();
    for (b, bb) in f.blocks.iter().enumerate() {
        if b != t {
            let mut see = |l: LocalId| {
                if set.contains(&l) {
                    read.push(l);
                }
            };
            for s in &bb.stmts {
                crate::stmt_reads(s, &mut see);
            }
            crate::term_reads(&bb.terminator, &mut see);
        }
    }
    set.retain(|l| read.contains(l));
    set
}

fn fresh(f: &mut MirFunction, like: LocalId) -> LocalId {
    let id = LocalId(u32::try_from(f.locals.len()).expect("a local"));
    let ty = f.locals[like.0 as usize].ty.clone();
    f.locals.push(LocalDecl { id, name: None, ty });
    id
}
