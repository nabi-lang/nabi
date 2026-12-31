//! Release flags and the finally blocks the lowering adds.

#[allow(clippy::wildcard_imports)]
use crate::lower::affine::*;

/// The finally block releasing local `n` when its flag is set.
pub(crate) fn release_block(n: u32, span: Span) -> Block {
    let call = Expr {
        span,
        kind: ExprKind::MethodCall {
            receiver: Box::new(path_expr(&format!("{REL}{n}"), span)),
            method: nabic_ast::USING_DROP_METHOD.to_owned(),
            type_args: Vec::new(),
            args: Vec::new(),
            trailing_closure: None,
            origin: None,
            written: false,
        },
    };
    let release = Expr {
        span,
        kind: ExprKind::If {
            cond: Box::new(path_expr(&format!("{OWN}{n}"), span)),
            then_branch: Block {
                stmts: vec![Stmt {
                    kind: StmtKind::Expr(call),
                    span,
                }],
                trailing: None,
                span,
                label: None,
            },
            else_branch: None,
        },
    };
    Block {
        stmts: vec![Stmt {
            kind: StmtKind::Expr(release),
            span,
        }],
        trailing: None,
        span,
        label: None,
    }
}

pub(crate) const fn flag_value(on: bool, span: Span) -> HirExpr {
    HirExpr {
        kind: HirExprKind::Const(ConstVal::Bool(on)),
        ty: HirTy::Prim(PrimTy::Bool),
        span,
    }
}

/// `local` (of type `ty`) now holds a value the compiler releases on
/// every exit of the current scope while its flag is set: the flag's
/// `let`, when `ty` is released that way.
pub(crate) fn owe(ctx: &mut LowerCtx<'_>, local: LocalId, ty: &HirTy) -> Option<HirStmt> {
    // A type that only closes (`io::Close` without `Drop`) has nothing
    // to release: the check makes the program close it.
    if affine(ctx, ty).is_none()
        || ctx.lang("drop_method").is_empty()
        || !crate::lower::expr::needs_drop(ctx, ty, 0)
    {
        return None;
    }
    let n = local.0;
    ctx.owed_at.insert(local, ctx.here());
    let flag = ctx.declare(Some(format!("{OWN}{n}")), HirTy::Prim(PrimTy::Bool));
    if let Some(scope) = ctx.scopes.last_mut() {
        scope.insert(format!("{REL}{n}"), local);
    }
    ctx.err_frames.push(ErrFrame::Finally {
        block: release_block(n, Span::DUMMY),
        hir: Vec::new(),
        try_depth: ctx.try_depth,
        breakables: ctx.breakables.len(),
    });
    Some(HirStmt::Let {
        local: flag,
        init: flag_value(true, Span::DUMMY),
    })
}

/// The lets in `stmts` from `from` on that bind a released value: their
/// flags follow each.
pub(crate) fn owe_lets(ctx: &mut LowerCtx<'_>, stmts: &mut Vec<HirStmt>, from: usize) {
    let mut i = from;
    while i < stmts.len() {
        let bound = match &stmts[i] {
            HirStmt::Let { local, init }
                if !ctx.locals[local.0 as usize]
                    .name
                    .as_deref()
                    .is_some_and(|n| n.starts_with(OWN) || n.starts_with(HELD)) =>
            {
                let ty = match ctx.local_ty(*local) {
                    HirTy::Unknown | HirTy::Var(_) => init.ty.clone(),
                    t => t,
                };
                Some((*local, ty))
            }
            _ => None,
        };
        i += 1;
        if let Some((local, ty)) = bound
            && let Some(s) = owe(ctx, local, &ty)
        {
            stmts.insert(i, s);
            i += 1;
        }
    }
}

/// Name prefix of the local an unnamed value is held in until the
/// statement that made it ends (`make().use()`).
pub(crate) const HELD: &str = "#held";

/// Name prefix of the local a named argument waits in while the ones
/// written after it are evaluated: still the value it was given.
pub(crate) const ARG: &str = "#given";

/// Where unnamed values end: a statement, a block's value, a condition, a
/// `try` body.
#[derive(Clone)]
pub(crate) struct Held {
    /// The scope the releases are looked up in.
    scope: usize,
    breakables: usize,
    try_depth: u32,
    /// `err_frames` before it.
    mark: usize,
    /// The holding locals and their flags, unset.
    lets: Vec<HirStmt>,
}

impl Held {
    pub(crate) const fn len(&self) -> usize {
        self.lets.len()
    }

    /// Forget what a speculative lowering held.
    pub(crate) fn truncate(&mut self, len: usize) {
        self.lets.truncate(len);
    }
}

/// An unnamed value `e` makes may need an owner: a call's result, a
/// struct or tuple literal. The value of a block or a branch may be a variable of
/// the program, which keeps it.
pub(crate) fn makes(e: &Expr) -> bool {
    match &e.kind {
        ExprKind::Call { .. }
        | ExprKind::MethodCall { .. }
        | ExprKind::Await(_)
        | ExprKind::StructInit { .. }
        | ExprKind::Tuple(_) => true,
        ExprKind::Try { operand, .. } => makes(operand),
        ExprKind::NullishCoalesce(a, b) => {
            makes(a) && (makes(b) || matches!(b.kind, ExprKind::Literal(_)))
        }
        _ => false,
    }
}

/// Start a place unnamed values end at.
pub(crate) fn open_held(ctx: &mut LowerCtx<'_>) {
    ctx.held.push(Held {
        scope: ctx.scopes.len() - 1,
        breakables: ctx.breakables.len(),
        try_depth: ctx.try_depth,
        mark: ctx.err_frames.len(),
        lets: Vec::new(),
    });
}

/// End it: the values held since are released after `stmts[from..]` and
/// `trailing`, unless they moved.
pub(crate) fn close_held(
    ctx: &mut LowerCtx<'_>,
    stmts: &mut Vec<HirStmt>,
    from: usize,
    trailing: &mut Option<HirExpr>,
    span: Span,
) {
    let h = ctx.held.pop().expect("opened and closed in pairs");
    if h.lets.is_empty() {
        return;
    }
    stmts.splice(from..from, h.lets);
    settle(ctx, h.mark, stmts, trailing, span);
}

/// `lower` as a value whose unnamed parts end with it.
pub(crate) fn holding(
    ctx: &mut LowerCtx<'_>,
    lower: impl FnOnce(&mut LowerCtx<'_>) -> HirExpr,
) -> HirExpr {
    open_held(ctx);
    let e = lower(ctx);
    if ctx.held.last().is_none_or(|h| h.lets.is_empty()) {
        ctx.held.pop();
        return e;
    }
    let (ty, span) = (e.ty.clone(), e.span);
    let (mut stmts, mut trailing) = (Vec::new(), Some(e));
    close_held(ctx, &mut stmts, 0, &mut trailing, span);
    HirExpr {
        kind: HirExprKind::Block(Box::new(HirBlock {
            stmts,
            trailing,
            label: None,
        })),
        ty,
        span,
    }
}

/// `e` as an owner of its own: `{ #held = e; #own = true; #held }`,
/// released where the statement ends while the flag is set. Only a value
/// the compiler releases; one that must be closed is an error (E0134).
pub(crate) fn hold(ctx: &mut LowerCtx<'_>, e: HirExpr) -> HirExpr {
    if ctx.held.is_empty()
        || ctx.lang("drop_method").is_empty()
        || affine(ctx, &e.ty) != Some(Kind::Auto)
        || !crate::lower::expr::needs_drop(ctx, &e.ty, 0)
        || crate::lower::hir_expr_diverges(&e)
        || crate::lower::affine::flow::base_local(&e).is_some()
    {
        return e;
    }
    let (ty, span) = (e.ty.clone(), e.span);
    let local = ctx.declare(Some(format!("{HELD}{}", ctx.locals.len())), ty.clone());
    let n = local.0;
    ctx.owed_at.insert(local, ctx.here());
    let flag = ctx.declare(Some(format!("{OWN}{n}")), HirTy::Prim(PrimTy::Bool));
    let h = ctx.held.last_mut().expect("checked above");
    // Set on one path of a condition only: both start out empty.
    h.lets.push(HirStmt::Let {
        local,
        init: crate::lower::throws::undef(&ty, Span::DUMMY),
    });
    h.lets.push(HirStmt::Let {
        local: flag,
        init: flag_value(false, Span::DUMMY),
    });
    let (breakables, try_depth) = (h.breakables, h.try_depth);
    let scope = &mut ctx.scopes[h.scope];
    scope.insert(format!("{REL}{n}"), local);
    scope.insert(format!("{OWN}{n}"), flag);
    ctx.err_frames.push(ErrFrame::Finally {
        block: release_block(n, Span::DUMMY),
        hir: Vec::new(),
        try_depth,
        breakables,
    });
    HirExpr {
        kind: HirExprKind::Block(Box::new(HirBlock {
            stmts: vec![
                HirStmt::Assign { local, value: e },
                HirStmt::Assign {
                    local: flag,
                    value: flag_value(true, Span::DUMMY),
                },
            ],
            trailing: Some(crate::lower::expr::hir_local(local, &ty, span)),
            label: None,
        })),
        ty,
        span,
    }
}

/// A collection with `index_put` whose values the compiler releases.
pub(crate) fn keeps_released(ctx: &LowerCtx<'_>, ty: &HirTy) -> bool {
    let HirTy::Struct(sid) = ty else {
        return false;
    };
    let d = ctx.struct_def(*sid);
    let value = match crate::lower::enum_base_name(&d.name) {
        crate::lower::expr::LIST | "core::collections::deque::Deque" => d.generic_args.first(),
        crate::lower::expr::DICT | "core::collections::sorted::SortedDict" => d.generic_args.get(1),
        _ => None,
    };
    value.is_some_and(|t| {
        affine(ctx, t) == Some(Kind::Auto) && crate::lower::expr::needs_drop(ctx, t, 0)
    })
}

/// The number of the local a value `hold` made is in.
fn held_local(e: &HirExpr) -> Option<u32> {
    let HirExprKind::Block(b) = &e.kind else {
        return None;
    };
    match (b.stmts.as_slice(), &b.trailing) {
        ([HirStmt::Assign { local, .. }, HirStmt::Assign { .. }], Some(t)) if matches!(t.kind, HirExprKind::Local(l) if l == *local) => {
            Some(local.0)
        }
        _ => None,
    }
}

/// `f(make())` with an `async fn` that is not awaited here: the body runs
/// after this statement, so the future holds on to what `make` gave
/// (`AsyncFuture::holding`).
pub(crate) fn outlive(ctx: &mut LowerCtx<'_>, expr: &Expr, e: HirExpr) -> HirExpr {
    if ctx.awaited == Some(expr.span)
        || !matches!(
            expr.kind,
            ExprKind::Call { .. } | ExprKind::MethodCall { .. }
        )
        || !is_future(ctx, &e.ty)
    {
        return e;
    }
    // Named arguments are bound first: `{ let a = ..; f(a) }`.
    let mut held: Vec<u32> = Vec::new();
    let mut call = &e;
    while let HirExprKind::Block(b) = &call.kind {
        for s in &b.stmts {
            if let HirStmt::Let { init, .. } = s {
                held.extend(held_local(init));
            }
        }
        let Some(t) = &b.trailing else { return e };
        call = t;
    }
    let HirExprKind::Call { args, .. } = &call.kind else {
        return e;
    };
    held.extend(args.iter().filter_map(held_local));
    let span = expr.span;
    held.into_iter().fold(e, |e, n| {
        // `{ let #was = #own; #own = false; #was }`: this place gives it up.
        let (own, was) = (format!("{OWN}{n}"), format!("#was{n}"));
        let stmt = |kind| Stmt { kind, span };
        let off = Expr {
            kind: ExprKind::Literal(nabic_ast::Literal::Bool(false)),
            span,
        };
        let owned = Expr {
            kind: ExprKind::Block(Block {
                stmts: vec![
                    stmt(StmtKind::Let {
                        name: was.clone(),
                        ty: None,
                        init: path_expr(&own, span),
                    }),
                    stmt(StmtKind::Assign(path_expr(&own, span), off)),
                ],
                trailing: Some(Box::new(path_expr(&was, span))),
                span,
                label: None,
            }),
            span,
        };
        let kept = path_expr(&format!("{REL}{n}"), span);
        let args = [owned, kept].map(nabic_ast::CallArg::Positional);
        // Without a span: not the program's use of an internal method.
        let call = crate::lower::expr::method_call_on(ctx, e, "holding", &args, Span::DUMMY);
        HirExpr { span, ..call }
    })
}

pub(crate) fn is_future(ctx: &LowerCtx<'_>, ty: &HirTy) -> bool {
    matches!(ty, HirTy::Struct(sid) if matches!(
        ctx.struct_def(*sid).name.split("__").next(),
        Some("core::future::AsyncFuture" | "core::future::TryAsyncFuture")
    ))
}

/// Close the releases owed since `mark` (err frames): on normal
/// completion of the scope they run after its value.
pub(crate) fn settle(
    ctx: &mut LowerCtx<'_>,
    mark: usize,
    stmts: &mut Vec<HirStmt>,
    trailing: &mut Option<HirExpr>,
    span: Span,
) {
    if ctx.err_frames.len() <= mark {
        return;
    }
    let mut blocks = Vec::new();
    while ctx.err_frames.len() > mark {
        match ctx.err_frames.pop() {
            Some(ErrFrame::Finally { block, .. }) => blocks.push(block),
            Some(f) => {
                // Not ours: frames nest, so this cannot happen.
                ctx.err_frames.push(f);
                break;
            }
            None => break,
        }
    }
    let ends = trailing
        .as_ref()
        .map_or_else(|| stmts_diverge(stmts), crate::lower::hir_expr_diverges);
    if ends {
        return;
    }
    if let Some(t) = trailing.take() {
        if t.ty == HirTy::Unit {
            stmts.push(HirStmt::Expr(t));
        } else {
            let ty = t.ty.clone();
            let tmp = ctx.declare(Some(format!("#val{}", ctx.locals.len())), ty.clone());
            stmts.push(HirStmt::Let {
                local: tmp,
                init: t,
            });
            *trailing = Some(crate::lower::expr::hir_local(tmp, &ty, span));
        }
    }
    for b in blocks {
        ctx.push_expected(HirTy::Unit);
        // The release has no span of its own: what it reports is here.
        let h = ctx.at_span(span, |ctx| crate::lower::expr::lower_block(ctx, &b));
        ctx.pop_expected();
        stmts.push(HirStmt::Expr(HirExpr {
            kind: HirExprKind::Block(Box::new(h)),
            ty: HirTy::Unit,
            span,
        }));
    }
}

pub(crate) fn stmts_diverge(stmts: &[HirStmt]) -> bool {
    stmts.last().is_some_and(|s| match s {
        HirStmt::Return(_)
        | HirStmt::Panic(_)
        | HirStmt::Break { .. }
        | HirStmt::Continue { .. } => true,
        HirStmt::Expr(e) => crate::lower::hir_expr_diverges(e),
        _ => false,
    })
}

/// `settle` for a body that is one expression (a closure's, a coroutine's).
pub(crate) fn settle_expr(ctx: &mut LowerCtx<'_>, mark: usize, e: HirExpr) -> HirExpr {
    if ctx.err_frames.len() <= mark {
        return e;
    }
    let (ty, span) = (e.ty.clone(), e.span);
    let mut stmts = Vec::new();
    let mut trailing = Some(e);
    settle(ctx, mark, &mut stmts, &mut trailing, span);
    let ty = if trailing.is_none() && ty != HirTy::Never {
        HirTy::Unit
    } else {
        ty
    };
    HirExpr {
        kind: HirExprKind::Block(Box::new(HirBlock {
            stmts,
            trailing,
            label: None,
        })),
        ty,
        span,
    }
}

/// `x = value` for a local with a release flag: the old value is
/// released first (after `value`, which may move it), then the flag set.
pub(crate) fn reassign(ctx: &mut LowerCtx<'_>, stmt: HirStmt, span: Span) -> HirStmt {
    let HirStmt::Assign { local, value } = stmt else {
        return stmt;
    };
    let Some(flag) = ctx.lookup(&format!("{OWN}{}", local.0)) else {
        return HirStmt::Assign { local, value };
    };
    let ty = value.ty.clone();
    let tmp = ctx.declare(Some(format!("#mv{}", local.0)), ty.clone());
    ctx.push_expected(HirTy::Unit);
    let release = crate::lower::expr::lower_block(ctx, &release_block(local.0, Span::DUMMY));
    ctx.pop_expected();
    let stmts = vec![
        HirStmt::Let {
            local: tmp,
            init: value,
        },
        HirStmt::Expr(HirExpr {
            kind: HirExprKind::Block(Box::new(release)),
            ty: HirTy::Unit,
            span,
        }),
        HirStmt::Assign {
            local,
            value: crate::lower::expr::hir_local(tmp, &ty, span),
        },
        HirStmt::Assign {
            local: flag,
            value: flag_value(true, Span::DUMMY),
        },
    ];
    HirStmt::Expr(HirExpr {
        kind: HirExprKind::Block(Box::new(HirBlock {
            stmts,
            trailing: None,
            label: None,
        })),
        ty: HirTy::Unit,
        span,
    })
}

/// `orig = value` where `value` reads a narrowing of `orig` that was just
/// given a new value: the old one is released before the store.
pub(crate) fn restore(ctx: &mut LowerCtx<'_>, stmt: HirStmt, span: Span) -> Vec<HirStmt> {
    let HirStmt::Assign { local, .. } = &stmt else {
        return vec![stmt];
    };
    let n = local.0;
    let Some(flag) = ctx.lookup(&format!("{OWN}{n}")) else {
        return vec![stmt];
    };
    ctx.push_expected(HirTy::Unit);
    let release = crate::lower::expr::lower_block(ctx, &release_block(n, Span::DUMMY));
    ctx.pop_expected();
    vec![
        HirStmt::Expr(HirExpr {
            kind: HirExprKind::Block(Box::new(release)),
            ty: HirTy::Unit,
            span,
        }),
        stmt,
        HirStmt::Assign {
            local: flag,
            value: flag_value(true, Span::DUMMY),
        },
    ]
}
