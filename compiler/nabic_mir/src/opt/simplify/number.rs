//! Value numbering over the dominator tree.

#[allow(clippy::wildcard_imports)]
use crate::opt::simplify::*;

/// An aggregate a local is known to hold.
#[derive(Clone, Debug)]
pub(crate) enum Agg {
    /// Built from these fields.
    Fields(Vec<Operand>),
    /// Element 0 of buffer `buf` as loaded (a struct or tuple `ty`), while
    /// memory is unchanged: its field `k` reads the object in place.
    Elem0(Operand, MirTy),
}

#[derive(Clone, Default)]
pub(crate) struct State {
    pub(crate) pw: u32,
    /// Local -> an operand of equal value and type.
    pub(crate) vals: HashMap<LocalId, Operand>,
    /// Available pure expressions and loads `(rvalue, holder, load)`.
    pub(crate) exprs: Vec<(Rc<RValue>, LocalId, bool)>,
    pub(crate) aggs: HashMap<LocalId, Rc<Agg>>,
    pub(crate) facts: Vec<Fact>,
    /// Loads of a place a store wrote, and the value it wrote.
    pub(crate) stored: Vec<(Rc<RValue>, Operand)>,
}

pub(crate) fn reads(o: &Operand, l: LocalId) -> bool {
    matches!(o, Operand::Copy(x) if *x == l)
}

/// Whether `rv` reads a local `hit` picks.
pub(crate) fn rv_reads_any(rv: &RValue, hit: &dyn Fn(&LocalId) -> bool) -> bool {
    match rv {
        RValue::AddrOf(x) => hit(x),
        RValue::ArrayIndex { array, index, .. } => {
            hit(array) || matches!(index, Operand::Copy(x) if hit(x))
        }
        _ => {
            let mut any = false;
            crate::opt::rvalue_ops(rv, &mut |o| any |= matches!(o, Operand::Copy(x) if hit(x)));
            any
        }
    }
}

pub(crate) fn rv_reads(rv: &RValue, l: LocalId) -> bool {
    match rv {
        RValue::AddrOf(x) => *x == l,
        RValue::ArrayIndex { array, index, .. } => *array == l || reads(index, l),
        _ => {
            let mut any = false;
            crate::opt::rvalue_ops(rv, &mut |o| any |= reads(o, l));
            any
        }
    }
}

impl State {
    /// `l` changes (or ends): forget what it held and what used it.
    pub(crate) fn kill(&mut self, l: LocalId, ever: &[Cell<bool>]) {
        // Nothing here names it.
        if !ever[l.0 as usize].get() {
            return;
        }
        self.vals.remove(&l);
        self.vals.retain(|_, v| !reads(v, l));
        self.exprs.retain(|(rv, h, _)| *h != l && !rv_reads(rv, l));
        self.aggs.remove(&l);
        self.aggs.retain(|_, a| match &**a {
            Agg::Fields(fs) => !fs.iter().any(|o| reads(o, l)),
            Agg::Elem0(b, _) => !reads(b, l),
        });
        forget(&mut self.facts, l, self.pw);
        self.stored
            .retain(|(rv, v)| !rv_reads(rv, l) && !reads(v, l));
    }

    /// Effect `e` happened: forget the loads it may change.
    pub(crate) fn clobber(&mut self, e: &Eff, fresh: &HashSet<LocalId>) {
        if *e == Eff::None {
            return;
        }
        let offs = match e {
            Eff::Write(w) if w.part == alias::Part::Raw => offsets(&self.exprs, self.pw),
            _ => Vec::new(),
        };
        let pw = self.pw;
        let hit = |rv: &RValue| {
            alias::load(rv).is_some_and(|a| {
                alias::clobbers(e, &a, fresh)
                    && !matches!(e, Eff::Write(w) if alias::apart(&w.view(), &a, pw, |o| split(&offs, o)))
            })
        };
        // A pure call may read any memory but a fresh object's (no call
        // reaches one).
        let to_fresh =
            matches!(e, Eff::Write(w) if matches!(w.base, Operand::Copy(x) if fresh.contains(&x)));
        let call_hit = |rv: &RValue| matches!(rv, RValue::Call { .. }) && !to_fresh;
        self.exprs
            .retain(|(rv, _, load)| !load || !(hit(rv) || call_hit(rv)));
        // What a box was made of is not carried past a call: the box
        // would die early, and a collection there can tell.
        let call = *e == Eff::Any;
        self.stored
            .retain(|(rv, _)| !(hit(rv) || call && matches!(**rv, RValue::HeapLoad { .. })));
        self.aggs.retain(|_, a| match &**a {
            Agg::Fields(_) => true,
            Agg::Elem0(b, ty) => !alias::clobbers(
                e,
                &alias::View {
                    base: b,
                    ty,
                    part: alias::PartRef::Whole,
                },
                fresh,
            ),
        });
    }

    /// A local in memory was written: forget what raw loads read.
    pub(crate) fn clobber_raw(&mut self) {
        let raw = |rv: &RValue| matches!(rv, RValue::RawLoad { .. });
        self.exprs.retain(|(rv, _, _)| !raw(rv));
        self.stored.retain(|(rv, _)| !raw(rv));
    }

    /// What of this state, at the end of the immediate dominator of a
    /// block, holds at the block's entry: the blocks between assigned
    /// `kills` and did `effs`.
    pub(crate) fn carried(&self, kills: &[bool], effs: &[Eff], fresh: &HashSet<LocalId>) -> Self {
        let killed = |l: &LocalId| kills[l.0 as usize];
        let hit = |o: &Operand| matches!(o, Operand::Copy(x) if killed(x));
        let rv_hit = |rv: &RValue| rv_reads_any(rv, &killed);
        // Not a comparison: a branch reads it at once, and computing it
        // again beats holding a flag across the blocks between.
        let cheap = |rv: &RValue| matches!(rv, RValue::BinOp { op, .. } if is_cmp(*op));
        let mut st = Self {
            pw: self.pw,
            vals: self
                .vals
                .iter()
                .filter(|(l, v)| !killed(l) && !hit(v))
                .map(|(l, v)| (*l, v.clone()))
                .collect(),
            exprs: self
                .exprs
                .iter()
                .filter(|(rv, h, _)| !cheap(rv) && !killed(h) && !rv_hit(rv))
                .cloned()
                .collect(),
            aggs: self
                .aggs
                .iter()
                .filter(|(l, a)| {
                    !killed(l)
                        && match &***a {
                            Agg::Fields(fs) => !fs.iter().any(hit),
                            Agg::Elem0(b, _) => !hit(b),
                        }
                })
                .map(|(l, a)| (*l, a.clone()))
                .collect(),
            facts: Vec::new(),
            stored: self
                .stored
                .iter()
                .filter(|(rv, v)| !rv_hit(rv) && !hit(v))
                .cloned()
                .collect(),
        };
        for e in effs {
            st.clobber(e, fresh);
        }
        st
    }
}

pub(crate) struct Ctx<'a> {
    pub(crate) pw: u32,
    pub(crate) ro: &'a HashSet<FunctionId>,
    /// `alias::pure`.
    pub(crate) pure: &'a HashSet<FunctionId>,
    pub(crate) tys: &'a [crate::LocalDecl],
    /// The types of the block parameters a join made (`join`), after
    /// `tys`: the locals come once the walk is done.
    pub(crate) extra: Vec<OnceCell<MirTy>>,
    pub(crate) made: Cell<usize>,
    pub(crate) pinned: &'a HashSet<LocalId>,
    /// Addressed locals: a store through a pointer may change one.
    pub(crate) addressed: &'a HashSet<LocalId>,
    pub(crate) fresh: &'a HashSet<LocalId>,
    /// Locals some state ever named: a kill of any other finds nothing.
    pub(crate) ever: Vec<Cell<bool>>,
}

impl Ctx<'_> {
    pub(crate) fn mark(&self, l: LocalId) {
        self.ever[l.0 as usize].set(true);
    }

    pub(crate) fn mark_op(&self, o: &Operand) {
        if let Operand::Copy(l) = o {
            self.mark(*l);
        }
    }

    pub(crate) fn mark_rv(&self, rv: &RValue) {
        rv_reads_any(rv, &|l| {
            self.mark(*l);
            false
        });
    }

    pub(crate) fn mark_fact(&self, x: &Fact) {
        self.mark_op(&x.a);
        self.mark_op(&x.b);
    }

    pub(crate) fn ty(&self, l: LocalId) -> &MirTy {
        let i = l.0 as usize;
        match self.tys.get(i) {
            Some(d) => &d.ty,
            None => self.extra[i - self.tys.len()]
                .get()
                .expect("a join's parameter has a type"),
        }
    }

    /// A fresh local of type `ty`, if any are left.
    fn fresh_local(&self, ty: MirTy) -> Option<LocalId> {
        let k = self.made.get();
        let cell = self.extra.get(k)?;
        cell.set(ty).ok()?;
        self.made.set(k + 1);
        Some(LocalId((self.tys.len() + k) as u32))
    }

    /// A pure call (`alias::pure`).
    pub(crate) fn pure_call(&self, rv: &RValue) -> bool {
        matches!(rv, RValue::Call { callee, .. } if self.pure.contains(callee))
    }

    /// Whether `o` is a `t`.
    pub(crate) fn is(&self, o: &Operand, t: &MirTy) -> bool {
        match o {
            Operand::Copy(l) if l.0 as usize >= self.tys.len() => self.ty(*l) == t,
            _ => crate::opt::has_ty(self.tys, o, t),
        }
    }
}

/// A block further than this many blocks from its immediate dominator
/// starts afresh.
pub(crate) const MAX_SPAN: usize = 256;

/// More distinct stores than this between them count as any write.
pub(crate) const MAX_EFFS: usize = 64;

/// What block `b` assigns (parameters included) and may write; a write
/// of an `addressed` local is a write of memory a pointer may read.
pub(crate) fn summary(
    b: &crate::BasicBlock,
    ro: &HashSet<FunctionId>,
    addressed: &HashSet<LocalId>,
) -> (Vec<LocalId>, Vec<Eff>) {
    let mut kills: Vec<LocalId> = b.params.clone();
    let mut effs = Vec::new();
    for s in &b.stmts {
        let set = match s {
            Statement::Assign { target: l, .. }
            | Statement::StorageDead(l)
            | Statement::ArrayWrite { array: l, .. } => Some(*l),
            _ => None,
        };
        if let Some(l) = set {
            kills.push(l);
            if addressed.contains(&l) && !effs.contains(&Eff::Any) {
                effs.push(Eff::Any);
            }
        }
        let e = alias::effect(s, ro);
        if e != Eff::None && !effs.contains(&e) {
            effs.push(e);
        }
    }
    (kills, effs)
}

/// The effects `es` of the blocks between a block and its dominator, as
/// few: `Any` covers every write but one to a fresh object (no call
/// reaches it), so those stay listed beside it. `None` when too many
/// fresh writes are left to list.
pub(crate) fn merge_effs<'a>(
    es: impl Iterator<Item = &'a Eff>,
    fresh: &HashSet<LocalId>,
) -> Option<Vec<Eff>> {
    let to_fresh = |e: &Eff| matches!(e, Eff::Write(w) if matches!(w.base, Operand::Copy(x) if fresh.contains(&x)));
    let mut any = false;
    let mut effs: Vec<Eff> = Vec::new();
    for e in es {
        if *e == Eff::Any {
            any = true;
            continue;
        }
        if (any && !to_fresh(e)) || effs.contains(e) {
            continue;
        }
        if effs.len() >= MAX_EFFS {
            if to_fresh(e) {
                return None;
            }
            any = true;
            continue;
        }
        effs.push(e.clone());
    }
    if any {
        effs.retain(to_fresh);
        effs.push(Eff::Any);
    }
    Some(effs)
}

/// The blocks on some way from `d` to `b` (`d` excluded, `b` itself only
/// in a loop), if few.
pub(crate) fn span(preds: &[Vec<usize>], d: usize, b: usize) -> Option<Vec<usize>> {
    let mut seen: HashSet<usize> = HashSet::default();
    let mut work: Vec<usize> = preds[b].clone();
    while let Some(p) = work.pop() {
        if p == d || !seen.insert(p) {
            continue;
        }
        if seen.len() > MAX_SPAN {
            return None;
        }
        work.extend(preds[p].iter().copied());
    }
    Some(seen.into_iter().collect())
}

/// New parameters a join makes at most in one block, and in one walk.
pub(crate) const MAX_JOIN: usize = 6;
pub(crate) const MAX_MADE: usize = 64;

/// Blocks of more predecessors than this are not joined.
pub(crate) const MAX_INS: usize = 8;

/// A parameter a join added: its block (index) and what each
/// predecessor (index) passes it.
pub(crate) struct Made {
    block: usize,
    param: LocalId,
    args: Vec<(usize, Operand)>,
}

/// A predecessor at a join: its index, its end state and the arguments
/// of each of its edges to the block.
type In<'a> = (usize, &'a State, Vec<Vec<Operand>>);

/// Dominator-tree value numbering over every block.
pub(crate) fn blocks(f: &mut MirFunction, sh: &Shape<'_>, pw: u32, k: &alias::Calls) -> bool {
    let Shape {
        idx,
        preds,
        dom,
        pinned,
    } = sh;
    let order = crate::opt::rpo(f, idx);
    let facts = entry_facts(f, idx, pinned, pw);
    let fresh = alias::fresh(f);
    let addressed = crate::addressed(f);
    // Only a block of several predecessors reads them.
    let merges = (1..f.blocks.len()).any(|b| preds[b].len() > 1);
    let sums: Vec<(Vec<LocalId>, Vec<Eff>)> = if merges {
        f.blocks
            .iter()
            .map(|b| summary(b, &k.ro, &addressed))
            .collect()
    } else {
        Vec::new()
    };
    // Statements change, locals do not: lend their types out.
    let tys = std::mem::take(&mut f.locals);
    let n = tys.len();
    let cx = Ctx {
        pw,
        ro: &k.ro,
        pure: &k.pure,
        tys: &tys,
        extra: (0..MAX_MADE).map(|_| OnceCell::new()).collect(),
        made: Cell::new(0),
        pinned,
        addressed: &addressed,
        fresh: &fresh,
        ever: (0..n + MAX_MADE).map(|_| Cell::new(false)).collect(),
    };
    // The block whose end state each block starts from: its only
    // predecessor, else its immediate dominator.
    let from: Vec<Option<usize>> = (0..f.blocks.len())
        .map(|b| match preds[b][..] {
            [p] if p != b => Some(p),
            _ if b != 0 && dom.reachable(b) => Some(dom.idom(b)),
            _ => None,
        })
        .collect();
    // Blocks whose predecessors all come before them, each predecessor
    // once.
    let mut at = vec![usize::MAX; f.blocks.len()];
    for (i, &b) in order.iter().enumerate() {
        at[b] = i;
    }
    let ins: Vec<Vec<usize>> = (0..f.blocks.len())
        .map(|b| {
            let mut ps = preds[b].clone();
            ps.sort_unstable();
            ps.dedup();
            let ok = b != 0
                && at[b] != usize::MAX
                && (2..=MAX_INS).contains(&preds[b].len())
                && ps.iter().all(|&p| {
                    at[p] < at[b] && !matches!(f.blocks[p].terminator, Terminator::Suspend { .. })
                });
            if ok { ps } else { Vec::new() }
        })
        .collect();
    let mut left: HashMap<usize, usize> = HashMap::default();
    for p in from.iter().flatten().chain(ins.iter().flatten()) {
        *left.entry(*p).or_default() += 1;
    }
    let mut out: HashMap<usize, State> = HashMap::default();
    // Locals assigned between a block and its immediate dominator.
    let mut kills = vec![false; n + MAX_MADE];
    let mut made: Vec<Made> = Vec::new();
    let mut changed = false;
    for &b in &order {
        let fresh_st = || State {
            pw,
            ..State::default()
        };
        // States read here, let go once the block has its own.
        let mut done: Vec<usize> = Vec::new();
        let mut st = match from.get(b).copied().flatten() {
            Some(p) if preds[b].len() > 1 => {
                done.push(p);
                match (span(preds, p, b), out.get(&p)) {
                    (Some(between), Some(from_st)) => 'carry: {
                        let mut touched: Vec<LocalId> = Vec::new();
                        for &x in &between {
                            touched.extend(sums[x].0.iter().copied());
                            touched.extend(made.iter().filter(|m| m.block == x).map(|m| m.param));
                        }
                        let Some(effs) =
                            merge_effs(between.iter().flat_map(|&x| &sums[x].1), &fresh)
                        else {
                            break 'carry fresh_st();
                        };
                        touched.extend(f.blocks[b].params.iter().copied());
                        for l in &touched {
                            kills[l.0 as usize] = true;
                        }
                        let st = from_st.carried(&kills, &effs, &fresh);
                        for l in &touched {
                            kills[l.0 as usize] = false;
                        }
                        st
                    }
                    _ => fresh_st(),
                }
            }
            Some(p) => {
                let last = left.get(&p) == Some(&1);
                if let Some(c) = left.get_mut(&p) {
                    *c -= 1;
                }
                if last {
                    out.remove(&p).unwrap_or_else(fresh_st)
                } else {
                    out.get(&p).cloned().unwrap_or_else(fresh_st)
                }
            }
            None => fresh_st(),
        };
        // The facts, in the operands the state reads them as.
        {
            st.facts.clone_from(&facts[b]);
            for x in &mut st.facts {
                for o in [&mut x.a, &mut x.b] {
                    if let Operand::Copy(l) = o {
                        if let Some(v) = st.vals.get(l) {
                            *o = v.clone();
                        }
                    }
                }
                cx.mark_fact(x);
            }
            for p in &f.blocks[b].params.clone() {
                st.kill(*p, &cx.ever);
            }
        };
        if !ins[b].is_empty() {
            let bid = f.blocks[b].id;
            let edges = |t: &Terminator| -> Vec<Vec<Operand>> {
                match t {
                    Terminator::Goto { target, args } if *target == bid => vec![args.clone()],
                    Terminator::If {
                        then_bb,
                        then_args,
                        else_bb,
                        else_args,
                        ..
                    } => {
                        let mut v = Vec::new();
                        if *then_bb == bid {
                            v.push(then_args.clone());
                        }
                        if *else_bb == bid {
                            v.push(else_args.clone());
                        }
                        v
                    }
                    _ => Vec::new(),
                }
            };
            let got: Option<Vec<In<'_>>> = ins[b]
                .iter()
                .map(|&p| Some((p, out.get(&p)?, edges(&f.blocks[p].terminator))))
                .collect();
            if let Some(got) = got {
                join(&cx, &mut st, b, &f.blocks[b].params, &got, &mut made);
            }
            done.extend(ins[b].iter().copied());
        }
        for p in done {
            if let Some(c) = left.get_mut(&p) {
                *c -= 1;
                if *c == 0 {
                    out.remove(&p);
                }
            }
        }
        changed |= walk(&cx, &mut st, &mut f.blocks[b]);
        if left.get(&b).is_some_and(|&c| c > 0) {
            out.insert(b, st);
        }
    }
    let extra: Vec<MirTy> = cx
        .extra
        .into_iter()
        .filter_map(OnceCell::into_inner)
        .collect();
    f.locals = tys;
    if !made.is_empty() {
        changed |= add_params(f, made, extra);
    }
    changed
}

/// What holds at the entry of block `b` (parameters `params`) since it
/// holds at the end of each predecessor (`ins`): a local's value, one
/// value passed a parameter on every edge, and an expression, load or
/// store every predecessor has. One held in a local of its own per
/// predecessor comes in a new parameter (`made`), passed that local.
fn join(
    cx: &Ctx<'_>,
    st: &mut State,
    b: usize,
    params: &[LocalId],
    ins: &[In<'_>],
    made: &mut Vec<Made>,
) {
    let edges: Vec<&Vec<Operand>> = ins.iter().flat_map(|(_, _, es)| es).collect();
    if edges.is_empty() || edges.iter().any(|a| a.len() != params.len()) {
        return;
    }
    let mut j = Join {
        cx,
        b,
        params,
        ins,
        sigma: Vec::new(),
        new: 0,
    };
    j.values(st, &edges);
    // Per predecessor, the parameter each local it passes becomes: what
    // it held at its end is that parameter's value here. Not with two
    // edges from one predecessor, which may pass two things.
    let two = ins.iter().any(|(_, _, es)| es.len() != 1);
    j.sigma = ins
        .iter()
        .map(|(_, _, es)| {
            let mut m = HashMap::default();
            if !two {
                for (a, &p) in es[0].iter().zip(params) {
                    if let Operand::Copy(y) = a {
                        if !cx.pinned.contains(&p) && cx.ty(*y) == cx.ty(p) {
                            m.entry(*y).or_insert(p);
                        }
                    }
                }
            }
            m
        })
        .collect();
    // Each round may name what the last one passed in (a load of an
    // object both arms read).
    for _ in 0..3 {
        let before = j.new;
        j.exprs(st, made);
        j.stored(st, made);
        if j.new == before {
            break;
        }
    }
}

/// A join in progress (`join`).
struct Join<'c, 'a> {
    cx: &'c Ctx<'a>,
    b: usize,
    params: &'c [LocalId],
    ins: &'c [In<'c>],
    /// Per predecessor, the parameter a local it passes becomes.
    sigma: Vec<HashMap<LocalId, LocalId>>,
    /// Parameters made so far.
    new: usize,
}

impl Join<'_, '_> {
    fn param(&self, o: &Operand) -> bool {
        matches!(o, Operand::Copy(x) if self.params.contains(x))
    }

    /// `rv` of predecessor `i` as it reads here: `None` when it reads a
    /// parameter (the value before the edge), or names a passed local as
    /// a place.
    fn here(&self, i: usize, rv: &RValue) -> Option<RValue> {
        if rv_reads_any(rv, &|l| self.params.contains(l)) {
            return None;
        }
        subst(rv, &self.sigma[i])
    }

    /// Operand `o` of predecessor `i` as it reads here.
    fn at(&self, i: usize, o: &Operand) -> Operand {
        match o {
            Operand::Copy(x) => Operand::Copy(self.sigma[i].get(x).copied().unwrap_or(*x)),
            Operand::Const(_) => o.clone(),
        }
    }

    /// A new parameter of type `ty`, passed `args` (one per
    /// predecessor), if one more may be made.
    fn make(&mut self, ty: &MirTy, args: Vec<Operand>, made: &mut Vec<Made>) -> Option<LocalId> {
        if self.new >= MAX_JOIN {
            return None;
        }
        let t = self.cx.fresh_local(ty.clone())?;
        self.new += 1;
        for (s, a) in self.sigma.iter_mut().zip(&args) {
            if let Operand::Copy(x) = a {
                s.entry(*x).or_insert(t);
            }
        }
        made.push(Made {
            block: self.b,
            param: t,
            args: self.ins.iter().map(|(p, ..)| *p).zip(args).collect(),
        });
        Some(t)
    }

    /// A parameter passed one value on every edge, or what an earlier
    /// one is passed on each; a local of one value on every way in.
    fn values(&self, st: &mut State, edges: &[&Vec<Operand>]) {
        let cx = self.cx;
        let pinned = |o: &Operand| matches!(o, Operand::Copy(x) if cx.pinned.contains(x));
        for (j, &p) in self.params.iter().enumerate() {
            if cx.pinned.contains(&p) {
                continue;
            }
            let a = &edges[0][j];
            if edges.iter().all(|e| e[j] == *a)
                && !self.param(a)
                && !pinned(a)
                && cx.is(a, cx.ty(p))
            {
                cx.mark(p);
                cx.mark_op(a);
                st.vals.insert(p, a.clone());
                continue;
            }
            let same = (0..j).find(|&i| edges.iter().all(|e| e[i] == e[j]));
            if let Some(q) = same.map(|i| self.params[i]) {
                if !cx.pinned.contains(&q) && cx.ty(q) == cx.ty(p) {
                    cx.mark(p);
                    cx.mark(q);
                    st.vals.insert(p, Operand::Copy(q));
                }
            }
        }
        let (first, rest) = (self.ins[0].1, &self.ins[1..]);
        let mut vals: Vec<(&LocalId, &Operand)> = first
            .vals
            .iter()
            .filter(|(x, v)| {
                !self.params.contains(x)
                    && !self.param(v)
                    && !st.vals.contains_key(x)
                    && rest.iter().all(|(_, s, _)| s.vals.get(x) == Some(v))
            })
            .collect();
        vals.sort_unstable_by_key(|(x, _)| x.0);
        for (x, v) in vals {
            cx.mark(*x);
            cx.mark_op(v);
            st.vals.insert(*x, v.clone());
        }
    }

    /// Expressions and loads each predecessor holds.
    fn exprs(&mut self, st: &mut State, made: &mut Vec<Made>) {
        let cx = self.cx;
        let first = self.ins[0].1;
        for (rv, h, load) in &first.exprs {
            let cheap = matches!(**rv, RValue::BinOp { op, .. } if is_cmp(op));
            if cheap || self.params.contains(h) || cx.pinned.contains(h) {
                continue;
            }
            let Some(here) = self.here(0, rv) else {
                continue;
            };
            if st.exprs.iter().any(|(e, ..)| **e == here) {
                continue;
            }
            let ty = cx.ty(*h);
            let mut hs: Vec<Operand> = vec![Operand::Copy(*h)];
            for (i, (_, s, _)) in self.ins.iter().enumerate().skip(1) {
                let found = s.exprs.iter().find(|(e, x, _)| {
                    cx.ty(*x) == ty
                        && !self.params.contains(x)
                        && !cx.pinned.contains(x)
                        && self.here(i, e).is_some_and(|e| e == here)
                });
                match found {
                    Some((_, x, _)) => hs.push(Operand::Copy(*x)),
                    None => break,
                }
            }
            if hs.len() != self.ins.len() {
                continue;
            }
            let at: Vec<Operand> = hs.iter().enumerate().map(|(i, x)| self.at(i, x)).collect();
            let holder = if at.iter().all(|x| *x == at[0]) {
                at[0].clone()
            } else {
                match self.make(ty, hs, made) {
                    Some(t) => Operand::Copy(t),
                    None => continue,
                }
            };
            let Operand::Copy(holder) = holder else {
                continue;
            };
            if st.exprs.len() >= 48 {
                st.exprs.remove(0);
            }
            cx.mark(holder);
            cx.mark_rv(&here);
            st.exprs.push((Rc::new(here), holder, *load));
        }
    }

    /// What each predecessor stored to one place, last.
    fn stored(&mut self, st: &mut State, made: &mut Vec<Made>) {
        let cx = self.cx;
        let pinned = |o: &Operand| matches!(o, Operand::Copy(x) if cx.pinned.contains(x));
        let first = self.ins[0].1;
        for (pl, v) in first.stored.iter().rev() {
            if self.param(v) {
                continue;
            }
            let (Some(here), Some(ty)) = (self.here(0, pl), load_ty(pl)) else {
                continue;
            };
            if st.stored.iter().any(|(e, _)| **e == here) {
                continue;
            }
            let mut vs: Vec<Operand> = vec![v.clone()];
            for (i, (_, s, _)) in self.ins.iter().enumerate().skip(1) {
                let found = s
                    .stored
                    .iter()
                    .rev()
                    .find(|(e, _)| self.here(i, e).is_some_and(|e| e == here));
                match found {
                    Some((_, w)) if !self.param(w) => vs.push(w.clone()),
                    _ => break,
                }
            }
            if vs.len() != self.ins.len() || vs.iter().any(|w| pinned(w) || !cx.is(w, ty)) {
                continue;
            }
            let at: Vec<Operand> = vs.iter().enumerate().map(|(i, w)| self.at(i, w)).collect();
            let value = if at.iter().all(|w| *w == at[0]) {
                at[0].clone()
            } else {
                match self.make(ty, vs, made) {
                    Some(t) => Operand::Copy(t),
                    None => continue,
                }
            };
            if st.stored.len() >= 16 {
                st.stored.remove(0);
            }
            cx.mark_rv(&here);
            cx.mark_op(&value);
            st.stored.push((Rc::new(here), value));
        }
    }
}

/// `rv` with the locals `s` maps read as what they map to; `None` when
/// it names one as a place (an array, an address).
fn subst(rv: &RValue, s: &HashMap<LocalId, LocalId>) -> Option<RValue> {
    if let RValue::AddrOf(l) | RValue::ArrayIndex { array: l, .. } = rv {
        if s.contains_key(l) {
            return None;
        }
    }
    let mut out = rv.clone();
    crate::opt::rvalue_ops_mut(&mut out, &mut |o| {
        if let Operand::Copy(x) = o {
            if let Some(p) = s.get(x) {
                *x = *p;
            }
        }
    });
    Some(out)
}

/// The type load `rv` reads.
fn load_ty(rv: &RValue) -> Option<&MirTy> {
    match rv {
        RValue::HeapField {
            ty: MirTy::Struct(_, fs) | MirTy::Tuple(fs),
            index,
            ..
        } => fs.get(*index as usize),
        RValue::BufLoad { elem_ty: ty, .. }
        | RValue::HeapLoad { ty, .. }
        | RValue::RawLoad { ty, .. } => Some(ty),
        _ => None,
    }
}

/// Adds the parameters joins made (`made`, of types `tys`, numbered
/// from the first local past `f`'s) that something reads, passed on
/// each edge into their block; whether any was.
fn add_params(f: &mut MirFunction, made: Vec<Made>, tys: Vec<MirTy>) -> bool {
    let n = f.locals.len();
    let new = |l: LocalId| (l.0 as usize).checked_sub(n);
    let mut used = vec![false; made.len()];
    for b in &f.blocks {
        let mut see = |l: LocalId| {
            if let Some(k) = new(l) {
                used[k] = true;
            }
        };
        for s in &b.stmts {
            crate::stmt_reads(s, &mut see);
        }
        crate::term_reads(&b.terminator, &mut see);
    }
    // One read only as what another passes is read if that one is.
    loop {
        let mut more = false;
        for k in 0..made.len() {
            if !used[k] {
                continue;
            }
            for (_, o) in &made[k].args {
                if let Some(j) = match o {
                    Operand::Copy(l) => new(*l),
                    Operand::Const(_) => None,
                } {
                    if !used[j] {
                        used[j] = true;
                        more = true;
                    }
                }
            }
        }
        if !more {
            break;
        }
    }
    if !used.contains(&true) {
        return false;
    }
    // The ones kept, numbered on from `n`.
    let mut id: Vec<Option<LocalId>> = vec![None; made.len()];
    for (k, ty) in tys.into_iter().enumerate() {
        if used[k] {
            let l = LocalId(f.locals.len() as u32);
            id[k] = Some(l);
            f.locals.push(crate::LocalDecl {
                id: l,
                name: None,
                ty,
            });
        }
    }
    let renum = |o: &mut Operand| {
        if let Operand::Copy(l) = o {
            if let Some(k) = new(*l) {
                *l = id[k].expect("a read parameter is kept");
            }
        }
    };
    for b in &mut f.blocks {
        for s in &mut b.stmts {
            crate::opt::stmt_ops_mut(s, &mut |o| renum(o));
            // A place is no operand, but `walk` may point an element
            // read at a parameter (`stmt_reads` counts it as read above):
            // left alone it names another local, or none at all.
            if let Statement::Assign {
                rvalue: RValue::ArrayIndex { array: l, .. } | RValue::AddrOf(l),
                ..
            }
            | Statement::ArrayWrite { array: l, .. } = s
            {
                if let Some(k) = new(*l) {
                    *l = id[k].expect("a read parameter is kept");
                }
            }
        }
        crate::opt::term_ops_mut(&mut b.terminator, &mut |o| renum(o));
    }
    for (k, m) in made.into_iter().enumerate() {
        let Some(p) = id[k] else { continue };
        debug_assert_eq!(new(m.param), Some(k));
        let bid = f.blocks[m.block].id;
        f.blocks[m.block].params.push(p);
        for (pred, mut o) in m.args {
            renum(&mut o);
            match &mut f.blocks[pred].terminator {
                Terminator::Goto { target, args } if *target == bid => args.push(o),
                Terminator::If {
                    then_bb,
                    then_args,
                    else_bb,
                    else_args,
                    ..
                } => {
                    if *then_bb == bid {
                        then_args.push(o.clone());
                    }
                    if *else_bb == bid {
                        else_args.push(o);
                    }
                }
                _ => unreachable!("a joined predecessor jumps to its block"),
            }
        }
    }
    true
}

/// Value numbering through block `bb`, from state `st`.
pub(crate) fn walk(cx: &Ctx<'_>, st: &mut State, bb: &mut crate::BasicBlock) -> bool {
    let pw = cx.pw;
    let mut changed = false;
    let mut dead_stores: Vec<usize> = Vec::new();
    // Stores to memory nothing read since, by statement.
    let mut pending: Vec<(usize, Acc)> = Vec::new();
    // Last unread assignment of a local in this block, if removable.
    let mut unread: HashMap<LocalId, usize> = HashMap::default();
    let n = bb.stmts.len();
    for si in 0..n {
        let s = &mut bb.stmts[si];
        crate::opt::stmt_ops_mut(s, &mut |o| {
            if let Operand::Copy(x) = o {
                if let Some(v) = st.vals.get(x) {
                    *o = v.clone();
                    changed = true;
                }
            }
        });
        // An element of a copy is the element of what it copies (a
        // struct parameter an inlined body copied).
        if let Statement::Assign {
            rvalue: RValue::ArrayIndex { array, .. },
            ..
        } = s
        {
            if let Some(Operand::Copy(y)) = st.vals.get(array) {
                if !cx.pinned.contains(array) && !cx.pinned.contains(y) {
                    *array = *y;
                    changed = true;
                }
            }
        }
        // Element 0 stored back with one field changed: a store of that
        // field (no barrier for the fields that hold references).
        if let Some(one) = one_field(st, s) {
            *s = one;
            changed = true;
        }
        if !unread.is_empty() {
            crate::stmt_reads(s, &mut |r| {
                unread.remove(&r);
            });
        }
        read_memory(cx, s, &mut pending);
        match s {
            Statement::Assign { target, rvalue } => {
                let t = *target;
                // What a checked step proves, whatever it becomes.
                let made = if cx.pinned.contains(&t) || rv_reads(rvalue, t) {
                    None
                } else {
                    step_of(cx.tys, cx.pinned, pw, t, rvalue)
                };
                if let Some(new) = simplify_rv(cx, st, t, rvalue) {
                    *rvalue = new;
                    changed = true;
                }
                if let Some(a) = alias::load(rvalue) {
                    read_by(cx, st, &a, &mut pending);
                } else if !pure(rvalue, pw) {
                    // A call, a trap, an allocation: a store may be seen.
                    pending.clear();
                }
                pending.retain(|(_, w)| !w.reads(t));
                // Dead store: assigned again before any read.
                if let Some(prev) = unread.remove(&t) {
                    dead_stores.push(prev);
                }
                if !cx.pinned.contains(&t) && removable(rvalue, pw) && !rv_reads(rvalue, t) {
                    unread.insert(t, si);
                }
                st.kill(t, &cx.ever);
                st.clobber(&alias::effect(s, cx.ro), cx.fresh);
                if cx.addressed.contains(&t) {
                    st.clobber_raw();
                }
                let Statement::Assign { rvalue, .. } = &*s else {
                    unreachable!()
                };
                if !cx.pinned.contains(&t) && !rv_reads(rvalue, t) {
                    record(cx, st, t, rvalue);
                }
                if let Some(x) = &made {
                    cx.mark_fact(x);
                }
                st.facts.extend(made);
            }
            Statement::StorageDead(l) => {
                let l = *l;
                st.kill(l, &cx.ever);
                unread.remove(&l);
                pending.retain(|(_, w)| !w.reads(l));
            }
            Statement::ArrayWrite { array, .. } => {
                let a = *array;
                if cx.addressed.contains(&a) {
                    st.clobber_raw();
                }
                st.kill(a, &cx.ever);
                unread.remove(&a);
                pending.retain(|(_, w)| !w.reads(a));
            }
            Statement::BufStore { value, .. }
            | Statement::HeapStore { value, .. }
            | Statement::RawStore {
                value,
                volatile: false,
                ..
            } => {
                let value = value.clone();
                let e = alias::effect(s, cx.ro);
                stored(cx, st, si, e, value, &mut pending, &mut dead_stores);
            }
            Statement::Loc(..) => {}
            s => {
                st.clobber(&alias::effect(s, cx.ro), cx.fresh);
                pending.clear();
            }
        }
    }
    if !dead_stores.is_empty() {
        dead_stores.sort_unstable();
        for i in dead_stores.into_iter().rev() {
            bb.stmts.remove(i);
        }
        changed = true;
    }
    let t = &mut bb.terminator;
    crate::opt::term_ops_mut(t, &mut |o| {
        if let Operand::Copy(x) = o {
            if let Some(v) = st.vals.get(x) {
                *o = v.clone();
                changed = true;
            }
        }
    });
    // A branch the facts decide.
    if let Terminator::If {
        cond: cond @ Operand::Copy(_),
        ..
    } = t
    {
        let Operand::Copy(c) = cond else {
            unreachable!()
        };
        let known = st.exprs.iter().find_map(|(rv, h, _)| match &**rv {
            RValue::BinOp {
                op,
                op_ty: MirTy::Prim(p),
                lhs,
                rhs,
            } if h == c && is_cmp(*op) && fact_ty(&MirTy::Prim(*p)) => decide(
                &st.facts,
                &Fact {
                    op: *op,
                    ty: *p,
                    a: lhs.clone(),
                    b: rhs.clone(),
                },
            ),
            _ => None,
        });
        if let Some(v) = known {
            *cond = Operand::Const(ConstVal::Bool(v));
            changed = true;
        }
    }
    changed
}

/// A checked `x - c` / `x + c` (`c > 0`) that did not trap is below /
/// above `x`; an unsigned `x % y` below `y`.
pub(crate) fn step_of(
    tys: &[crate::LocalDecl],
    pinned: &HashSet<LocalId>,
    pw: u32,
    t: LocalId,
    rv: &RValue,
) -> Option<Fact> {
    // Unsigned `x % y` (`y` not zero, or it trapped) is below `y`.
    if let RValue::BinOp {
        op: PrimOp::Rem,
        op_ty: MirTy::Prim(p),
        rhs: y @ Operand::Copy(yl),
        ..
    } = rv
    {
        let ok = p.is_unsigned_int()
            && !pinned.contains(yl)
            && *yl != t
            && tys
                .get(t.0 as usize)
                .is_some_and(|d| d.ty == MirTy::Prim(*p))
            && tys
                .get(yl.0 as usize)
                .is_some_and(|d| d.ty == MirTy::Prim(*p));
        return ok.then(|| Fact {
            op: PrimOp::Lt,
            ty: *p,
            a: Operand::Copy(t),
            b: y.clone(),
        });
    }
    let RValue::BinOp {
        op: op @ (PrimOp::Add | PrimOp::Sub),
        op_ty: MirTy::Prim(p),
        lhs: x @ Operand::Copy(xl),
        rhs: Operand::Const(c),
    } = rv
    else {
        return None;
    };
    let ok = (p.is_signed_int() || p.is_unsigned_int())
        && int_val(c, *p, pw).is_some_and(|v| v > 0)
        && !pinned.contains(xl)
        && *xl != t
        && tys
            .get(t.0 as usize)
            .is_some_and(|d| d.ty == MirTy::Prim(*p))
        && tys
            .get(xl.0 as usize)
            .is_some_and(|d| d.ty == MirTy::Prim(*p));
    ok.then(|| Fact {
        op: if *op == PrimOp::Sub {
            PrimOp::Lt
        } else {
            PrimOp::Gt
        },
        ty: *p,
        a: Operand::Copy(t),
        b: x.clone(),
    })
}

/// Store `si` (effect `e`, of `value`) happened: forget what it may
/// change, make an earlier store of `pending` it overwrites dead, and
/// let later loads of the place read `value`.
fn stored(
    cx: &Ctx<'_>,
    st: &mut State,
    si: usize,
    e: Eff,
    value: Operand,
    pending: &mut Vec<(usize, Acc)>,
    dead_stores: &mut Vec<usize>,
) {
    st.clobber(&e, cx.fresh);
    let Eff::Write(w) = e else { unreachable!() };
    // A place named through a local in memory moves under a store
    // through a pointer: not followed.
    if w_reads(&w, cx.addressed) {
        return;
    }
    // Overwritten before any read.
    if let Some(k) = pending.iter().position(|(_, p)| *p == w) {
        dead_stores.push(pending.swap_remove(k).0);
    }
    if !matches!(&value, Operand::Copy(v) if cx.pinned.contains(v)) {
        if st.stored.len() >= 16 {
            st.stored.remove(0);
        }
        let pl = place(&w);
        cx.mark_rv(&pl);
        cx.mark_op(&value);
        st.stored.push((Rc::new(pl), value));
    }
    pending.push((si, w));
}

/// Statement `s` read a local in memory: it may read what a raw store
/// of `pending` wrote.
fn read_memory(cx: &Ctx<'_>, s: &Statement, pending: &mut Vec<(usize, Acc)>) {
    if cx.addressed.is_empty() || pending.is_empty() {
        return;
    }
    let mut mem = false;
    crate::stmt_reads(s, &mut |r| mem |= cx.addressed.contains(&r));
    if mem {
        pending.retain(|(_, w)| w.part != alias::Part::Raw);
    }
}

/// Load `a` read what the stores of `pending` it may overlap wrote.
fn read_by(cx: &Ctx<'_>, st: &State, a: &alias::View<'_>, pending: &mut Vec<(usize, Acc)>) {
    let offs = if matches!(a.part, alias::PartRef::Raw) {
        offsets(&st.exprs, cx.pw)
    } else {
        Vec::new()
    };
    pending.retain(|(_, w)| {
        !alias::may_alias(&w.view(), a, cx.fresh)
            || alias::apart(&w.view(), a, cx.pw, |o| split(&offs, o))
    });
}

/// Whether access `w` names a local of `ls`.
fn w_reads(w: &Acc, ls: &HashSet<LocalId>) -> bool {
    !ls.is_empty() && ls.iter().any(|l| w.reads(*l))
}

/// The raw addresses `exprs` know as a local plus a constant: `(x, y,
/// c)` for `x = y + c` (pointer-sized integers; a subtraction or a sign
/// change too).
pub(crate) fn offsets(
    exprs: &[(Rc<RValue>, LocalId, bool)],
    pw: u32,
) -> Vec<(LocalId, Operand, i128)> {
    let word = |t: &MirTy| matches!(t, MirTy::Prim(PrimTy::Usize | PrimTy::Isize));
    let k = |c: &ConstVal, t: &MirTy| match t {
        MirTy::Prim(p) => int_val(c, *p, pw),
        _ => None,
    };
    let mut out = Vec::new();
    for (rv, h, load) in exprs {
        if *load {
            continue;
        }
        let one = match &**rv {
            RValue::BinOp {
                op: op @ (PrimOp::Add | PrimOp::WrappingAdd | PrimOp::Sub | PrimOp::WrappingSub),
                op_ty,
                lhs,
                rhs,
            } if word(op_ty) => {
                let add = matches!(op, PrimOp::Add | PrimOp::WrappingAdd);
                match (lhs, rhs) {
                    (x @ Operand::Copy(_), Operand::Const(c)) => {
                        k(c, op_ty).map(|v| (x.clone(), if add { v } else { -v }))
                    }
                    (Operand::Const(c), x @ Operand::Copy(_)) if add => {
                        k(c, op_ty).map(|v| (x.clone(), v))
                    }
                    _ => None,
                }
            }
            RValue::Cast {
                source: x @ Operand::Copy(_),
                from_ty,
                to_ty,
            } if word(from_ty) && word(to_ty) => Some((x.clone(), 0)),
            _ => None,
        };
        if let Some((x, c)) = one {
            out.push((*h, x, c));
        }
    }
    out
}

/// Address `o` as a base and a constant offset (`offsets`).
pub(crate) fn split(offs: &[(LocalId, Operand, i128)], o: &Operand) -> (Operand, i128) {
    let (mut o, mut c) = (o.clone(), 0i128);
    for _ in 0..8 {
        let Operand::Copy(x) = o else { break };
        let Some((_, y, d)) = offs.iter().find(|(h, _, _)| *h == x) else {
            break;
        };
        o = y.clone();
        c += d;
    }
    (o, c)
}

/// The load reading what store `w` wrote.
pub(crate) fn place(w: &Acc) -> RValue {
    match &w.part {
        alias::Part::Field(k) => RValue::HeapField {
            ptr: w.base.clone(),
            ty: w.ty.clone(),
            index: *k,
        },
        alias::Part::Elem(i) => RValue::BufLoad {
            buf: w.base.clone(),
            index: i.clone(),
            elem_ty: w.ty.clone(),
        },
        alias::Part::Raw => RValue::RawLoad {
            addr: w.base.clone(),
            ty: w.ty.clone(),
            volatile: false,
        },
    }
}

/// `b[0] = v` where `v` is built of what `b[0]` holds but for field
/// `k`, as the store of field `k` alone: the other fields are loads of
/// the same place memory has not changed since.
fn one_field(st: &State, s: &Statement) -> Option<Statement> {
    let Statement::BufStore {
        buf,
        index: Operand::Const(i),
        value: Operand::Copy(v),
        elem_ty: ty @ (MirTy::Struct(_, tys) | MirTy::Tuple(tys)),
    } = s
    else {
        return None;
    };
    if int_val(i, PrimTy::Usize, st.pw) != Some(0) {
        return None;
    }
    let Agg::Fields(fs) = &**st.aggs.get(v)? else {
        return None;
    };
    if fs.len() != tys.len() {
        return None;
    }
    let held = |j: usize, o: &Operand| {
        let Operand::Copy(h) = o else {
            return false;
        };
        st.exprs.iter().any(|(rv, x, load)| {
            *load
                && x == h
                && matches!(&**rv, RValue::HeapField { ptr, ty: t, index }
                    if ptr == buf && t == ty && *index as usize == j)
        })
    };
    let mut changed = (0..fs.len()).filter(|&j| !held(j, &fs[j]));
    let k = changed.next()?;
    if changed.next().is_some() {
        return None;
    }
    Some(Statement::HeapStore {
        ptr: buf.clone(),
        ty: ty.clone(),
        index: k as u32,
        value: fs[k].clone(),
    })
}

/// What `t = rv` lets later statements know.
pub(crate) fn record(cx: &Ctx<'_>, st: &mut State, t: LocalId, rv: &RValue) {
    // A local in memory may change under a store through a pointer or a
    // call: what reads one holds for this statement only.
    if !cx.addressed.is_empty() && rv_reads_any(rv, &|l| cx.addressed.contains(l)) {
        return;
    }
    let tt = cx.ty(t);
    match rv {
        RValue::Use(o) => {
            if cx.is(o, tt) && !matches!(o, Operand::Copy(y) if cx.pinned.contains(y)) {
                cx.mark(t);
                cx.mark_op(o);
                if let Some(a) = match o {
                    Operand::Copy(y) => st.aggs.get(y).cloned(),
                    Operand::Const(_) => None,
                } {
                    st.aggs.insert(t, a);
                }
                st.vals.insert(t, o.clone());
            }
            return;
        }
        RValue::StructInit { fields, .. }
        | RValue::ArrayInit {
            elements: fields, ..
        } => {
            cx.mark(t);
            fields.iter().for_each(|o| cx.mark_op(o));
            st.aggs.insert(t, Rc::new(Agg::Fields(fields.clone())));
        }
        // A box holds what it was made of until a store or call says
        // otherwise.
        RValue::HeapBox { value, ty } if !matches!(value, Operand::Copy(v) if cx.pinned.contains(v)) =>
        {
            if st.stored.len() >= 16 {
                st.stored.remove(0);
            }
            let pl = RValue::HeapLoad {
                ptr: Operand::Copy(t),
                ty: ty.clone(),
            };
            cx.mark(t);
            cx.mark_op(value);
            st.stored.push((Rc::new(pl), value.clone()));
        }
        RValue::BufLoad {
            buf,
            index: Operand::Const(i),
            elem_ty: ty @ (MirTy::Struct(..) | MirTy::Tuple(_)),
        } if matches!(int_val(i, PrimTy::Usize, cx.pw), Some(0)) => {
            cx.mark(t);
            cx.mark_op(buf);
            st.aggs
                .insert(t, Rc::new(Agg::Elem0(buf.clone(), ty.clone())));
        }
        _ => {}
    }
    // A pure call reads memory as a load does (`clobber`).
    let load = alias::load(rv).is_some() || cx.pure_call(rv);
    if (load || pure(rv, cx.pw) || arith(rv)) && !matches!(rv, RValue::ArrayInit { .. }) {
        if st.exprs.len() >= 48 {
            st.exprs.remove(0);
        }
        cx.mark(t);
        cx.mark_rv(rv);
        st.exprs.push((Rc::new(rv.clone()), t, load));
    }
}

/// Arithmetic that may trap: where an equal computation already ran, it
/// did not trap and its value is this one's.
pub(crate) const fn arith(rv: &RValue) -> bool {
    matches!(
        rv,
        RValue::BinOp {
            op_ty: MirTy::Prim(_),
            ..
        } | RValue::UnaryOp {
            op_ty: MirTy::Prim(_),
            ..
        }
    )
}

/// A simpler form of `rv` (the value of `t`), if one is known.
pub(crate) fn simplify_rv(cx: &Ctx<'_>, st: &State, t: LocalId, rv: &RValue) -> Option<RValue> {
    let tt = cx.ty(t);
    // An expression some local already holds.
    let cse = alias::load(rv).is_some()
        || arith(rv)
        || cx.pure_call(rv)
        || (pure(rv, cx.pw) && !matches!(rv, RValue::Use(_) | RValue::ArrayInit { .. }));
    if cse {
        if let Some((_, h, _)) = st.exprs.iter().find(|(e, h, _)| **e == *rv && *h != t) {
            if cx.ty(*h) == tt && !cx.pinned.contains(h) {
                return Some(RValue::Use(Operand::Copy(*h)));
            }
        }
    }
    if let Some(new) = fold(cx, st, tt, rv) {
        return Some(new);
    }
    // What a store there wrote.
    if let Some((_, v)) = st.stored.iter().rev().find(|(e, _)| **e == *rv) {
        if cx.is(v, tt) && !reads(v, t) {
            return Some(RValue::Use(v.clone()));
        }
    }
    None
}

pub(crate) const fn bool_of(o: &Operand) -> Option<bool> {
    match o {
        Operand::Const(ConstVal::Bool(b)) => Some(*b),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{BasicBlock, LocalDecl};
    use nabic_diagnostic::Span;
    use nabic_ir_common::BlockId;

    const I64: MirTy = MirTy::Prim(PrimTy::I64);

    const fn x(l: u32) -> Operand {
        Operand::Copy(LocalId(l))
    }

    const fn int(v: i128) -> Operand {
        Operand::Const(ConstVal::Int {
            value: v,
            ty: PrimTy::I64,
        })
    }

    const fn set(t: u32, rvalue: RValue) -> Statement {
        Statement::Assign {
            target: LocalId(t),
            rvalue,
        }
    }

    const fn bin(op: PrimOp, a: Operand, b: Operand) -> RValue {
        RValue::BinOp {
            op,
            op_ty: I64,
            lhs: a,
            rhs: b,
        }
    }

    const fn call(callee: u32, args: Vec<Operand>) -> RValue {
        RValue::Call {
            callee: FunctionId(callee),
            args,
            ret_ty: I64,
        }
    }

    const fn goto(t: u32, args: Vec<Operand>) -> Terminator {
        Terminator::Goto {
            target: BlockId(t),
            args,
        }
    }

    const fn branch(c: u32, then_bb: u32, else_bb: u32) -> Terminator {
        Terminator::If {
            cond: x(c),
            then_bb: BlockId(then_bb),
            then_args: Vec::new(),
            else_bb: BlockId(else_bb),
            else_args: Vec::new(),
        }
    }

    fn block(id: u32, params: Vec<u32>, stmts: Vec<Statement>, t: Terminator) -> BasicBlock {
        BasicBlock {
            id: BlockId(id),
            params: params.into_iter().map(LocalId).collect(),
            stmts,
            terminator: t,
        }
    }

    /// A function of parameters `params` and locals of types `tys`.
    fn func(tys: &[MirTy], params: &[u32], blocks: Vec<BasicBlock>) -> MirFunction {
        MirFunction {
            id: FunctionId(0),
            def_id: None,
            name: "f".into(),
            params: params.iter().map(|&p| LocalId(p)).collect(),
            locals: tys
                .iter()
                .enumerate()
                .map(|(i, t)| LocalDecl {
                    id: LocalId(i as u32),
                    name: None,
                    ty: t.clone(),
                })
                .collect(),
            blocks,
            param_tys: params.iter().map(|&p| tys[p as usize].clone()).collect(),
            ret_ty: I64,
            span: Span::default(),
            facts: nabic_ir_common::FnFacts::default(),
            strips: Vec::new(),
            pins: Vec::new(),
            dbg: crate::FnDbg::default(),
        }
    }

    fn calls(pure: &[u32]) -> alias::Calls {
        let ids: HashSet<FunctionId> = pure.iter().map(|&i| FunctionId(i)).collect();
        alias::Calls {
            ro: ids.clone(),
            pure: ids,
        }
    }

    fn count(f: &MirFunction, hit: impl Fn(&RValue) -> bool) -> usize {
        f.blocks
            .iter()
            .flat_map(|b| &b.stmts)
            .filter(|s| matches!(s, Statement::Assign { rvalue, .. } if hit(rvalue)))
            .count()
    }

    fn muls(f: &MirFunction) -> usize {
        count(f, |rv| {
            matches!(
                rv,
                RValue::BinOp {
                    op: PrimOp::Mul,
                    ..
                }
            )
        })
    }

    /// `if c { t = a * b + 1 } else { t = a * b + 2 }; t + a * b`, the
    /// arms' products `_5` / `_6` (`same`: both arms write `_5`).
    fn diamond(same: bool) -> MirFunction {
        let tys = [I64, I64, MirTy::Prim(PrimTy::Bool), I64, I64, I64, I64, I64];
        let other = if same { 5 } else { 6 };
        func(
            &tys,
            &[0, 1, 2],
            vec![
                block(0, vec![], vec![], branch(2, 1, 3)),
                block(
                    1,
                    vec![],
                    vec![
                        set(5, bin(PrimOp::Mul, x(0), x(1))),
                        set(3, bin(PrimOp::Add, x(5), int(1))),
                    ],
                    goto(2, vec![]),
                ),
                block(
                    3,
                    vec![],
                    vec![
                        set(other, bin(PrimOp::Mul, x(0), x(1))),
                        set(3, bin(PrimOp::Add, x(other), int(2))),
                    ],
                    goto(2, vec![]),
                ),
                block(
                    2,
                    vec![],
                    vec![
                        set(4, bin(PrimOp::Mul, x(0), x(1))),
                        set(7, bin(PrimOp::Add, x(3), x(4))),
                    ],
                    Terminator::Return(Some(x(7))),
                ),
            ],
        )
    }

    #[test]
    fn a_product_both_arms_hold_comes_in_a_parameter() {
        let mut f = diamond(false);
        assert!(crate::opt::simplify::run(&mut f, 64, &calls(&[])));
        assert_eq!(muls(&f), 2, "{f:#?}");
        let join = &f.blocks[3];
        assert_eq!(join.params.len(), 1);
        let p = join.params[0];
        assert!(
            matches!(&f.blocks[1].terminator, Terminator::Goto { args, .. } if *args == [x(5)])
        );
        assert!(
            matches!(&f.blocks[2].terminator, Terminator::Goto { args, .. } if *args == [x(6)])
        );
        assert!(matches!(
            &join.stmts[..],
            [Statement::Assign { rvalue: RValue::BinOp { rhs, .. }, .. }] if *rhs == Operand::Copy(p)
        ));
    }

    #[test]
    fn a_product_both_arms_hold_in_one_local_needs_no_parameter() {
        let mut f = diamond(true);
        assert!(crate::opt::simplify::run(&mut f, 64, &calls(&[])));
        assert_eq!(muls(&f), 2);
        assert!(f.blocks[3].params.is_empty());
    }

    #[test]
    fn a_product_one_arm_lacks_is_computed_again() {
        let mut f = diamond(false);
        f.blocks[2].stmts.remove(0);
        f.blocks[2].stmts[0] = set(3, bin(PrimOp::Add, x(0), int(2)));
        crate::opt::simplify::run(&mut f, 64, &calls(&[]));
        assert_eq!(muls(&f), 2);
        assert!(f.blocks[3].params.is_empty());
    }

    #[test]
    fn a_product_of_a_local_an_arm_writes_is_computed_again() {
        let mut f = diamond(false);
        // The else arm changes `a` after its product.
        f.blocks[2]
            .stmts
            .push(set(0, bin(PrimOp::Add, x(0), int(1))));
        crate::opt::simplify::run(&mut f, 64, &calls(&[]));
        assert_eq!(muls(&f), 3);
        assert!(f.blocks[3].params.is_empty());
    }

    #[test]
    fn a_loop_header_joins_nothing() {
        // `bb1` is entered from `bb0` and from its own latch `bb2`.
        let tys = [I64, I64, MirTy::Prim(PrimTy::Bool), I64, I64];
        let mut f = func(
            &tys,
            &[0, 1, 2],
            vec![
                block(
                    0,
                    vec![],
                    vec![set(3, bin(PrimOp::Mul, x(0), x(1)))],
                    goto(1, vec![]),
                ),
                block(
                    1,
                    vec![],
                    vec![set(4, bin(PrimOp::Mul, x(0), x(1)))],
                    branch(2, 2, 3),
                ),
                block(
                    2,
                    vec![],
                    vec![set(0, bin(PrimOp::Add, x(0), int(1)))],
                    goto(1, vec![]),
                ),
                block(3, vec![], vec![], Terminator::Return(Some(x(4)))),
            ],
        );
        crate::opt::simplify::run(&mut f, 64, &calls(&[]));
        assert!(matches!(
            &f.blocks[1].stmts[..],
            [Statement::Assign {
                rvalue: RValue::BinOp {
                    op: PrimOp::Mul,
                    ..
                },
                ..
            }]
        ));
        assert!(f.blocks.iter().all(|b| b.params.is_empty()));
    }

    #[test]
    fn a_parameter_passed_one_value_is_that_value() {
        // `bb3(p)` gets `a` on both edges: `p + 1` is `a + 1`.
        let tys = [I64, MirTy::Prim(PrimTy::Bool), I64, I64];
        let mut f = func(
            &tys,
            &[0, 1],
            vec![
                block(0, vec![], vec![], branch(1, 1, 2)),
                block(1, vec![], vec![], goto(3, vec![x(0)])),
                block(2, vec![], vec![], goto(3, vec![x(0)])),
                block(
                    3,
                    vec![2],
                    vec![set(3, bin(PrimOp::Add, x(2), int(1)))],
                    Terminator::Return(Some(x(3))),
                ),
            ],
        );
        assert!(crate::opt::simplify::run(&mut f, 64, &calls(&[])));
        assert!(matches!(
            &f.blocks[3].stmts[..],
            [Statement::Assign { rvalue: RValue::BinOp { lhs, .. }, .. }] if *lhs == x(0)
        ));
    }

    /// `_1 = g(_0); <between>; _2 = g(_0); _1 + _2`, `_3` a buffer.
    fn twice(between: Vec<Statement>) -> MirFunction {
        let tys = [I64, I64, I64, MirTy::GcRef, I64];
        let mut stmts = vec![set(1, call(1, vec![x(0)]))];
        stmts.extend(between);
        stmts.push(set(2, call(1, vec![x(0)])));
        stmts.push(set(4, bin(PrimOp::Add, x(1), x(2))));
        func(
            &tys,
            &[0, 3],
            vec![block(0, vec![], stmts, Terminator::Return(Some(x(4))))],
        )
    }

    fn call_count(f: &MirFunction) -> usize {
        count(f, |rv| matches!(rv, RValue::Call { .. }))
    }

    #[test]
    fn a_pure_call_made_again_is_its_first_result() {
        let mut f = twice(Vec::new());
        assert!(crate::opt::simplify::run(&mut f, 64, &calls(&[1])));
        assert_eq!(call_count(&f), 1);
    }

    #[test]
    fn a_pure_call_after_a_store_is_made_again() {
        let store = Statement::BufStore {
            buf: x(3),
            index: Operand::Const(ConstVal::UInt {
                value: 0,
                ty: PrimTy::Usize,
            }),
            value: int(7),
            elem_ty: I64,
        };
        let mut f = twice(vec![store]);
        crate::opt::simplify::run(&mut f, 64, &calls(&[1]));
        assert_eq!(call_count(&f), 2);
    }

    #[test]
    fn a_readonly_call_not_pure_is_made_again() {
        let mut f = twice(Vec::new());
        let k = alias::Calls {
            ro: std::iter::once(FunctionId(1)).collect(),
            pure: HashSet::default(),
        };
        crate::opt::simplify::run(&mut f, 64, &k);
        assert_eq!(call_count(&f), 2);
    }

    #[test]
    fn a_pure_call_both_arms_made_comes_in_a_parameter() {
        let tys = [I64, MirTy::Prim(PrimTy::Bool), I64, I64, I64];
        let mut f = func(
            &tys,
            &[0, 1],
            vec![
                block(0, vec![], vec![], branch(1, 1, 2)),
                block(
                    1,
                    vec![],
                    vec![set(2, call(1, vec![x(0)]))],
                    goto(3, vec![]),
                ),
                block(
                    2,
                    vec![],
                    vec![set(3, call(1, vec![x(0)]))],
                    goto(3, vec![]),
                ),
                block(
                    3,
                    vec![],
                    vec![set(4, call(1, vec![x(0)]))],
                    Terminator::Return(Some(x(4))),
                ),
            ],
        );
        assert!(crate::opt::simplify::run(&mut f, 64, &calls(&[1])));
        assert_eq!(call_count(&f), 2);
        assert_eq!(f.blocks[3].params.len(), 1);
    }

    #[test]
    fn float_equality_with_itself_stays() {
        // `x == x` is false for a NaN.
        let f64t = MirTy::Prim(PrimTy::F64);
        let tys = [f64t.clone(), MirTy::Prim(PrimTy::Bool)];
        let mut f = func(
            &tys,
            &[0],
            vec![block(
                0,
                vec![],
                vec![set(
                    1,
                    RValue::BinOp {
                        op: PrimOp::Eq,
                        op_ty: f64t,
                        lhs: x(0),
                        rhs: x(0),
                    },
                )],
                Terminator::Return(Some(x(1))),
            )],
        );
        crate::opt::simplify::run(&mut f, 64, &calls(&[]));
        assert_eq!(count(&f, |rv| matches!(rv, RValue::BinOp { .. })), 1);
    }

    // Raw memory (`bare::ptr`): `_0`, `_1` addresses (`usize`), `_2` a
    // GC object, `_3.._9` values, `_10` an addressed `i64`.
    const USZ: MirTy = MirTy::Prim(PrimTy::Usize);

    const fn uint(v: u128) -> Operand {
        Operand::Const(ConstVal::UInt {
            value: v,
            ty: PrimTy::Usize,
        })
    }

    const fn rload(addr: Operand, volatile: bool) -> RValue {
        RValue::RawLoad {
            addr,
            ty: I64,
            volatile,
        }
    }

    const fn rstore(addr: Operand, value: Operand, volatile: bool) -> Statement {
        Statement::RawStore {
            addr,
            value,
            ty: I64,
            volatile,
        }
    }

    /// `_4 = add(_3, 8)`-like address arithmetic on `usize`.
    const fn at(t: u32, base: u32, off: u128) -> Statement {
        set(
            t,
            RValue::BinOp {
                op: PrimOp::Add,
                op_ty: USZ,
                lhs: x(base),
                rhs: uint(off),
            },
        )
    }

    fn raw(stmts: Vec<Statement>) -> MirFunction {
        let mut tys = vec![USZ, USZ, MirTy::GcRef];
        tys.extend([I64, I64, I64, I64, USZ, USZ, I64, I64]);
        func(
            &tys,
            &[0, 1, 2],
            vec![block(0, vec![], stmts, Terminator::Return(Some(x(9))))],
        )
    }

    fn raw_loads(f: &MirFunction) -> usize {
        count(f, |rv| matches!(rv, RValue::RawLoad { .. }))
    }

    fn raw_stores(f: &MirFunction) -> usize {
        f.blocks
            .iter()
            .flat_map(|b| &b.stmts)
            .filter(|s| matches!(s, Statement::RawStore { .. }))
            .count()
    }

    /// `_3 = *a; between; _4 = *a; _9 = _3 + _4`.
    fn load_twice(a: u32, between: Vec<Statement>) -> MirFunction {
        let mut stmts = vec![set(3, rload(x(a), false))];
        stmts.extend(between);
        stmts.push(set(4, rload(x(a), false)));
        stmts.push(set(9, bin(PrimOp::Add, x(3), x(4))));
        raw(stmts)
    }

    fn simplified(mut f: MirFunction, ro: &[u32]) -> MirFunction {
        crate::opt::simplify::run(&mut f, 64, &calls(ro));
        f
    }

    #[test]
    fn a_raw_load_again_is_the_first() {
        assert_eq!(raw_loads(&simplified(load_twice(0, vec![]), &[])), 1);
    }

    #[test]
    fn a_raw_load_reads_what_a_raw_store_wrote() {
        let f = simplified(
            raw(vec![
                rstore(x(0), int(7), false),
                set(9, rload(x(0), false)),
            ]),
            &[],
        );
        assert_eq!(raw_loads(&f), 0);
        assert!(matches!(
            f.blocks[0].terminator,
            Terminator::Return(Some(Operand::Const(_)))
        ));
    }

    #[test]
    fn a_raw_store_overwritten_unread_goes() {
        let f = simplified(
            raw(vec![
                rstore(x(0), int(1), false),
                rstore(x(0), int(2), false),
                set(9, int_use(0)),
            ]),
            &[],
        );
        assert_eq!(raw_stores(&f), 1);
    }

    const fn int_use(v: i128) -> RValue {
        RValue::Use(int(v))
    }

    #[test]
    fn a_raw_store_through_another_address_may_change_it() {
        // Unknown provenance: `_1` may be `_0`.
        let f = simplified(load_twice(0, vec![rstore(x(1), int(5), false)]), &[]);
        assert_eq!(raw_loads(&f), 2);
    }

    #[test]
    fn a_raw_store_at_an_offset_apart_leaves_it() {
        // `_7 = _0 + 8`: an `i64` at `_0` and one at `_0 + 8` share no byte.
        let f = simplified(
            load_twice(0, vec![at(7, 0, 8), rstore(x(7), int(5), false)]),
            &[],
        );
        assert_eq!(raw_loads(&f), 1);
    }

    #[test]
    fn a_raw_store_at_an_overlapping_offset_changes_it() {
        // `_7 = _0 + 4`: the two `i64`s share four bytes.
        let f = simplified(
            load_twice(0, vec![at(7, 0, 4), rstore(x(7), int(5), false)]),
            &[],
        );
        assert_eq!(raw_loads(&f), 2);
        // Below it too: `_7 = _0 - 4` (wrapping).
        let f = simplified(
            load_twice(
                0,
                vec![
                    at(7, 0, u128::from(u64::MAX) - 3),
                    rstore(x(7), int(5), false),
                ],
            ),
            &[],
        );
        assert_eq!(raw_loads(&f), 2);
    }

    #[test]
    fn offsets_from_a_base_assigned_again_tell_nothing() {
        // `_8 = _0 + 16; *_8; _0 = _0 + 8; _7 = _0 + 8; *_7 = 5`: the
        // store hits `_8`, though both seem 8 apart from some `_0`.
        let f = simplified(
            raw(vec![
                at(8, 0, 16),
                set(3, rload(x(8), false)),
                at(0, 0, 8),
                at(7, 0, 8),
                rstore(x(7), int(5), false),
                set(4, rload(x(8), false)),
                set(9, bin(PrimOp::Add, x(3), x(4))),
            ]),
            &[],
        );
        assert_eq!(raw_loads(&f), 2);
    }

    #[test]
    fn a_raw_store_at_an_offset_apart_is_no_dead_store() {
        let f = simplified(
            raw(vec![
                at(7, 0, 8),
                rstore(x(0), int(1), false),
                rstore(x(7), int(2), false),
                set(9, int_use(0)),
            ]),
            &[],
        );
        assert_eq!(raw_stores(&f), 2);
    }

    #[test]
    fn a_volatile_raw_load_is_made_each_time() {
        let mut stmts = vec![set(3, rload(x(0), true)), set(4, rload(x(0), true))];
        stmts.push(set(9, bin(PrimOp::Add, x(3), x(4))));
        assert_eq!(raw_loads(&simplified(raw(stmts), &[])), 2);
        // Nor forwarded from, nor through.
        let f = simplified(
            raw(vec![
                rstore(x(0), int(7), true),
                set(3, rload(x(0), false)),
                set(4, rload(x(0), true)),
                set(9, bin(PrimOp::Add, x(3), x(4))),
            ]),
            &[],
        );
        assert_eq!(raw_loads(&f), 2);
    }

    #[test]
    fn volatile_raw_stores_all_stay() {
        let f = simplified(
            raw(vec![
                rstore(x(0), int(1), true),
                rstore(x(0), int(2), true),
                set(9, int_use(0)),
            ]),
            &[],
        );
        assert_eq!(raw_stores(&f), 2);
        // A volatile load between two plain stores reads the first.
        let f = simplified(
            raw(vec![
                rstore(x(0), int(1), false),
                set(9, rload(x(1), true)),
                rstore(x(0), int(2), false),
            ]),
            &[],
        );
        assert_eq!(raw_stores(&f), 2);
    }

    #[test]
    fn a_call_between_raw_loads_may_change_it() {
        let f = simplified(load_twice(0, vec![set(5, call(1, vec![]))]), &[]);
        assert_eq!(raw_loads(&f), 2);
        // A call between two raw stores may read the first.
        let f = simplified(
            raw(vec![
                rstore(x(0), int(1), false),
                set(5, call(1, vec![])),
                rstore(x(0), int(2), false),
                set(9, int_use(0)),
            ]),
            &[],
        );
        assert_eq!(raw_stores(&f), 2);
    }

    #[test]
    fn a_readonly_call_between_raw_loads_leaves_it() {
        let f = simplified(load_twice(0, vec![set(5, call(1, vec![]))]), &[1]);
        assert_eq!(raw_loads(&f), 1);
    }

    #[test]
    fn an_atomic_between_raw_loads_may_change_it() {
        let atomic = set(
            5,
            RValue::BufAtomic {
                op: "add",
                buf: x(2),
                index: uint(0),
                args: vec![int(1)],
                elem_ty: I64,
                order: ["seqcst", "seqcst"],
            },
        );
        assert_eq!(raw_loads(&simplified(load_twice(0, vec![atomic]), &[])), 2);
    }

    #[test]
    fn a_raw_store_may_change_a_gc_object() {
        let field = || RValue::BufLoad {
            buf: x(2),
            index: uint(0),
            elem_ty: I64,
        };
        let f = simplified(
            raw(vec![
                set(3, field()),
                rstore(x(0), int(5), false),
                set(4, field()),
                set(9, bin(PrimOp::Add, x(3), x(4))),
            ]),
            &[],
        );
        assert_eq!(count(&f, |rv| matches!(rv, RValue::BufLoad { .. })), 2);
        // And a GC store what a raw load read.
        let f = simplified(
            load_twice(
                0,
                vec![Statement::BufStore {
                    buf: x(2),
                    index: uint(0),
                    value: int(1),
                    elem_ty: I64,
                }],
            ),
            &[],
        );
        assert_eq!(raw_loads(&f), 2);
    }

    /// `_10` addressed (`_7 = &_10`), and statements over it.
    fn addressed(stmts: Vec<Statement>) -> MirFunction {
        let mut f = raw(Vec::new());
        f.locals.push(LocalDecl {
            id: LocalId(10),
            name: None,
            ty: I64,
        });
        let mut all = vec![
            set(10, RValue::Use(x(3))),
            set(7, RValue::AddrOf(LocalId(10))),
        ];
        all.extend(stmts);
        f.blocks[0].stmts = all;
        f
    }

    #[test]
    fn what_reads_an_addressed_local_is_not_kept_past_a_raw_store() {
        // `a = x + 1; *&x = 9; b = x + 1`: `b` is computed again.
        let f = simplified(
            addressed(vec![
                set(4, bin(PrimOp::Add, x(10), int(1))),
                rstore(x(7), int(9), false),
                set(5, bin(PrimOp::Add, x(10), int(1))),
                set(9, bin(PrimOp::Add, x(4), x(5))),
            ]),
            &[],
        );
        assert_eq!(
            count(
                &f,
                |rv| matches!(rv, RValue::BinOp { op: PrimOp::Add, lhs, .. } if *lhs == x(10))
            ),
            2
        );
    }

    #[test]
    fn a_raw_store_read_back_through_its_local_stays() {
        let f = simplified(
            addressed(vec![
                rstore(x(7), int(1), false),
                set(4, RValue::Use(x(10))),
                rstore(x(7), int(2), false),
                set(9, RValue::Use(x(4))),
            ]),
            &[],
        );
        assert_eq!(raw_stores(&f), 2);
    }

    #[test]
    fn a_raw_load_is_not_kept_past_an_assignment_of_its_local() {
        let f = simplified(
            addressed(vec![
                set(4, rload(x(7), false)),
                set(10, RValue::Use(int(3))),
                set(5, rload(x(7), false)),
                set(9, bin(PrimOp::Add, x(4), x(5))),
            ]),
            &[],
        );
        assert_eq!(raw_loads(&f), 2);
    }

    #[test]
    fn a_raw_load_that_may_read_it_keeps_a_store() {
        let f = simplified(
            raw(vec![
                rstore(x(0), int(1), false),
                set(3, rload(x(1), false)),
                rstore(x(0), int(2), false),
                set(9, RValue::Use(x(3))),
            ]),
            &[],
        );
        assert_eq!(raw_stores(&f), 2);
    }

    #[test]
    fn a_raw_load_both_ways_hold_comes_in_a_parameter() {
        // `if c { _3 = *a } else { _3 = *a }; _4 = *a`: the join knows it.
        let tys = [USZ, MirTy::Prim(PrimTy::Bool), I64, I64, I64];
        let mut f = func(
            &tys,
            &[0, 1],
            vec![
                block(0, vec![], vec![], branch(1, 1, 2)),
                block(1, vec![], vec![set(2, rload(x(0), false))], goto(3, vec![])),
                block(2, vec![], vec![set(3, rload(x(0), false))], goto(3, vec![])),
                block(
                    3,
                    vec![],
                    vec![set(4, rload(x(0), false))],
                    Terminator::Return(Some(x(4))),
                ),
            ],
        );
        crate::opt::simplify::run(&mut f, 64, &calls(&[]));
        assert_eq!(raw_loads(&f), 2);
    }

    #[test]
    fn an_element_read_of_a_joined_parameter_names_the_kept_one() {
        // `if c { _3 = a * a; _4 = *p } else { _5 = a * a; _6 = *p };
        // _7 = *p; _7[0]`: the join makes a parameter for the product,
        // which nothing reads, and one for the array the element read
        // now names. Dropping the first renumbers the second.
        let arr = MirTy::Array(Box::new(I64), 2);
        let tys = [
            MirTy::GcRef,
            I64,
            MirTy::Prim(PrimTy::Bool),
            I64,
            arr.clone(),
            I64,
            arr.clone(),
            arr.clone(),
            I64,
        ];
        let load = || RValue::HeapLoad {
            ptr: x(0),
            ty: arr.clone(),
        };
        let mut f = func(
            &tys,
            &[0, 1, 2],
            vec![
                block(0, vec![], vec![], branch(2, 1, 2)),
                block(
                    1,
                    vec![],
                    vec![set(3, bin(PrimOp::Mul, x(1), x(1))), set(4, load())],
                    goto(3, vec![]),
                ),
                block(
                    2,
                    vec![],
                    vec![set(5, bin(PrimOp::Mul, x(1), x(1))), set(6, load())],
                    goto(3, vec![]),
                ),
                block(
                    3,
                    vec![],
                    vec![
                        set(7, load()),
                        set(
                            8,
                            RValue::ArrayIndex {
                                array: LocalId(7),
                                offset: 0,
                                index: int(0),
                                elem_ty: I64,
                                len: 2,
                            },
                        ),
                    ],
                    Terminator::Return(Some(x(8))),
                ),
            ],
        );
        crate::opt::simplify::run(&mut f, 64, &calls(&[]));
        let join = &f.blocks[3];
        assert_eq!(join.params.len(), 1, "{f:#?}");
        let p = join.params[0];
        assert!((p.0 as usize) < f.locals.len());
        let arrays: Vec<LocalId> = (f.blocks.iter().flat_map(|b| &b.stmts))
            .filter_map(|s| match s {
                Statement::Assign {
                    rvalue: RValue::ArrayIndex { array, .. },
                    ..
                } => Some(*array),
                _ => None,
            })
            .collect();
        assert_eq!(arrays, [p], "{f:#?}");
    }

    #[test]
    fn a_pin_keeps_its_assignments() {
        // `_2 = _3_obj; _2 = other`: a pin assigned twice, never read.
        let tys = [MirTy::GcRef, MirTy::GcRef, MirTy::GcRef, I64];
        let mut f = func(
            &tys,
            &[0, 1],
            vec![block(
                0,
                vec![],
                vec![
                    set(2, RValue::Use(x(0))),
                    set(2, RValue::Use(x(1))),
                    set(3, RValue::Use(int(0))),
                ],
                Terminator::Return(Some(x(3))),
            )],
        );
        f.pins = vec![LocalId(2)];
        crate::opt::simplify::run(&mut f, 64, &calls(&[]));
        assert_eq!(
            count(&f, |rv| matches!(rv, RValue::Use(Operand::Copy(_)))),
            2
        );
        // Without the pin both go.
        f.pins.clear();
        crate::opt::simplify::run(&mut f, 64, &calls(&[]));
        assert_eq!(
            count(&f, |rv| matches!(rv, RValue::Use(Operand::Copy(_)))),
            0
        );
    }
}
