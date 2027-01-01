//! Loops of a few iterations, written out. A loop of one block that
//! steps its counter by one from a constant to a constant bound runs a
//! known number of times: few enough, its body goes that many times
//! in a row, the counter a constant in each copy. What a short array or
//! list literal copies element by element is then plain values.
//!
//! ```text
//! P:  i = 0; goto H                  P:  i = 0; goto H
//! H:  b[i] = a[i]; i += 1            H:  b[i] = a[i]; i += 1
//!     c = i < 2                          b[i] = a[i]; i += 1
//!     if c then H else E                 goto E
//! ```

use crate::{MirFunction, MirTy, Operand, RValue, Statement, Terminator};
use nabic_ir_common::{LocalId, PrimOp};

/// Iterations, and statements of all copies, at most.
pub const FEW: (i128, i128) = (8, 32);

/// The same at `-O3`, once nothing else can be done for the loop.
pub const MANY: (i128, i128) = (16, 320);

/// Writes out such loops of `f`; whether any.
pub fn run(f: &mut MirFunction, pw: u32, (trip, room): (i128, i128)) -> bool {
    let mut todo = Vec::new();
    for (h, b) in f.blocks.iter().enumerate() {
        if let Some(n) = trips(f, h, pw) {
            let size = b.stmts.iter().filter(|s| !crate::opt::marker(s)).count();
            if n <= trip && n * i128::try_from(size).unwrap_or(room + 1) <= room {
                todo.push((h, n));
            }
        }
    }
    for &(h, n) in &todo {
        let b = &mut f.blocks[h];
        let once = b.stmts.clone();
        for _ in 1..n {
            b.stmts.extend(once.iter().cloned());
        }
        if let Terminator::If {
            else_bb, else_args, ..
        } = &b.terminator
        {
            b.terminator = Terminator::Goto {
                target: *else_bb,
                args: else_args.clone(),
            };
        }
        let id = b.id.0;
        f.strips.retain(|s| *s != id);
    }
    !todo.is_empty()
}

/// Drops new objects that are only written: nothing reads what an object
/// reached through its own local alone (`alias::fresh`) holds.
pub fn unread(f: &mut MirFunction, pw: u32) -> bool {
    let mut only = crate::opt::alias::fresh(f);
    if only.is_empty() {
        return false;
    }
    let base = |s: &Statement| match s {
        Statement::BufStore {
            buf: Operand::Copy(l),
            ..
        }
        | Statement::HeapStore {
            ptr: Operand::Copy(l),
            ..
        } => Some(*l),
        _ => None,
    };
    // `fresh` lets an object be the base of accesses: a write's is.
    for s in f.blocks.iter().flat_map(|b| &b.stmts) {
        let own = base(s);
        crate::stmt_reads(s, &mut |l| {
            if own != Some(l) {
                only.remove(&l);
            }
        });
        if let Statement::Assign { target, rvalue } = s
            && only.contains(target)
            && !crate::opt::removable(rvalue, pw)
        {
            only.remove(target);
        }
    }
    if only.is_empty() {
        return false;
    }
    for b in &mut f.blocks {
        b.stmts.retain(|s| match s {
            Statement::Assign { target, .. } => !only.contains(target),
            _ => base(s).is_none_or(|l| !only.contains(&l)),
        });
    }
    true
}

/// How often the loop of the one block `h` runs, if that is known.
fn trips(f: &MirFunction, h: usize, pw: u32) -> Option<i128> {
    let b = &f.blocks[h];
    let Terminator::If {
        cond: Operand::Copy(c),
        then_bb,
        then_args,
        else_bb,
        ..
    } = &b.terminator
    else {
        return None;
    };
    if *then_bb != b.id || *else_bb == b.id || !b.params.is_empty() || !then_args.is_empty() {
        return None;
    }
    let sets = |s: &Statement, l: LocalId| crate::liveness::stmt_uses(s).1 == Some(l);
    // The test, on the counter's last value.
    let at = b.stmts.iter().rposition(|s| sets(s, *c))?;
    let Statement::Assign {
        rvalue:
            RValue::BinOp {
                op: PrimOp::Lt,
                op_ty: MirTy::Prim(p),
                lhs: Operand::Copy(i),
                rhs: Operand::Const(n),
            },
        ..
    } = &b.stmts[at]
    else {
        return None;
    };
    let n = crate::opt::int_val(n, *p, pw)?;
    if crate::opt::pinned(f).contains(i) {
        return None;
    }
    // One step by one, before the test.
    let mut steps = b.stmts.iter().enumerate().filter(|(_, s)| sets(s, *i));
    let (Some((k, step)), None) = (steps.next(), steps.next()) else {
        return None;
    };
    let one = matches!(step, Statement::Assign {
        rvalue: RValue::BinOp {
            op: PrimOp::Add | PrimOp::WrappingAdd,
            op_ty: MirTy::Prim(q),
            lhs: Operand::Copy(x),
            rhs: Operand::Const(d),
        },
        ..
    } if x == i && q == p && crate::opt::int_val(d, *p, pw) == Some(1));
    if !one || k > at {
        return None;
    }
    // The one way in sets it to a constant.
    let mut ways = (f.blocks.iter().enumerate())
        .filter(|(j, x)| *j != h && crate::opt::succs(&x.terminator).contains(&b.id));
    let (Some((_, from)), None) = (ways.next(), ways.next()) else {
        return None;
    };
    let Statement::Assign {
        rvalue: RValue::Use(Operand::Const(start)),
        ..
    } = from.stmts.iter().rev().find(|s| sets(s, *i))?
    else {
        return None;
    };
    let start = crate::opt::int_val(start, *p, pw)?;
    // The body runs before the first test.
    Some((n - start).max(1))
}
