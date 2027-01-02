//! Stack maps: per safepoint, the root words of the shadow-stack frame
//! that hold references there, and which of them a collection may move.
//!
//! Lowering lists every root word's address in the frame (`roots`). On
//! the targets `on` names, once the frame is laid out, that list becomes
//! a map in read-only data (`gc_abi::STACK_MAP`): the frame holds
//! `{ prev, !site, map }` and each safepoint stores its site number's
//! complement in the count word first, unless the word holds it already
//! on every path there. A safepoint is a call (but not one inside a C call's
//! native window, whose start is the site instead: the collector may
//! scan the frame all through it). A site lists every root word, as the
//! root list did: a dead word holds null once lowering clears it, and
//! until then keeps what it held alive (a `str` whose `as_ptr` is still
//! in use, its variable in scope). Liveness only decides what live
//! temporaries hold (`Taint`).
//!
//! A word is exact (`MAP_MOVE`) when its type says it holds an
//! object's start (`Target::root_kinds`) and nothing derived from it
//! outlives the site: no live temporary holds it or a pointer computed
//! from it, no argument passes a pointer computed from it, no runtime
//! call is passed it, and the function never stores it (or a pointer
//! computed from it) where the frame cannot see: through a pointer
//! that may point into a stack, or through any pointer when derived.
//! Inside a native window nothing is exact. Every word is `MAP_RELOAD`:
//! roots live in memory across safepoints, and cached copies reload
//! after each call (`regalloc::cache_roots`).
//!
//! Lists, and maps, are shared when equal. A map of one list needs no
//! `site` stores. The sites of a loop share one list (`loops`), stored
//! where the loop is entered, so a loop stores no site number.

use crate::lir::{Callee, Func, Inst, K, Mem, Order, Slot, SymId, V};
use crate::obj::{Obj, Sect};
use crate::regalloc::{Acc, Cfg, operands, succs};
use crate::roots::Runs;
use nabic_core::{HashMap, HashSet};
use nabic_mir::tls_abi;
use nabir_abi::gc::{MAP_MOVE, MAP_RELOAD, MAP_RUN_SHIFT, MAP_VERSION};

/// Whether `t`'s native code describes its frames with stack maps; the
/// others (wasm32) list their root words.
pub(crate) fn on(t: &nabic_mir::Target) -> bool {
    t.arch != "wasm32"
}

/// A set of root words, by index.
#[derive(Clone, Default, PartialEq, Eq)]
struct Set(Vec<u64>);

impl Set {
    fn new(n: usize) -> Self {
        Self(vec![0; n.div_ceil(64)])
    }
    fn set(&mut self, i: usize) {
        self.0[i / 64] |= 1 << (i % 64);
    }
    fn has(&self, i: usize) -> bool {
        self.0[i / 64] & (1 << (i % 64)) != 0
    }
    /// Add `o`; whether that changed anything.
    fn add(&mut self, o: &Self) -> bool {
        let mut changed = false;
        for (a, b) in self.0.iter_mut().zip(&o.0) {
            changed |= *a | b != *a;
            *a |= b;
        }
        changed
    }
}

/// What a safepoint is.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Site {
    /// A call to a function compiled from nabi (directly or through a
    /// pointer): it roots what it keeps of its arguments.
    Nabi,
    /// A call into the runtime, which may hold what it is passed across
    /// a collection.
    Runtime,
    /// The start of a C call's native window.
    Native,
}

/// The values derived from root words: per slot, the root words whose
/// value it may hold (`copy`) or a pointer computed from (`derived`).
/// Flow-insensitive.
struct Taint {
    copy: Vec<Set>,
    derived: Vec<Set>,
    /// Root words a pointer may point into a stack (a parameter's, an
    /// address taken) and so may reach another frame's memory.
    stackish: Vec<bool>,
    /// Never exact: stored where no frame sees it.
    pinned: Set,
}

/// The words of `f`'s frame list and what the analysis needs of them.
struct Roots {
    /// Each root word: `(slot, offset)`.
    words: Vec<(Slot, u32)>,
    /// Root words of each slot.
    of: HashMap<Slot, Vec<usize>>,
    exact: Vec<bool>,
    /// Callees in the runtime (`nabi_*`).
    runtime: HashSet<SymId>,
}

impl Roots {
    fn runtime(&self, c: &Callee) -> bool {
        matches!(c, Callee::Sym(s) if self.runtime.contains(s))
    }

    /// The root words of slot `s` that `[o, o + size)` overlaps (all of
    /// them for `size` 0).
    fn overlap(&self, s: Slot, o: u32, size: u32, word: u32) -> impl Iterator<Item = usize> + '_ {
        self.of
            .get(&s)
            .into_iter()
            .flatten()
            .copied()
            .filter(move |&w| {
                let at = self.words[w].1;
                size == 0 || (at < o + size && o < at + word)
            })
    }
    /// The root words of slot `s` that `[o, o + size)` covers whole.
    fn covered(&self, s: Slot, o: u32, size: u32, word: u32) -> impl Iterator<Item = usize> + '_ {
        self.of
            .get(&s)
            .into_iter()
            .flatten()
            .copied()
            .filter(move |&w| {
                let at = self.words[w].1;
                o <= at && at + word <= o + size
            })
    }
}

/// `f`'s frame as a stack map (`f.gc_maps`), with slot offsets `off`
/// and words of `word` bytes; `None` when the frame is not as lowering
/// left it (its list stays).
pub fn frame(
    obj: &mut Obj,
    f: &Func,
    off: &[u32],
    word: u32,
    gone: &dyn Fn(Slot) -> bool,
) -> Option<Runs> {
    let exact = f.gc_maps.as_ref()?;
    let (fs, rooted) = f.gc_frame.as_ref()?;
    let fs = *fs;
    let at = f.insts.iter().position(|i| {
        matches!(i, Inst::Mov { dst: Mem::Frame(s, o), src: V::I(_), .. } if *s == fs && *o == word)
    })?;
    let Inst::Mov {
        k, src: V::I(n), ..
    } = f.insts[at]
    else {
        return None;
    };
    let end = at + 1 + usize::try_from(n).ok()?;
    let runtime = f
        .insts
        .iter()
        .filter_map(|i| match i {
            Inst::Call {
                callee: Callee::Sym(s),
                ..
            } if obj.syms[*s as usize].name.starts_with("nabi_") => Some(*s),
            _ => None,
        })
        .collect();
    let mut roots = Roots {
        words: Vec::new(),
        of: HashMap::default(),
        exact: Vec::new(),
        runtime,
    };
    for (j, i) in f.insts.get(at + 1..end)?.iter().enumerate() {
        let Inst::Addr {
            dst: Mem::Frame(d, o),
            src: Mem::Frame(s, so),
        } = *i
        else {
            return None;
        };
        if d != fs || o != word * (2 + j as u32) || !rooted.contains(&s) || gone(s) {
            return None;
        }
        if roots.words.contains(&(s, so)) {
            continue;
        }
        roots.of.entry(s).or_default().push(roots.words.len());
        roots.exact.push(exact.contains(&(s, so)));
        roots.words.push((s, so));
    }
    let mut lists = sites(f, &roots, word, (at, end));
    let cfg = Cfg::new(f);
    let enter = loops(f, &cfg, &mut lists, end);
    // Each word's place: its offset from the frame, in words.
    let base = i64::from(off[fs as usize]);
    let mut place = Vec::with_capacity(roots.words.len());
    for &(s, so) in &roots.words {
        let d = (i64::from(off[s as usize] + so) - base) / i64::from(word);
        place.push(i16::try_from(d).ok()?);
    }
    // Each distinct list, encoded: `(place, flags)` sorted, merged where
    // two slots share memory, in runs.
    let mut encoded: Vec<Vec<u16>> = Vec::new();
    let mut site_of: Vec<u16> = Vec::with_capacity(lists.len());
    for (_, list) in &lists {
        let mut ws: Vec<(i16, u16)> = list
            .iter()
            .map(|&(w, mv)| (place[w], MAP_RELOAD | if mv { MAP_MOVE } else { 0 }))
            .collect();
        ws.sort_unstable();
        ws.dedup_by(|b, a| {
            let same = a.0 == b.0;
            if same {
                a.1 &= b.1;
            }
            same
        });
        let mut e: Vec<(i16, u16, u16)> = Vec::new();
        for (p, fl) in ws {
            match e.last_mut() {
                Some(r)
                    if r.1 == fl
                        && i32::from(r.0) + i32::from(r.2) + 1 == i32::from(p)
                        && r.2 < 0xff =>
                {
                    r.2 += 1;
                }
                _ => e.push((p, fl, 0)),
            }
        }
        let mut code = vec![u16::try_from(e.len()).ok()?];
        for (p, fl, run) in e {
            code.push(p as u16);
            code.push(fl | (run << MAP_RUN_SHIFT));
        }
        let id = encoded.iter().position(|c| *c == code).unwrap_or_else(|| {
            encoded.push(code);
            encoded.len() - 1
        });
        site_of.push(u16::try_from(id).ok()?);
    }
    if encoded.is_empty() {
        encoded.push(vec![0]);
    }
    // The map: version, count, each list's start, the lists.
    let nsites = encoded.len();
    let mut map: Vec<u16> = vec![MAP_VERSION, u16::try_from(nsites).ok()?];
    let mut start = 2 + nsites;
    for c in &encoded {
        map.push(u16::try_from(start).ok()?);
        start += c.len();
    }
    for c in &encoded {
        map.extend_from_slice(c);
    }
    let bytes: Vec<u8> = map
        .iter()
        .flat_map(|&e| obj.int_bytes(u64::from(e), 2))
        .collect();
    let name = format!("nabi.gcmap.{:016x}", nabic_core::hash::fnv(&bytes));
    let defined = obj.named(&name);
    let sym = obj.sym(&name);
    if !defined {
        obj.define_data(sym, Sect::Const, &bytes, 2, true);
        let y = &mut obj.syms[sym as usize];
        y.weak = true;
        y.hidden = true;
    }
    let slot = |j: u32| Mem::Frame(fs, word * j);
    let multi = nsites > 1;
    // The site the frame starts at: the first one's, so a function whose
    // first safepoint comes before any branch stores nothing there.
    let first = site_of.first().copied().unwrap_or(0);
    // The count word holds the site's complement (`gc_abi::STACK_MAP`).
    let site = |id: u16| Inst::Mov {
        k,
        dst: slot(1),
        src: V::I(!i64::from(id)),
    };
    let setup = vec![
        site(first),
        Inst::Sym {
            dst: slot(2),
            sym,
            got: false,
        },
    ];
    let mut edits: HashMap<usize, Vec<Inst>> = (at + 1..end).map(|j| (j, Vec::new())).collect();
    edits.insert(at, setup);
    crate::roots::zeros(f, at, off, rooted, gone, &mut edits);
    if multi {
        let at_site: HashMap<usize, u16> = lists.iter().map(|l| l.0).zip(site_of).collect();
        // A loop's sites share one list: its number, stored where the
        // loop is entered.
        let enter: Vec<(usize, u16)> = enter.into_iter().map(|(i, s)| (i, at_site[&s])).collect();
        let mut put: HashMap<usize, usize> = HashMap::default();
        for (i, id) in stores(&cfg, &at_site, &enter, first, end) {
            let mut rep = edits.remove(&i).unwrap_or_else(|| vec![f.insts[i].clone()]);
            let n = put.entry(i).or_default();
            rep.insert(*n, site(id));
            *n += 1;
            edits.insert(i, rep);
        }
    }
    Some(Runs(edits))
}

/// The sites that must store their number: those where the `site` word
/// may hold another on some path from the frame's setup (`from`), which
/// leaves `first` there.
fn stores(
    cfg: &Cfg,
    at_site: &HashMap<usize, u16>,
    enter: &[(usize, u16)],
    first: u16,
    from: usize,
) -> Vec<(usize, u16)> {
    let forced: HashMap<usize, u16> = enter.iter().copied().collect();
    let nb = cfg.starts.len();
    // Per block on entry: `None` unseen, `Some(None)` unknown.
    let mut known: Vec<Option<Option<u16>>> = vec![None; nb];
    // Before the setup the word holds nothing; it runs once, in the
    // entry block.
    known[0] = Some(None);
    let mut work = vec![0];
    let mut out = HashMap::default();
    while let Some(b) = work.pop() {
        let mut v = known[b].flatten();
        for i in cfg.starts[b]..cfg.end(b) {
            if i + 1 == from {
                v = Some(first);
            }
            if let Some(&id) = forced.get(&i) {
                v = Some(id);
            }
            if let Some(&id) = at_site.get(&i) {
                if v != Some(id) {
                    out.insert(i, id);
                }
                v = Some(id);
            }
        }
        for &s in &cfg.succ[b] {
            let next = match &known[s] {
                None => Some(v),
                Some(old) if *old == v => continue,
                Some(_) => Some(None),
            };
            if known[s] != next {
                known[s] = next;
                work.push(s);
            }
        }
    }
    // Blocks no path from the entry reaches store at each site.
    for (b, k) in known.iter().enumerate() {
        if k.is_none() {
            for i in cfg.starts[b]..cfg.end(b) {
                if let Some(&id) = at_site.get(&i) {
                    out.insert(i, id);
                }
            }
        }
    }
    // Before an instruction: a loop's number, then a site's.
    let mut v: Vec<(usize, bool, u16)> = enter.iter().map(|&(i, id)| (i, false, id)).collect();
    v.extend(out.into_iter().map(|(i, id)| (i, true, id)));
    v.sort_unstable();
    v.into_iter().map(|(i, _, id)| (i, id)).collect()
}

/// Where to store before the branch at `last`: before the comparison
/// it reads, if just before it, as an emitter may fuse the two and keep
/// the comparison's operands in scratch registers until the branch.
fn before_cmp(f: &Func, last: usize, start: usize) -> usize {
    match (&f.insts[last], last.checked_sub(1).map(|i| &f.insts[i])) {
        (Inst::Br { c: V::M(m), .. }, Some(Inst::Cmp { dst, .. })) if last > start && dst == m => {
            last - 1
        }
        _ => last,
    }
}

/// Give the sites of each loop of `f` (a cycle of blocks) one list,
/// exact where each of theirs is, so the loop stores no site number.
/// Returns where each loop is entered from outside: the instruction to
/// store before (a block's branch, or the start of the block it falls
/// into) and a site of the loop. Not for a loop entered before the
/// frame's setup (`from`).
fn loops(
    f: &Func,
    cfg: &Cfg,
    lists: &mut [(usize, Vec<(usize, bool)>)],
    from: usize,
) -> Vec<(usize, usize)> {
    let nb = cfg.starts.len();
    let comp = scc(&cfg.succ);
    let block = |i: usize| cfg.starts.partition_point(|&s| s <= i) - 1;
    // Sites by loop: components of more than one block, or a block that
    // branches to itself.
    let mut size = vec![0usize; nb];
    for &c in &comp {
        size[c] += 1;
    }
    let looped = |b: usize| size[comp[b]] > 1 || cfg.succ[b].contains(&b);
    let mut by: HashMap<usize, Vec<usize>> = HashMap::default();
    for (n, (i, _)) in lists.iter().enumerate() {
        let b = block(*i);
        if looped(b) {
            by.entry(comp[b]).or_default().push(n);
        }
    }
    let mut enter = Vec::new();
    for (c, ns) in by {
        // Entered from outside: the edges into the component.
        let mut at = Vec::new();
        for p in 0..nb {
            if comp[p] == c {
                continue;
            }
            for &s in &cfg.succ[p] {
                if comp[s] != c {
                    continue;
                }
                let last = cfg.end(p) - 1;
                let (ls, fall) = succs(&f.insts[last]);
                at.push(if !ls.is_empty() || !fall {
                    before_cmp(f, last, cfg.starts[p])
                } else {
                    cfg.end(p)
                });
            }
        }
        if at.iter().any(|&i| i < from) {
            continue;
        }
        let mut all = lists[ns[0]].1.clone();
        for &n in &ns[1..] {
            for (a, b) in all.iter_mut().zip(&lists[n].1) {
                a.1 &= b.1;
            }
        }
        for &n in &ns {
            lists[n].1.clone_from(&all);
        }
        at.sort_unstable();
        at.dedup();
        enter.extend(at.into_iter().map(|i| (i, lists[ns[0]].0)));
    }
    enter
}

/// Strongly connected components of a graph: each node's component.
fn scc(succ: &[Vec<usize>]) -> Vec<usize> {
    let n = succ.len();
    // Kosaraju: finish order on the graph, then components on its
    // reverse, both without recursion.
    let mut seen = vec![false; n];
    let mut order = Vec::with_capacity(n);
    for r in 0..n {
        if seen[r] {
            continue;
        }
        seen[r] = true;
        let mut stack = vec![(r, 0usize)];
        while let Some(&mut (v, ref mut k)) = stack.last_mut() {
            if let Some(&w) = succ[v].get(*k) {
                *k += 1;
                if !seen[w] {
                    seen[w] = true;
                    stack.push((w, 0));
                }
            } else {
                order.push(v);
                stack.pop();
            }
        }
    }
    let mut pred = vec![Vec::new(); n];
    for (v, ss) in succ.iter().enumerate() {
        for &w in ss {
            pred[w].push(v);
        }
    }
    let mut comp = vec![usize::MAX; n];
    for &r in order.iter().rev() {
        if comp[r] != usize::MAX {
            continue;
        }
        comp[r] = r;
        let mut stack = vec![r];
        while let Some(v) = stack.pop() {
            for &w in &pred[v] {
                if comp[w] == usize::MAX {
                    comp[w] = r;
                    stack.push(w);
                }
            }
        }
    }
    comp
}

/// Each safepoint of `f` (by instruction) and the root words it lists,
/// each with whether it is exact there. `skip`: the frame's setup.
fn sites(
    f: &Func,
    roots: &Roots,
    word: u32,
    skip: (usize, usize),
) -> Vec<(usize, Vec<(usize, bool)>)> {
    let nw = roots.words.len();
    let ns = f.slots.len();
    let kind = site_kinds(f, roots, word);
    let taint = taint(f, roots, word, skip);
    // Liveness: root words `0..nw`, then every slot (`nw + s`); slots
    // whose address is taken are live throughout (`always`).
    let n = nw + ns;
    let mut always = Set::new(n);
    let mut uses: Vec<Vec<usize>> = vec![Vec::new(); f.insts.len()];
    let mut defs: Vec<Vec<usize>> = vec![Vec::new(); f.insts.len()];
    let mut ops = Vec::new();
    for (i, inst) in f.insts.iter().enumerate() {
        if (skip.0..skip.1).contains(&i) {
            continue;
        }
        ops.clear();
        operands(inst, word, &mut ops);
        for &(m, size, _, acc) in &ops {
            match m {
                Mem::Ind(s, _) => {
                    uses[i].push(nw + s as usize);
                    uses[i].extend(roots.overlap(s, 0, word, word));
                }
                Mem::Frame(s, o) => {
                    let whole = f.slots[s as usize].0;
                    match (acc, inst) {
                        (Acc::Write, _) => {
                            defs[i].extend(roots.covered(s, o, size, word));
                            if o == 0 && size >= whole {
                                defs[i].push(nw + s as usize);
                            }
                        }
                        (Acc::Read, _) => {
                            uses[i].push(nw + s as usize);
                            uses[i].extend(roots.overlap(s, o, size, word));
                        }
                        (Acc::Whole, Inst::Zero { size, .. } | Inst::Copy { size, .. }) if matches!(inst, Inst::Zero { dst, .. } | Inst::Copy { dst, .. } if *dst == m) =>
                        {
                            defs[i].extend(roots.covered(s, o, *size, word));
                            if o == 0 && *size >= whole {
                                defs[i].push(nw + s as usize);
                            }
                        }
                        (Acc::Whole, Inst::Copy { .. } | Inst::VLoop(_)) => {
                            uses[i].push(nw + s as usize);
                            uses[i].extend(roots.overlap(s, 0, 0, word));
                        }
                        // An address taken, a result in memory, an atomic
                        // operand: reached where no instruction shows.
                        _ => {
                            always.set(nw + s as usize);
                            for w in roots.overlap(s, 0, 0, word) {
                                always.set(w);
                            }
                        }
                    }
                }
            }
        }
    }
    let cfg = Cfg::new(f);
    let nb = cfg.starts.len();
    let mut live_in = vec![Set::new(n); nb];
    let mut changed = true;
    while changed {
        changed = false;
        for b in (0..nb).rev() {
            let mut live = Set::new(n);
            for &s in &cfg.succ[b] {
                live.add(&live_in[s]);
            }
            for i in (cfg.starts[b]..cfg.end(b)).rev() {
                for &d in &defs[i] {
                    live.0[d / 64] &= !(1 << (d % 64));
                }
                for &u in &uses[i] {
                    live.set(u);
                }
            }
            if live != live_in[b] {
                live_in[b] = live;
                changed = true;
            }
        }
    }
    let mut out = Vec::new();
    for b in 0..nb {
        let mut live = Set::new(n);
        for &s in &cfg.succ[b] {
            live.add(&live_in[s]);
        }
        live.add(&always);
        let mut found = Vec::new();
        for i in (cfg.starts[b]..cfg.end(b)).rev() {
            if let Some(k) = kind.get(&i) {
                // Live across: what the call does not write on return.
                let mut across = live.clone();
                if *k != Site::Native {
                    for &d in &defs[i] {
                        if !always.has(d) {
                            across.0[d / 64] &= !(1 << (d % 64));
                        }
                    }
                }
                found.push((i, list(f, roots, &taint, &across, *k, i)));
            }
            for &d in &defs[i] {
                if !always.has(d) {
                    live.0[d / 64] &= !(1 << (d % 64));
                }
            }
            for &u in &uses[i] {
                live.set(u);
            }
        }
        found.reverse();
        out.extend(found);
    }
    out
}

/// The root words site `at` (a `k`) lists, with `live` live across it.
fn list(
    f: &Func,
    roots: &Roots,
    taint: &Taint,
    live: &Set,
    k: Site,
    at: usize,
) -> Vec<(usize, bool)> {
    let nw = roots.words.len();
    // What live values and arguments hold or point into: pinned there.
    let mut held = Set::new(nw);
    for s in 0..f.slots.len() {
        if live.has(nw + s) && !roots.of.contains_key(&(s as Slot)) {
            held.add(&taint.copy[s]);
            held.add(&taint.derived[s]);
        }
    }
    if let Inst::Call { args, callee, .. } = &f.insts[at] {
        let ptr = match callee {
            Callee::Ptr(m) => Some(V::M(*m)),
            Callee::Sym(_) => None,
        };
        for v in args.iter().map(|a| a.1).chain(ptr) {
            let V::M(Mem::Frame(s, o)) = v else { continue };
            held.add(&taint.derived[s as usize]);
            if k == Site::Runtime {
                held.add(&taint.copy[s as usize]);
                for w in roots.overlap(s, o, 0, 0) {
                    held.set(w);
                }
            }
        }
    }
    let mut out = Vec::new();
    for (w, &exact) in roots.exact.iter().enumerate().take(nw) {
        let mv = exact && k != Site::Native && !held.has(w) && !taint.pinned.has(w);
        out.push((w, mv));
    }
    out
}

/// Each safepoint of `f`: its instruction and kind.
fn site_kinds(f: &Func, roots: &Roots, word: u32) -> HashMap<usize, Site> {
    safepoints(f, word)
        .into_iter()
        .map(|(i, native)| {
            let k = match &f.insts[i] {
                _ if native => Site::Native,
                Inst::Call { callee, .. } if roots.runtime(callee) => Site::Runtime,
                _ => Site::Nabi,
            };
            (i, k)
        })
        .collect()
}

/// By instruction of `f`, whether a collection may read the frame's
/// roots there (`word`: the pointer size): a cached root's value must be
/// back in its root before it (`regalloc::cache_roots`).
pub(crate) fn spill_points(f: &Func, word: u32) -> Vec<bool> {
    let mut out = vec![false; f.insts.len()];
    for (i, _) in safepoints(f, word) {
        out[i] = true;
    }
    out
}

/// The safepoints of `f` in order: each call, except within a C call's
/// native window, whose start (`true`) is the safepoint instead.
fn safepoints(f: &Func, word: u32) -> Vec<(usize, bool)> {
    let state = tls_abi::MUTATOR_STATE.offset(word) as i32;
    let flag = tls_abi::YIELD_FLAG.offset(word) as i32;
    // `native_edge`: the state's store, then the flag's load.
    let edge = |i: usize, to: i64| match &f.insts[i] {
        Inst::AtomicStore {
            k: K::I8,
            ptr: Mem::Ind(b, o),
            src: V::I(s),
            ord: Order::SeqCst,
        } if *o == state && *s == to => matches!(
            f.insts.get(i + 1),
            Some(Inst::AtomicLoad { k: K::I8, ptr: Mem::Ind(c, p), ord: Order::SeqCst, .. })
                if c == b && *p == flag
        ),
        _ => false,
    };
    let mut out = Vec::new();
    let mut native = false;
    for (i, inst) in f.insts.iter().enumerate() {
        if !native && edge(i, 2) {
            out.push((i, true));
            native = true;
        } else if native && edge(i, 0) {
            native = false;
        } else if matches!(inst, Inst::Call { .. }) && !native {
            out.push((i, false));
        }
    }
    out
}

/// `Taint` of `f`'s slots; `skip`: the frame's setup.
fn taint(f: &Func, roots: &Roots, word: u32, skip: (usize, usize)) -> Taint {
    let nw = roots.words.len();
    let ns = f.slots.len();
    let mut t = Taint {
        copy: vec![Set::new(nw); ns],
        derived: vec![Set::new(nw); ns],
        stackish: vec![false; ns],
        pinned: Set::new(nw),
    };
    // What value operand `v` carries: (copies, derived).
    let carry = |t: &Taint, v: &V, size: u32| -> (Set, Set) {
        let (mut c, mut d) = (Set::new(nw), Set::new(nw));
        if let V::M(Mem::Frame(s, o)) = v {
            c.add(&t.copy[*s as usize]);
            d.add(&t.derived[*s as usize]);
            for w in roots.overlap(*s, *o, size, word) {
                c.set(w);
            }
        }
        (c, d)
    };
    let mut changed = true;
    while changed {
        changed = false;
        for (i, inst) in f.insts.iter().enumerate() {
            if (skip.0..skip.1).contains(&i) {
                continue;
            }
            // (destination, copies, derived) of this instruction.
            let mut flow: Vec<(Mem, Set, Set)> = Vec::new();
            match inst {
                Inst::Mov { k, dst, src } => {
                    let (c, d) = carry(&t, src, k.size());
                    if k.size() == word && !k.is_float() {
                        flow.push((*dst, c, d));
                    } else {
                        let mut d = d;
                        d.add(&c);
                        flow.push((*dst, Set::new(nw), d));
                    }
                }
                Inst::Copy { dst, src, size } => {
                    let (c, d) = carry(&t, &V::M(*src), *size);
                    flow.push((*dst, c, d));
                }
                Inst::Bin { k, dst, a, b, .. } | Inst::Ovf { k, dst, a, b, .. } => {
                    let mut d = Set::new(nw);
                    for v in [a, b] {
                        let (x, y) = carry(&t, v, k.size());
                        d.add(&x);
                        d.add(&y);
                    }
                    flow.push((*dst, Set::new(nw), d));
                }
                Inst::Un { k, dst, a, .. }
                | Inst::Conv {
                    from: k, dst, a, ..
                } => {
                    let (x, mut d) = carry(&t, a, k.size());
                    d.add(&x);
                    flow.push((*dst, Set::new(nw), d));
                }
                Inst::Addr { dst, src } => {
                    let mut d = Set::new(nw);
                    match *src {
                        Mem::Frame(s, _) => {
                            // A pointer to a slot: what it holds may be
                            // read through it anywhere.
                            let mut held = t.copy[s as usize].clone();
                            held.add(&t.derived[s as usize]);
                            for w in roots.overlap(s, 0, 0, word) {
                                held.set(w);
                            }
                            changed |= t.pinned.add(&held);
                            if let Mem::Frame(x, _) = dst {
                                changed |= set_flag(&mut t.stackish[*x as usize]);
                            }
                        }
                        Mem::Ind(p, _) => {
                            d.add(&t.copy[p as usize]);
                            d.add(&t.derived[p as usize]);
                            for w in roots.overlap(p, 0, word, word) {
                                d.set(w);
                            }
                            if t.stackish[p as usize]
                                && let Mem::Frame(x, _) = dst
                            {
                                changed |= set_flag(&mut t.stackish[*x as usize]);
                            }
                        }
                    }
                    flow.push((*dst, Set::new(nw), d));
                }
                Inst::Param {
                    dst: Mem::Frame(s, _),
                    ..
                } if !roots.of.contains_key(s) => {
                    changed |= set_flag(&mut t.stackish[*s as usize]);
                }
                // A result may point into anything an argument reaches
                // (`as_ptr`): derived from every argument.
                Inst::Call {
                    args, rets, sret, ..
                } => {
                    let mut d = Set::new(nw);
                    for (p, v) in args {
                        let (x, y) = carry(&t, v, p.k.size());
                        d.add(&x);
                        d.add(&y);
                    }
                    for (_, m) in rets {
                        flow.push((*m, Set::new(nw), d.clone()));
                    }
                    if let Some(m) = sret {
                        flow.push((*m, Set::new(nw), d.clone()));
                    }
                }
                Inst::AtomicStore { k, src, .. }
                | Inst::AtomicRmw { k, val: src, .. }
                | Inst::Cas { k, new: src, .. } => {
                    let (mut c, d) = carry(&t, src, k.size());
                    c.add(&d);
                    changed |= t.pinned.add(&c);
                }
                Inst::V(x) => {
                    let mut d = Set::new(nw);
                    for m in x.srcs() {
                        let (a, b) = carry(&t, &V::M(m), x.vb);
                        d.add(&a);
                        d.add(&b);
                    }
                    flow.push((x.dst, Set::new(nw), d));
                }
                _ => {}
            }
            for (dst, c, d) in flow {
                match dst {
                    Mem::Frame(s, _) => {
                        changed |= t.copy[s as usize].add(&c);
                        changed |= t.derived[s as usize].add(&d);
                    }
                    // Stored through a pointer: a copy where a stack may
                    // be, or anything derived, escapes every frame.
                    Mem::Ind(p, _) => {
                        changed |= t.pinned.add(&d);
                        if t.stackish[p as usize] {
                            changed |= t.pinned.add(&c);
                        }
                    }
                }
            }
            // A move's source holds what its destination holds: a root
            // written from a temporary leaves its value there too, and
            // one loaded from a stack (an argument in the caller's
            // memory) leaves it in that stack.
            let pair = match inst {
                Inst::Mov {
                    k,
                    dst: Mem::Frame(d, o),
                    src: V::M(src),
                } if k.size() == word && !k.is_float() => Some((*d, *o, word, *src)),
                Inst::Copy {
                    dst: Mem::Frame(d, o),
                    src,
                    size,
                } => Some((*d, *o, *size, *src)),
                _ => None,
            };
            if let Some((d, o, size, src)) = pair {
                let mut back = t.copy[d as usize].clone();
                for w in roots.overlap(d, o, size, word) {
                    back.set(w);
                }
                match src {
                    Mem::Frame(s, _) => changed |= t.copy[s as usize].add(&back),
                    Mem::Ind(p, _) if t.stackish[p as usize] => changed |= t.pinned.add(&back),
                    Mem::Ind(..) => {}
                }
            }
            // Stack pointers through moves and arithmetic.
            if let Inst::Mov {
                dst: Mem::Frame(x, _),
                src: V::M(Mem::Frame(p, _)),
                ..
            }
            | Inst::Bin {
                dst: Mem::Frame(x, _),
                a: V::M(Mem::Frame(p, _)),
                ..
            } = inst
                && t.stackish[*p as usize]
            {
                changed |= set_flag(&mut t.stackish[*x as usize]);
            }
        }
    }
    t
}

/// Set `b`; whether it was clear.
const fn set_flag(b: &mut bool) -> bool {
    let was = *b;
    *b = true;
    !was
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lir::{Bin, Cc, Loc, Part};

    const W: u32 = 8;
    /// Slots: 0 the frame (four words), 1 and 2 roots, 3 a temporary,
    /// 4 the TLS block's address.
    const FS: Slot = 0;

    const fn m(s: Slot) -> Mem {
        Mem::Frame(s, 0)
    }

    fn call(obj: &mut Obj, name: &str, args: &[Slot]) -> Inst {
        Inst::Call {
            callee: Callee::Sym(obj.sym(name)),
            args: args
                .iter()
                .enumerate()
                .map(|(n, s)| {
                    let p = Part {
                        loc: Loc::Int(n as u8),
                        k: K::I64,
                        signed: false,
                    };
                    (p, V::M(m(*s)))
                })
                .collect(),
            rets: Vec::new(),
            sret: None,
            variadic: false,
            pop: 0,
            shape: None,
        }
    }

    const fn read(dst: Slot, src: Slot) -> Inst {
        Inst::Mov {
            k: K::I64,
            dst: m(dst),
            src: V::M(m(src)),
        }
    }

    /// The frame's setup for roots 1 and 2 (1 exact), then `body`.
    fn func(body: Vec<Inst>) -> Func {
        let mut insts = vec![
            Inst::Mov {
                k: K::I64,
                dst: Mem::Frame(FS, W),
                src: V::I(2),
            },
            Inst::Addr {
                dst: Mem::Frame(FS, 2 * W),
                src: m(1),
            },
            Inst::Addr {
                dst: Mem::Frame(FS, 3 * W),
                src: m(2),
            },
        ];
        insts.extend(body);
        insts.push(Inst::Ret { vals: Vec::new() });
        Func {
            slots: vec![(4 * W, W), (W, W), (W, W), (W, W), (W, W)],
            insts,
            labels: 4,
            opt: true,
            gc_frame: Some((FS, vec![1, 2])),
            gc_maps: Some(vec![(1, 0)]),
            ..Func::default()
        }
    }

    /// Each site's list: `(root word, exact)`; symbol `nabi_rt` is the
    /// runtime's.
    fn lists(obj: &Obj, f: &Func) -> Vec<Vec<(usize, bool)>> {
        let roots = Roots {
            words: vec![(1, 0), (2, 0)],
            of: [(1, vec![0]), (2, vec![1])].into_iter().collect(),
            exact: vec![true, false],
            runtime: obj
                .syms
                .iter()
                .enumerate()
                .filter(|(_, s)| s.name == "nabi_rt")
                .map(|(n, _)| n as SymId)
                .collect(),
        };
        sites(f, &roots, W, (0, 3))
            .into_iter()
            .map(|s| s.1)
            .collect()
    }

    /// Every root is listed at a call, read again or not, exact when its
    /// type says so.
    #[test]
    fn roots_listed() {
        let mut obj = Obj::new(true, true, false);
        let c = call(&mut obj, "f", &[]);
        let f = func(vec![c, read(3, 1)]);
        assert_eq!(lists(&obj, &f), [vec![(0, true), (1, false)]]);
        let c = call(&mut obj, "f", &[]);
        let f = func(vec![c]);
        assert_eq!(lists(&obj, &f), [vec![(0, true), (1, false)]]);
    }

    /// A pointer computed from a root and live across a call pins the
    /// root there, live or not; a runtime call pins what it is passed.
    #[test]
    fn derived_and_passed_pin() {
        let mut obj = Obj::new(true, true, false);
        let derived = Inst::Bin {
            op: Bin::Add,
            k: K::I64,
            signed: false,
            dst: m(3),
            a: V::M(m(1)),
            b: V::I(16),
        };
        let c = call(&mut obj, "f", &[]);
        let f = func(vec![derived, c, read(4, 3)]);
        assert_eq!(lists(&obj, &f), [vec![(0, false), (1, false)]]);
        let c = call(&mut obj, "nabi_rt", &[1]);
        let f = func(vec![c, read(3, 1)]);
        assert_eq!(lists(&obj, &f), [vec![(0, false), (1, false)]]);
        // A nabi callee roots its own arguments.
        let c = call(&mut obj, "f", &[1]);
        let f = func(vec![c]);
        assert_eq!(lists(&obj, &f), [vec![(0, true), (1, false)]]);
    }

    /// A C call's native window: its start is the one site, nothing in
    /// it exact.
    #[test]
    fn native_window_is_one_site() {
        let mut obj = Obj::new(true, true, false);
        let state = tls_abi::MUTATOR_STATE.offset(W) as i32;
        let flag = tls_abi::YIELD_FLAG.offset(W) as i32;
        let edge = |to: i64| {
            [
                Inst::AtomicStore {
                    k: K::I8,
                    ptr: Mem::Ind(4, state),
                    src: V::I(to),
                    ord: Order::SeqCst,
                },
                Inst::AtomicLoad {
                    k: K::I8,
                    dst: m(3),
                    ptr: Mem::Ind(4, flag),
                    ord: Order::SeqCst,
                },
            ]
        };
        let mut body = edge(2).to_vec();
        body.push(call(&mut obj, "c_fn", &[]));
        body.extend(edge(0));
        body.push(read(3, 1));
        let f = func(body);
        assert_eq!(safepoints(&f, W), [(3, true)]);
        assert_eq!(lists(&obj, &f), [vec![(0, false), (1, false)]]);
    }

    /// Sites with different lists: each stores its number unless the
    /// word holds it already.
    #[test]
    fn site_stores_only_on_change() {
        let mut obj = Obj::new(true, true, false);
        let mut body = Vec::new();
        for _ in 0..2 {
            body.push(call(&mut obj, "f", &[]));
        }
        body.push(read(3, 1));
        body.push(call(&mut obj, "nabi_rt", &[1]));
        let f = func(body);
        let off = [0, 32, 40, 48, 56];
        let runs = frame(&mut obj, &f, &off, W, &|_| false).unwrap();
        let site = |n: usize| {
            runs.at(n).is_some_and(|r| {
                r.iter()
                    .any(|i| matches!(i, Inst::Mov { dst: Mem::Frame(FS, o), .. } if *o == W))
            })
        };
        let stores: Vec<usize> = (3..f.insts.len()).filter(|&n| site(n)).collect();
        // The first site's number is set up front; the second has the
        // same list; the third (a runtime call pins) stores.
        assert_eq!(stores, [6]);
    }

    /// A loop's sites share one list, stored where the loop is entered,
    /// not in it.
    #[test]
    fn loop_stores_on_entry() {
        let mut obj = Obj::new(true, true, false);
        let body = vec![
            call(&mut obj, "f", &[]),
            Inst::Label(0),
            call(&mut obj, "f", &[]),
            call(&mut obj, "nabi_rt", &[1]),
            Inst::Br {
                c: V::M(m(3)),
                t: 0,
                f: 1,
            },
            Inst::Label(1),
            call(&mut obj, "f", &[]),
        ];
        let f = func(body);
        let off = [0, 32, 40, 48, 56];
        let runs = frame(&mut obj, &f, &off, W, &|_| false).unwrap();
        let site = |n: usize| {
            runs.at(n).is_some_and(|r| {
                r.iter()
                    .any(|i| matches!(i, Inst::Mov { dst: Mem::Frame(FS, o), .. } if *o == W))
            })
        };
        let stores: Vec<usize> = (3..f.insts.len()).filter(|&n| site(n)).collect();
        // Into the loop (falling into its label), and after it.
        assert_eq!(stores, [4, 9]);
    }

    #[test]
    fn loop_store_before_fused_cmp() {
        let mut obj = Obj::new(true, true, false);
        let body = vec![
            call(&mut obj, "f", &[]),
            Inst::Cmp {
                cc: Cc::Lt,
                k: K::I64,
                signed: false,
                dst: m(3),
                a: V::I(0),
                b: V::I(1),
            },
            Inst::Br {
                c: V::M(m(3)),
                t: 0,
                f: 1,
            },
            Inst::Label(0),
            call(&mut obj, "f", &[]),
            call(&mut obj, "nabi_rt", &[1]),
            Inst::Br {
                c: V::M(m(3)),
                t: 0,
                f: 1,
            },
            Inst::Label(1),
            call(&mut obj, "f", &[]),
        ];
        let f = func(body);
        let off = [0, 32, 40, 48, 56];
        let runs = frame(&mut obj, &f, &off, W, &|_| false).unwrap();
        let site = |n: usize| {
            runs.at(n).is_some_and(|r| {
                r.iter()
                    .any(|i| matches!(i, Inst::Mov { dst: Mem::Frame(FS, o), .. } if *o == W))
            })
        };
        let stores: Vec<usize> = (3..f.insts.len()).filter(|&n| site(n)).collect();
        // Before the comparison the entry branch reads, not between them.
        assert_eq!(stores, [4, 11]);
    }

    #[test]
    fn scc_finds_cycles() {
        let comp = scc(&[vec![1], vec![2], vec![1, 3], vec![]]);
        assert_eq!(comp[1], comp[2]);
        assert_ne!(comp[0], comp[1]);
        assert_ne!(comp[3], comp[1]);
    }
}
