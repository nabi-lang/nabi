//! Where blocks go. The code of a block follows the one before it in
//! `blocks`: put in an order where the way a loop takes most runs on, an
//! iteration jumps back once and nowhere else. A loop's blocks stay
//! together, what leaves it comes after them; a block is followed by one
//! it goes to; and `x == K`, rarely so, has its way after the others.

use crate::{BasicBlock, MirFunction, Operand, RValue, Statement, Terminator, back_edges};
use nabic_core::{HashMap, HashSet};
use nabic_ir_common::{ConstVal, LocalId, PrimOp};

pub fn run(f: &mut MirFunction, rotate: bool) {
    let mut latches: HashMap<u32, Vec<u32>> = HashMap::default();
    for (l, hs) in back_edges(f) {
        for h in hs {
            latches.entry(h).or_default().push(l);
        }
    }
    if latches.is_empty() {
        return;
    }
    let preds = crate::rotate::preds(f);
    let mut loops: Vec<(u32, HashSet<u32>)> = latches
        .iter()
        .map(|(h, ls)| (*h, crate::rotate::body_of(&preds, *h, ls)))
        .collect();
    // Inner ones first.
    loops.sort_by_key(|(h, b)| (b.len(), *h));
    let idx = crate::opt::index(f);
    let n = f.blocks.len();
    // The loops each block is in, inner ones first.
    let mut within: Vec<Vec<usize>> = vec![Vec::new(); n];
    for (k, (_, body)) in loops.iter().enumerate() {
        for b in body {
            within[idx[b]].push(k);
        }
    }
    // Each loop's blocks in today's order, and how many were looked at.
    let mut left: Vec<(Vec<usize>, usize)> = loops
        .iter()
        .map(|(_, body)| {
            let mut v: Vec<usize> = body.iter().map(|b| idx[b]).collect();
            v.sort_unstable();
            (v, 0)
        })
        .collect();
    let mut done = vec![false; n];
    let mut order = Vec::with_capacity(n);
    let mut first = 0;
    let mut cur = 0;
    loop {
        done[cur] = true;
        order.push(cur);
        // The innermost loop around with blocks left.
        let mut inside = None;
        for &k in &within[cur] {
            let (blocks, at) = &mut left[k];
            while *at < blocks.len() && done[blocks[*at]] {
                *at += 1;
            }
            if let Some(&b) = blocks.get(*at) {
                inside = Some((k, b));
                break;
            }
        }
        let fits = |b: usize| {
            !done[b]
                && inside.is_none_or(|(k, _)| within[b].contains(&k))
                && !matches!(f.blocks[b].terminator, Terminator::Unreachable)
        };
        let next = ways(&f.blocks[cur])
            .into_iter()
            .map(|b| idx[&b])
            .find(|&b| fits(b));
        cur = match (next, inside) {
            (Some(b), _) | (None, Some((_, b))) => b,
            (None, None) => {
                while first < n && done[first] {
                    first += 1;
                }
                if first == n {
                    break;
                }
                first
            }
        };
    }
    if rotate {
        for (h, body) in &loops {
            turn(f, &mut order, idx[h], body.len());
        }
    }
    if order.iter().enumerate().all(|(i, &b)| i == b) {
        return;
    }
    let mut blocks: Vec<Option<BasicBlock>> = f.blocks.drain(..).map(Some).collect();
    f.blocks = order
        .into_iter()
        .map(|i| blocks[i].take().expect("each block once"))
        .collect();
}

/// The loop of header `h`, its `n` blocks in a row in `order` from there
/// on, turned: what runs from the header to the first way out goes last,
/// so an iteration ends in that branch and not in a jump to it. Entering
/// takes the jump instead.
fn turn(f: &MirFunction, order: &mut [usize], h: usize, n: usize) {
    let Some(s) = order.iter().position(|&b| b == h).filter(|s| *s > 0) else {
        return;
    };
    let Some(row) = order.get_mut(s..s + n) else {
        return;
    };
    let id = |b: usize| f.blocks[b].id.0;
    let to_head = matches!(&f.blocks[row[n - 1]].terminator,
        Terminator::Goto { target, .. } if target.0 == id(h));
    if n < 2 || !to_head {
        return;
    }
    for k in 0..n - 1 {
        match &f.blocks[row[k]].terminator {
            Terminator::Goto { target, .. } if target.0 == id(row[k + 1]) => {}
            Terminator::If {
                then_bb, else_bb, ..
            } => {
                let (a, b) = (then_bb.0, else_bb.0);
                let next = id(row[k + 1]);
                let other = if a == next { b } else { a };
                let dead = f
                    .blocks
                    .iter()
                    .any(|x| x.id.0 == other && matches!(x.terminator, Terminator::Unreachable));
                if a != next && b != next {
                    return;
                }
                // A failed check is no way out.
                if dead {
                    continue;
                }
                if !row.iter().any(|&x| id(x) == other) {
                    row.rotate_left(k + 1);
                }
                return;
            }
            _ => return,
        }
    }
}

/// Where `b` goes, the likely way first.
fn ways(b: &BasicBlock) -> Vec<u32> {
    if let Terminator::If {
        cond: Operand::Copy(c),
        then_bb,
        else_bb,
        ..
    } = &b.terminator
    {
        if rare(b, *c) {
            vec![else_bb.0, then_bb.0]
        } else {
            vec![then_bb.0, else_bb.0]
        }
    } else {
        crate::rotate::succs(b)
    }
}

/// Whether `c`, as `b` computes it, is `x == K`.
fn rare(b: &BasicBlock, c: LocalId) -> bool {
    b.stmts.iter().rev().any(|s| {
        matches!(s, Statement::Assign {
            target,
            rvalue: RValue::BinOp {
                op: PrimOp::Eq,
                rhs: Operand::Const(ConstVal::Int { .. }),
                ..
            },
        } if *target == c)
    })
}
