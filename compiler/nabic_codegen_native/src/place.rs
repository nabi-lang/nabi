//! Block placement above `-O0`: rarely run blocks go after the rest of
//! the function, so hot code is contiguous and its branches fall through
//! (each ISA inverts a branch whose taken side comes next). Rarely run:
//! slow paths (`Func::cold`), blocks calling a `#[cold]` function, those
//! only ever reaching a trap (panics, noreturn calls), and blocks only
//! cold ones reach. Everything else keeps its order.
//!
//! A moved block is the same code at another address: stack maps sit at
//! call returns, CFI describes the prologue only (code after a return is
//! no different from an early return's), and scopes and lines come from
//! positions, which each block that changes neighbours restates.

use crate::lir::{Callee, Func, Inst};
use crate::regalloc::succs;

/// Move `f`'s cold blocks to its end; `Func::tail` names the first.
pub fn cold(f: &mut Func) {
    let insts = &f.insts;
    // Blocks: from each label to the next; the entry from 0.
    let mut starts = vec![0usize];
    for (at, i) in insts.iter().enumerate() {
        if matches!(i, Inst::Label(_)) && at != 0 {
            starts.push(at);
        }
    }
    let nb = starts.len();
    if nb < 3 {
        return;
    }
    let end = |b: usize| starts.get(b + 1).copied().unwrap_or(insts.len());
    let label = |b: usize| match insts[starts[b]] {
        Inst::Label(l) => Some(l),
        _ => None,
    };
    let mut block_of = vec![usize::MAX; f.labels as usize];
    for b in 0..nb {
        if let Some(l) = label(b) {
            block_of[l as usize] = b;
        }
    }
    let falls = |b: usize| end(b) > starts[b] && succs(&insts[end(b) - 1]).2;
    let mut succ: Vec<Vec<usize>> = vec![Vec::new(); nb];
    let mut pred: Vec<Vec<usize>> = vec![Vec::new(); nb];
    let mut ret = vec![false; nb];
    let mut rare = vec![false; nb];
    for b in 0..nb {
        for i in &insts[starts[b]..end(b)] {
            let (ls, k, _) = succs(i);
            for &l in &ls[..k] {
                let s = block_of[l as usize];
                if s != usize::MAX && !succ[b].contains(&s) {
                    succ[b].push(s);
                }
            }
            match i {
                Inst::Ret { .. } => ret[b] = true,
                Inst::Call {
                    callee: Callee::Sym(s),
                    ..
                } if f.cold_fns.contains(s) => rare[b] = true,
                _ => {}
            }
        }
        if falls(b) && b + 1 < nb && !succ[b].contains(&(b + 1)) {
            succ[b].push(b + 1);
        }
        rare[b] |= label(b).is_some_and(|l| f.cold.contains(&l));
    }
    for (b, ss) in succ.iter().enumerate() {
        for &s in ss {
            pred[s].push(b);
        }
    }
    // Only ever reaching a trap: the least fixed point, so a loop with
    // no way out is not cold.
    let mut dies = vec![false; nb];
    let mut changed = true;
    while changed {
        changed = false;
        for b in (0..nb).rev() {
            let d = !dies[b]
                && !ret[b]
                && if succ[b].is_empty() {
                    end(b) > starts[b] && matches!(insts[end(b) - 1], Inst::Trap)
                } else {
                    succ[b].iter().all(|&s| dies[s])
                };
            if d {
                dies[b] = true;
                changed = true;
            }
        }
    }
    if dies[0] {
        return;
    }
    let mut cold: Vec<bool> = (0..nb).map(|b| b != 0 && (dies[b] || rare[b])).collect();
    // Reached only from cold blocks.
    changed = true;
    while changed {
        changed = false;
        for b in 1..nb {
            if !cold[b] && !pred[b].is_empty() && pred[b].iter().all(|&p| cold[p]) {
                cold[b] = true;
                changed = true;
            }
        }
    }
    let order: Vec<usize> = (0..nb)
        .filter(|&b| !cold[b])
        .chain((0..nb).filter(|&b| cold[b]))
        .collect();
    if order.iter().enumerate().all(|(n, &b)| n == b) {
        return;
    }
    // The position each block starts under.
    let mut line = vec![None; nb];
    let mut cur = None;
    for b in 0..nb {
        line[b] = cur;
        for i in &insts[starts[b]..end(b)] {
            if let Inst::Line(l, c, s) = i {
                cur = Some((*l, *c, *s));
            }
        }
    }
    let mut out = Vec::with_capacity(insts.len() + 2 * nb);
    for (n, &b) in order.iter().enumerate() {
        let body = &insts[starts[b]..end(b)];
        let moved = n == 0 || order[n - 1] + 1 != b;
        let (head, rest) = body.split_at(usize::from(label(b).is_some()));
        out.extend_from_slice(head);
        if moved && b != 0 && !matches!(rest.first(), Some(Inst::Line(..))) {
            out.extend(line[b].map(|(l, c, s)| Inst::Line(l, c, s)));
        }
        out.extend_from_slice(rest);
        if falls(b) && b + 1 < nb && order.get(n + 1) != Some(&(b + 1)) {
            out.push(Inst::Jmp(
                label(b + 1).expect("a block after the entry has a label"),
            ));
        }
    }
    f.tail = order.iter().find(|&&b| cold[b]).and_then(|&b| label(b));
    f.insts = out;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lir::{K, Label, Mem, V};

    fn call(sym: u32) -> Inst {
        Inst::Call {
            callee: Callee::Sym(sym),
            args: Vec::new(),
            rets: Vec::new(),
            sret: None,
            variadic: false,
            pop: 0,
            shape: None,
        }
    }

    fn br(t: Label, f: Label) -> Inst {
        Inst::Br {
            c: V::M(Mem::Frame(0, 0)),
            t,
            f,
        }
    }

    fn ret() -> Inst {
        Inst::Ret { vals: Vec::new() }
    }

    fn func(insts: Vec<Inst>, labels: u32) -> Func {
        Func {
            slots: vec![(8, 8)],
            insts,
            labels,
            opt: true,
            ..Func::default()
        }
    }

    /// The labels in order.
    fn labels(f: &Func) -> Vec<Label> {
        f.insts
            .iter()
            .filter_map(|i| match i {
                Inst::Label(l) => Some(*l),
                _ => None,
            })
            .collect()
    }

    /// A loop with a poll's slow path and a bounds check's panic inline:
    /// both go after the return, the loop stays whole.
    #[test]
    fn slow_paths_and_panics_go_last() {
        let insts = vec![
            Inst::Jmp(0),
            Inst::Label(0),
            br(1, 5),
            Inst::Label(1),
            br(2, 3),
            Inst::Label(2),
            call(9),
            Inst::Jmp(3),
            Inst::Label(3),
            br(4, 6),
            Inst::Label(6),
            call(8),
            Inst::Trap,
            Inst::Label(4),
            Inst::Mov {
                k: K::I64,
                dst: Mem::Frame(0, 0),
                src: V::I(1),
            },
            Inst::Jmp(0),
            Inst::Label(5),
            ret(),
        ];
        let mut f = func(insts, 7);
        f.cold.push(2);
        cold(&mut f);
        assert_eq!(labels(&f), vec![0, 1, 3, 4, 5, 2, 6]);
        assert_eq!(f.tail, Some(2));
        // The loop's jump back is its only one: the slow path's is no
        // loop.
        let heads = crate::regalloc::loop_heads(&f);
        assert!(heads[0] && !heads[3]);
    }

    /// Blocks only cold ones reach and blocks calling a `#[cold]`
    /// function are cold too; a block that fell into one jumps to it, and
    /// one moved away from its fall-through jumps back.
    #[test]
    fn falls_through_by_jumps() {
        let insts = vec![
            br(1, 3),
            Inst::Label(1),
            call(7),
            Inst::Label(2),
            call(0),
            Inst::Label(3),
            ret(),
        ];
        let mut f = func(insts, 4);
        f.cold_fns.push(7);
        cold(&mut f);
        assert_eq!(labels(&f), vec![3, 1, 2]);
        let n = f.insts.len();
        assert!(matches!(f.insts[n - 1], Inst::Jmp(3)));
        assert!(!f.insts.iter().any(|i| matches!(i, Inst::Jmp(2))));
    }

    /// A loop with no way out is not cold, though it never returns.
    #[test]
    fn endless_loop_stays() {
        let insts = vec![
            br(1, 2),
            Inst::Label(1),
            call(0),
            Inst::Jmp(1),
            Inst::Label(2),
            ret(),
        ];
        let mut f = func(insts, 3);
        cold(&mut f);
        assert_eq!(labels(&f), vec![1, 2]);
        assert_eq!(f.tail, None);
    }

    /// A moved block, and the one after its old place, restate the
    /// position they started under.
    #[test]
    fn positions_restated() {
        let insts = vec![
            Inst::Line(1, 1, 0),
            br(1, 2),
            Inst::Label(1),
            call(0),
            Inst::Trap,
            Inst::Label(2),
            call(0),
            Inst::Line(2, 1, 0),
            ret(),
        ];
        let mut f = func(insts, 3);
        cold(&mut f);
        assert_eq!(labels(&f), vec![2, 1]);
        for l in [1, 2] {
            let at = f
                .insts
                .iter()
                .position(|i| matches!(i, Inst::Label(x) if *x == l));
            assert!(matches!(
                f.insts[at.expect("label") + 1],
                Inst::Line(1, 1, 0)
            ));
        }
    }
}
