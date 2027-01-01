//! Loads moved to what reads them. A struct is read whole at the top of a
//! block, its last field used at the end: each value then takes a float
//! register all along. Where those are few a load goes to its one reader
//! in the block, or into it as its memory operand, while nothing between
//! may write memory.

use crate::lir::{Bin, Func, Inst, K, Mem, V};
use crate::regalloc::{Acc, Class, operands};
use nabic_core::{HashMap, HashSet};

pub(crate) fn sink(f: &Func) -> Option<Func> {
    let load = |i: &Inst| match *i {
        Inst::Copy {
            dst: Mem::Frame(s, o),
            src: src @ Mem::Ind(p, _),
            size: size @ (4 | 8),
        } if s != p => Some(((s, o), src, p, size)),
        Inst::Mov {
            k: k @ (K::F32 | K::F64),
            dst: Mem::Frame(s, o),
            src: V::M(src @ Mem::Ind(p, _)),
        } if s != p => Some(((s, o), src, p, k.size())),
        _ => None,
    };
    if !f.insts.iter().any(|i| load(i).is_some()) {
        return None;
    }
    let (waits, escaped) = crate::lir::waitable(f);
    // Each load that may move: who reads it, and from which part.
    let mut to: HashMap<usize, (usize, (u32, u32))> = HashMap::default();
    // What waits: the load, its address, and the copies since.
    let mut open: HashMap<(u32, u32), (usize, u32, Vec<usize>)> = HashMap::default();
    let mut gone: HashSet<usize> = HashSet::default();
    let mut ops = Vec::new();
    for (n, i) in f.insts.iter().enumerate() {
        // A copy only passes it on.
        let copy = match *i {
            Inst::Copy {
                dst: Mem::Frame(s, o),
                src: Mem::Frame(t, q),
                size,
            } => Some(((s, o), (t, q), size)),
            Inst::Mov {
                k,
                dst: Mem::Frame(s, o),
                src: V::M(Mem::Frame(t, q)),
            } => Some(((s, o), (t, q), k.size())),
            _ => None,
        };
        if let Some((d, t, size)) = copy
            && waits.get(&d) == Some(&(size, 1))
            && let Some(mut x) = open.remove(&t)
        {
            x.2.push(n);
            open.insert(d, x);
            continue;
        }
        ops.clear();
        operands(i, 8, &mut ops);
        for (m, _, class, acc) in &ops {
            if let Mem::Frame(s, o) = *m
                && *acc == Acc::Read
                && let Some((at, _, copies)) = open.remove(&(s, o))
                && matches!(class, Class::Fp)
            {
                to.insert(at, (n, (s, o)));
                gone.insert(at);
                gone.extend(copies);
            }
        }
        let plain = matches!(
            i,
            Inst::Mov { .. }
                | Inst::Copy { .. }
                | Inst::Bin { .. }
                | Inst::Ovf { .. }
                | Inst::Un { .. }
                | Inst::Cmp { .. }
                | Inst::Select { .. }
                | Inst::Conv { .. }
                | Inst::Fma { .. }
                | Inst::Addr { .. }
                | Inst::Sym { .. }
                | Inst::Line(..)
        );
        let mut stop = !plain;
        for (m, _, _, acc) in &ops {
            if *acc == Acc::Read {
                continue;
            }
            match *m {
                Mem::Ind(..) => stop = true,
                Mem::Frame(s, _) if escaped[s as usize] => stop = true,
                Mem::Frame(s, _) => open.retain(|_, x| x.1 != s),
            }
        }
        if stop {
            open.clear();
        }
        if let Some((t, _, p, size)) = load(i)
            && waits.get(&t) == Some(&(size, 1))
        {
            open.insert(t, (n, p, Vec::new()));
        }
    }
    if to.is_empty() {
        return None;
    }
    let mut here: HashMap<usize, Vec<usize>> = HashMap::default();
    for (&at, &(n, _)) in &to {
        here.entry(n).or_default().push(at);
    }
    let mut out = f.with_insts(Vec::with_capacity(f.insts.len()));
    for (n, i) in f.insts.iter().enumerate() {
        if gone.contains(&n) {
            continue;
        }
        let Some(mut all) = here.remove(&n) else {
            out.insts.push(i.clone());
            continue;
        };
        all.sort_unstable();
        let mut i = i.clone();
        if let Inst::Bin { op, k, a, b, .. } = &mut i
            && k.is_float()
        {
            let of = |v: &V| {
                let V::M(Mem::Frame(s, o)) = *v else {
                    return None;
                };
                let j = all.iter().position(|x| to[x].1 == (s, o))?;
                Some((j, load(&f.insts[all[j]])?.1))
            };
            if of(b).is_none() && matches!(op, Bin::Add | Bin::Mul) && of(a).is_some() {
                std::mem::swap(a, b);
            }
            if matches!(op, Bin::Add | Bin::Sub | Bin::Mul | Bin::Div)
                && let Some((j, src)) = of(b)
            {
                *b = V::M(src);
                all.remove(j);
            }
        }
        for x in all {
            let (_, src, _, size) = load(&f.insts[x]).expect("a load");
            let (s, o) = to[&x].1;
            out.insts.push(Inst::Copy {
                dst: Mem::Frame(s, o),
                src,
                size,
            });
        }
        out.insts.push(i);
    }
    Some(out)
}
