//! The middle of a loop that keeps its index within limits. `for x in
//! 0..w` over the neighbors `max(0, min(x + i, w - 1))` of each `x` holds
//! them back at the two ends only: between, a copy of the loop asks
//! nothing.
//!
//! ```text
//! B: c = x - 4 < 0; d = x + 4 >= w; ..; x = x + 1; if x < n then B else E
//!
//! B: ..; if x < n then D else E
//! D: if 4 <= x and x < w - 4 and x < n then M else B
//! M: .. c, d false ..; x = x + 1; if x < min(w - 4, n) then M else L
//! L: if x < n then B else E
//! ```

use crate::opt::reroll::{Counted, Put, counted, usize_of};
use crate::{BasicBlock, MirFunction, MirTy, Operand, RValue, Statement, Terminator};
use nabic_core::HashMap;
use nabic_ir_common::{BlockId, ConstVal, LocalId, PrimOp, PrimTy};

/// Statements of a loop copied, at most, and how far from the counter a
/// neighbor lies.
const MOST: usize = 256;
const FAR: i128 = 1 << 20;

pub fn run(f: &mut MirFunction) -> bool {
    let mut changed = false;
    for b in 0..f.blocks.len() {
        if let Some(p) = plan(f, b) {
            apply(f, b, p);
            changed = true;
        }
    }
    changed
}

struct Plan {
    of: Counted,
    /// Statements that compare, false in the middle: from `from` on,
    /// `x + by` below each limit.
    no: Vec<usize>,
    from: i128,
    below: Vec<(Operand, i128)>,
}

fn plan(f: &MirFunction, b: usize) -> Option<Plan> {
    let of = counted(f, b)?;
    let ss = &f.blocks[b].stmts[..of.body];
    if ss.iter().filter(|s| !crate::opt::marker(s)).count() > MOST {
        return None;
    }
    let mut set: HashMap<LocalId, Option<&RValue>> = HashMap::default();
    for s in ss {
        if let Statement::Assign { target, rvalue } = s {
            set.entry(*target)
                .and_modify(|x| *x = None)
                .or_insert(Some(rvalue));
        }
    }
    // `o` is the counter and how much more.
    let past = |o: &Operand| {
        let (mut l, mut by) = match o {
            Operand::Copy(l) => (*l, 0i128),
            Operand::Const(_) => return None,
        };
        for _ in 0..8 {
            if l == of.x {
                return (by.abs() <= FAR).then_some(by);
            }
            let (o, n) = match set.get(&l)?.as_ref()? {
                RValue::Use(o) => (o, 0),
                RValue::Cast {
                    source,
                    from_ty: MirTy::Prim(PrimTy::Usize | PrimTy::Isize),
                    to_ty: MirTy::Prim(PrimTy::Usize | PrimTy::Isize),
                } => (source, 0),
                RValue::BinOp {
                    op: op @ (PrimOp::WrappingAdd | PrimOp::WrappingSub),
                    op_ty: MirTy::Prim(PrimTy::Usize | PrimTy::Isize),
                    lhs,
                    rhs: Operand::Const(c),
                } => {
                    let n = crate::opt::int_val(c, PrimTy::Isize, 64)?;
                    (lhs, if *op == PrimOp::WrappingAdd { n } else { -n })
                }
                _ => return None,
            };
            by += n;
            l = match o {
                Operand::Copy(l) => *l,
                Operand::Const(_) => return None,
            };
        }
        None
    };
    let (mut no, mut from) = (Vec::new(), 0);
    let mut below: Vec<(Operand, i128)> = Vec::new();
    for (i, s) in ss.iter().enumerate() {
        let Statement::Assign {
            target,
            rvalue:
                RValue::BinOp {
                    op: op @ (PrimOp::Lt | PrimOp::Ge),
                    op_ty: MirTy::Prim(PrimTy::Isize),
                    lhs,
                    rhs,
                },
        } = s
        else {
            continue;
        };
        if !matches!(set.get(target), Some(Some(_))) {
            continue;
        }
        let Some(by) = past(lhs) else { continue };
        match (op, rhs) {
            (PrimOp::Lt, Operand::Const(c))
                if crate::opt::int_val(c, PrimTy::Isize, 64) == Some(0) =>
            {
                from = from.max(-by);
                no.push(i);
            }
            (PrimOp::Ge, Operand::Copy(l)) if !set.contains_key(l) && *l != of.x => {
                if !below.contains(&(rhs.clone(), by)) {
                    below.push((rhs.clone(), by));
                }
                no.push(i);
            }
            _ => {}
        }
    }
    let mut limits: Vec<&Operand> = below.iter().map(|b| &b.0).collect();
    limits.dedup();
    // Both ends, and one limit: one comparison in front.
    if no.len() < 2 || limits.len() != 1 || from == 0 {
        return None;
    }
    Some(Plan {
        of,
        no,
        from,
        below,
    })
}

fn apply(f: &mut MirFunction, b: usize, p: Plan) {
    let (u, s) = (PrimTy::Usize, PrimTy::Isize);
    let old = f.blocks[b].id;
    let front = crate::opt::fresh_block(f);
    let [ask, mid, left] = [1, 2, 3].map(|n| BlockId(front.0 + n));
    let int = |value: i128| {
        Operand::Const(ConstVal::Int {
            value,
            ty: PrimTy::Isize,
        })
    };
    let most = p.below.iter().map(|b| b.1).max().unwrap_or(0).max(0);
    let limit = p.below[0].0.clone();
    let n = p.of.n.clone();
    let x = Operand::Copy(p.of.x);
    let mut to = Put { f, out: Vec::new() };
    // Once: the middle's end, `limit - most` where that is above 0 and
    // `x + by` stays far from wrapping, else 0; no further than `n`.
    let high = to.bin(PrimOp::Lt, s, limit.clone(), int(1 << 62));
    let over = to.bin(PrimOp::Gt, s, limit.clone(), int(most));
    let ok = to.bin(PrimOp::LogicalAnd, PrimTy::Bool, high, over);
    let end = to.bin(PrimOp::WrappingSub, s, limit, int(most));
    let end = to.set(
        u,
        RValue::Cast {
            source: end,
            from_ty: MirTy::Prim(s),
            to_ty: MirTy::Prim(u),
        },
    );
    let pick = |to: &mut Put<'_>, c: Operand, a: Operand, b: Operand| {
        to.set(
            u,
            RValue::Select {
                ty: MirTy::Prim(u),
                cond: c,
                then: a,
                other: b,
            },
        )
    };
    let end = pick(&mut to, ok, end, usize_of(0));
    let less = to.bin(PrimOp::Lt, u, n.clone(), end.clone());
    let end = pick(&mut to, less, n.clone(), end);
    let setup = std::mem::take(&mut to.out);
    let a = to.bin(PrimOp::Ge, u, x.clone(), usize_of(p.from as u64));
    let c = to.bin(PrimOp::Lt, u, x.clone(), end.clone());
    let inside = to.bin(PrimOp::LogicalAnd, PrimTy::Bool, a, c);
    let asks = std::mem::take(&mut to.out);
    let more = to.bin(PrimOp::Lt, u, x, n);
    let rest = std::mem::take(&mut to.out);
    // The copy.
    let mut stmts = f.blocks[b].stmts.clone();
    for &i in &p.no {
        if let Statement::Assign { rvalue, .. } = &mut stmts[i] {
            *rvalue = RValue::Use(Operand::Const(ConstVal::Bool(false)));
        }
    }
    let no: Vec<LocalId> = (p.no.iter())
        .filter_map(|&i| match &stmts[i] {
            Statement::Assign { target, .. } => Some(*target),
            _ => None,
        })
        .collect();
    for s in &mut stmts {
        if let Statement::Assign { rvalue, .. } = s
            && let RValue::Select {
                cond: Operand::Copy(c),
                other,
                ..
            } = rvalue
            && no.contains(c)
        {
            *rvalue = RValue::Use(other.clone());
        }
    }
    for s in &mut stmts[p.of.body..] {
        if let Statement::Assign {
            target,
            rvalue: RValue::BinOp { rhs, .. },
        } = s
            && *target == p.of.c
        {
            *rhs = end.clone();
        }
    }
    for (i, bb) in f.blocks.iter_mut().enumerate() {
        if i != b {
            crate::rotate::retarget(&mut bb.terminator, old.0, front.0);
        }
    }
    if let Terminator::If { then_bb, .. } = &mut f.blocks[b].terminator {
        *then_bb = ask;
    }
    let when = |cond: Operand, then_bb: BlockId, else_bb: BlockId| Terminator::If {
        cond,
        then_bb,
        then_args: Vec::new(),
        else_bb,
        else_args: Vec::new(),
    };
    let block = |id: BlockId, stmts: Vec<Statement>, terminator: Terminator| BasicBlock {
        id,
        params: Vec::new(),
        stmts,
        terminator,
    };
    let goto = Terminator::Goto {
        target: ask,
        args: Vec::new(),
    };
    f.blocks.push(block(front, setup, goto));
    f.blocks.push(block(ask, asks, when(inside, mid, old)));
    f.blocks
        .push(block(mid, stmts, when(Operand::Copy(p.of.c), mid, left)));
    f.blocks.push(block(left, rest, when(more, old, p.of.exit)));
}
