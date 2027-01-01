//! Elements inside values that lie in memory, changed in place.
//!
//! HIR changes `self.ch[i].env[j]` by copies: `let t = self.ch[i].env;
//! t[j] = v;`, and `t` goes back the way it came, level by level. So is a
//! `ref self` call on an element. Where the value holding the element is
//! in memory (`big`), `t` stands for the element itself and the way back
//! is nothing to do. Only temporaries the compiler made are taken so:
//! what a program names is a copy.

#[allow(clippy::wildcard_imports)]
use crate::lower::*;

/// One step into a place.
#[derive(Clone, Copy)]
enum Step<'a> {
    Field(u32),
    Index(&'a HirExpr),
}

type Place<'a> = (LocalId, Vec<Step<'a>>);

/// The place `e` names, elements included.
fn place(e: &HirExpr) -> Option<Place<'_>> {
    let (on, step) = match &e.kind {
        HirExprKind::Local(l) => return Some((*l, Vec::new())),
        HirExprKind::FieldRead {
            target,
            field_index: i,
            ..
        }
        | HirExprKind::TupleField {
            target, index: i, ..
        } if !matches!(target.ty, HirTy::Throws { .. }) => (target, Step::Field(*i)),
        HirExprKind::ArrayIndex { array, index, .. } => (array, Step::Index(index)),
        _ => return None,
    };
    let mut p = place(on)?;
    p.1.push(step);
    Some(p)
}

/// The place `s` stores to, and the value.
fn store(s: &HirStmt) -> Option<(Place<'_>, &HirExpr)> {
    match s {
        HirStmt::Assign { local, value } => {
            let ((l, fields), v) = big::written(*local, value);
            Some(((l, fields.into_iter().map(Step::Field).collect()), v))
        }
        HirStmt::ArrayAssign {
            array_local,
            path,
            index,
            value,
            ..
        } => {
            let mut steps: Vec<Step<'_>> = path.iter().map(|k| Step::Field(*k)).collect();
            steps.push(Step::Index(index));
            Some(((*array_local, steps), value))
        }
        _ => None,
    }
}

/// The fields before the first element.
fn fields(p: &Place<'_>) -> big::Path {
    let lead = p.1.iter().map_while(|s| match s {
        Step::Field(k) => Some(*k),
        Step::Index(_) => None,
    });
    (p.0, lead.collect())
}

/// What follows `let t = place;` in its block.
struct Rest<'a> {
    stmts: Vec<&'a HirStmt>,
    exprs: Vec<&'a HirExpr>,
    lets: HashMap<LocalId, &'a HirExpr>,
}

impl<'a> Rest<'a> {
    fn new(before: &'a [HirStmt], after: &'a [HirStmt], trailing: Option<&'a HirExpr>) -> Self {
        let mut r = Self {
            stmts: Vec::new(),
            exprs: Vec::new(),
            lets: HashMap::default(),
        };
        for s in before {
            if let HirStmt::Let { local, init } = s {
                r.lets.insert(*local, init);
            }
        }
        for s in after {
            r.stmt(s);
        }
        if let Some(t) = trailing {
            r.expr(t);
        }
        for s in &r.stmts {
            if let HirStmt::Let { local, init } = s {
                r.lets.insert(*local, init);
            }
        }
        r
    }

    fn stmt(&mut self, s: &'a HirStmt) {
        self.stmts.push(s);
        match s {
            HirStmt::Let { init: e, .. }
            | HirStmt::Assign { value: e, .. }
            | HirStmt::StaticAssign { value: e, .. }
            | HirStmt::Expr(e)
            | HirStmt::Panic(e)
            | HirStmt::Return(Some(e))
            | HirStmt::Break { value: Some(e), .. } => self.expr(e),
            HirStmt::ArrayAssign { index, value, .. } => {
                self.expr(index);
                self.expr(value);
            }
            HirStmt::Return(None) | HirStmt::Break { .. } | HirStmt::Continue { .. } => {}
        }
    }

    fn expr(&mut self, e: &'a HirExpr) {
        let (mut all, from) = (Vec::new(), self.exprs.len());
        nabic_hir::each_expr(e, &mut |x| all.push(x));
        self.exprs.extend(all);
        for i in from..self.exprs.len() {
            if let HirExprKind::Block(b)
            | HirExprKind::While { body: b, .. }
            | HirExprKind::Loop { body: b, .. }
            | HirExprKind::If { then_block: b, .. } = &self.exprs[i].kind
            {
                self.stmts.extend(&b.stmts);
            }
        }
    }

    /// `e`, or what the temporary it names was made from.
    fn made(&self, e: &'a HirExpr) -> &'a HirExpr {
        match &e.kind {
            HirExprKind::Local(l) => match self.lets.get(l) {
                Some(x) if self.fixed(x, None) => self.made(x),
                _ => e,
            },
            _ => e,
        }
    }

    /// Whether `e` is the same all through, but for writes at `at`.
    fn fixed(&self, e: &HirExpr, at: Option<&big::Path>) -> bool {
        match &e.kind {
            HirExprKind::Const(_) => true,
            HirExprKind::Local(_)
            | HirExprKind::FieldRead { .. }
            | HirExprKind::TupleField { .. } => big::path(e).is_some_and(|p| {
                !at.is_some_and(|a| big::overlap(a, &p))
                    && !self.stmts.iter().any(|s| big::stmt_writes(s, &p))
            }),
            HirExprKind::PrimBinOp { lhs, rhs, .. } => self.fixed(lhs, at) && self.fixed(rhs, at),
            HirExprKind::PrimUnaryOp { operand, .. } | HirExprKind::Cast { operand, .. } => {
                self.fixed(operand, at)
            }
            _ => false,
        }
    }

    fn same_expr(&self, a: &'a HirExpr, b: &'a HirExpr) -> bool {
        let (a, b) = (self.made(a), self.made(b));
        a.ty == b.ty
            && match (&a.kind, &b.kind) {
                (HirExprKind::Const(x), HirExprKind::Const(y)) => x == y,
                (
                    HirExprKind::PrimBinOp { op, lhs, rhs },
                    HirExprKind::PrimBinOp {
                        op: other,
                        lhs: left,
                        rhs: right,
                    },
                ) => op == other && self.same_expr(lhs, left) && self.same_expr(rhs, right),
                (
                    HirExprKind::PrimUnaryOp { op, operand },
                    HirExprKind::PrimUnaryOp { op: o, operand: x },
                ) => op == o && self.same_expr(operand, x),
                (HirExprKind::Cast { operand, .. }, HirExprKind::Cast { operand: x, .. }) => {
                    self.same_expr(operand, x)
                }
                _ => big::path(a).is_some_and(|p| Some(p) == big::path(b)),
            }
    }

    fn same(&self, a: &Place<'a>, b: &Place<'a>) -> bool {
        a.0 == b.0
            && a.1.len() == b.1.len()
            && a.1.iter().zip(&b.1).all(|(x, y)| match (x, y) {
                (Step::Field(x), Step::Field(y)) => x == y,
                (Step::Index(x), Step::Index(y)) => self.same_expr(x, y),
                _ => false,
            })
    }

    /// The local `v` names, if one of `known`.
    fn known<'k>(known: &'k [(LocalId, Place<'a>)], v: &HirExpr) -> Option<&'k Place<'a>> {
        let HirExprKind::Local(l) = v.kind else {
            return None;
        };
        known.iter().find(|k| k.0 == l).map(|k| &k.1)
    }

    /// The statements that only carry `t`, the element `at`, back to where
    /// it came from; `None`: `t` cannot stand for the element.
    fn way_back(&self, t: LocalId, at: Place<'a>) -> Option<Vec<*const HirStmt>> {
        let part = fields(&at);
        let mut skip: Vec<*const HirStmt> = Vec::new();
        let mut known = vec![(t, at)];
        // The levels above: `let x = <around>; x.f = t;`, then `x` back.
        loop {
            let before = known.len();
            for s in &self.stmts {
                let HirStmt::Let { local, init } = s else {
                    continue;
                };
                let Some(around) = place(init).filter(|p| p.0 == part.0 && !p.1.is_empty()) else {
                    continue;
                };
                if known.iter().any(|k| k.0 == *local) {
                    continue;
                }
                let mut into = self.stmts.iter().filter_map(|s| {
                    let (p, v) = store(s)?;
                    (p.0 == *local).then_some((*s, p, v))
                });
                let (Some((write, p, value)), None) = (into.next(), into.next()) else {
                    continue;
                };
                let whole = (around.0, [&around.1[..], &p.1[..]].concat());
                if Self::known(&known, value).is_some_and(|k| self.same(k, &whole)) {
                    skip.extend([std::ptr::from_ref(*s), std::ptr::from_ref(write)]);
                    known.push((*local, around));
                }
            }
            if known.len() == before {
                break;
            }
        }
        let mut back = false;
        let mut changes = 0;
        for s in &self.stmts {
            let Some((p, v)) = store(s) else { continue };
            changes += usize::from(p.0 == t);
            if p.0 != part.0 || !big::overlap(&fields(&p), &part) {
                continue;
            }
            if !Self::known(&known, v).is_some_and(|k| self.same(k, &p)) {
                return None;
            }
            back = true;
            skip.push(std::ptr::from_ref(*s));
        }
        (back && changes == 1).then_some(skip)
    }
}

impl FnBuilder<'_> {
    /// `let t = init;`, statement `k` of `b`: whether `t` stands for the
    /// element `init` from here on.
    pub(crate) fn elem_let(&mut self, b: &HirBlock, k: usize) -> bool {
        let HirStmt::Let { local, init } = &b.stmts[k] else {
            return false;
        };
        if self.coro || !self.temps[local.0 as usize] {
            return false;
        }
        let Some(at) = place(init).filter(|_| !self.in_bits(init)) else {
            return false;
        };
        let root = at.0;
        let elem = at.1.iter().any(|s| matches!(s, Step::Index(_)));
        if !elem || !(self.at.contains_key(&root) || self.placed.contains(&root)) {
            return false;
        }
        let rest = Rest::new(&b.stmts[..k], &b.stmts[k + 1..], b.trailing.as_ref());
        let part = fields(&at);
        let steady = at.1.iter().all(|s| match s {
            Step::Field(_) => true,
            Step::Index(e) => rest.fixed(e, Some(&part)),
        });
        // Nothing else may reach the element while `t` changes.
        let shared = rest.exprs.iter().any(|e| match &e.kind {
            HirExprKind::AddrOf { place } => big::root(place) == Some(root),
            HirExprKind::Call { callee, args } => self.sigs.get(callee).is_some_and(|sig| {
                args.iter().zip(&sig.pass).any(|(a, p)| {
                    *p != big::Pass::Value
                        && place(a).is_some_and(|p| p.0 == root && big::overlap(&fields(&p), &part))
                })
            }),
            _ => false,
        });
        if !steady || shared {
            return false;
        }
        let Some(skip) = rest.way_back(*local, at) else {
            return false;
        };
        let a = self.place_addr(init);
        let Operand::Copy(a) = a else { return false };
        self.at.insert(*local, a);
        self.done.extend(skip);
        true
    }
}
