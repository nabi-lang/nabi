//! Chains of tests on one integer as one decision, above `-O0`. MIR
//! branches two ways, so a `match` on an integer or a tag is a block per
//! arm, each comparing and going on to the next. Here the blocks that
//! only test the integer are run at compile time for each of its values
//! (or for each range between the constants it is compared with): every
//! value then has the block the chain ends at. The values are searched
//! by halves, a dense part of them through a table of jumps.
//!
//! The tests may be anything computed from the integer alone: `==`,
//! ranges, `|`, a bit pattern's `x & mask == bits`. A value a test
//! computes that later blocks read is computed after the jump, on the
//! ways that passed the test.

use crate::lir::{Bin, Cc, Conv, Inst, K, Label, V};
#[allow(clippy::wildcard_imports)]
use crate::lower::*;
use nabic_ir_common::{BlockId, PrimOp};

/// What `FnLower::terminator` jumps by instead of a block's branch, and
/// the blocks no longer reached.
#[derive(Default)]
pub struct Plan {
    pub heads: HashMap<u32, Switch>,
    pub gone: HashSet<u32>,
}

#[derive(Clone)]
pub struct Switch {
    /// The integer tested.
    x: LocalId,
    signed: bool,
    /// `(first value, outcome)`, in order; a range ends where the next
    /// starts, the last at `max`.
    ranges: Vec<(i128, usize)>,
    max: i128,
    outs: Vec<Out>,
}

/// Where a value goes: the block, its arguments, the roots that end on
/// the way, and the statements there that later blocks need, by block
/// position and index.
#[derive(Clone, PartialEq)]
struct Out {
    to: BlockId,
    args: Vec<Operand>,
    clear: Vec<LocalId>,
    made: Vec<(usize, usize)>,
}

/// What a decision looks at, its blocks, where its ranges start, and the
/// values it can have.
type Chain = (LocalId, Vec<usize>, Vec<i128>, (i128, i128));

impl Out {
    /// Nothing but a jump.
    const fn bare(&self) -> bool {
        self.args.is_empty() && self.clear.is_empty() && self.made.is_empty()
    }
}

/// Fewer tests are left as they are.
const MIN_TESTS: usize = 4;
/// The most blocks of a chain taken at once.
const MAX_TESTS: usize = 512;
/// The most values run one by one.
const MAX_DOMAIN: i128 = 1024;
/// Fewer ranges are compared: a jump to one of many places is harder to
/// predict than a few branches.
const MIN_TABLE: i128 = 10;
/// Values that go one way, found by comparing before any table.
const WIDE: i128 = 16;
/// A table this small needs no density.
const SMALL: i128 = 64;

/// `v` as a value of type `p`.
fn wrap(v: i128, p: PrimTy, pw: u32) -> i128 {
    if p == PrimTy::Bool {
        return v & 1;
    }
    let s = 128 - p.bit_width(pw);
    if p.is_signed_int() {
        (v << s) >> s
    } else {
        ((v as u128) << s >> s) as i128
    }
}

const fn whole(t: &MirTy) -> Option<PrimTy> {
    match t {
        MirTy::Prim(p)
            if p.is_signed_int()
                || p.is_unsigned_int()
                || matches!(p, PrimTy::Bool | PrimTy::Char) =>
        {
            Some(*p)
        }
        _ => None,
    }
}

fn constant(o: &Operand) -> Option<i128> {
    match o {
        Operand::Const(ConstVal::Int { value, .. }) => Some(*value),
        Operand::Const(ConstVal::UInt { value, .. }) => i128::try_from(*value).ok(),
        Operand::Const(ConstVal::Bool(b)) => Some(i128::from(*b)),
        Operand::Const(ConstVal::Char(c)) => Some(i128::from(*c)),
        _ => None,
    }
}

const fn compares(op: PrimOp) -> bool {
    matches!(
        op,
        PrimOp::Eq | PrimOp::Ne | PrimOp::Lt | PrimOp::Le | PrimOp::Gt | PrimOp::Ge
    )
}

struct Finder<'a> {
    f: &'a MirFunction,
    pw: u32,
    /// Integers assigned once, by something computed from others with no
    /// effect.
    pure: HashMap<LocalId, &'a RValue>,
    at: HashMap<u32, usize>,
    /// The blocks reading each local.
    readers: HashMap<LocalId, Vec<usize>>,
    /// Blocks that only compute such integers and branch.
    plain: Vec<bool>,
}

impl<'a> Finder<'a> {
    fn new(f: &'a MirFunction, pw: u32, fixed: &dyn Fn(u32) -> bool) -> Self {
        let addressed = nabic_mir::addressed(f);
        let mut defs: HashMap<LocalId, (u32, Option<&RValue>)> = HashMap::default();
        for p in f
            .params
            .iter()
            .chain(f.blocks.iter().flat_map(|b| &b.params))
        {
            defs.insert(*p, (2, None));
        }
        let mut readers: HashMap<LocalId, Vec<usize>> = HashMap::default();
        for (n, b) in f.blocks.iter().enumerate() {
            for s in &b.stmts {
                match s {
                    Statement::Assign { target, rvalue } => {
                        let d = defs.entry(*target).or_insert((0, None));
                        *d = (d.0 + 1, Some(rvalue));
                    }
                    Statement::ArrayWrite { array, .. } => {
                        defs.insert(*array, (2, None));
                    }
                    _ => {}
                }
                nabic_mir::stmt_reads(s, &mut |l| readers.entry(l).or_default().push(n));
            }
            nabic_mir::term_reads(&b.terminator, &mut |l| {
                readers.entry(l).or_default().push(n);
            });
        }
        let pure = defs
            .into_iter()
            .filter_map(|(l, (n, rv))| {
                let rv = rv?;
                let int = whole(&f.locals[l.0 as usize].ty).is_some();
                (n == 1 && int && !addressed.contains(&l) && effect_free(rv, pw)).then_some((l, rv))
            })
            .collect::<HashMap<_, _>>();
        let plain = f
            .blocks
            .iter()
            .map(|b| {
                b.params.is_empty()
                    && !fixed(b.id.0)
                    && matches!(b.terminator, Terminator::If { .. })
                    && b.stmts.iter().all(|s| match s {
                        Statement::Loc(..) => true,
                        Statement::Assign { target, .. } => pure.contains_key(target),
                        _ => false,
                    })
            })
            .collect();
        Self {
            f,
            pw,
            pure,
            at: f
                .blocks
                .iter()
                .enumerate()
                .map(|(n, b)| (b.id.0, n))
                .collect(),
            readers,
            plain,
        }
    }

    fn cond(&self, b: usize) -> Option<LocalId> {
        match &self.f.blocks[b].terminator {
            Terminator::If {
                cond: Operand::Copy(l),
                ..
            } => Some(*l),
            _ => None,
        }
    }

    /// `l` and everything it is computed from, nearest first.
    fn sources(&self, l: LocalId, out: &mut Vec<LocalId>) {
        if out.contains(&l) || out.len() > 12 {
            return;
        }
        out.push(l);
        if let Some(rv) = self.pure.get(&l) {
            each(rv, &mut |o| {
                if let Operand::Copy(s) = o {
                    self.sources(*s, out);
                }
            });
        }
    }

    /// The values `l` can hold.
    fn domain(&self, l: LocalId, depth: u32) -> Option<(i128, i128)> {
        let p = whole(&self.f.locals[l.0 as usize].ty)?;
        let w = p.bit_width(self.pw);
        let all = if p == PrimTy::Bool {
            (0, 1)
        } else if p.is_signed_int() {
            (-(1i128 << (w - 1)), (1i128 << (w - 1)) - 1)
        } else {
            (0, (1i128 << w) - 1)
        };
        let src = |o: &Operand| match o {
            Operand::Copy(s) if depth < 6 => self.domain(*s, depth + 1),
            _ => None,
        };
        let got = match self.pure.get(&l) {
            Some(RValue::BinOp {
                op: PrimOp::BitAnd,
                lhs,
                rhs,
                ..
            }) => [lhs, rhs]
                .into_iter()
                .find_map(constant)
                .filter(|c| *c >= 0)
                .map(|c| (0, c)),
            Some(RValue::BinOp {
                op: PrimOp::Shr,
                lhs,
                rhs,
                ..
            }) => match (src(lhs), constant(rhs)) {
                (Some((lo, hi)), Some(n)) if lo >= 0 => Some((lo >> n, hi >> n)),
                _ => None,
            },
            Some(RValue::Use(s) | RValue::Cast { source: s, .. }) => {
                src(s).filter(|d| d.0 >= all.0 && d.1 <= all.1)
            }
            _ => None,
        };
        Some(got.filter(|d| d.1 <= all.1).unwrap_or(all))
    }

    /// `l` when `x` is `v`.
    fn eval(&self, l: LocalId, x: LocalId, v: i128) -> Option<i128> {
        if l == x {
            return Some(v);
        }
        let rv = self.pure.get(&l)?;
        let o = |o: &Operand| match o {
            Operand::Copy(s) => self.eval(*s, x, v),
            c @ Operand::Const(_) => constant(c),
        };
        let to = whole(&self.f.locals[l.0 as usize].ty)?;
        let r = match rv {
            RValue::Use(s) => o(s)?,
            RValue::Cast {
                source, to_ty: t, ..
            } => {
                let a = o(source)?;
                match whole(t)? {
                    PrimTy::Bool => i128::from(a != 0),
                    _ => a,
                }
            }
            RValue::UnaryOp {
                op: PrimOp::LogicalNot,
                operand,
                ..
            } => i128::from(o(operand)? == 0),
            RValue::UnaryOp { operand, .. } => !o(operand)?,
            RValue::BinOp {
                op,
                op_ty,
                lhs,
                rhs,
            } => {
                let p = whole(op_ty)?;
                let (a, b) = (wrap(o(lhs)?, p, self.pw), wrap(o(rhs)?, p, self.pw));
                match op {
                    PrimOp::BitAnd | PrimOp::LogicalAnd => a & b,
                    PrimOp::BitOr | PrimOp::LogicalOr => a | b,
                    PrimOp::BitXor => a ^ b,
                    PrimOp::Shl => a << b,
                    PrimOp::Shr => a >> b,
                    PrimOp::WrappingAdd => a + b,
                    PrimOp::WrappingSub => a - b,
                    PrimOp::Eq => i128::from(a == b),
                    PrimOp::Ne => i128::from(a != b),
                    PrimOp::Lt => i128::from(a < b),
                    PrimOp::Le => i128::from(a <= b),
                    PrimOp::Gt => i128::from(a > b),
                    PrimOp::Ge => i128::from(a >= b),
                    _ => return None,
                }
            }
            _ => return None,
        };
        Some(wrap(r, to, self.pw))
    }

    /// Whether `l` is computed from `x` alone; with `cuts`, only by
    /// comparing it with constants, after which its value may change: they
    /// go to `cuts`.
    fn only(&self, l: LocalId, x: LocalId, cuts: &mut Option<Vec<i128>>) -> bool {
        if l == x {
            return cuts.is_none();
        }
        let Some(rv) = self.pure.get(&l) else {
            return false;
        };
        if let (Some(cs), RValue::BinOp { op, lhs, rhs, .. }) = (&mut *cuts, rv)
            && compares(*op)
        {
            let c = match (lhs, rhs) {
                (Operand::Copy(y), c) | (c, Operand::Copy(y)) if *y == x => constant(c),
                _ => None,
            };
            cs.extend(c.into_iter().flat_map(|c| [c, c + 1]));
            return c.is_some();
        }
        if cuts.is_some()
            && !matches!(
                rv,
                RValue::Use(_)
                    | RValue::UnaryOp {
                        op: PrimOp::LogicalNot,
                        ..
                    }
                    | RValue::BinOp {
                        op: PrimOp::LogicalAnd | PrimOp::LogicalOr,
                        ..
                    }
            )
        {
            return false;
        }
        let mut ok = true;
        each(rv, &mut |o| {
            if let Operand::Copy(s) = o {
                ok = ok && self.only(*s, x, cuts);
            }
        });
        ok
    }

    /// Whether block `n` computes what more than tests read: where an arm
    /// of its own starts.
    fn makes(&self, n: usize) -> bool {
        self.f.blocks[n].stmts.iter().any(|s| {
            matches!(s, Statement::Assign { target, .. }
                if self.readers.get(target).is_some_and(|r| r.iter().any(|b| !self.plain[*b])))
        })
    }

    /// The chain from block `h` testing `x`: its other blocks, and the
    /// values it changes at.
    fn chain(&self, h: usize, x: LocalId, small: bool) -> Option<(Vec<usize>, Vec<i128>)> {
        let mut cuts = (!small).then(Vec::new);
        if !self.only(self.cond(h)?, x, &mut cuts) {
            return None;
        }
        let (mut blocks, mut seen) = (Vec::new(), HashSet::default());
        seen.insert(h);
        let mut next = vec![h];
        while let Some(b) = next.pop() {
            for s in nabic_mir::succs(&self.f.blocks[b]).into_iter().rev() {
                let n = self.at[&s];
                if blocks.len() >= MAX_TESTS || !self.plain[n] || self.makes(n) || !seen.insert(n) {
                    continue;
                }
                let kept = cuts.as_ref().map_or(0, Vec::len);
                if self.cond(n).is_some_and(|c| self.only(c, x, &mut cuts)) {
                    blocks.push(n);
                    next.push(n);
                } else if let Some(c) = &mut cuts {
                    c.truncate(kept);
                }
            }
        }
        Some((blocks, cuts.unwrap_or_default()))
    }

    /// Where the chain of `h` and `blocks` takes `v`.
    fn run(
        &self,
        h: usize,
        blocks: &HashSet<usize>,
        x: LocalId,
        v: i128,
        deaths: &nabic_mir::Deaths,
        need: &[(usize, usize)],
    ) -> Option<Out> {
        let mut passed: Vec<usize> = Vec::new();
        let mut clear: Vec<LocalId> = Vec::new();
        let mut b = h;
        for _ in 0..=blocks.len() {
            let Terminator::If {
                then_bb,
                then_args,
                else_bb,
                else_args,
                ..
            } = &self.f.blocks[b].terminator
            else {
                return None;
            };
            let (to, args) = if self.eval(self.cond(b)?, x, v)? != 0 {
                (then_bb, then_args)
            } else {
                (else_bb, else_args)
            };
            let n = self.at[&to.0];
            if !blocks.contains(&n) {
                return Some(Out {
                    to: *to,
                    args: args.clone(),
                    clear,
                    made: need
                        .iter()
                        .copied()
                        .filter(|n| passed.contains(&n.0))
                        .collect(),
                });
            }
            clear.extend(deaths.on_entry.get(n).into_iter().flatten());
            passed.push(n);
            b = n;
        }
        None
    }

    /// The statements of `blocks` other blocks read a result of.
    fn needed(&self, blocks: &[usize], set: &HashSet<usize>) -> Vec<(usize, usize)> {
        let mut need: HashSet<LocalId> = HashSet::default();
        let all: Vec<(usize, usize, LocalId, &RValue)> = blocks
            .iter()
            .flat_map(|&b| {
                self.f.blocks[b]
                    .stmts
                    .iter()
                    .enumerate()
                    .filter_map(move |(i, s)| match s {
                        Statement::Assign { target, rvalue } => Some((b, i, *target, rvalue)),
                        _ => None,
                    })
            })
            .collect();
        let mut out = Vec::new();
        for &(b, i, l, rv) in all.iter().rev() {
            let read = need.contains(&l)
                || self
                    .readers
                    .get(&l)
                    .is_some_and(|r| r.iter().any(|n| !set.contains(n)));
            // An edge out of the chain passing it is a reader in it.
            let passed = blocks.iter().any(|&n| {
                matches!(&self.f.blocks[n].terminator, Terminator::If { then_args, else_args, .. }
                    if then_args.iter().chain(else_args).any(|a| *a == Operand::Copy(l)))
            });
            if read || passed {
                each(rv, &mut |o| {
                    if let Operand::Copy(s) = o {
                        need.insert(*s);
                    }
                });
                out.push((b, i));
            }
        }
        out.reverse();
        out
    }

    /// The decision block `h` starts, if a long one.
    fn switch(&self, h: usize, deaths: &nabic_mir::Deaths) -> Option<(Switch, usize)> {
        let mut from = Vec::new();
        self.sources(self.cond(h)?, &mut from);
        let mut best = None::<Chain>;
        for &x in from.iter().skip(1).rev() {
            let Some(d) = self.domain(x, 0) else { continue };
            let small = d.1 - d.0 < MAX_DOMAIN;
            let Some((blocks, cuts)) = self.chain(h, x, small) else {
                continue;
            };
            if blocks.len() + 1 >= MIN_TESTS
                // The nearest of two that do: it has fewer ranges.
                && best.as_ref().is_none_or(|b| blocks.len() >= b.1.len())
            {
                best = Some((x, blocks, cuts, d));
            }
        }
        let (x, blocks, mut cuts, (lo, hi)) = best?;
        if hi - lo < MAX_DOMAIN {
            cuts = (lo..=hi).collect();
        } else {
            cuts.push(lo);
            cuts.retain(|c| (lo..=hi).contains(c));
            cuts.sort_unstable();
            cuts.dedup();
        }
        let set: HashSet<usize> = blocks.iter().copied().collect();
        let need = self.needed(&blocks, &set);
        let mut outs: Vec<Out> = Vec::new();
        let mut ranges: Vec<(i128, usize)> = Vec::new();
        for v in cuts {
            let o = self.run(h, &set, x, v, deaths, &need)?;
            let n = outs.iter().position(|y| *y == o).unwrap_or_else(|| {
                outs.push(o);
                outs.len() - 1
            });
            if ranges.last().is_none_or(|r| r.1 != n) {
                ranges.push((v, n));
            }
        }
        if ranges.len() < 4 || (outs.len() < 4 && ranges.len() < 8) {
            return None;
        }
        if outs.iter().any(|o| o.made.len() > 8) {
            return None;
        }
        let signed = whole(&self.f.locals[x.0 as usize].ty)?.is_signed_int();
        Some((
            Switch {
                x,
                signed,
                ranges,
                max: hi,
                outs,
            },
            blocks.len(),
        ))
    }
}

/// `g` on each operand of an effect-free `rv`.
fn each(rv: &RValue, g: &mut dyn FnMut(&Operand)) {
    match rv {
        RValue::Use(o) | RValue::Cast { source: o, .. } | RValue::UnaryOp { operand: o, .. } => {
            g(o);
        }
        RValue::BinOp { lhs, rhs, .. } => {
            g(lhs);
            g(rhs);
        }
        _ => {}
    }
}

/// Whether `rv` computes an integer from integers and cannot panic.
fn effect_free(rv: &RValue, pw: u32) -> bool {
    match rv {
        RValue::Use(_) => true,
        RValue::Cast { from_ty, to_ty, .. } => whole(from_ty).is_some() && whole(to_ty).is_some(),
        RValue::UnaryOp { op, op_ty, .. } => {
            matches!(op, PrimOp::LogicalNot | PrimOp::Not) && whole(op_ty).is_some()
        }
        RValue::BinOp { op, op_ty, rhs, .. } => whole(op_ty).is_some_and(|p| match op {
            PrimOp::Shl | PrimOp::Shr => {
                constant(rhs).is_some_and(|n| (0..i128::from(p.bit_width(pw))).contains(&n))
            }
            _ => {
                compares(*op)
                    || matches!(
                        op,
                        PrimOp::BitAnd
                            | PrimOp::BitOr
                            | PrimOp::BitXor
                            | PrimOp::LogicalAnd
                            | PrimOp::LogicalOr
                            | PrimOp::WrappingAdd
                            | PrimOp::WrappingSub
                    )
            }
        }),
        _ => false,
    }
}

/// The long chains of tests in `f`; `fixed` blocks start none and stay.
pub fn plan(
    f: &MirFunction,
    pw: u32,
    deaths: &nabic_mir::Deaths,
    fixed: &dyn Fn(u32) -> bool,
) -> Plan {
    let mut out = Plan::default();
    let tests = f
        .blocks
        .iter()
        .filter(|b| matches!(b.terminator, Terminator::If { .. }))
        .count();
    if tests < MIN_TESTS {
        return out;
    }
    let g = Finder::new(f, pw, fixed);
    if g.plain.iter().filter(|p| **p).count() + 1 < MIN_TESTS {
        return out;
    }
    // Blocks as they are reached, each chain passed over.
    let mut seen: HashSet<u32> = HashSet::default();
    let mut next = vec![f.blocks[0].id.0];
    while let Some(b) = next.pop() {
        if !seen.insert(b) {
            continue;
        }
        let n = g.at[&b];
        if !fixed(b)
            && let Some((s, _)) = g.switch(n, deaths)
        {
            next.extend(s.outs.iter().rev().map(|o| o.to.0));
            out.heads.insert(b, s);
            continue;
        }
        next.extend(nabic_mir::succs(&f.blocks[n]).into_iter().rev());
    }
    if !out.heads.is_empty() {
        out.gone = f
            .blocks
            .iter()
            .map(|b| b.id.0)
            .filter(|b| !seen.contains(b))
            .collect();
    }
    out
}

/// One decision being emitted.
struct Search<'a> {
    s: &'a Switch,
    v: V,
    k: K,
    labels: Vec<Label>,
    tables: bool,
}

impl Search<'_> {
    /// The last value of range `n`.
    fn last(&self, n: usize) -> i128 {
        self.s.ranges.get(n + 1).map_or(self.s.max, |r| r.0 - 1)
    }

    fn label(&self, n: usize) -> Label {
        self.labels[self.s.ranges[n].1]
    }

    /// Of ranges `a..b`, too many to be compared, one that holds many of
    /// the values. Two branches find it and are foreseen better than one
    /// jump to any of the places.
    fn wide(&self, a: usize, b: usize) -> Option<usize> {
        let len = |n: usize| self.last(n) - self.s.ranges[n].0 + 1;
        let all = self.last(b - 1) - self.s.ranges[a].0 + 1;
        if ((b - a) as i128) < MIN_TABLE || all > MAX_DOMAIN {
            return None;
        }
        (a..b)
            .max_by_key(|&n| (len(n), std::cmp::Reverse(n)))
            .filter(|&n| len(n) >= WIDE && len(n) * 8 >= all)
    }
}

impl FnLower<'_, '_> {
    /// Jump by `s` instead of through its chain of tests.
    pub(crate) fn switch(&mut self, s: &Switch) {
        let f = self.f;
        let ty = self.local_ty(s.x);
        let (v, k) = self.scalar(&Operand::Copy(s.x), &ty);
        let labels = s
            .outs
            .iter()
            .map(|o| {
                if o.bare() {
                    self.block_label[&o.to.0]
                } else {
                    self.label()
                }
            })
            .collect::<Vec<_>>();
        let g = Search {
            s,
            v,
            k,
            labels,
            tables: matches!(self.c.t.arch.as_str(), "aarch64" | "x86_64" | "wasm32"),
        };
        self.search(&g, 0, s.ranges.len());
        for (o, &l) in s.outs.iter().zip(&g.labels) {
            if !o.bare() {
                self.push(Inst::Label(l));
                for &(b, i) in &o.made {
                    self.plain(b, i, &f.blocks[b].stmts[i]);
                }
                for &d in &o.clear {
                    self.clear(d);
                }
                self.edge(o.to.0, &o.args);
            }
        }
    }

    /// Branch to `t` when the value is `cc` `c`, else go on.
    fn test(&mut self, g: &Search<'_>, cc: Cc, c: i128, t: Label) {
        let dst = self.tmp_k(K::I8);
        self.push(Inst::Cmp {
            cc,
            k: g.k,
            signed: g.s.signed,
            dst,
            a: g.v,
            b: V::I(c as i64),
        });
        let on = self.label();
        self.push(Inst::Br {
            c: V::M(dst),
            t,
            f: on,
        });
        self.push(Inst::Label(on));
    }

    /// Among ranges `a..b`, one of which holds the value.
    fn search(&mut self, g: &Search<'_>, a: usize, b: usize) {
        let r = &g.s.ranges;
        if b - a == 1 {
            self.push(Inst::Jmp(g.label(a)));
            return;
        }
        if g.tables {
            if let Some(n) = g.wide(a, b) {
                self.around(g, a, b, n);
                return;
            }
            if self.table(g, a, b) {
                return;
            }
        }
        // One value apart from the same outcome around it.
        if b - a == 3 && g.label(a) == g.label(a + 2) && g.last(a + 1) == r[a + 1].0 {
            self.test(g, Cc::Eq, r[a + 1].0, g.label(a + 1));
            self.push(Inst::Jmp(g.label(a)));
            return;
        }
        let mid = a + (b - a) / 2;
        if mid - a == 1 {
            self.test(g, Cc::Lt, r[mid].0, g.label(a));
            self.search(g, mid, b);
            return;
        }
        let low = self.label();
        self.test(g, Cc::Lt, r[mid].0, low);
        self.search(g, mid, b);
        self.push(Inst::Label(low));
        self.search(g, a, mid);
    }

    /// Ranges `a..b`, range `n` of them by comparisons.
    fn around(&mut self, g: &Search<'_>, a: usize, b: usize, n: usize) {
        let first = |n: usize| g.s.ranges[n].0;
        let low = self.label();
        if n > a {
            self.test(g, Cc::Lt, first(n), low);
        }
        if n + 1 < b {
            self.test(g, Cc::Lt, first(n + 1), g.label(n));
            self.search(g, n + 1, b);
        } else {
            self.push(Inst::Jmp(g.label(n)));
        }
        if n > a {
            self.push(Inst::Label(low));
            self.search(g, a, n);
        }
    }

    /// Ranges `a..b` through a table, when dense enough. The outer two go
    /// by a comparison unless they are short.
    fn table(&mut self, g: &Search<'_>, a: usize, b: usize) -> bool {
        let r = &g.s.ranges;
        let n = (b - a) as i128;
        let size = |x: usize, y: usize| g.last(y - 1) - r[x].0 + 1;
        let fits =
            |sz: i128, n: i128| n >= MIN_TABLE && (sz <= SMALL || sz <= 10 * n) && sz <= 4096;
        // The range of all of `x`'s values needs no check.
        let all =
            a == 0 && b == r.len() && n >= MIN_TABLE && (size(a, b) <= 256 || fits(size(a, b), n));
        let (x, y) = if all { (a, b) } else { (a + 1, b - 1) };
        if y <= x || (!all && !fits(size(x, y), n)) {
            return false;
        }
        let (base, sz) = (r[x].0, size(x, y));
        if !all && g.label(a) != g.label(b - 1) {
            self.test(g, Cc::Lt, base, g.label(a));
        }
        let wide = |k: K| if k.size() < 4 { K::I32 } else { k };
        let k = wide(g.k);
        let mut v = g.v;
        if k != g.k {
            let d = self.tmp_k(k);
            self.push(Inst::Conv {
                conv: Conv::Int { signed: g.s.signed },
                from: g.k,
                to: k,
                dst: d,
                a: v,
            });
            v = V::M(d);
        }
        if base != 0 {
            let d = self.tmp_k(k);
            self.push(Inst::Bin {
                op: Bin::Sub,
                k,
                signed: false,
                dst: d,
                a: v,
                b: V::I(base as i64),
            });
            v = V::M(d);
        }
        if !all {
            let dst = self.tmp_k(K::I8);
            self.push(Inst::Cmp {
                cc: Cc::Ge,
                k,
                signed: false,
                dst,
                a: v,
                b: V::I(sz as i64),
            });
            let on = self.label();
            self.push(Inst::Br {
                c: V::M(dst),
                t: g.label(b - 1),
                f: on,
            });
            self.push(Inst::Label(on));
        }
        if k == K::I64 {
            let d = self.tmp_k(K::I32);
            self.push(Inst::Conv {
                conv: Conv::Int { signed: false },
                from: k,
                to: K::I32,
                dst: d,
                a: v,
            });
            v = V::M(d);
        }
        let mut to = Vec::with_capacity(sz as usize);
        for (n, r) in r.iter().enumerate().take(y).skip(x) {
            let len = g.last(n) - r.0 + 1;
            to.extend(std::iter::repeat_n(g.label(n), len as usize));
        }
        self.push(Inst::Switch {
            v,
            to: to.into_boxed_slice(),
        });
        true
    }
}
