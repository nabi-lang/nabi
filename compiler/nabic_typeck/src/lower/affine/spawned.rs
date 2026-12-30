//! Tasks that outlive the value they borrow. `task::spawn(show(g))` runs
//! `show` later, and an `async fn` that does not keep `g` only borrows it:
//! `g` is released where its own scope ends (a parameter's is the
//! caller's), which may be before the task reads it. Warned when the task is surely left to run past that scope:
//! its handle is thrown away, is the value of the scope, or goes into a
//! list from outside it.

use crate::lower::MethodOrFn;
use crate::lower::affine::flow::base_local;
#[allow(clippy::wildcard_imports)]
use crate::lower::affine::*;
use nabic_hir_check::send::{Child, each_child};

/// The lint the warning belongs to.
pub(crate) const LINT: &str = "spawn_borrows";

/// `spawn`, and what it is lowered to when the output is plain data.
const SPAWN: &[&str] = &["core::task::spawn", "core::task::spawn_plain"];
const PUSH: &str = "core::collections::list::List__push";

struct Walk<'a> {
    fns: &'a HashMap<FunctionId, &'a HirFunction>,
    f: &'a HirFunction,
    sums: &'a Sums,
    released: &'a dyn Fn(&HirTy) -> bool,
    /// The parameters, then the locals each open block declares.
    scopes: Vec<Vec<LocalId>>,
    /// The call, the function run and the value it borrows.
    out: Vec<(Span, FunctionId, LocalId)>,
    main: bool,
}

/// Warn in each function `own` says is the package's.
pub(crate) fn spawned(
    env: &Env<'_>,
    functions: &[HirFunction],
    sums: &Sums,
    own: &dyn Fn(&str) -> bool,
) {
    // Coroutine bodies and instances of generic functions are apart.
    let extras = env.sink.extras.borrow();
    let all = || functions.iter().chain(extras.iter());
    let fns: HashMap<FunctionId, &HirFunction> = all().map(|f| (f.id, f)).collect();
    let spawns = |id: &FunctionId| fns.get(id).is_some_and(|f| SPAWN.contains(&base(&f.name)));
    // The function each coroutine and closure body is written in.
    let mut outer: HashMap<FunctionId, FunctionId> = HashMap::default();
    let mut has: Vec<&HirFunction> = Vec::new();
    for f in all() {
        let Some(body) = &f.body else { continue };
        let mut found = false;
        crate::each_block(body, &mut |e| match &e.kind {
            HirExprKind::CoroNew { body_fn: id, .. }
            | HirExprKind::ClosureValue { fn_id: id, .. } => {
                outer.insert(*id, f.id);
            }
            HirExprKind::Call { callee, .. } => found |= spawns(callee),
            _ => {}
        });
        if found {
            has.push(f);
        }
    }
    if has.is_empty() {
        return;
    }
    let no_subst = HashMap::default();
    let ctx = LowerCtx::new(env, &no_subst, None, Span::DUMMY);
    // What only the program closes is not released behind its back.
    let released = |t: &HirTy| affine(&ctx, t) == Some(Kind::Auto);
    for f in has {
        let mut id = f.id;
        while env.decl(id).is_none()
            && let Some(up) = outer.get(&id)
        {
            id = *up;
        }
        let (Some(decl), Some(body)) = (env.decl(id), &f.body) else {
            continue;
        };
        let module = match decl {
            MethodOrFn::Fn(d) => crate::lower::fn_module(env, d),
            MethodOrFn::Method { module, .. } => module.clone(),
        };
        if !own(&module) || fns[&id].name.contains(nabic_ir_common::MONO_MARK) {
            continue;
        }
        let mut w = Walk {
            fns: &fns,
            f,
            sums,
            released: &released,
            scopes: vec![f.params.iter().map(|p| p.local).collect()],
            out: Vec::new(),
            main: fns[&id].name == "main",
        };
        w.block(body, true);
        for (at, callee, local) in w.out {
            let name = w.f.locals[local.0 as usize].name.as_deref().unwrap_or("_");
            let callee = base(&fns[&callee].name)
                .rsplit("::")
                .next()
                .unwrap_or_default();
            ctx.push_warning(crate::lower::diag::lint_diag(
                LINT,
                at,
                format!(
                    "`{callee}` only borrows `{name}`, which may be released before this task runs"
                ),
                format!(
                    "give `{name}` to the task: `task::spawn(async {{ await {callee}({name}) }})`"
                ),
            ));
        }
    }
}

fn base(name: &str) -> &str {
    name.split(nabic_ir_common::MONO_MARK).next().unwrap_or("")
}

/// What `b` binds the local `e` to, else `e`.
fn bound<'h>(b: &'h HirBlock, e: &'h HirExpr) -> &'h HirExpr {
    let init = b.stmts.iter().find_map(|s| match (s, &e.kind) {
        (HirStmt::Let { local, init }, HirExprKind::Local(l)) if local == l => Some(init),
        _ => None,
    });
    init.unwrap_or(e)
}

impl<'a> Walk<'a> {
    fn block(&mut self, b: &'a HirBlock, top: bool) {
        self.scopes.push(Vec::new());
        for s in &b.stmts {
            match s {
                HirStmt::Let { local, init } => {
                    self.expr(init, false);
                    if let Some(open) = self.scopes.last_mut() {
                        open.push(*local);
                    }
                }
                HirStmt::Expr(e) => {
                    // A task `main` leaves behind ends with the program.
                    if !(self.main && top) {
                        self.leaves(e, 0);
                    }
                    // What a coroutine wraps its body in.
                    self.expr(e, top && matches!(e.kind, HirExprKind::If { .. }));
                }
                HirStmt::Assign { value: e, .. }
                | HirStmt::StaticAssign { value: e, .. }
                | HirStmt::Panic(e)
                | HirStmt::Break {
                    value: Some(e),
                    label: None,
                } => self.expr(e, false),
                // `return` in a coroutine leaves its body's block.
                HirStmt::Return(Some(e))
                | HirStmt::Break {
                    value: Some(e),
                    label: Some(_),
                } => {
                    self.leaves(bound(b, e), 1);
                    self.expr(e, false);
                }
                HirStmt::ArrayAssign { index, value, .. } => {
                    self.expr(index, false);
                    self.expr(value, false);
                }
                HirStmt::Return(None) | HirStmt::Break { .. } | HirStmt::Continue { .. } => {}
            }
        }
        if let Some(t) = &b.trailing {
            self.leaves(bound(b, t), self.scopes.len() - 1);
            self.expr(t, top);
        }
        self.scopes.pop();
    }

    fn expr(&mut self, e: &'a HirExpr, top: bool) {
        match &e.kind {
            HirExprKind::Match { scrutinee, arms } => {
                self.expr(scrutinee, false);
                for a in arms {
                    if let Some(g) = &a.guard {
                        self.expr(g, false);
                    }
                    self.expr(&a.body, false);
                }
                return;
            }
            HirExprKind::Call { callee, args } => {
                if let [list, task, ..] = args.as_slice()
                    && self.fns.get(callee).is_some_and(|f| base(&f.name) == PUSH)
                    && let Some(at) = base_local(list).and_then(|l| self.scope_of(l))
                {
                    self.leaves(task, at + 1);
                }
            }
            _ => {}
        }
        let top = top
            && match &e.kind {
                HirExprKind::Block(_) => true,
                HirExprKind::If { cond, .. } => {
                    matches!(cond.kind, HirExprKind::Const(ConstVal::Bool(true)))
                }
                _ => false,
            };
        let mut parts = Vec::new();
        each_child(e, &mut |c| parts.push(c));
        for c in parts {
            match c {
                Child::E(x) => self.expr(x, false),
                Child::B(b) => self.block(b, top),
            }
        }
    }

    fn scope_of(&self, l: LocalId) -> Option<usize> {
        self.scopes.iter().rposition(|s| s.contains(&l))
    }

    /// The task `e` makes runs on past every scope from `from` in.
    fn leaves(&mut self, e: &'a HirExpr, from: usize) {
        if let HirExprKind::Block(b) = &e.kind
            && let Some(t) = &b.trailing
        {
            return self.leaves(bound(b, t), from);
        }
        let HirExprKind::Call { callee, args } = &e.kind else {
            return;
        };
        if !self
            .fns
            .get(callee)
            .is_some_and(|f| SPAWN.contains(&base(&f.name)))
        {
            return;
        }
        let Some(HirExprKind::Call { callee: run, args }) = args.first().map(|a| &a.kind) else {
            return;
        };
        for (i, a) in args.iter().enumerate() {
            let HirExprKind::Local(l) = a.kind else {
                continue;
            };
            let i = u32::try_from(i).unwrap_or(u32::MAX);
            if (self.released)(&a.ty)
                && !self.sums.keeps(*run, i)
                && self.scope_of(l).is_some_and(|at| at >= from)
            {
                self.out.push((e.span, *run, l));
                return;
            }
        }
    }
}
