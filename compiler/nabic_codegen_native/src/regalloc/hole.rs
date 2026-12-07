//! Values left in memory, split into the holes of a register.

#[allow(clippy::wildcard_imports)]
use crate::regalloc::*;

/// A region a value may be split into: its blocks, and the instruction
/// ranges they cover.
struct Region {
    blocks: Bits,
    span: Ranges,
}

/// After an allocation, the values it left in memory split where a
/// register has a hole: a region of blocks the value is used in (one
/// block, or a loop) where the ranges of some register's values miss
/// those of the value. A temporary carries the value there, copied in on
/// the edges into the region where the value is live and back on the
/// edges out of it when the region writes it (critical edges split); the
/// value itself stays in memory elsewhere, and the next allocation gives
/// the temporary the register. A region is taken when the uses it serves
/// outweigh twice the copies on its edges. `f` split, if anything was.
///
/// GC roots never come here: they are no candidates (`candidates`), so
/// what a collection reads stays in memory at every safepoint.
pub(crate) fn split_holes(
    f: &Func,
    regs: &Regs,
    lv: &Live,
    sp: &Spills,
    copies: &mut Vec<Carry>,
) -> Option<Func> {
    let nv = lv.cands.len();
    let mut want: Vec<usize> = (0..nv)
        .filter(|&v| sp.spill[v] && sp.weight[v] >= SPLIT_MIN)
        .collect();
    // New blocks go at the end, which must not fall off it.
    let tail_ok = f.insts.last().is_none_or(|i| !succs(i).2);
    if want.is_empty() || !tail_ok {
        return None;
    }
    want.sort_by_key(|&v| (std::cmp::Reverse(sp.weight[v]), v));
    let cfg = &lv.cfg;
    let nb = cfg.starts.len();
    let mut pred: Vec<Vec<usize>> = vec![Vec::new(); nb];
    for (b, ss) in cfg.succ.iter().enumerate() {
        for &s in ss {
            if !pred[s].contains(&b) {
                pred[s].push(b);
            }
        }
    }
    let bfreq = |b: usize| sp.freq.get(cfg.starts[b]).copied().unwrap_or(1);
    let edge = |p: usize, s: usize| bfreq(p).min(bfreq(s));
    let loops = cfg.block_freqs(f).1;
    let mut index = vec![usize::MAX; nv];
    for (n, &v) in want.iter().enumerate() {
        index[v] = n;
    }
    // Per wanted value, the blocks it is used in: weight, and whether
    // it is written there.
    let mut touch: Vec<Vec<(usize, u64, bool)>> = vec![Vec::new(); want.len()];
    for b in 0..nb {
        for at in cfg.starts[b]..cfg.end(b) {
            let uses = lv.uses[at].iter().map(|&x| (x, false));
            for (x, w) in uses.chain(lv.defs[at].iter().map(|&x| (x, true))) {
                let n = index[x];
                if n == usize::MAX {
                    continue;
                }
                let t = &mut touch[n];
                match t.last_mut() {
                    Some(l) if l.0 == b => {
                        l.1 += sp.freq[at];
                        l.2 |= w;
                    }
                    _ => t.push((b, sp.freq[at], w)),
                }
            }
        }
    }
    let region = |blocks: Bits| {
        let span = merge(
            blocks
                .iter()
                .filter(|&b| cfg.end(b) > cfg.starts[b])
                .map(|b| (cfg.starts[b], cfg.end(b) - 1))
                .collect(),
        );
        Region { blocks, span }
    };
    // Every block's region, and every loop's.
    let mut regions: Vec<Region> = Vec::new();
    let mut of_block = vec![usize::MAX; nb];
    let mut of_loop = vec![usize::MAX; loops.len()];
    let mut occ = sp.occ.clone();
    // `(value, region, register)`.
    let mut chosen: Vec<(usize, usize, u32)> = Vec::new();
    for (n, &v) in want.iter().enumerate() {
        let ((_, _), size, fp) = lv.cands[v];
        let c = usize::from(fp);
        let mut cands: Vec<usize> = Vec::new();
        for &(b, _, _) in &touch[n] {
            if of_block[b] == usize::MAX {
                let mut bs = Bits::new(nb);
                bs.set(b);
                of_block[b] = regions.len();
                regions.push(region(bs));
            }
            cands.push(of_block[b]);
            for (k, (_, body)) in loops.iter().enumerate() {
                if body.has(b) {
                    if of_loop[k] == usize::MAX {
                        of_loop[k] = regions.len();
                        regions.push(region(body.clone()));
                    }
                    cands.push(of_loop[k]);
                }
            }
        }
        cands.sort_unstable();
        cands.dedup();
        // Each region's gain over its copies.
        let mut scored: Vec<(i64, usize)> = Vec::new();
        for &r in &cands {
            let rg = &regions[r];
            // Live into the function's entry: nothing to copy in from.
            if rg.blocks.has(0) && lv.live_in.has(0, v) {
                continue;
            }
            let mut gain = 0;
            let mut wrote = false;
            for &(b, w, d) in &touch[n] {
                if rg.blocks.has(b) {
                    gain += w;
                    wrote |= d;
                }
            }
            let mut cost = 0;
            for b in rg.blocks.iter() {
                if lv.live_in.has(b, v) {
                    for &p in pred[b].iter().filter(|&&p| !rg.blocks.has(p)) {
                        cost += edge(p, b);
                    }
                }
                if wrote {
                    for &s in &cfg.succ[b] {
                        if !rg.blocks.has(s) && lv.live_in.has(s, v) {
                            cost += edge(b, s);
                        }
                    }
                }
            }
            if gain >= SPLIT_MIN && gain > 2 * cost {
                scored.push(((gain - cost) as i64, r));
            }
        }
        scored.sort_by_key(|&(net, r)| (std::cmp::Reverse(net), r));
        let mut taken = Bits::new(nb);
        for (_, r) in scored {
            let rg = &regions[r];
            if rg.blocks.0.iter().zip(&taken.0).any(|(a, b)| a & b != 0) {
                continue;
            }
            let piece = clip(&sp.ranges[v], &rg.span);
            if piece.is_empty() {
                continue;
            }
            let Some(reg) = hole(f, regs, &occ, &piece, &sp.ranges[v], fp, size, sp.no[v]) else {
                continue;
            };
            let o = occ[c][reg as usize].get_or_insert_with(Vec::new);
            *o = union(o, &piece);
            for (a, b) in taken.0.iter_mut().zip(&rg.blocks.0) {
                *a |= b;
            }
            chosen.push((v, r, reg));
        }
    }
    if chosen.is_empty() {
        return None;
    }
    let mut f = f.clone();
    let before = HashMap::default();
    let after = HashMap::default();
    let mut edges = Edges::new();
    for &(v, r, _) in &chosen {
        let rg = &regions[r];
        let ((vs, vo), size, fp) = lv.cands[v];
        let ts = f.slot(size, size);
        copies.push(((vs, vo), (ts, 0)));
        let (k, m, t) = (cand_kind(fp, size), Mem::Frame(vs, vo), Mem::Frame(ts, 0));
        let mut wrote = false;
        for b in rg.blocks.iter() {
            for i in &mut f.insts[cfg.starts[b]..cfg.end(b)] {
                map_mems(i, &mut |x, acc| match *x {
                    Mem::Frame(..) if *x == m => {
                        wrote |= acc == Acc::Write;
                        *x = t;
                    }
                    Mem::Ind(s, d) if vo == 0 && s == vs => *x = Mem::Ind(ts, d),
                    _ => {}
                });
            }
        }
        for b in rg.blocks.iter() {
            if lv.live_in.has(b, v) {
                for &p in pred[b].iter().filter(|&&p| !rg.blocks.has(p)) {
                    edges.entry((p, b)).or_default().1.push(Inst::Mov {
                        k,
                        dst: t,
                        src: V::M(m),
                    });
                }
            }
            if wrote {
                for &s in &cfg.succ[b] {
                    if !rg.blocks.has(s) && lv.live_in.has(s, v) {
                        edges.entry((b, s)).or_default().0.push(Inst::Mov {
                            k,
                            dst: m,
                            src: V::M(t),
                        });
                    }
                }
            }
        }
    }
    place(&mut f, cfg, &pred, edges, before, after);
    Some(f)
}

/// The parts of `a` within `b`.
fn clip(a: &Ranges, b: &Ranges) -> Ranges {
    let mut out = Vec::new();
    let (mut i, mut j) = (0, 0);
    while i < a.len() && j < b.len() {
        let (lo, hi) = (a[i].0.max(b[j].0), a[i].1.min(b[j].1));
        if lo <= hi {
            out.push((lo, hi));
        }
        if a[i].1 < b[j].1 {
            i += 1;
        } else {
            j += 1;
        }
    }
    out
}

/// A register whose values' ranges leave `piece` of a value (`whole`: all
/// its ranges) free, one already in use: no callee-saved register opens
/// for a piece. A piece across a call takes a callee-saved one.
#[allow(clippy::too_many_arguments)]
fn hole(
    f: &Func,
    regs: &Regs,
    occ: &[Vec<Option<Ranges>>; 2],
    piece: &Ranges,
    whole: &Ranges,
    fp: bool,
    size: u32,
    no: u64,
) -> Option<u32> {
    let c = usize::from(fp);
    let (saved, free, arg) = if fp {
        (regs.fp_saved, regs.fp_free, regs.fp_arg)
    } else {
        (regs.int_saved, regs.int_free, regs.int_arg)
    };
    let saved = if size > 8 && !regs.vec_saved {
        &[][..]
    } else {
        saved
    };
    // Live across a call within the piece: not only its last read there,
    // nor the call's own result.
    let ends: Vec<usize> = whole.iter().map(|r| r.1).collect();
    let starts: Vec<usize> = whole.iter().map(|r| r.0).collect();
    let crosses = piece.iter().any(|&(a, b)| {
        (a..=b).any(|at| {
            clobbers(&f.insts[at])
                && !(at == b && ends.binary_search(&at).is_ok())
                && !(at == a && starts.binary_search(&at).is_ok())
        })
    });
    let pool: Vec<u32> = if crosses {
        saved.to_vec()
    } else {
        free.iter().chain(arg).chain(saved).copied().collect()
    };
    pool.into_iter()
        .filter(|r| no & (1 << r) == 0)
        .find(|&r| match &occ[c][r as usize] {
            Some(o) => !overlap(o, piece),
            None => !saved.contains(&r) || regs.saves_all && !fp,
        })
}
