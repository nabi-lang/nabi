//! Arms of a `match` that differ in constants only, as one. `match i {
//! 0 => self.b, 1 => self.c, .. }` reads a byte at one distance or
//! another: the distance comes from a table and every `i` goes the same
//! way, where a jump to one of eight places is often foreseen wrong.

use crate::opt::{index, int_val, preds, stmt_ops_mut, term_ops_mut};
use crate::{
    BasicBlock, LocalDecl, MirFunction, MirTy, Operand, RValue, Statement, Terminator, stmt_reads,
    term_reads,
};
use nabic_core::{HashMap, HashSet};
use nabic_ir_common::{BlockId, ConstVal, LocalId, PrimOp, PrimTy};

/// Fewer arms stay as they are.
const MIN_ARMS: usize = 4;
/// The most tests left before the arms made one.
const MAX_REST: usize = 2;
/// The most values of the table.
const MAX_LEN: i128 = 64;
/// Statements of an arm.
const MAX_SIZE: usize = 8;
/// Constants that differ from arm to arm.
const MAX_TABLES: usize = 2;

/// What a value leads to: a block only the test goes to, or an edge.
#[derive(Clone)]
struct Arm {
    to: BlockId,
    args: Vec<Operand>,
    /// What runs there, line marks left out, and what ends it.
    stmts: Vec<Statement>,
    end: Terminator,
}

struct Facts<'a> {
    /// Locals assigned once, by what.
    defs: HashMap<LocalId, Option<&'a RValue>>,
    addressed: HashSet<LocalId>,
    /// Those with one value: assigned once, or parameters never.
    fixed: HashSet<LocalId>,
    /// The blocks reading each local.
    readers: HashMap<LocalId, Vec<usize>>,
    idx: HashMap<u32, usize>,
    preds: Vec<Vec<usize>>,
    /// Locals of `base`, and how many.
    fresh: std::cell::Cell<u32>,
    first: u32,
}

impl<'a> Facts<'a> {
    fn of(f: &'a MirFunction) -> Self {
        let mut defs: HashMap<LocalId, Option<&RValue>> = HashMap::default();
        let mut readers: HashMap<LocalId, Vec<usize>> = HashMap::default();
        for p in f
            .params
            .iter()
            .chain(f.blocks.iter().flat_map(|b| &b.params))
        {
            defs.insert(*p, None);
        }
        for (n, b) in f.blocks.iter().enumerate() {
            for s in &b.stmts {
                if let Statement::Assign { target, rvalue } = s {
                    defs.entry(*target)
                        .and_modify(|d| *d = None)
                        .or_insert_with(|| Some(rvalue));
                }
                stmt_reads(s, &mut |l| readers.entry(l).or_default().push(n));
            }
            term_reads(&b.terminator, &mut |l| {
                readers.entry(l).or_default().push(n);
            });
        }
        let mut n: HashMap<LocalId, u32> = HashMap::default();
        for p in f
            .params
            .iter()
            .chain(f.blocks.iter().flat_map(|b| &b.params))
        {
            *n.entry(*p).or_default() += 1;
        }
        for s in f.blocks.iter().flat_map(|b| &b.stmts) {
            if let Statement::Assign { target, .. } = s {
                *n.entry(*target).or_default() += 1;
            }
        }
        let fixed = n.into_iter().filter(|x| x.1 == 1).map(|x| x.0).collect();
        let idx = index(f);
        Self {
            defs,
            addressed: crate::addressed(f),
            fixed,
            readers,
            preds: preds(f, &idx),
            idx,
            fresh: std::cell::Cell::new(0),
            first: f.locals.len() as u32,
        }
    }

    /// Whether `l` is assigned in one block alone and read nowhere else.
    fn own(&self, l: LocalId, at: BlockId) -> bool {
        l.0 >= self.first
            || self.fixed.contains(&l)
                && self
                    .readers
                    .get(&l)
                    .is_none_or(|r| r.iter().all(|x| *x == self.idx[&at.0]))
    }

    /// What address `l` is: another and a distance from it.
    fn base(&self, mut l: LocalId) -> (LocalId, u64) {
        let mut off = 0u64;
        for _ in 0..8 {
            let Some(Some(RValue::BinOp {
                op: PrimOp::WrappingAdd,
                op_ty: MirTy::Prim(PrimTy::Usize),
                lhs: Operand::Copy(b),
                rhs: Operand::Const(c),
            })) = self.defs.get(&l)
            else {
                break;
            };
            // Assigned again, it may not be what it was.
            let same = self.fixed.contains(b) && !self.addressed.contains(b);
            let Some(n) = int_val(c, PrimTy::Usize, 64)
                .and_then(|n| u64::try_from(n).ok())
                .and_then(|n| off.checked_add(n))
                .filter(|n| same && *n < 1 << 24)
            else {
                break;
            };
            (l, off) = (*b, n);
        }
        (l, off)
    }

    /// `stmts` with each address of a load or store written as a sum, be
    /// the distance 0 or the sum made before.
    fn sums(&self, stmts: Vec<Statement>, end: &Terminator) -> Vec<Statement> {
        let mut out: Vec<Statement> = Vec::with_capacity(stmts.len());
        for mut s in stmts {
            if let Statement::RawStore { addr, .. }
            | Statement::Assign {
                rvalue: RValue::RawLoad { addr, .. },
                ..
            } = &mut s
                && let Operand::Copy(l) = addr
            {
                let (b, off) = self.base(*l);
                let t = LocalId(self.first + self.fresh.get());
                self.fresh.set(self.fresh.get() + 1);
                out.push(Statement::Assign {
                    target: t,
                    rvalue: RValue::BinOp {
                        op: PrimOp::WrappingAdd,
                        op_ty: MirTy::Prim(PrimTy::Usize),
                        lhs: Operand::Copy(b),
                        rhs: Operand::Const(crate::opt::int_const(i128::from(off), PrimTy::Usize)),
                    },
                });
                *addr = Operand::Copy(t);
            }
            out.push(s);
        }
        // The sums nothing reads now, and what only those read.
        loop {
            let mut read: HashSet<LocalId> = HashSet::default();
            for s in &out {
                stmt_reads(s, &mut |l| {
                    read.insert(l);
                });
            }
            term_reads(end, &mut |l| {
                read.insert(l);
            });
            let n = out.len();
            out.retain(|s| match s {
                Statement::Assign {
                    target,
                    rvalue:
                        RValue::BinOp {
                            op: PrimOp::WrappingAdd,
                            ..
                        },
                } => read.contains(target) || target.0 < self.first && !self.fixed.contains(target),
                _ => true,
            });
            if out.len() == n {
                break;
            }
        }
        out
    }

    /// No value of `l`, a `p`, is more.
    fn most(&self, l: LocalId, p: PrimTy, pw: u32, depth: u32) -> i128 {
        let all = (1i128 << p.bit_width(pw)) - 1;
        let of = |o: &Operand, q: PrimTy| match o {
            Operand::Copy(s) if depth < 4 && q.is_unsigned_int() => self.most(*s, q, pw, depth + 1),
            _ => i128::MAX,
        };
        let n = match self.defs.get(&l) {
            Some(Some(RValue::BinOp {
                op,
                op_ty: MirTy::Prim(q),
                lhs,
                rhs: Operand::Const(c),
            })) => match (op, int_val(c, *q, pw)) {
                (PrimOp::BitAnd, Some(c)) if c >= 0 => c,
                (PrimOp::Shr, Some(c)) if (0..64).contains(&c) => of(lhs, *q) >> c,
                _ => all,
            },
            Some(Some(RValue::Cast {
                source,
                from_ty: MirTy::Prim(q),
                ..
            })) => of(source, *q),
            _ => all,
        };
        n.min(all)
    }

    /// The `==` block `b` ends in: what is compared, the constant, and
    /// the ways it goes when they are equal and when not.
    #[allow(clippy::type_complexity)]
    fn test(
        &self,
        f: &MirFunction,
        b: usize,
        pw: u32,
    ) -> Option<(
        LocalId,
        PrimTy,
        i128,
        (BlockId, Vec<Operand>),
        (BlockId, Vec<Operand>),
    )> {
        let Terminator::If {
            cond: Operand::Copy(c),
            then_bb,
            then_args,
            else_bb,
            else_args,
        } = &f.blocks[b].terminator
        else {
            return None;
        };
        let Some(Some(RValue::BinOp {
            op: op @ (PrimOp::Eq | PrimOp::Ne),
            op_ty: MirTy::Prim(p),
            lhs: Operand::Copy(x),
            rhs: Operand::Const(k),
        })) = self.defs.get(c)
        else {
            return None;
        };
        let k = int_val(k, *p, pw).filter(|_| p.is_unsigned_int() && p.bit_width(pw) <= 64)?;
        let t = (*then_bb, then_args.clone());
        let e = (*else_bb, else_args.clone());
        let (t, e) = if *op == PrimOp::Eq { (t, e) } else { (e, t) };
        Some((*x, *p, k, t, e))
    }

    fn arm(&self, f: &MirFunction, (to, args): (BlockId, Vec<Operand>)) -> Arm {
        let n = self.idx[&to.0];
        let b = &f.blocks[n];
        let own = self.preds[n].len() == 1
            && b.params.is_empty()
            && matches!(
                b.terminator,
                Terminator::Goto { .. } | Terminator::Return(_)
            );
        let stmts: Vec<Statement> = b
            .stmts
            .iter()
            .filter(|s| !matches!(s, Statement::Loc(..)))
            .cloned()
            .collect();
        let inside = |s: &Statement| !matches!(s, Statement::Assign { target, .. } if self.addressed.contains(target));
        if own && stmts.len() <= MAX_SIZE && stmts.iter().all(inside) {
            return Arm {
                to,
                args,
                stmts: self.sums(stmts, &b.terminator),
                end: b.terminator.clone(),
            };
        }
        Arm {
            to,
            args: args.clone(),
            stmts: Vec::new(),
            end: Terminator::Goto { target: to, args },
        }
    }
}

/// The constants of a statement another may stand for.
const fn open(s: &Statement) -> bool {
    match s {
        Statement::Assign { rvalue, .. } => match rvalue {
            RValue::Use(_) => true,
            RValue::BinOp { op, .. } => matches!(
                op,
                PrimOp::WrappingAdd
                    | PrimOp::WrappingSub
                    | PrimOp::BitAnd
                    | PrimOp::BitOr
                    | PrimOp::BitXor
            ),
            _ => false,
        },
        Statement::RawStore { .. } => true,
        _ => false,
    }
}

/// The operands of `a`, in order, and whether each may be another
/// constant; `a` is left without them.
fn strip(a: &mut Arm) -> Vec<(Operand, bool)> {
    let mut out = Vec::new();
    let blank = Operand::Const(ConstVal::Unit);
    for s in &mut a.stmts {
        let free = open(s);
        stmt_ops_mut(s, &mut |o| {
            out.push((std::mem::replace(o, blank.clone()), free));
        });
    }
    term_ops_mut(&mut a.end, &mut |o| {
        out.push((std::mem::replace(o, blank.clone()), true));
    });
    out
}

fn const_ty(c: &ConstVal) -> Option<PrimTy> {
    match c {
        ConstVal::Int { ty, .. } | ConstVal::UInt { ty, .. } => {
            (ty.bit_width(64) <= 64).then_some(*ty)
        }
        _ => None,
    }
}

/// Whether `b` does what `a` does but for integer constants: the
/// operands, in the order of `strip`, that are other ones.
fn alike(f: &MirFunction, k: &Facts<'_>, a: &Arm, b: &Arm) -> Option<Vec<usize>> {
    if a.stmts.len() != b.stmts.len() {
        return None;
    }
    let (mut a, mut b) = (a.clone(), b.clone());
    let (x, y) = (strip(&mut a), strip(&mut b));
    if x.len() != y.len() {
        return None;
    }
    // A sum of `sums` is no local yet.
    let ty = |l: &LocalId| f.locals.get(l.0 as usize).map(|d| &d.ty);
    let mut same: HashMap<LocalId, LocalId> = HashMap::default();
    for (s, t) in a.stmts.iter().zip(&b.stmts) {
        let ok = match (s, t) {
            (
                Statement::Assign {
                    target: l,
                    rvalue: r,
                },
                Statement::Assign {
                    target: m,
                    rvalue: q,
                },
            ) => {
                same.insert(*l, *m);
                let plain = matches!(
                    r,
                    RValue::Use(_)
                        | RValue::BinOp { .. }
                        | RValue::UnaryOp { .. }
                        | RValue::Cast { .. }
                        | RValue::FieldRead { .. }
                        | RValue::StructInit { .. }
                        | RValue::RawLoad { .. }
                );
                // A local read after the arm is the same in both.
                let to = l == m || k.own(*l, a.to) && k.own(*m, b.to);
                plain && to && r == q && ty(l) == ty(m)
            }
            (
                Statement::RawStore {
                    ty, volatile: v, ..
                },
                Statement::RawStore {
                    ty: u, volatile: w, ..
                },
            ) => ty == u && v == w,
            _ => false,
        };
        if !ok {
            return None;
        }
    }
    let ends = match (&a.end, &b.end) {
        (Terminator::Goto { target: s, .. }, Terminator::Goto { target: t, .. }) => s == t,
        (Terminator::Return(s), Terminator::Return(t)) => s.is_some() == t.is_some(),
        _ => false,
    };
    if !ends {
        return None;
    }
    let mut out = Vec::new();
    for (n, ((o, free), (p, _))) in x.iter().zip(&y).enumerate() {
        match (o, p) {
            (Operand::Copy(l), Operand::Copy(m)) if same.get(l).unwrap_or(l) == m => {}
            (Operand::Const(c), Operand::Const(d)) if c == d => {}
            (Operand::Const(c), Operand::Const(d))
                if *free && const_ty(c).is_some() && const_ty(c) == const_ty(d) =>
            {
                out.push(n);
            }
            _ => return None,
        }
    }
    Some(out)
}

/// A `match` to be made shorter.
struct Plan {
    head: usize,
    x: LocalId,
    p: PrimTy,
    /// Values tested for first, then what is not below `len`.
    rest: Vec<(i128, Arm)>,
    out: Option<Arm>,
    /// What the others do, and for each of the operands that differ the
    /// constants by value.
    arm: Arm,
    tables: Vec<(Vec<usize>, Vec<Operand>)>,
}

fn plan(
    f: &MirFunction,
    k: &Facts<'_>,
    head: usize,
    pw: u32,
    seen: &mut HashSet<usize>,
) -> Option<Plan> {
    let (x, p, first, to, mut next) = k.test(f, head, pw)?;
    if k.addressed.contains(&x) {
        return None;
    }
    let mut keys: HashSet<i128> = HashSet::default();
    keys.insert(first);
    let mut arms = vec![(first, k.arm(f, to))];
    loop {
        let n = k.idx[&next.0.0];
        let b = &f.blocks[n];
        let Some((y, _, c, to, other)) = k.test(f, n, pw) else {
            break;
        };
        // Nothing there but the test.
        let mut tests = 0;
        let only = b.stmts.iter().all(|s| match s {
            Statement::Loc(..) => true,
            Statement::Assign { target, .. } => {
                tests += 1;
                matches!(&b.terminator, Terminator::If { cond: Operand::Copy(c), .. } if c == target)
                    && k.readers.get(target).is_some_and(|r| r == &[n])
            }
            _ => false,
        });
        if y != x
            || n == head
            || !only
            || tests > 1
            || k.preds[n].len() != 1
            || !b.params.is_empty()
            || !seen.insert(n)
        {
            break;
        }
        if keys.insert(c) {
            arms.push((c, k.arm(f, to)));
        }
        next = other;
    }
    let last = k.arm(f, next);
    let most = k.most(x, p, pw, 0);
    let all: Vec<&Arm> = arms.iter().map(|a| &a.1).chain([&last]).collect();
    let group =
        |a: &Arm| -> Vec<Option<Vec<usize>>> { all.iter().map(|b| alike(f, k, a, b)).collect() };
    // The arm most others are like.
    let mut best: Option<(usize, Vec<Option<Vec<usize>>>)> = None;
    for (i, a) in all.iter().enumerate().take(3) {
        let g = group(a);
        let n = |g: &[Option<Vec<usize>>]| g.iter().flatten().count();
        if best.as_ref().is_none_or(|b| n(&g) > n(&b.1)) {
            best = Some((i, g));
        }
    }
    let (rep, g) = best?;
    let with_last = g[arms.len()].is_some() && most < MAX_LEN;
    let len = if with_last {
        most + 1
    } else {
        let top = |i: usize| g[i].is_some().then_some(arms[i].0);
        (0..arms.len()).filter_map(top).max()? + 1
    };
    let by: HashMap<i128, usize> = arms.iter().enumerate().map(|(i, a)| (a.0, i)).collect();
    if !(1..=MAX_LEN).contains(&len) || (!with_last && (0..len).any(|v| !by.contains_key(&v))) {
        return None;
    }
    let taken = (0..arms.len()).filter(|&i| g[i].is_some()).count();
    let rest: Vec<(i128, Arm)> = (0..arms.len())
        .filter(|&i| g[i].is_none() && arms[i].0 <= most && (arms[i].0 < len || with_last))
        .map(|i| arms[i].clone())
        .collect();
    // An arm above the table goes with the last one's test: not known here.
    let above = (0..arms.len()).any(|i| g[i].is_none() && arms[i].0 >= len && arms[i].0 <= most);
    if taken + usize::from(with_last) < MIN_ARMS || rest.len() > MAX_REST || above {
        return None;
    }
    let mut at: Vec<usize> = (0..arms.len())
        .filter_map(|i| g[i].clone())
        .chain(with_last.then(|| g[arms.len()].clone()).flatten())
        .flatten()
        .collect();
    at.sort_unstable();
    at.dedup();
    let ops: Vec<Vec<(Operand, bool)>> = all.iter().map(|a| strip(&mut (*a).clone())).collect();
    let mut tables: Vec<(Vec<usize>, Vec<Operand>)> = Vec::new();
    for n in at {
        let col: Vec<Operand> = (0..len)
            .map(|v| {
                let i = match by.get(&v) {
                    Some(&i) if g[i].is_some() => i,
                    // Never read.
                    Some(_) => rep,
                    None => arms.len(),
                };
                ops[i][n].0.clone()
            })
            .collect();
        match tables.iter_mut().find(|t| t.1 == col) {
            Some(t) => t.0.push(n),
            None => tables.push((vec![n], col)),
        }
    }
    if tables.len() > MAX_TABLES {
        return None;
    }
    Some(Plan {
        head,
        x,
        p,
        rest,
        out: (!with_last && most >= len).then(|| last.clone()),
        arm: all[rep].clone(),
        tables,
    })
}

fn local(f: &mut MirFunction, ty: MirTy) -> LocalId {
    let id = LocalId(f.locals.len() as u32);
    f.locals.push(LocalDecl { id, name: None, ty });
    id
}

fn apply(f: &mut MirFunction, p: Plan) {
    let usize_ = MirTy::Prim(PrimTy::Usize);
    let mut next = f.blocks.iter().map(|b| b.id.0 + 1).max().unwrap_or(0);
    let mut block = || {
        next += 1;
        BlockId(next - 1)
    };
    let len = p.tables.first().map_or(0, |t| t.1.len());
    let c = |v: i128| Operand::Const(crate::opt::int_const(v, p.p));
    let mut tests: Vec<(PrimOp, Operand, Arm)> = Vec::new();
    if let Some(o) = p.out {
        tests.push((PrimOp::Ge, c(len as i128), o));
    }
    tests.extend(p.rest.into_iter().map(|(v, a)| (PrimOp::Eq, c(v), a)));
    let mut made: Vec<BasicBlock> = Vec::new();
    // Each test in the block before, the first in the head.
    let mut stmts = std::mem::take(&mut f.blocks[p.head].stmts);
    let mut id = f.blocks[p.head].id;
    for (op, v, a) in tests {
        let t = local(f, MirTy::Prim(PrimTy::Bool));
        stmts.push(Statement::Assign {
            target: t,
            rvalue: RValue::BinOp {
                op,
                op_ty: MirTy::Prim(p.p),
                lhs: Operand::Copy(p.x),
                rhs: v,
            },
        });
        let on = block();
        made.push(BasicBlock {
            id,
            params: Vec::new(),
            stmts: std::mem::take(&mut stmts),
            terminator: Terminator::If {
                cond: Operand::Copy(t),
                then_bb: a.to,
                then_args: a.args,
                else_bb: on,
                else_args: Vec::new(),
            },
        });
        id = on;
    }
    let mut at = Operand::Copy(p.x);
    if p.p != PrimTy::Usize && !p.tables.is_empty() {
        let i = local(f, usize_.clone());
        stmts.push(Statement::Assign {
            target: i,
            rvalue: RValue::Cast {
                source: at,
                from_ty: MirTy::Prim(p.p),
                to_ty: usize_,
            },
        });
        at = Operand::Copy(i);
    }
    let mut new: HashMap<usize, LocalId> = HashMap::default();
    for (ns, col) in p.tables {
        let Some(Operand::Const(k)) = col.first() else {
            continue;
        };
        let elem = MirTy::Prim(const_ty(k).expect("an integer"));
        let array = local(f, MirTy::Array(Box::new(elem.clone()), col.len() as u32));
        let v = local(f, elem.clone());
        stmts.push(Statement::Assign {
            target: array,
            rvalue: RValue::ArrayInit {
                elem_ty: elem.clone(),
                elements: col,
            },
        });
        stmts.push(Statement::Assign {
            target: v,
            rvalue: RValue::ArrayIndex {
                array,
                offset: 0,
                index: at.clone(),
                elem_ty: elem,
                len: len as u32,
            },
        });
        new.extend(ns.into_iter().map(|n| (n, v)));
    }
    let mut arm = p.arm;
    let mut n = 0;
    let mut put = |o: &mut Operand| {
        if let Some(v) = new.get(&n) {
            *o = Operand::Copy(*v);
        }
        n += 1;
    };
    for s in &mut arm.stmts {
        stmt_ops_mut(s, &mut put);
    }
    term_ops_mut(&mut arm.end, &mut put);
    stmts.append(&mut arm.stmts);
    made.push(BasicBlock {
        id,
        params: Vec::new(),
        stmts,
        terminator: arm.end,
    });
    made[0].params = std::mem::take(&mut f.blocks[p.head].params);
    f.blocks.splice(p.head..=p.head, made);
}

/// Make one of such arms; whether any were.
pub fn run(f: &mut MirFunction, pw: u32) -> bool {
    let tests = f
        .blocks
        .iter()
        .flat_map(|b| &b.stmts)
        .filter(|s| {
            matches!(
                s,
                Statement::Assign {
                    rvalue: RValue::BinOp {
                        op: PrimOp::Eq | PrimOp::Ne,
                        rhs: Operand::Const(_),
                        ..
                    },
                    ..
                }
            )
        })
        .count();
    if tests + 1 < MIN_ARMS {
        return false;
    }
    let k = Facts::of(f);
    let mut seen: HashSet<usize> = HashSet::default();
    let mut plans = Vec::new();
    for b in 0..f.blocks.len() {
        if !seen.contains(&b)
            && let Some(p) = plan(f, &k, b, pw, &mut seen)
        {
            plans.push(p);
        }
    }
    let any = !plans.is_empty();
    let fresh = k.fresh.get();
    if any {
        for _ in 0..fresh {
            local(f, MirTy::Prim(PrimTy::Usize));
        }
    }
    // From the end: the places before stay.
    for p in plans.into_iter().rev() {
        apply(f, p);
    }
    any
}
