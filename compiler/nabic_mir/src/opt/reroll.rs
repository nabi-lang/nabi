//! Copies of one body for neighboring elements, rolled back into a loop
//! over all of them. A loop over pixels whose body was written out for
//! their channels does to each element what it does to the next:
//!
//! ```text
//! B: o[3*(a + x)] = f(s[3*(b + x)]); o[3*(a + x) + 1] = f(s[3*(b + x) + 1]);
//!    o[3*(a + x) + 2] = f(s[3*(b + x) + 2]); x = x + 1; if x < n then B else E
//!
//! P: p = 3*(a + x); q = 3*(b + x); t = 0; m = 3*(n - x)
//! R: o[p + t] = f(s[q + t]); t = t + 1; if t < m then R else X
//! X: x = n; goto E
//! ```
//!
//! The vectorizer takes `R`: whole vectors of elements, where `B` held
//! three of them.

use crate::opt::alias::{self, PartRef};
use crate::{BasicBlock, MirFunction, MirTy, Operand, RValue, Statement, Terminator};
use nabic_core::{HashMap, HashSet};
use nabic_ir_common::{BlockId, ConstVal, FunctionId, LocalId, PrimOp, PrimTy};

/// Copies, at most, and the depth of what one computes.
const MOST: u64 = 8;
const DEPTH: u32 = 64;

pub fn run(f: &mut MirFunction, ro: &HashSet<FunctionId>) -> bool {
    let mut changed = false;
    for b in 0..f.blocks.len() {
        if let Some(p) = plan(f, b, ro) {
            apply(f, b, p);
            changed = true;
        }
    }
    changed
}

/// A loop of one block, `..; x = x + 1; c = x < n; if c then B else E`:
/// its `x`, `n`, `c` and `E`, and how many statements come before the step.
pub struct Counted {
    pub x: LocalId,
    pub n: Operand,
    pub c: LocalId,
    pub exit: BlockId,
    pub body: usize,
}

/// Block `b` of `f` as such a loop, `x` set nowhere else in it and `n`
/// not at all.
pub fn counted(f: &MirFunction, b: usize) -> Option<Counted> {
    let bb = &f.blocks[b];
    let Terminator::If {
        cond: Operand::Copy(c),
        then_bb,
        then_args,
        else_bb,
        else_args,
    } = &bb.terminator
    else {
        return None;
    };
    if *then_bb != bb.id
        || *else_bb == bb.id
        || !then_args.is_empty()
        || !else_args.is_empty()
        || !bb.params.is_empty()
    {
        return None;
    }
    let mut last = (bb.stmts.iter().enumerate().rev()).filter(|(_, s)| !crate::opt::marker(s));
    let (_, test) = last.next()?;
    let (body, step) = last.next()?;
    let Statement::Assign {
        target,
        rvalue:
            RValue::BinOp {
                op: PrimOp::Lt,
                op_ty: MirTy::Prim(PrimTy::Usize),
                lhs: Operand::Copy(x),
                rhs: n,
            },
    } = test
    else {
        return None;
    };
    let steps = matches!(step, Statement::Assign {
        target,
        rvalue: RValue::BinOp {
            op: PrimOp::WrappingAdd,
            lhs: Operand::Copy(y),
            rhs: Operand::Const(k),
            ..
        },
    } if target == x && y == x && crate::opt::int_val(k, PrimTy::Usize, 64) == Some(1));
    if target != c || !steps || x == c {
        return None;
    }
    let sets = |l: LocalId| {
        bb.stmts
            .iter()
            .filter(|s| matches!(s, Statement::Assign { target, .. } if *target == l))
            .count()
    };
    if sets(*x) != 1 || sets(*c) != 1 || matches!(n, Operand::Copy(l) if sets(*l) != 0 || l == x) {
        return None;
    }
    let pinned = crate::opt::pinned(f);
    if [x, c].into_iter().any(|l| pinned.contains(l))
        || matches!(n, Operand::Copy(l) if pinned.contains(l))
    {
        return None;
    }
    Some(Counted {
        x: *x,
        n: n.clone(),
        c: *c,
        exit: *else_bb,
        body,
    })
}

/// A sum of multiples of values the loop never changes, `k` times the
/// counter and `c`, as 64 bits wrap.
#[derive(Clone, PartialEq, Debug)]
struct Sum {
    of: Vec<(LocalId, u64)>,
    k: u64,
    c: u64,
}

impl Sum {
    fn add(mut self, o: &Self, by: u64) -> Self {
        for &(l, n) in &o.of {
            let n = n.wrapping_mul(by);
            match self.of.iter_mut().find(|t| t.0 == l) {
                Some(t) => t.1 = t.1.wrapping_add(n),
                None => self.of.push((l, n)),
            }
        }
        self.of.retain(|t| t.1 != 0);
        self.of.sort_unstable_by_key(|t| t.0.0);
        self.k = self.k.wrapping_add(o.k.wrapping_mul(by));
        self.c = self.c.wrapping_add(o.c.wrapping_mul(by));
        self
    }
}

const fn zero() -> Sum {
    Sum {
        of: Vec::new(),
        k: 0,
        c: 0,
    }
}

const fn word(p: PrimTy) -> bool {
    matches!(p, PrimTy::Usize | PrimTy::Isize | PrimTy::U64 | PrimTy::I64)
}

/// The body of a loop, each operand read as the statement before sets it.
struct Body<'a> {
    f: &'a MirFunction,
    ss: &'a [Statement],
    x: LocalId,
    set: HashSet<LocalId>,
    /// The stores, and whether one may touch what is loaded: each copy
    /// then loads after the store of the one before, as the loop will.
    stores: Vec<usize>,
    touch: bool,
    /// Whether one may touch raw memory it loads from.
    raw: bool,
}

impl<'a> Body<'a> {
    /// What sets `l` last before statement `at`.
    fn def(&self, l: LocalId, at: usize) -> Option<(usize, &'a RValue)> {
        self.ss[..at]
            .iter()
            .enumerate()
            .rev()
            .find_map(|(i, s)| match s {
                Statement::Assign { target, rvalue } if *target == l => Some((i, rvalue)),
                _ => None,
            })
    }

    fn sum(&self, o: &Operand, at: usize, depth: u32) -> Option<Sum> {
        let l = match o {
            Operand::Const(c) => {
                let c = crate::opt::int_val(c, PrimTy::Isize, 64)
                    .or_else(|| crate::opt::int_val(c, PrimTy::Usize, 64))?;
                return Some(Sum {
                    c: c as u64,
                    ..zero()
                });
            }
            Operand::Copy(l) => *l,
        };
        if l == self.x {
            return Some(Sum { k: 1, ..zero() });
        }
        if !self.set.contains(&l) {
            let p = self.f.locals.get(l.0 as usize)?;
            return matches!(p.ty, MirTy::Prim(p) if word(p)).then(|| Sum {
                of: vec![(l, 1)],
                ..zero()
            });
        }
        if depth == 0 {
            return None;
        }
        let (i, rv) = self.def(l, at)?;
        let of = |o: &Operand| self.sum(o, i, depth - 1);
        match rv {
            RValue::Use(o) => of(o),
            RValue::Cast {
                source,
                from_ty: MirTy::Prim(a),
                to_ty: MirTy::Prim(b),
            } if word(*a) && word(*b) => of(source),
            RValue::BinOp {
                op,
                op_ty: MirTy::Prim(p),
                lhs,
                rhs,
            } if word(*p) => match op {
                PrimOp::WrappingAdd => Some(of(lhs)?.add(&of(rhs)?, 1)),
                PrimOp::WrappingSub => Some(of(lhs)?.add(&of(rhs)?, 1u64.wrapping_neg())),
                PrimOp::WrappingMul => {
                    let (a, b) = (of(lhs)?, of(rhs)?);
                    let only = |s: &Sum| (s.of.is_empty() && s.k == 0).then_some(s.c);
                    match (only(&a), only(&b)) {
                        (_, Some(n)) => Some(zero().add(&a, n)),
                        (Some(n), _) => Some(zero().add(&b, n)),
                        _ => None,
                    }
                }
                _ => None,
            },
            _ => None,
        }
    }

    /// Whether `o` read at `at`, and `p` at `to`, are made alike, but that
    /// what the second loads lies `d` further on.
    fn alike(
        &self,
        (o, at): (&Operand, usize),
        (p, to): (&Operand, usize),
        d: u64,
        depth: u32,
    ) -> bool {
        let (a, b) = match (o, p) {
            (Operand::Const(a), Operand::Const(b)) => return same(a, b),
            (Operand::Copy(a), Operand::Copy(b)) => (*a, *b),
            _ => return false,
        };
        if !self.set.contains(&a) || !self.set.contains(&b) {
            return a == b && a != self.x;
        }
        let (Some((i, r)), Some((j, s))) = (self.def(a, at), self.def(b, to)) else {
            return false;
        };
        if depth == 0 || a == self.x || b == self.x {
            return false;
        }
        let both = |x: &Operand, y: &Operand| self.alike((x, i), (y, j), d, depth - 1);
        match (r, s) {
            (RValue::Use(x), RValue::Use(y)) => both(x, y),
            (
                RValue::BufLoad {
                    buf: x,
                    index: m,
                    elem_ty: t,
                },
                RValue::BufLoad {
                    buf: y,
                    index: n,
                    elem_ty: u,
                },
            ) => {
                x == y
                    && t == u
                    && self.fixed(x)
                    && self.next(m, i, n, j, d)
                    && (!self.touch || j > self.stores[d as usize - 1])
            }
            (RValue::ArrayIndex { .. }, RValue::ArrayIndex { .. })
            | (RValue::RawLoad { .. }, RValue::RawLoad { .. }) => self.still(r) && r == s,
            (
                RValue::BinOp {
                    op: m,
                    op_ty: MirTy::Prim(t),
                    lhs: a,
                    rhs: b,
                },
                RValue::BinOp {
                    op: n,
                    op_ty: MirTy::Prim(u),
                    lhs: x,
                    rhs: y,
                },
            ) => m == n && t == u && lanes(*m, *t) && both(a, x) && both(b, y),
            (
                RValue::Cast {
                    source: a,
                    from_ty: MirTy::Prim(t),
                    to_ty: MirTy::Prim(v),
                },
                RValue::Cast {
                    source: b,
                    from_ty: MirTy::Prim(u),
                    to_ty: MirTy::Prim(w),
                },
            ) => t == u && v == w && narrow(*t) && narrow(*v) && both(a, b),
            _ => false,
        }
    }

    fn next(&self, m: &Operand, i: usize, n: &Operand, j: usize, d: u64) -> bool {
        match (self.sum(m, i, 16), self.sum(n, j, 16)) {
            (Some(a), Some(b)) => a.of == b.of && a.k == b.k && b.c == a.c.wrapping_add(d),
            _ => false,
        }
    }

    fn fixed(&self, o: &Operand) -> bool {
        !matches!(o, Operand::Copy(l) if self.set.contains(l))
    }

    /// Whether `rv` is an element of an array the loop leaves alone, one
    /// of its own or one it has the address of.
    fn still(&self, rv: &RValue) -> bool {
        match rv {
            RValue::ArrayIndex {
                array,
                index: Operand::Const(_),
                ..
            } => !self.set.contains(array),
            RValue::RawLoad { addr, .. } => self.fixed(addr) && !self.raw,
            _ => false,
        }
    }
}

fn same(a: &ConstVal, b: &ConstVal) -> bool {
    format!("{a:?}") == format!("{b:?}")
}

const fn narrow(p: PrimTy) -> bool {
    matches!(
        p,
        PrimTy::F32
            | PrimTy::I32
            | PrimTy::U32
            | PrimTy::I16
            | PrimTy::U16
            | PrimTy::I8
            | PrimTy::U8
    )
}

/// Whether the vectorizer has `op` for lanes of `p`.
const fn lanes(op: PrimOp, p: PrimTy) -> bool {
    if matches!(p, PrimTy::F32 | PrimTy::F64) {
        matches!(op, PrimOp::Add | PrimOp::Sub | PrimOp::Mul | PrimOp::Div)
    } else {
        narrow(p)
            && matches!(
                op,
                PrimOp::WrappingAdd
                    | PrimOp::WrappingSub
                    | PrimOp::WrappingMul
                    | PrimOp::BitAnd
                    | PrimOp::BitOr
                    | PrimOp::BitXor
            )
    }
}

struct Plan {
    of: Counted,
    k: u64,
    /// The first copy's statements, in order, its store last.
    keep: Vec<usize>,
    /// Of those: the accesses and where they are for `x` = 0; those that
    /// do not change.
    at: HashMap<usize, Sum>,
    still: HashSet<usize>,
}

fn plan(f: &MirFunction, b: usize, ro: &HashSet<FunctionId>) -> Option<Plan> {
    let of = counted(f, b)?;
    let ss = &f.blocks[b].stmts[..of.body];
    let mut set: HashSet<LocalId> = [of.x, of.c].into_iter().collect();
    let mut stores = Vec::new();
    for (i, s) in ss.iter().enumerate() {
        match s {
            Statement::Assign { target, rvalue } => {
                if alias::load(rvalue).is_none()
                    && !crate::opt::pure(rvalue, 64)
                    && !matches!(
                        rvalue,
                        RValue::ArrayIndex {
                            index: Operand::Const(_),
                            ..
                        }
                    )
                {
                    return None;
                }
                set.insert(*target);
            }
            Statement::BufStore { .. } => stores.push(i),
            s if crate::opt::marker(s) => {}
            _ => return None,
        }
    }
    let k = stores.len() as u64;
    if !(2..=MOST).contains(&k) {
        return None;
    }
    // Nothing it sets is read after it.
    let id = f.blocks[b].id;
    let live = crate::liveness::live_out_of(
        f,
        |l| set.contains(&l) && l != of.x && l != of.c,
        |k| k == id,
    );
    let mut out = live.values().any(|l| !l.is_empty());
    for (_, bb) in f.blocks.iter().enumerate().filter(|(i, _)| *i != b) {
        let mut see = |l: LocalId| out |= l == of.c && !first(bb, l);
        bb.stmts.iter().for_each(|s| crate::stmt_reads(s, &mut see));
        crate::term_reads(&bb.terminator, &mut see);
    }
    let pinned = crate::opt::pinned(f);
    if out || set.iter().any(|l| pinned.contains(l)) {
        return None;
    }
    let body = Body {
        f,
        ss,
        x: of.x,
        set,
        touch: touch(f, ss, stores[0], ro, |v| !matches!(v, PartRef::Raw)),
        raw: touch(f, ss, stores[0], ro, |v| matches!(v, PartRef::Raw)),
        stores,
    };
    let stores = &body.stores;
    // One store each, the next element on.
    let parts = |i: usize| match &ss[i] {
        Statement::BufStore {
            buf,
            index,
            value,
            elem_ty,
        } => Some((buf, index, value, elem_ty)),
        _ => None,
    };
    let first = stores[0];
    let (buf, index, value, ty) = parts(first)?;
    if !body.fixed(buf) || !matches!(ty, MirTy::Prim(p) if narrow(*p)) {
        return None;
    }
    for (d, &i) in stores.iter().enumerate().skip(1) {
        let (b2, i2, v2, t2) = parts(i)?;
        if b2 != buf
            || t2 != ty
            || !body.next(index, first, i2, i, d as u64)
            || !body.alike((value, first), (v2, i), d as u64, DEPTH)
        {
            return None;
        }
    }
    // What the first is made of.
    let mut keep = vec![first];
    let mut at: HashMap<usize, Sum> = HashMap::default();
    let mut still: HashSet<usize> = HashSet::default();
    at.insert(first, body.sum(index, first, 16).filter(|s| s.k == k)?);
    let mut work = vec![(value, first)];
    while let Some((o, i)) = work.pop() {
        let Operand::Copy(l) = o else { continue };
        if !body.set.contains(l) {
            continue;
        }
        let (j, rv) = body.def(*l, i)?;
        if keep.contains(&j) {
            continue;
        }
        keep.push(j);
        match rv {
            RValue::BufLoad { index, .. } => {
                at.insert(j, body.sum(index, j, 16).filter(|s| s.k == k)?);
            }
            RValue::ArrayIndex { .. } | RValue::RawLoad { .. } => {
                still.insert(j);
            }
            RValue::BinOp { lhs, rhs, .. } => work.extend([(lhs, j), (rhs, j)]),
            RValue::Use(o) | RValue::Cast { source: o, .. } => work.push((o, j)),
            _ => return None,
        }
    }
    keep.sort_unstable();
    Some(Plan {
        of,
        k,
        keep,
        at,
        still,
    })
}

/// Whether the buffer store `ss[at]` writes may be one `ss` loads from
/// with one of the loads `of` takes.
fn touch(
    f: &MirFunction,
    ss: &[Statement],
    at: usize,
    ro: &HashSet<FunctionId>,
    of: impl Fn(&PartRef<'_>) -> bool,
) -> bool {
    let fresh = alias::reach(f);
    let alias::Eff::Write(w) = alias::effect(&ss[at], ro) else {
        return true;
    };
    let w = alias::View {
        part: PartRef::Whole,
        ..w.view()
    };
    ss.iter().any(|s| match s {
        Statement::Assign { rvalue, .. } => alias::load(rvalue).is_some_and(|v| {
            if !of(&v.part) {
                return false;
            }
            let v = match v.part {
                PartRef::Raw => v,
                _ => alias::View {
                    part: PartRef::Whole,
                    ..v
                },
            };
            alias::may_alias(&w, &v, &fresh)
        }),
        _ => false,
    })
}

/// Whether `bb` sets `l` before it reads it.
fn first(bb: &BasicBlock, l: LocalId) -> bool {
    for s in &bb.stmts {
        let mut read = false;
        crate::stmt_reads(s, &mut |x| read |= x == l);
        if read {
            return false;
        }
        if matches!(s, Statement::Assign { target, .. } if *target == l) {
            return true;
        }
    }
    false
}

/// Statements put one after another, each into a local of its own.
pub struct Put<'a> {
    pub f: &'a mut MirFunction,
    pub out: Vec<Statement>,
}

impl Put<'_> {
    pub fn set(&mut self, ty: PrimTy, rvalue: RValue) -> Operand {
        let target = crate::opt::fresh_local(self.f, MirTy::Prim(ty));
        self.out.push(Statement::Assign { target, rvalue });
        Operand::Copy(target)
    }

    pub fn bin(&mut self, op: PrimOp, ty: PrimTy, lhs: Operand, rhs: Operand) -> Operand {
        let to = if matches!(
            op,
            PrimOp::Lt | PrimOp::Le | PrimOp::Gt | PrimOp::Ge | PrimOp::Eq | PrimOp::LogicalAnd
        ) {
            PrimTy::Bool
        } else {
            ty
        };
        self.set(
            to,
            RValue::BinOp {
                op,
                op_ty: MirTy::Prim(ty),
                lhs,
                rhs,
            },
        )
    }
}

pub const fn usize_of(value: u64) -> Operand {
    Operand::Const(ConstVal::UInt {
        value: value as u128,
        ty: PrimTy::Usize,
    })
}

fn apply(f: &mut MirFunction, b: usize, p: Plan) {
    let u = PrimTy::Usize;
    let (add, mul) = (PrimOp::WrappingAdd, PrimOp::WrappingMul);
    let old = f.blocks[b].id;
    let ss = f.blocks[b].stmts.clone();
    let ahead = crate::opt::fresh_block(f);
    let (roll, done) = (BlockId(ahead.0 + 1), BlockId(ahead.0 + 2));
    let front = BlockId(ahead.0 + 3);
    let mut to = Put { f, out: Vec::new() };
    let x = Operand::Copy(p.of.x);
    // In front: whether it runs by the count, as it does unless entered
    // past its end.
    let fits = to.bin(PrimOp::Lt, u, x.clone(), p.of.n.clone());
    let test = std::mem::take(&mut to.out);
    let left = to.bin(PrimOp::WrappingSub, u, p.of.n.clone(), x.clone());
    let most = to.bin(mul, u, left, usize_of(p.k));
    let mut bases: Vec<(Sum, Operand)> = Vec::new();
    let mut base = |to: &mut Put<'_>, s: &Sum| {
        if let Some((_, o)) = bases.iter().find(|x| x.0 == *s) {
            return o.clone();
        }
        let mut sum = to.bin(mul, u, x.clone(), usize_of(s.k));
        for &(l, n) in &s.of {
            let is = to.f.locals[l.0 as usize].ty.clone();
            let mut l = Operand::Copy(l);
            if is != MirTy::Prim(u) {
                l = to.set(
                    u,
                    RValue::Cast {
                        source: l,
                        from_ty: is,
                        to_ty: MirTy::Prim(u),
                    },
                );
            }
            let l = if n == 1 {
                l
            } else {
                to.bin(mul, u, l, usize_of(n))
            };
            sum = to.bin(add, u, sum, l);
        }
        let sum = if s.c == 0 {
            sum
        } else {
            to.bin(add, u, sum, usize_of(s.c))
        };
        bases.push((s.clone(), sum.clone()));
        sum
    };
    let t = crate::opt::fresh_local(to.f, MirTy::Prim(u));
    let mut names: HashMap<LocalId, LocalId> = HashMap::default();
    let mut body = Vec::new();
    for &i in &p.keep {
        let mut s = ss[i].clone();
        crate::opt::rename_reads(&mut s, |l| names.get(&l).copied());
        if let Statement::Assign { target, .. } = &mut s {
            let ty = to.f.locals[target.0 as usize].ty.clone();
            let new = crate::opt::fresh_local(to.f, ty);
            names.insert(*target, new);
            *target = new;
        }
        if p.still.contains(&i) {
            to.out.push(s);
            continue;
        }
        if let Some(sum) = p.at.get(&i) {
            let from = base(&mut to, sum);
            let front = std::mem::take(&mut to.out);
            let place = to.bin(add, u, from, Operand::Copy(t));
            body.append(&mut to.out);
            to.out = front;
            if let Statement::BufStore { index, .. }
            | Statement::Assign {
                rvalue: RValue::BufLoad { index, .. },
                ..
            } = &mut s
            {
                *index = place;
            }
        }
        body.push(s);
    }
    to.out.push(Statement::Assign {
        target: t,
        rvalue: RValue::Use(usize_of(0)),
    });
    let setup = std::mem::take(&mut to.out);
    body.push(Statement::Assign {
        target: t,
        rvalue: RValue::BinOp {
            op: add,
            op_ty: MirTy::Prim(u),
            lhs: Operand::Copy(t),
            rhs: usize_of(1),
        },
    });
    let more = to.bin(PrimOp::Lt, u, Operand::Copy(t), most);
    body.append(&mut to.out);
    let goto = |target: BlockId| Terminator::Goto {
        target,
        args: Vec::new(),
    };
    let when = |cond: Operand, then_bb: BlockId, else_bb: BlockId| Terminator::If {
        cond,
        then_bb,
        then_args: Vec::new(),
        else_bb,
        else_args: Vec::new(),
    };
    for (i, bb) in f.blocks.iter_mut().enumerate() {
        if i != b {
            crate::rotate::retarget(&mut bb.terminator, old.0, front.0);
        }
    }
    let block = |id: BlockId, stmts: Vec<Statement>, terminator: Terminator| BasicBlock {
        id,
        params: Vec::new(),
        stmts,
        terminator,
    };
    f.blocks.push(block(front, test, when(fits, ahead, old)));
    f.blocks.push(block(ahead, setup, goto(roll)));
    f.blocks.push(block(roll, body, when(more, roll, done)));
    let end = Statement::Assign {
        target: p.of.x,
        rvalue: RValue::Use(p.of.n),
    };
    f.blocks.push(block(done, vec![end], goto(p.of.exit)));
}
