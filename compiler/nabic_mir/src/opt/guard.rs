//! Checks of a whole loop nest made once, in front of it. An image filter
//! reads `src[(y * w + x) * 3 + c]` in its innermost loop: three products
//! and sums that may overflow and an index that may be out of bounds, all
//! tested each time, though what the counters and sizes are when the nest
//! starts decides every one. The nest gets a copy without those checks,
//! entered when a test in front finds that none can fail:
//!
//! ```text
//! G: every size the nest reads is below 2^30,
//!    (h - 1) * w + (w - 1)) * 3 + 2 < src.len()
//!    if so then the copy else the nest as it was
//! ```
//!
//! Each value gets the least it can be, a constant, and the most, as an
//! expression over values the nest does not change, by how it is computed
//! and by the tests on the way to where it is read. With those values
//! below `2^30` (or `2^20`) the most any expression comes to is a constant
//! too: one that fits its type is never checked. An index is tested in
//! front against its length, the expression computed once.
//!
//! Only nests that change no length and call nothing, but on a way that
//! ends in a panic. What cannot be decided in front keeps its check.

use crate::opt::{Dom, alias, held, index, int_range, int_val, preds, succs};
use crate::{BasicBlock, LocalDecl, MirFunction, MirTy, Operand, RValue, Statement, Terminator};
use nabic_core::{HashMap, HashSet};
use nabic_ir_common::{BlockId, ConstVal, FunctionId, LocalId, PrimOp, PrimTy};

/// A nest copied has at most this many statements.
const MAX_NEST: usize = 240;

/// What an expression may be at most: no more ways than this.
const MAX_WAYS: usize = 4;

/// Tests in front at most.
const MAX_TESTS: usize = 24;

/// Steps back from a value to what it is computed from.
const MAX_DEPTH: u32 = 48;

/// Values looked at for one check.
const FUEL: u32 = 3000;

/// The bounds tried for the values the nest does not change.
const LIMITS: [i128; 2] = [1 << 30, 1 << 20];

/// Spans by local and by where they were asked for.
type Memo = HashMap<(LocalId, (usize, usize)), Option<Span>>;

/// The most a value is, as the code in front computes it.
#[derive(Clone, Debug, PartialEq)]
enum Most {
    Const(i128),
    /// A value the nest does not change.
    Of(Base),
    Add(Box<Self>, Box<Self>),
    Mul(Box<Self>, Box<Self>),
    /// By a positive constant.
    Div(Box<Self>, i128),
}

/// A value the nest does not change, read or computed in front.
#[derive(Clone, Debug, PartialEq)]
enum Base {
    Local(LocalId, PrimTy),
    /// Statement `.1` of block `.0`, which reads only such values.
    Made(usize, usize, PrimTy),
}

/// A value lies between `lo` and each of `most` at once being at least
/// it for some way there; `top`: no more than this whatever they are.
#[derive(Clone, Debug)]
struct Span {
    lo: i128,
    most: Vec<Most>,
    top: i128,
    /// The values read in front this rests on.
    on: Vec<Base>,
}

impl Span {
    fn constant(c: i128) -> Self {
        Self {
            lo: c,
            most: vec![Most::Const(c)],
            top: c,
            on: Vec::new(),
        }
    }

    fn upto(top: i128) -> Self {
        Self {
            lo: 0,
            most: vec![Most::Const(top)],
            top,
            on: Vec::new(),
        }
    }

    fn join(mut self, o: Self) -> Option<Self> {
        self.lo = self.lo.min(o.lo);
        self.top = self.top.max(o.top);
        self.on = both(self.on, &o.on);
        for m in o.most {
            if let Most::Const(c) = m
                && let Some(Most::Const(k)) =
                    (self.most.iter_mut()).find(|m| matches!(m, Most::Const(_)))
            {
                *k = c.max(*k);
            } else if !self.most.contains(&m) {
                self.most.push(m);
            }
        }
        (self.most.len() <= MAX_WAYS).then_some(self)
    }

    fn with(self, o: &Self, f: impl Fn(Most, Most) -> Most) -> Option<Vec<Most>> {
        if self.most.len() * o.most.len() > MAX_WAYS {
            return None;
        }
        Some(
            self.most
                .iter()
                .flat_map(|a| o.most.iter().map(|b| f(a.clone(), b.clone())))
                .collect(),
        )
    }
}

fn both(mut a: Vec<Base>, b: &[Base]) -> Vec<Base> {
    for x in b {
        if !a.contains(x) {
            a.push(x.clone());
        }
    }
    a
}

fn add(a: Most, b: Most) -> Most {
    match (a, b) {
        (Most::Const(a), Most::Const(b)) => Most::Const(a + b),
        (a, Most::Const(0)) | (Most::Const(0), a) => a,
        (a, b) => Most::Add(Box::new(a), Box::new(b)),
    }
}

fn mul(a: Most, b: Most) -> Most {
    match (a, b) {
        (Most::Const(a), Most::Const(b)) => Most::Const(a * b),
        (a, Most::Const(1)) | (Most::Const(1), a) => a,
        (a, b) => Most::Mul(Box::new(a), Box::new(b)),
    }
}

/// A nest: its header, its blocks, and what of `f` it sets.
struct Nest<'a> {
    f: &'a MirFunction,
    idx: &'a HashMap<u32, usize>,
    preds: &'a [Vec<usize>],
    dom: &'a Dom,
    pw: u32,
    body: HashSet<usize>,
    /// Where the nest sets each local.
    defs: HashMap<LocalId, Vec<(usize, usize)>>,
    /// Where the whole function does, block parameters as its first
    /// statements.
    sets: &'a HashMap<LocalId, Vec<(usize, usize)>>,
    /// The block whose parameter a local is.
    params: HashMap<LocalId, (usize, usize)>,
    held: HashSet<LocalId>,
    /// What the nest sets, but may read as it was before.
    before: HashSet<LocalId>,
    limit: i128,
    fuel: std::cell::Cell<u32>,
    /// `span` of a local where it was asked for; `None` while it is found.
    memo: std::cell::RefCell<Memo>,
}

impl Nest<'_> {
    fn prim(&self, l: LocalId) -> Option<PrimTy> {
        match self.f.locals[l.0 as usize].ty {
            MirTy::Prim(p) if p.is_int() && p.bit_width(self.pw) <= 64 => Some(p),
            _ => None,
        }
    }

    fn fixed(&self, l: LocalId) -> bool {
        !self.defs.contains_key(&l) && !self.params.contains_key(&l) && !self.held.contains(&l)
    }

    fn rvalue(&self, (b, i): (usize, usize)) -> Option<&RValue> {
        match &self.f.blocks[b].stmts[i] {
            Statement::Assign { rvalue, .. } => Some(rvalue),
            _ => None,
        }
    }

    /// The one place the nest sets `l`.
    fn only(&self, l: LocalId) -> Option<(usize, usize)> {
        if self.held.contains(&l) || self.params.contains_key(&l) || self.before.contains(&l) {
            return None;
        }
        match self.defs.get(&l).map(Vec::as_slice) {
            Some([d]) => Some(*d),
            _ => None,
        }
    }

    fn base(&self, b: Base) -> Span {
        Span {
            lo: 0,
            most: vec![Most::Of(b.clone())],
            top: self.limit - 1,
            on: vec![b],
        }
    }

    /// What `o` of type `p` may be where statement `at` reads it.
    fn span(&self, o: &Operand, p: PrimTy, at: (usize, usize), depth: u32) -> Option<Span> {
        let l = match o {
            Operand::Const(c) => return int_val(c, p, self.pw).map(Span::constant),
            Operand::Copy(l) => *l,
        };
        if depth > MAX_DEPTH || self.prim(l) != Some(p) || self.fuel.get() == 0 {
            return None;
        }
        self.fuel.set(self.fuel.get() - 1);
        if let Some(s) = self.memo.borrow().get(&(l, at)) {
            return s.clone();
        }
        self.memo.borrow_mut().insert((l, at), None);
        let s = self.local(l, p, at, depth);
        self.memo.borrow_mut().insert((l, at), s.clone());
        s
    }

    fn local(&self, l: LocalId, p: PrimTy, at: (usize, usize), depth: u32) -> Option<Span> {
        if self.fixed(l) {
            return Some(self.base(Base::Local(l, p)));
        }
        if self.held.contains(&l) {
            return self.small(p);
        }
        let all = if let Some(&(b, k)) = self.params.get(&l) {
            self.param(b, k, p, depth)
        } else if let Some(d) = self.only(l) {
            self.made(d, p, depth)
        } else {
            self.counter(l, p, depth)
        };
        let known = self.known(l, p, at, depth);
        let (lo, hi) = (known.0, known.1);
        let out = match (all, hi) {
            (Some(a), Some(h)) => Some(Span {
                on: both(a.on, &h.on),
                lo: a.lo,
                top: a.top.min(h.top),
                most: h.most,
            }),
            (Some(a), None) => Some(a),
            (None, Some(h)) if p.is_unsigned_int() => Some(Span { lo: 0, ..h }),
            (None, Some(h)) => lo.map(|lo| Span { lo, ..h }),
            (None, None) => self.small(p),
        }?;
        Some(Span {
            lo: lo.map_or(out.lo, |l| l.max(out.lo)),
            ..out
        })
    }

    /// Any value of a type with few.
    fn small(&self, p: PrimTy) -> Option<Span> {
        let (lo, hi) = int_range(p, self.pw)?;
        (lo == 0 && hi <= i128::from(u32::MAX)).then(|| Span::upto(hi))
    }

    fn param(&self, b: usize, k: usize, p: PrimTy, depth: u32) -> Option<Span> {
        let id = self.f.blocks[b].id;
        let mut out: Option<Span> = None;
        for &q in &self.preds[b] {
            if !self.body.contains(&q) {
                return None;
            }
            let t = &self.f.blocks[q].terminator;
            let at = (q, self.f.blocks[q].stmts.len());
            let mut one = |args: &[Operand]| -> Option<()> {
                let s = self.span(args.get(k)?, p, at, depth + 1)?;
                out = Some(match out.take() {
                    Some(o) => o.join(s)?,
                    None => s,
                });
                Some(())
            };
            match t {
                Terminator::Goto { args, .. } => one(args)?,
                Terminator::If {
                    then_bb,
                    then_args,
                    else_bb,
                    else_args,
                    ..
                } => {
                    if *then_bb == id {
                        one(then_args)?;
                    }
                    if *else_bb == id {
                        one(else_args)?;
                    }
                }
                _ => return None,
            }
        }
        out
    }

    /// The value statement `d` computes.
    fn made(&self, d: (usize, usize), p: PrimTy, depth: u32) -> Option<Span> {
        let depth = depth + 1;
        let (lo, hi) = int_range(p, self.pw)?;
        let fits = |s: Span| (s.lo >= lo && s.top <= hi).then_some(s);
        let rv = self.rvalue(d)?;
        let out = match rv {
            RValue::Use(o) => self.span(o, p, d, depth),
            RValue::Cast {
                source,
                from_ty: MirTy::Prim(q),
                to_ty: MirTy::Prim(_),
            } if q.is_int() => self.span(source, *q, d, depth),
            RValue::BinOp {
                op,
                op_ty: MirTy::Prim(q),
                lhs,
                rhs,
            } if *q == p => self.op(*op, p, lhs, rhs, d, depth),
            _ => None,
        };
        out.and_then(fits)
            .or_else(|| self.in_front(d, p))
            .or_else(|| self.small(p))
    }

    fn op(
        &self,
        op: PrimOp,
        p: PrimTy,
        lhs: &Operand,
        rhs: &Operand,
        d: (usize, usize),
        depth: u32,
    ) -> Option<Span> {
        let konst = |o: &Operand| match o {
            Operand::Const(c) => int_val(c, p, self.pw),
            Operand::Copy(_) => None,
        };
        if let (PrimOp::BitAnd, Some(c)) = (op, konst(rhs).filter(|c| *c >= 0)) {
            return Some(Span::upto(c));
        }
        let a = self.span(lhs, p, d, depth)?;
        match op {
            PrimOp::Add | PrimOp::WrappingAdd => {
                let b = self.span(rhs, p, d, depth)?;
                Some(Span {
                    on: both(a.on.clone(), &b.on),
                    lo: a.lo + b.lo,
                    top: a.top + b.top,
                    most: a.with(&b, add)?,
                })
            }
            PrimOp::Sub | PrimOp::WrappingSub => {
                let b = self.span(rhs, p, d, depth)?;
                let less = Span::constant(-b.lo);
                Some(Span {
                    on: both(a.on.clone(), &b.on),
                    lo: a.lo - b.top,
                    top: a.top - b.lo,
                    most: a.with(&less, add)?,
                })
            }
            PrimOp::Mul | PrimOp::WrappingMul if a.lo >= 0 => {
                let b = self.span(rhs, p, d, depth)?;
                if b.lo < 0 {
                    return None;
                }
                Some(Span {
                    on: both(a.on.clone(), &b.on),
                    lo: a.lo * b.lo,
                    top: a.top.checked_mul(b.top)?,
                    most: a.with(&b, mul)?,
                })
            }
            PrimOp::Div | PrimOp::Shr if a.lo >= 0 => {
                let c = konst(rhs)?;
                let c = match op {
                    PrimOp::Div if c > 0 => c,
                    PrimOp::Shr if (0..63).contains(&c) => 1 << c,
                    _ => return None,
                };
                Some(Span {
                    on: a.on,
                    lo: a.lo / c,
                    top: a.top / c,
                    most: a
                        .most
                        .into_iter()
                        .map(|m| Most::Div(Box::new(m), c))
                        .collect(),
                })
            }
            PrimOp::Rem if a.lo >= 0 => konst(rhs).filter(|c| *c > 0).map(|c| Span::upto(c - 1)),
            _ => None,
        }
    }

    /// Statement `d` as a value of its own, computed in front: a sum of
    /// values the nest does not change.
    fn in_front(&self, d: (usize, usize), p: PrimTy) -> Option<Span> {
        let fixed = |o: &Operand| match o {
            Operand::Const(_) => true,
            Operand::Copy(l) => self.fixed(*l),
        };
        match self.rvalue(d)? {
            RValue::BinOp {
                op: PrimOp::WrappingAdd | PrimOp::WrappingSub | PrimOp::WrappingMul,
                op_ty: MirTy::Prim(_),
                lhs,
                rhs,
            } if fixed(lhs) && fixed(rhs) => Some(self.base(Base::Made(d.0, d.1, p))),
            _ => None,
        }
    }

    /// A local set in several places: what it starts at, or one more than
    /// it was where a test holds.
    fn counter(&self, l: LocalId, p: PrimTy, depth: u32) -> Option<Span> {
        if depth > MAX_DEPTH {
            return None;
        }
        let mut out: Option<Span> = None;
        for &d in self.defs.get(&l)? {
            let s = match self.step(d, l, p) {
                Some((c, at)) => {
                    let (_, hi) = self.known(l, p, at, depth + 1);
                    let Some(h) = hi else {
                        // The limit of a strip: what it was set to just
                        // before is no less.
                        return None;
                    };
                    let c = Span::constant(c);
                    Span {
                        on: h.on.clone(),
                        lo: i128::MAX,
                        top: h.top + c.top,
                        most: h.with(&c, add)?,
                    }
                }
                None if self.strip(d, l) => continue,
                None => self.made(d, p, depth + 1)?,
            };
            out = Some(match out {
                Some(o) => o.join(s)?,
                None => s,
            });
        }
        let out = out?;
        // One the nest is entered with.
        let out = if self.before.contains(&l) {
            out.join(self.base(Base::Local(l, p)))?
        } else {
            out
        };
        (out.lo != i128::MAX).then_some(out)
    }

    /// `l = l + c` at `d`, straight or through a temporary: `c`, and where
    /// `l` is read.
    fn step(&self, d: (usize, usize), l: LocalId, p: PrimTy) -> Option<(i128, (usize, usize))> {
        let mut at = d;
        let mut rv = self.rvalue(d)?;
        if let RValue::Use(Operand::Copy(t)) = rv {
            at = self.only(*t)?;
            rv = self.rvalue(at)?;
        }
        match rv {
            RValue::BinOp {
                op: PrimOp::Add | PrimOp::WrappingAdd,
                op_ty: MirTy::Prim(q),
                lhs: Operand::Copy(x),
                rhs: Operand::Const(c),
            } if *x == l && *q == p => {
                let c = int_val(c, p, self.pw)?;
                (1..=64).contains(&c).then_some((c, at))
            }
            _ => None,
        }
    }

    /// Whether `d` sets `l` to the end of a strip, `ctr + K` where
    /// `bound - ctr > K` holds, `l = bound` set before: below the bound.
    fn strip(&self, d: (usize, usize), l: LocalId) -> bool {
        let Some(RValue::BinOp {
            op: PrimOp::WrappingAdd,
            lhs: Operand::Copy(ctr),
            rhs: Operand::Const(k),
            ..
        }) = self.rvalue(d)
        else {
            return false;
        };
        let [q] = self.preds[d.0][..] else {
            return false;
        };
        let b = &self.f.blocks[q];
        let Terminator::If {
            cond: Operand::Copy(c),
            then_bb,
            else_bb,
            ..
        } = &b.terminator
        else {
            return false;
        };
        if then_bb == else_bb || *then_bb != self.f.blocks[d.0].id {
            return false;
        }
        let set = |x: LocalId| {
            b.stmts.iter().rev().find_map(|s| match s {
                Statement::Assign { target, rvalue } if *target == x => Some(rvalue),
                _ => None,
            })
        };
        let Some(RValue::BinOp {
            op: PrimOp::Gt,
            lhs: Operand::Copy(room),
            rhs: Operand::Const(k2),
            ..
        }) = set(*c)
        else {
            return false;
        };
        let Some(RValue::BinOp {
            op: PrimOp::WrappingSub,
            lhs: bound,
            rhs: Operand::Copy(ctr2),
            ..
        }) = set(*room)
        else {
            return false;
        };
        k == k2
            && ctr == ctr2
            && matches!(set(l), Some(RValue::Use(x)) if x == bound)
            && set(*ctr).is_none()
            && !matches!(bound, Operand::Copy(x) if set(*x).is_some())
    }

    /// What the tests on every way to `at` say of `l`: at least, at most.
    fn known(
        &self,
        l: LocalId,
        p: PrimTy,
        at: (usize, usize),
        depth: u32,
    ) -> (Option<i128>, Option<Span>) {
        let (mut lo, mut hi): (Option<i128>, Option<Span>) = (None, None);
        if depth > MAX_DEPTH {
            return (lo, hi);
        }
        let mut b = at.0;
        loop {
            if self.fuel.get() == 0 {
                return (lo, hi);
            }
            self.fuel.set(self.fuel.get() - 1);
            // Every way into `b`: what its test says, or the one before.
            let tests: Vec<_> = self.preds[b]
                .iter()
                .map(|&q| (q, self.test(q, b, l, p)))
                .collect();
            if tests.iter().any(|(_, t)| t.is_some()) && self.holds(l, b, at) {
                let (mut least, mut most) = (Vec::new(), Vec::new());
                for (q, t) in &tests {
                    let site = (*q, self.f.blocks[*q].stmts.len());
                    let (a, z) = match t {
                        Some((_, Operand::Copy(x)))
                            if !self.body.contains(q)
                                && (!self.fixed(*x) || !self.holds(*x, b, at)) =>
                        {
                            (None, None)
                        }
                        Some((op, x)) => self.says(*op, x, p, site, depth),
                        None => (None, None),
                    };
                    let (a, z) = if a.is_none() && z.is_none() && !self.sets_in(l, *q) {
                        self.known(l, p, site, depth + 1)
                    } else if a.is_none() || z.is_none() {
                        // Entered with a constant: no test left to say so.
                        let c = self.set_to(l, *q, p);
                        (a.or(c), z.or_else(|| c.map(Span::constant)))
                    } else {
                        (a, z)
                    };
                    least.push(a);
                    most.push(z);
                }
                if lo.is_none() {
                    lo = least
                        .into_iter()
                        .collect::<Option<Vec<_>>>()
                        .and_then(|v| v.into_iter().min());
                }
                if hi.is_none() {
                    hi = most.into_iter().collect::<Option<Vec<_>>>().and_then(|v| {
                        let mut v = v.into_iter();
                        let first = v.next()?;
                        v.try_fold(first, Span::join)
                    });
                }
            }
            let up = self.dom.idom(b);
            if up == b || up == usize::MAX || (lo.is_some() && hi.is_some()) {
                return (lo, hi);
            }
            b = up;
        }
    }

    /// What `l op x` says where the test at `site` held: at least, at most.
    fn says(
        &self,
        op: PrimOp,
        x: &Operand,
        p: PrimTy,
        site: (usize, usize),
        depth: u32,
    ) -> (Option<i128>, Option<Span>) {
        match op {
            PrimOp::Lt | PrimOp::Le => {
                let less = i128::from(op == PrimOp::Lt);
                let hi = self.span(x, p, site, depth + 1).and_then(|s| {
                    let c = Span::constant(-less);
                    let top = s.top - less;
                    let on = s.on.clone();
                    s.with(&c, add).map(|most| Span {
                        lo: 0,
                        most,
                        top,
                        on,
                    })
                });
                (None, hi)
            }
            _ => match x {
                Operand::Const(c) => {
                    let more = i128::from(op == PrimOp::Gt);
                    (int_val(c, p, self.pw).map(|c| c + more), None)
                }
                Operand::Copy(_) => (None, None),
            },
        }
    }

    /// `l op x` known on the edge `q -> b`.
    fn test(&self, q: usize, b: usize, l: LocalId, p: PrimTy) -> Option<(PrimOp, Operand)> {
        let bb = &self.f.blocks[q];
        let Terminator::If {
            cond: Operand::Copy(c),
            then_bb,
            else_bb,
            ..
        } = &bb.terminator
        else {
            return None;
        };
        if then_bb == else_bb {
            return None;
        }
        let holds = *then_bb == self.f.blocks[b].id;
        let at = bb
            .stmts
            .iter()
            .rposition(|s| matches!(s, Statement::Assign { target, .. } if target == c))?;
        let Statement::Assign {
            rvalue:
                RValue::BinOp {
                    op,
                    op_ty: MirTy::Prim(q),
                    lhs,
                    rhs,
                },
            ..
        } = &bb.stmts[at]
        else {
            return None;
        };
        if *q != p {
            return None;
        }
        // Neither side set since.
        let moved = |o: &Operand| {
            matches!(o, Operand::Copy(x) if bb.stmts[at + 1..]
                .iter()
                .any(|s| crate::liveness::stmt_uses(s).1 == Some(*x)))
        };
        if moved(lhs) || moved(rhs) {
            return None;
        }
        let swap = |op: PrimOp| match op {
            PrimOp::Lt => PrimOp::Gt,
            PrimOp::Le => PrimOp::Ge,
            PrimOp::Gt => PrimOp::Lt,
            PrimOp::Ge => PrimOp::Le,
            o => o,
        };
        let not = |op: PrimOp| match op {
            PrimOp::Lt => PrimOp::Ge,
            PrimOp::Le => PrimOp::Gt,
            PrimOp::Gt => PrimOp::Le,
            PrimOp::Ge => PrimOp::Lt,
            o => o,
        };
        // `l` itself, or the constant this block sets it to.
        let start = bb.stmts.iter().rev().find_map(|s| match s {
            Statement::Assign { target, rvalue } if *target == l => Some(rvalue),
            _ => None,
        });
        let is = |o: &Operand| match o {
            Operand::Copy(a) => *a == l,
            c @ Operand::Const(_) => matches!(start, Some(RValue::Use(k)) if k == c),
        };
        let (op, x) = match (lhs, rhs) {
            (a, x) if is(a) => (*op, x),
            (x, a) if is(a) => (swap(*op), x),
            _ => return None,
        };
        if !matches!(op, PrimOp::Lt | PrimOp::Le | PrimOp::Gt | PrimOp::Ge) {
            return None;
        }
        Some((if holds { op } else { not(op) }, x.clone()))
    }

    /// Whether `l`, as it is on entry to block `b`, is the same where `at`
    /// reads it, `b` on every way there.
    fn holds(&self, l: LocalId, b: usize, at: (usize, usize)) -> bool {
        let inside = self.body.contains(&b) && self.body.contains(&at.0);
        if inside && self.params.contains_key(&l) {
            return !self.defs.contains_key(&l) && self.params[&l].0 == b;
        }
        let defs = if inside { &self.defs } else { self.sets };
        let Some(ds) = defs.get(&l) else {
            return true;
        };
        for &(d, i) in ds {
            if d == at.0 && i < at.1 {
                return false;
            }
            // From after `d` to `at` without entering `b` again.
            let mut seen: HashSet<usize> = HashSet::default();
            let mut work: Vec<usize> = self.next(d);
            while let Some(x) = work.pop() {
                if x == b || inside && !self.body.contains(&x) || !seen.insert(x) {
                    continue;
                }
                if x == at.0 {
                    return false;
                }
                work.extend(self.next(x));
            }
        }
        true
    }

    /// The constant block `b` leaves in `l`.
    fn set_to(&self, l: LocalId, b: usize, p: PrimTy) -> Option<i128> {
        let last = self.f.blocks[b]
            .stmts
            .iter()
            .rev()
            .find(|s| crate::liveness::stmt_uses(s).1 == Some(l))?;
        match last {
            Statement::Assign {
                rvalue: RValue::Use(Operand::Const(c)),
                ..
            } => int_val(c, p, self.pw),
            _ => None,
        }
    }

    fn sets_in(&self, l: LocalId, b: usize) -> bool {
        self.sets
            .get(&l)
            .is_some_and(|ds| ds.iter().any(|d| d.0 == b))
    }

    fn next(&self, b: usize) -> Vec<usize> {
        succs(&self.f.blocks[b].terminator)
            .iter()
            .map(|s| self.idx[&s.0])
            .collect()
    }
}

/// What the copy of a nest does without, and what is tested for it.
struct Plan {
    header: usize,
    body: HashSet<usize>,
    limit: i128,
    bases: Vec<Base>,
    /// Sums and products that fit, and what becomes a float from below
    /// 2^63.
    plain: HashSet<(usize, usize)>,
    /// Blocks whose branch to a panic is never taken.
    straight: HashSet<usize>,
    /// Each index's most, and the length it must be below.
    below: Vec<(Most, Len)>,
    /// The locals only the nest uses: the copy has its own.
    own: Vec<LocalId>,
}

/// A length read in front: a local, or a field of an object.
#[derive(Clone, PartialEq)]
enum Len {
    Local(Operand),
    Field { ptr: Ptr, ty: MirTy, index: u32 },
}

#[derive(Clone, PartialEq)]
enum Ptr {
    Local(LocalId),
    /// Field `.1` of a struct.
    Of(LocalId, u32),
}

/// Gives the nests of `f` a copy without checks; whether any.
pub fn run(f: &mut MirFunction, pw: u32, ro: &HashSet<FunctionId>) -> bool {
    let idx = index(f);
    let pre = preds(f, &idx);
    let dom = Dom::new(f, &idx, &pre);
    let mut loops: HashMap<usize, HashSet<usize>> = HashMap::default();
    for (b, bb) in f.blocks.iter().enumerate() {
        for s in succs(&bb.terminator) {
            let h = idx[&s.0];
            if dom.dominates(h, b) {
                let body = loops.entry(h).or_insert_with(|| HashSet::from_iter([h]));
                let mut work = vec![b];
                while let Some(x) = work.pop() {
                    if body.insert(x) {
                        work.extend(pre[x].iter().copied());
                    }
                }
            }
        }
    }
    if loops.is_empty() {
        return false;
    }
    let mut all: Vec<(usize, HashSet<usize>)> = loops.into_iter().collect();
    // Outer ones first.
    all.sort_by_key(|(h, b)| (std::cmp::Reverse(b.len()), *h));
    let mut plans: Vec<Plan> = Vec::new();
    for (h, body) in &all {
        if plans.iter().any(|p| p.body.contains(h)) {
            continue;
        }
        let inner: HashSet<usize> = all
            .iter()
            .filter(|(x, b)| !all.iter().any(|(y, _)| y != x && b.contains(y)))
            .flat_map(|(_, b)| b.iter().copied())
            .collect();
        if let Some(p) = plan(f, (&idx, &pre, &dom), (*h, body), &inner, pw, ro) {
            plans.push(p);
        }
    }
    let any = !plans.is_empty();
    for p in plans {
        apply(f, &p, pw);
    }
    any
}

fn plan(
    f: &MirFunction,
    (idx, pre, dom): (&HashMap<u32, usize>, &[Vec<usize>], &Dom),
    (h, body): (usize, &HashSet<usize>),
    inner: &HashSet<usize>,
    pw: u32,
    ro: &HashSet<FunctionId>,
) -> Option<Plan> {
    let size: usize = body.iter().map(|&b| f.blocks[b].stmts.len()).sum();
    if h == 0 || !f.blocks[h].params.is_empty() || size > MAX_NEST {
        return None;
    }
    let held = held(f);
    let mut writes = Vec::new();
    let mut defs: HashMap<LocalId, Vec<(usize, usize)>> = HashMap::default();
    let mut params = HashMap::default();
    for &b in body {
        let bb = &f.blocks[b];
        if matches!(bb.terminator, Terminator::Suspend { .. }) {
            return None;
        }
        for (k, p) in bb.params.iter().enumerate() {
            params.insert(*p, (b, k));
        }
        for (i, s) in bb.stmts.iter().enumerate() {
            match alias::effect(s, ro) {
                alias::Eff::None => {}
                alias::Eff::Any => return None,
                e @ alias::Eff::Write(_) => writes.push(e),
            }
            match s {
                Statement::Assign { target, rvalue } => {
                    if matches!(rvalue, RValue::Call { .. } | RValue::CallIndirect { .. }) {
                        return None;
                    }
                    defs.entry(*target).or_default().push((b, i));
                }
                Statement::ArrayWrite { array: l, .. } | Statement::StorageDead(l) => {
                    defs.entry(*l).or_default().push((b, i));
                }
                _ => {}
            }
        }
    }
    for ds in defs.values_mut() {
        ds.sort_unstable();
    }
    let mut sets: HashMap<LocalId, Vec<(usize, usize)>> = HashMap::default();
    for (b, bb) in f.blocks.iter().enumerate() {
        for p in &bb.params {
            sets.entry(*p).or_default().push((b, 0));
        }
        for (i, s) in bb.stmts.iter().enumerate() {
            let l = match s {
                Statement::Assign { target: l, .. }
                | Statement::ArrayWrite { array: l, .. }
                | Statement::StorageDead(l) => *l,
                _ => continue,
            };
            sets.entry(l).or_default().push((b, i));
        }
    }
    let before = entered_with(f, idx, h, body, &defs);
    let fresh = alias::reach(f);
    let safe = crate::opt::licm::safe_bases(f, dom, h, idx);
    let mut blocks: Vec<usize> = body.iter().copied().collect();
    blocks.sort_unstable();
    for limit in LIMITS {
        let nest = Nest {
            f,
            idx,
            preds: pre,
            dom,
            pw,
            body: body.clone(),
            defs: defs.clone(),
            sets: &sets,
            params: params.clone(),
            held: held.clone(),
            before: before.clone(),
            limit,
            memo: std::cell::RefCell::default(),
            fuel: std::cell::Cell::new(FUEL),
        };
        let mut p = Plan {
            header: h,
            body: body.clone(),
            limit,
            bases: Vec::new(),
            plain: HashSet::default(),
            straight: HashSet::default(),
            below: Vec::new(),
            own: Vec::new(),
        };
        // Checks gone in innermost loops, and those left there.
        let (mut gone, mut kept) = (0, 0);
        let mut checks = false;
        let mut floats = Vec::new();
        for &b in &blocks {
            let bb = &f.blocks[b];
            for (i, s) in bb.stmts.iter().enumerate() {
                if let Some((x, t)) = crate::opt::range::to_float(s, pw) {
                    nest.fuel.set(FUEL);
                    let fits = (nest.span(x, t, (b, i), 0))
                        .filter(|s| s.lo >= 0 && s.top <= i128::from(i64::MAX));
                    floats.extend(fits.map(|s| ((b, i), s.on)));
                }
                let Statement::Assign {
                    rvalue:
                        RValue::BinOp {
                            op: op @ (PrimOp::Add | PrimOp::Sub | PrimOp::Mul),
                            op_ty: MirTy::Prim(t),
                            lhs,
                            rhs,
                        },
                    ..
                } = s
                else {
                    continue;
                };
                if !t.is_int() || t.bit_width(pw) > 64 {
                    continue;
                }
                nest.fuel.set(FUEL);
                let fits = int_range(*t, pw).and_then(|(lo, hi)| {
                    nest.op(*op, *t, lhs, rhs, (b, i), 0)
                        .filter(|s| s.lo >= lo && s.top <= hi)
                });
                if let Some(s) = fits {
                    p.bases = both(std::mem::take(&mut p.bases), &s.on);
                    p.plain.insert((b, i));
                    gone += usize::from(inner.contains(&b));
                    // Of a product: both halves, and a branch.
                    checks |= *op == PrimOp::Mul && t.bit_width(pw) == 64 && inner.contains(&b);
                } else {
                    kept += usize::from(inner.contains(&b));
                }
            }
            nest.fuel.set(FUEL);
            match bounds(&nest, b, &writes, &fresh, &safe) {
                Some(Some((s, len))) => {
                    p.bases = both(std::mem::take(&mut p.bases), &s.on);
                    for m in s.most {
                        if !p.below.contains(&(m.clone(), len.clone())) {
                            p.below.push((m, len.clone()));
                        }
                    }
                    p.straight.insert(b);
                    checks |= inner.contains(&b);
                    gone += usize::from(inner.contains(&b));
                }
                Some(None) => {
                    kept += usize::from(inner.contains(&b));
                }
                None => {}
            }
        }
        // Not worth a test of their own.
        for (at, on) in floats {
            if on.iter().all(|x| p.bases.contains(x)) {
                p.plain.insert(at);
            }
        }
        if p.bases.len() + p.below.len() > MAX_TESTS {
            continue;
        }
        // A bounds check is a branch and a load of the length, and keeps
        // the loop polling; a wide product costs as much.
        if (checks || gone >= 2) && gone > kept {
            p.own = own(f, body, &before);
            return Some(p);
        }
    }
    None
}

/// The scalars only the nest `body` mentions, none of them in `before`
/// (`entered_with`): a copy of the nest may hold them in others. A named
/// one stays, for a debugger.
fn own(f: &MirFunction, body: &HashSet<usize>, before: &HashSet<LocalId>) -> Vec<LocalId> {
    let held = held(f);
    let mut inside: HashSet<LocalId> = HashSet::default();
    let mut out: HashSet<LocalId> = f.params.iter().copied().collect();
    for (b, bb) in f.blocks.iter().enumerate() {
        let to = if body.contains(&b) {
            &mut inside
        } else {
            &mut out
        };
        to.extend(&bb.params);
        for s in &bb.stmts {
            let (uses, def) = crate::liveness::stmt_uses(s);
            to.extend(uses);
            to.extend(def);
        }
        to.extend(crate::liveness::term_uses(&bb.terminator));
        for s in &bb.stmts {
            if let Statement::ArrayWrite { array: l, .. } | Statement::StorageDead(l) = s {
                out.insert(*l);
            }
        }
    }
    let mut own: Vec<LocalId> = inside
        .into_iter()
        .filter(|l| {
            let d = &f.locals[l.0 as usize];
            d.name.is_none()
                && matches!(d.ty, MirTy::Prim(_) | MirTy::GcRef)
                && !(out.contains(l) || before.contains(l) || held.contains(l))
        })
        .collect();
    own.sort_unstable_by_key(|l| l.0);
    own
}

/// The locals of `defs` read in the nest `body` as they were before it.
fn entered_with(
    f: &MirFunction,
    idx: &HashMap<u32, usize>,
    h: usize,
    body: &HashSet<usize>,
    defs: &HashMap<LocalId, Vec<(usize, usize)>>,
) -> HashSet<LocalId> {
    // Each block's reads before it sets the local, and what it sets.
    let mut facts: HashMap<usize, (HashSet<LocalId>, HashSet<LocalId>)> = HashMap::default();
    for &b in body {
        let bb = &f.blocks[b];
        let (mut read, mut set) = (HashSet::default(), HashSet::default());
        for s in &bb.stmts {
            let (uses, def) = crate::liveness::stmt_uses(s);
            read.extend(
                uses.into_iter()
                    .filter(|u| defs.contains_key(u) && !set.contains(u)),
            );
            set.extend(def);
        }
        read.extend(
            crate::liveness::term_uses(&bb.terminator)
                .into_iter()
                .filter(|u| defs.contains_key(u) && !set.contains(u)),
        );
        facts.insert(b, (read, set));
    }
    loop {
        let mut changed = false;
        for &b in body {
            let more: Vec<LocalId> = succs(&f.blocks[b].terminator)
                .iter()
                .filter_map(|s| facts.get(&idx[&s.0]))
                .flat_map(|(r, _)| r.iter().copied())
                .filter(|l| !facts[&b].0.contains(l) && !facts[&b].1.contains(l))
                .collect();
            if let Some((r, _)) = facts.get_mut(&b) {
                changed |= !more.is_empty();
                r.extend(more);
            }
        }
        if !changed {
            return facts.remove(&h).map_or_default(|x| x.0);
        }
    }
}

/// The bounds check block `b` ends in, if it does: what to test in front
/// for it, if that decides it.
#[allow(clippy::option_option)]
fn bounds(
    n: &Nest<'_>,
    b: usize,
    writes: &[alias::Eff],
    fresh: &HashSet<LocalId>,
    safe: &HashSet<LocalId>,
) -> Option<Option<(Span, Len)>> {
    let bb = &n.f.blocks[b];
    let Terminator::If {
        cond: Operand::Copy(c),
        then_bb,
        else_args,
        ..
    } = &bb.terminator
    else {
        return None;
    };
    let out = &n.f.blocks[n.idx[&then_bb.0]];
    if !matches!(out.terminator, Terminator::Unreachable) || !else_args.is_empty() {
        return None;
    }
    let at = bb
        .stmts
        .iter()
        .rposition(|s| matches!(s, Statement::Assign { target, .. } if target == c))?;
    let Statement::Assign {
        rvalue:
            RValue::BinOp {
                op: PrimOp::Ge,
                op_ty: MirTy::Prim(PrimTy::Usize),
                lhs,
                rhs: Operand::Copy(len),
            },
        ..
    } = &bb.stmts[at]
    else {
        return None;
    };
    Some((|| {
        let len = if n.fixed(*len) {
            Len::Local(Operand::Copy(*len))
        } else {
            let rv = n.rvalue(n.only(*len)?)?;
            let view = alias::load(rv)?;
            if writes.iter().any(|w| alias::clobbers(w, &view, fresh)) {
                return None;
            }
            let RValue::HeapField {
                ptr: Operand::Copy(ptr),
                ty,
                index,
            } = rv
            else {
                return None;
            };
            let ptr = if n.fixed(*ptr) && safe.contains(ptr) {
                Ptr::Local(*ptr)
            } else {
                let RValue::FieldRead {
                    target: Operand::Copy(x),
                    index: k,
                    ..
                } = n.rvalue(n.only(*ptr)?)?
                else {
                    return None;
                };
                if !n.fixed(*x) || !whole(n, *x) {
                    return None;
                }
                Ptr::Of(*x, *k)
            };
            Len::Field {
                ptr,
                ty: ty.clone(),
                index: *index,
            }
        };
        let s = n.span(lhs, PrimTy::Usize, (b, at), 0)?;
        // Computed in front in 64 signed bits.
        (s.lo >= 0 && s.top < 1 << 62).then_some((s, len))
    })())
}

/// Whether `x` holds a value when the nest is entered: an argument, or a
/// call's result made on every way there, never changed.
fn whole(n: &Nest<'_>, x: LocalId) -> bool {
    let mut at = Vec::new();
    for (b, bb) in n.f.blocks.iter().enumerate() {
        if bb.params.contains(&x) {
            return false;
        }
        for s in &bb.stmts {
            match s {
                Statement::Assign { target, rvalue } if *target == x => {
                    at.push((b, matches!(rvalue, RValue::Call { .. })));
                }
                Statement::ArrayWrite { array: l, .. } | Statement::StorageDead(l) if *l == x => {
                    return false;
                }
                _ => {}
            }
        }
    }
    let head = *n
        .body
        .iter()
        .find(|b| n.body.iter().all(|x| n.dom.dominates(**b, *x)))
        .expect("a loop has a header");
    match at[..] {
        [] => n.f.params.contains(&x),
        [(b, call)] => call && !n.f.params.contains(&x) && n.dom.dominates(b, head),
        _ => false,
    }
}

struct Front<'a> {
    f: &'a mut MirFunction,
    stmts: Vec<Statement>,
    conds: Vec<LocalId>,
    made: Vec<(Base, Operand)>,
}

const WORD: PrimTy = PrimTy::I64;

const fn word(value: i128) -> Operand {
    Operand::Const(ConstVal::Int { value, ty: WORD })
}

impl Front<'_> {
    fn local(&mut self, ty: MirTy) -> LocalId {
        let id = LocalId(u32::try_from(self.f.locals.len()).expect("a local"));
        self.f.locals.push(LocalDecl { id, name: None, ty });
        id
    }

    fn set(&mut self, ty: MirTy, rvalue: RValue) -> Operand {
        let target = self.local(ty);
        self.stmts.push(Statement::Assign { target, rvalue });
        Operand::Copy(target)
    }

    fn op(&mut self, op: PrimOp, lhs: Operand, rhs: Operand) -> Operand {
        let op_ty = MirTy::Prim(WORD);
        self.set(
            op_ty.clone(),
            RValue::BinOp {
                op,
                op_ty,
                lhs,
                rhs,
            },
        )
    }

    fn cond(&mut self, op: PrimOp, ty: PrimTy, lhs: Operand, rhs: Operand) {
        let c = self.local(MirTy::Prim(PrimTy::Bool));
        self.stmts.push(Statement::Assign {
            target: c,
            rvalue: RValue::BinOp {
                op,
                op_ty: MirTy::Prim(ty),
                lhs,
                rhs,
            },
        });
        self.conds.push(c);
    }

    fn widen(&mut self, o: Operand, p: PrimTy) -> Operand {
        if p == WORD {
            return o;
        }
        self.set(
            MirTy::Prim(WORD),
            RValue::Cast {
                source: o,
                from_ty: MirTy::Prim(p),
                to_ty: MirTy::Prim(WORD),
            },
        )
    }

    fn most(&mut self, m: &Most) -> Operand {
        match m {
            Most::Const(c) => word(*c),
            Most::Of(b) => self
                .made
                .iter()
                .find(|(x, _)| x == b)
                .map(|(_, o)| o.clone())
                .expect("a value read in front"),
            Most::Add(a, b) => {
                let (a, b) = (self.most(a), self.most(b));
                self.op(PrimOp::WrappingAdd, a, b)
            }
            Most::Mul(a, b) => {
                let (a, b) = (self.most(a), self.most(b));
                self.op(PrimOp::WrappingMul, a, b)
            }
            Most::Div(a, c) => {
                let a = self.most(a);
                self.op(PrimOp::Div, a, word(*c))
            }
        }
    }
}

fn apply(f: &mut MirFunction, p: &Plan, pw: u32) {
    let own: HashMap<LocalId, LocalId> = p
        .own
        .iter()
        .map(|&l| {
            let id = LocalId(u32::try_from(f.locals.len()).expect("a local"));
            let ty = f.locals[l.0 as usize].ty.clone();
            f.locals.push(LocalDecl { id, name: None, ty });
            (l, id)
        })
        .collect();
    let rename = |l: &mut LocalId| {
        if let Some(n) = own.get(l) {
            *l = *n;
        }
    };
    let header = f.blocks[p.header].id;
    let mut next = f.blocks.iter().map(|b| b.id.0 + 1).max().unwrap_or(0);
    let mut blocks: Vec<usize> = p.body.iter().copied().collect();
    blocks.sort_unstable();
    let map: HashMap<u32, u32> = blocks
        .iter()
        .map(|&b| {
            next += 1;
            (f.blocks[b].id.0, next - 1)
        })
        .collect();
    // The copy, without the checks.
    let mut copy: Vec<BasicBlock> = Vec::new();
    for &b in &blocks {
        let mut bb = f.blocks[b].clone();
        bb.id = BlockId(map[&bb.id.0]);
        for (i, s) in bb.stmts.iter_mut().enumerate() {
            if p.plain.contains(&(b, i)) {
                crate::opt::range::as_signed(s);
            }
            if let Statement::Assign {
                rvalue: RValue::BinOp { op, .. },
                ..
            } = s
                && p.plain.contains(&(b, i))
            {
                *op = match op {
                    PrimOp::Add => PrimOp::WrappingAdd,
                    PrimOp::Sub => PrimOp::WrappingSub,
                    _ => PrimOp::WrappingMul,
                };
            }
        }
        if p.straight.contains(&b)
            && let Terminator::If {
                else_bb, else_args, ..
            } = &bb.terminator
        {
            bb.terminator = Terminator::Goto {
                target: *else_bb,
                args: else_args.clone(),
            };
        }
        for s in crate::opt::succs_mut(&mut bb.terminator) {
            if let Some(n) = map.get(&s.0) {
                *s = BlockId(*n);
            }
        }
        bb.params.iter_mut().for_each(rename);
        let op = &mut |o: &mut Operand| {
            if let Operand::Copy(l) = o {
                rename(l);
            }
        };
        for s in &mut bb.stmts {
            crate::opt::rename_reads(s, |l| own.get(&l).copied());
            if let Statement::Assign { target, .. } = s {
                rename(target);
            }
        }
        crate::opt::term_ops_mut(&mut bb.terminator, op);
        copy.push(bb);
    }
    // The test in front.
    let made: Vec<(Base, Option<RValue>)> = p
        .bases
        .iter()
        .map(|b| {
            let rv = match b {
                Base::Local(..) => None,
                Base::Made(at, i, _) => match &f.blocks[*at].stmts[*i] {
                    Statement::Assign { rvalue, .. } => Some(rvalue.clone()),
                    _ => unreachable!("an assignment"),
                },
            };
            (b.clone(), rv)
        })
        .collect();
    let mut g = Front {
        f,
        stmts: Vec::new(),
        conds: Vec::new(),
        made: Vec::new(),
    };
    for (b, rv) in made {
        let (o, ty) = match (&b, rv) {
            (Base::Local(l, ty), _) => (Operand::Copy(*l), *ty),
            (Base::Made(_, _, ty), Some(rv)) => (g.set(MirTy::Prim(*ty), rv), *ty),
            (Base::Made(..), None) => unreachable!("computed in front"),
        };
        let small = int_range(ty, pw).is_some_and(|(lo, hi)| lo == 0 && hi < p.limit);
        let o = g.widen(o, ty);
        if !small {
            // As unsigned: below the limit, and not below zero.
            g.cond(PrimOp::Lt, WORD, o.clone(), word(p.limit));
            g.cond(PrimOp::Ge, WORD, o.clone(), word(0));
        }
        g.made.push((b, o));
    }
    let mut lens: Vec<(Len, Operand)> = Vec::new();
    for (m, len) in &p.below {
        let known = lens.iter().find(|(l, _)| l == len).map(|(_, o)| o.clone());
        let l = known.unwrap_or_else(|| {
            let o = match len {
                Len::Local(o) => o.clone(),
                Len::Field { ptr, ty, index } => {
                    let ptr = match ptr {
                        Ptr::Local(l) => Operand::Copy(*l),
                        Ptr::Of(x, k) => g.set(
                            MirTy::GcRef,
                            RValue::FieldRead {
                                target: Operand::Copy(*x),
                                field_ty: MirTy::GcRef,
                                index: *k,
                            },
                        ),
                    };
                    g.set(
                        MirTy::Prim(PrimTy::Usize),
                        RValue::HeapField {
                            ptr,
                            ty: ty.clone(),
                            index: *index,
                        },
                    )
                }
            };
            let o = g.widen(o, PrimTy::Usize);
            lens.push((len.clone(), o.clone()));
            o
        });
        let m = g.most(m);
        g.cond(PrimOp::Lt, WORD, m, l);
    }
    let (mut stmts, conds) = (g.stmts, g.conds);
    let mut all: Option<Operand> = None;
    for c in conds {
        let c = Operand::Copy(c);
        all = Some(match all {
            None => c,
            Some(a) => {
                let id = LocalId(u32::try_from(f.locals.len()).expect("a local"));
                f.locals.push(LocalDecl {
                    id,
                    name: None,
                    ty: MirTy::Prim(PrimTy::Bool),
                });
                stmts.push(Statement::Assign {
                    target: id,
                    rvalue: RValue::BinOp {
                        op: PrimOp::LogicalAnd,
                        op_ty: MirTy::Prim(PrimTy::Bool),
                        lhs: a,
                        rhs: c,
                    },
                });
                Operand::Copy(id)
            }
        });
    }
    let fast = BlockId(map[&header.0]);
    let front = BlockId(next);
    for (b, bb) in f.blocks.iter_mut().enumerate() {
        if !p.body.contains(&b) {
            crate::rotate::retarget(&mut bb.terminator, header.0, front.0);
        }
    }
    let strips: Vec<u32> = f
        .strips
        .iter()
        .filter_map(|s| map.get(s).copied())
        .collect();
    f.strips.extend(strips);
    f.blocks.push(BasicBlock {
        id: front,
        params: Vec::new(),
        stmts,
        terminator: match all {
            Some(cond) => Terminator::If {
                cond,
                then_bb: fast,
                then_args: Vec::new(),
                else_bb: header,
                else_args: Vec::new(),
            },
            None => Terminator::Goto {
                target: fast,
                args: Vec::new(),
            },
        },
    });
    f.blocks.extend(copy);
}
