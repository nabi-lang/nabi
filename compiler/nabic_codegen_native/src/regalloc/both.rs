//! Divisions two at a time. A divider works on a whole vector in the time
//! of one number: two `F64` divisions of a block (or square roots) that do
//! not wait for each other go together, and the code around keeps its
//! order, so every sum is made as it was written.
//!
//! What the second needs is moved before the first, what lies between and
//! is not needed goes after both.

use crate::lir::{Bin, Func, Inst, K, Label, Mem, Un, V};
use crate::regalloc::{Acc, operands};
use nabic_core::HashMap;

/// Instructions between the two, at most.
const FAR: usize = 96;

/// What an instruction reads and writes: bytes `[from, to)` of slots, and
/// memory behind pointers.
#[derive(Default)]
struct Touch {
    reads: Vec<(u32, u32, u32)>,
    writes: Vec<(u32, u32, u32)>,
    loads: bool,
    stores: bool,
}

impl Touch {
    /// Whether the two have to stay in order.
    fn ties(&self, o: &Self) -> bool {
        let meet = |a: &[(u32, u32, u32)], b: &[(u32, u32, u32)]| {
            a.iter().any(|&(slot, from, to)| {
                (b.iter()).any(|&(other, start, end)| slot == other && from < end && start < to)
            })
        };
        meet(&self.writes, &o.reads)
            || meet(&self.reads, &o.writes)
            || meet(&self.writes, &o.writes)
            || (self.stores && (o.loads || o.stores))
            || (o.stores && self.loads)
    }

    fn add(&mut self, o: Self) {
        self.reads.extend(o.reads);
        self.writes.extend(o.writes);
        self.loads |= o.loads;
        self.stores |= o.stores;
    }
}

/// `f` with every pair it finds, or none. A pair leaves what stood
/// between the two together: a division there finds its own.
pub(crate) fn both(f: &Func) -> Option<Func> {
    let mut out = round(f)?;
    for _ in 0..4 {
        let Some(x) = round(&out) else { break };
        out = x;
    }
    Some(out)
}

fn round(f: &Func) -> Option<Func> {
    let all: Vec<usize> = (0..f.insts.len())
        .filter(|&n| slow(&f.insts[n]).is_some())
        .collect();
    if all.len() < 2 || f.track {
        return None;
    }
    let (_, escaped) = crate::lir::waitable(f);
    let at: HashMap<Label, usize> = (f.insts.iter().enumerate())
        .filter_map(|(n, i)| match i {
            Inst::Label(l) => Some((*l, n)),
            _ => None,
        })
        .collect();
    let touch = |i: &Inst| {
        let mut t = Touch::default();
        let mut add = |i: &Inst, exit: bool| {
            let mut ops = Vec::new();
            operands(i, 8, &mut ops);
            for (m, size, _, acc) in ops {
                match m {
                    Mem::Frame(s, o) => {
                        let r = if matches!(acc, Acc::Whole) {
                            (s, 0, u32::MAX)
                        } else {
                            (s, o, o + size)
                        };
                        if escaped[s as usize] {
                            t.loads = true;
                            t.stores |= !matches!(acc, Acc::Read) && !exit;
                        }
                        if !matches!(acc, Acc::Write) {
                            t.reads.push(r);
                        }
                        if !matches!(acc, Acc::Read) && !exit {
                            t.writes.push(r);
                        }
                    }
                    Mem::Ind(s, _) => {
                        t.reads.push((s, 0, 8));
                        t.loads = true;
                        t.stores |= matches!(acc, Acc::Write) && !exit;
                    }
                }
            }
        };
        add(i, false);
        // It may leave: what is read there.
        if let Inst::Ovf { fail, .. } = i {
            for x in f.insts.get(at[fail] + 1..).unwrap_or_default() {
                add(x, true);
                if ends(x) {
                    break;
                }
            }
            t.loads = true;
        }
        t
    };
    let mut out = f.with_insts(Vec::with_capacity(f.insts.len()));
    let mut from = 0;
    let mut k = 0;
    while k + 1 < all.len() {
        let i = all[k];
        let root = |n: usize| slow(&f.insts[n]).is_some_and(|x| x.2.is_none());
        let Some(&j) = all[k + 1..].iter().find(|&&j| root(j) == root(i)) else {
            k += 1;
            continue;
        };
        k += 1;
        let (Some(x), Some(y)) = (slow(&f.insts[i]), slow(&f.insts[j])) else {
            continue;
        };
        if j - i > FAR
            || i < from
            || (matches!(y.1, V::I(_)) && y.1 != x.1)
            || !f.insts[i + 1..j].iter().all(plain)
        {
            continue;
        }
        let first = touch(&f.insts[i]);
        let mut need = touch(&f.insts[j]);
        let mut early = vec![false; j - i];
        for n in (i + 1..j).rev() {
            let t = touch(&f.insts[n]);
            if t.ties(&need) {
                early[n - i] = true;
                need.add(t);
            }
        }
        if first.ties(&need) {
            continue;
        }
        out.insts.extend_from_slice(&f.insts[from..i]);
        let part = |which: bool| (i + 1..j).filter(move |n| early[n - i] == which).collect();
        let (before, after): (Vec<usize>, Vec<usize>) = (part.clone()(true), part(false));
        out.insts.extend(before.iter().map(|&n| f.insts[n].clone()));
        out.insts.push(Inst::Both {
            dst: [x.0, y.0],
            a: [x.1, y.1],
            b: x.2.zip(y.2).map(Into::into),
        });
        out.insts.extend(after.iter().map(|&n| f.insts[n].clone()));
        from = j + 1;
    }
    if from == 0 {
        return None;
    }
    out.insts.extend_from_slice(&f.insts[from..]);
    Some(out)
}

/// The result and the operands of an `F64` division or square root into a
/// slot.
const fn slow(i: &Inst) -> Option<(Mem, V, Option<V>)> {
    match *i {
        Inst::Bin {
            op: Bin::Div,
            k: K::F64,
            dst: dst @ Mem::Frame(..),
            a,
            b: b @ V::M(_),
            ..
        } => Some((dst, a, Some(b))),
        Inst::Un {
            op: Un::Sqrt,
            k: K::F64,
            dst: dst @ Mem::Frame(..),
            a: a @ V::M(_),
        } => Some((dst, a, None)),
        _ => None,
    }
}

/// Whether `i` does nothing but what its operands say, or leave.
const fn plain(i: &Inst) -> bool {
    matches!(
        i,
        Inst::Mov { .. }
            | Inst::Copy { .. }
            | Inst::Bin { .. }
            | Inst::Ovf { .. }
            | Inst::Un { .. }
            | Inst::Cmp { .. }
            | Inst::Select { .. }
            | Inst::Conv { .. }
            | Inst::Sym { .. }
            | Inst::Line(..)
    )
}

const fn ends(i: &Inst) -> bool {
    matches!(
        i,
        Inst::Label(_)
            | Inst::Jmp(_)
            | Inst::Br { .. }
            | Inst::Switch { .. }
            | Inst::Ret { .. }
            | Inst::Trap
    )
}
