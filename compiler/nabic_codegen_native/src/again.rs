//! What picks the next of many ways, again at the end of each. In
//!
//! ```text
//! loop { let op = mem[pc]; pc += 1; match op { .. } }
//! ```
//!
//! every arm jumps back to the one jump through the table. The processor
//! guesses where a jump goes by what it remembers of it, and of the jumps
//! in the same few bytes it remembers only some: an arm's way back, the
//! loop's test and the jump through the table were guessed right or not
//! by where the function happened to start, three times as slow in the
//! worst place. So the code from the top of the loop to that jump is
//! emitted once more in place of an arm's jump to it: the arm ends in a
//! jump of its own, straight to the next. All of them read one table.
//!
//! Done where the code is emitted, on allocated code: the copies are the
//! instructions as they were, with the same registers.

use crate::lir::{Func, Inst, Label};
use nabic_core::{HashMap, HashSet};

/// Instructions repeated, at most, for one jump and in a function.
const LONG: usize = 32;
const MOST: usize = 6000;
/// Jumps back a top has at least, and ways its table has.
const JUMPS: usize = 4;
const WAYS: usize = 8;

/// An instruction and, if it is not what follows it, the label next.
pub type Step = (usize, Option<Inst>);

/// By jump: the instructions in its place, a `Switch` last.
#[derive(Default)]
pub struct Again {
    tops: HashMap<Label, Vec<Step>>,
    jumps: HashMap<usize, Label>,
}

impl Again {
    /// What to emit instead of instruction `n`.
    #[must_use]
    pub fn at(&self, n: usize) -> Option<&[Step]> {
        self.tops.get(self.jumps.get(&n)?).map(Vec::as_slice)
    }
}

#[must_use]
pub fn plan(f: &Func) -> Again {
    let mut out = Again::default();
    if std::env::var_os("NOAGAIN").is_some()
        || !f.again
        || !f.insts.iter().any(|i| matches!(i, Inst::Switch { .. }))
    {
        return out;
    }
    let mut at: HashMap<Label, usize> = HashMap::default();
    // Rarely run code keeps its jumps.
    let mut end = f.insts.len();
    for (n, i) in f.insts.iter().enumerate() {
        if let Inst::Label(l) = i {
            at.insert(*l, n);
            if f.tail == Some(*l) {
                end = n;
            }
        }
    }
    let mut jumps: HashMap<Label, Vec<usize>> = HashMap::default();
    for (n, i) in f.insts[..end].iter().enumerate() {
        if let Inst::Jmp(l) = i
            && !matches!(f.insts.get(n + 1), Some(Inst::Label(x)) if x == l)
        {
            jumps.entry(*l).or_default().push(n);
        }
    }
    let mut tops: Vec<(Label, Vec<usize>)> = jumps.into_iter().collect();
    tops.sort_unstable();
    let mut left = MOST;
    for (l, ns) in tops {
        if ns.len() < JUMPS {
            continue;
        }
        let mut steps = Vec::new();
        if !follow(f, &at, l, &mut HashSet::default(), &mut steps) {
            continue;
        }
        // The table is where the first of them is.
        let table = steps.last().expect("a switch").0;
        let ns: Vec<usize> = ns.into_iter().filter(|n| *n > table).collect();
        let cost = ns.len() * steps.len();
        if ns.len() < JUMPS || cost > left {
            continue;
        }
        left -= cost;
        out.jumps.extend(ns.into_iter().map(|n| (n, l)));
        out.tops.insert(l, steps);
    }
    out
}

/// The instructions from `l` to a `Switch`, if that is where it leads.
fn follow(
    f: &Func,
    at: &HashMap<Label, usize>,
    l: Label,
    seen: &mut HashSet<Label>,
    steps: &mut Vec<Step>,
) -> bool {
    let Some(&start) = at.get(&l) else {
        return false;
    };
    if f.cold.contains(&l) || !seen.insert(l) {
        return false;
    }
    let mut n = start + 1;
    while steps.len() < LONG {
        match f.insts.get(n) {
            Some(Inst::Switch { to, .. }) => {
                steps.push((n, None));
                return to.len() >= WAYS;
            }
            Some(Inst::Jmp(l)) => return follow(f, at, *l, seen, steps),
            Some(Inst::Br { t, f: e, .. }) => {
                let had = steps.len();
                for side in [t, e] {
                    steps.push((n, Some(Inst::Label(*side))));
                    if follow(f, at, *side, seen, steps) {
                        return true;
                    }
                    steps.truncate(had);
                }
                return false;
            }
            None | Some(Inst::Call { .. } | Inst::Ret { .. } | Inst::Trap | Inst::VLoop(_)) => {
                return false;
            }
            Some(Inst::Label(x)) if !seen.insert(*x) => return false,
            Some(_) => steps.push((n, None)),
        }
        n += 1;
    }
    false
}

#[cfg(test)]
mod tests {
    use crate::again::plan;
    use crate::lir::{Func, Inst, K, Mem, V};

    const fn add(slot: u32) -> Inst {
        Inst::Mov {
            k: K::I32,
            dst: Mem::Frame(slot, 0),
            src: V::I(1),
        }
    }

    /// `0: if c then 1 else 99; 1: switch to 10 .. 10 + arms`, each arm
    /// jumping back to 0.
    fn looped(arms: u32) -> Func {
        let c = V::M(Mem::Frame(0, 0));
        let mut insts = vec![
            Inst::Label(0),
            add(0),
            Inst::Br { c, t: 1, f: 99 },
            Inst::Label(1),
            add(1),
            Inst::Switch {
                v: c,
                to: (10..10 + arms).collect(),
            },
        ];
        for l in 10..10 + arms {
            insts.extend([Inst::Label(l), add(2), Inst::Jmp(0)]);
        }
        insts.extend([Inst::Label(99), Inst::Trap]);
        Func {
            slots: vec![(4, 4); 3],
            insts,
            labels: 100,
            opt: true,
            again: true,
            ..Func::default()
        }
    }

    #[test]
    fn each_arm_gets_the_way_to_the_table() {
        let f = looped(9);
        let p = plan(&f);
        let mut jumps = 0;
        for (n, i) in f.insts.iter().enumerate() {
            let Some(steps) = p.at(n) else { continue };
            assert!(matches!(i, Inst::Jmp(0)));
            jumps += 1;
            let at: Vec<usize> = steps.iter().map(|s| s.0).collect();
            assert_eq!(at, [1, 2, 4, 5]);
            // The loop goes on where the branch falls through.
            assert!(matches!(steps[1].1, Some(Inst::Label(1))));
        }
        assert_eq!(jumps, 9);
    }

    #[test]
    fn small_or_rarely_run_ones_stay() {
        let none = |f: &Func| (0..f.insts.len()).all(|n| plan(f).at(n).is_none());
        assert!(none(&looped(5)));
        let mut f = looped(9);
        f.again = false;
        assert!(none(&f));
        // The way leads through a slow path.
        let mut f = looped(9);
        f.cold = vec![1];
        assert!(none(&f));
        // Arms moved to the end of the function.
        let mut f = looped(9);
        f.tail = Some(10);
        assert!(none(&f));
    }
}
