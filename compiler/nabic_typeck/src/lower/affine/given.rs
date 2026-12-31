//! Values given to a function value. A call through one cannot see what
//! the callee keeps, so it takes what it is passed. Where a parameter's
//! type is one the compiler releases, the call passes one more argument:
//! a bit per parameter the caller owned. The function behind the value is
//! a thunk that calls the real one and releases what came with its bit and
//! was not kept. An element a container only shows (`l.retain(f)`) comes
//! without it and stays the container's. Other function types are as they
//! were.
//!
//! What the thunks call (`Helpers`) is made before the check, which has to
//! see every body; the thunks after it, from what it found.

#[allow(clippy::wildcard_imports)]
use crate::lower::affine::*;
use crate::{HirLocal, HirParam};
use nabic_ir_common::PrimOp;

/// What each call of a function value gives: the parameter and the flag of
/// the local it comes from.
pub(crate) type Gifts = Vec<(u32, LocalId)>;

/// Functions a thunk ends a value with.
#[derive(Default)]
pub(crate) struct Helpers {
    /// `fn(T)`: releases it.
    drops: HashMap<HirTy, FunctionId>,
    /// `fn(Future, bool, T) -> Future`: the future releases it when done.
    holds: HashMap<(HirTy, HirTy), FunctionId>,
}

/// A parameter of type `ty` comes with a bit.
fn marked(ctx: &LowerCtx<'_>, ty: &HirTy) -> bool {
    affine(ctx, ty) == Some(Kind::Auto) && crate::lower::expr::needs_drop(ctx, ty, 0)
}

/// The parameter types of a function value `ty`, if a call of it passes
/// the bits.
fn marked_fn<'t>(ctx: &LowerCtx<'_>, ty: &'t HirTy) -> Option<&'t [HirTy]> {
    let (HirTy::Fn(args, ..) | HirTy::Closure { args, .. }) = ty else {
        return None;
    };
    (!ty.is_c_fn() && args.iter().any(|t| marked(ctx, t))).then_some(args)
}

/// The function `e` makes a value of, if its calls pass the bits.
fn made(ctx: &LowerCtx<'_>, e: &HirExpr) -> Option<FunctionId> {
    match &e.kind {
        HirExprKind::FnRef(id) => marked_fn(ctx, &e.ty).map(|_| *id),
        HirExprKind::ClosureValue { fn_id, arg_tys, .. } => {
            arg_tys.iter().any(|t| marked(ctx, t)).then_some(*fn_id)
        }
        _ => None,
    }
}

fn fresh(ctx: &LowerCtx<'_>) -> FunctionId {
    let id = FunctionId(ctx.env.sink.next_id.get());
    ctx.env.sink.next_id.set(id.0 + 1);
    id
}

fn thunk(
    id: FunctionId,
    params: Vec<HirParam>,
    locals: Vec<HirLocal>,
    ret_ty: HirTy,
    body: HirBlock,
    span: Span,
) -> HirFunction {
    HirFunction {
        id,
        def_id: None,
        name: format!("__thunk_{}", id.0),
        params,
        locals,
        ret_ty,
        body: Some(body),
        is_async: false,
        is_generator: false,
        span,
        facts: nabic_ir_common::FnFacts::default(),
    }
}

fn param(ctx: &mut LowerCtx<'_>, name: &str, ty: &HirTy) -> HirParam {
    HirParam {
        name: name.to_owned(),
        local: ctx.declare(Some(name.to_owned()), ty.clone()),
        ty: ty.clone(),
        by_ref: false,
    }
}

/// The helpers for every function value of `functions` and the lifted
/// bodies.
pub(crate) fn helpers(env: &Env<'_>, functions: &[HirFunction]) -> Helpers {
    let mut out = Helpers::default();
    if env.names.lang_item("drop_method").is_empty() {
        return out;
    }
    let no_subst = HashMap::default();
    let ctx = LowerCtx::new(env, &no_subst, None, Span::DUMMY);
    // Making a helper may lift more bodies.
    let mut seen = 0;
    loop {
        let mut wants: Vec<(HirTy, HirTy, Span)> = Vec::new();
        let n = {
            let extras = env.sink.extras.borrow();
            let first = if seen == 0 { functions } else { &[] };
            for f in first.iter().chain(&extras[seen..]) {
                let Some(b) = &f.body else { continue };
                crate::each_block(b, &mut |e| {
                    if made(&ctx, e).is_none() {
                        return;
                    }
                    let (args, ret) = match (&e.kind, &e.ty) {
                        (
                            HirExprKind::ClosureValue {
                                arg_tys, ret_ty, ..
                            },
                            _,
                        ) => (arg_tys, ret_ty),
                        (_, HirTy::Fn(a, r, _)) => (a, &**r),
                        _ => return,
                    };
                    for t in args.iter().filter(|t| marked(&ctx, t)) {
                        wants.push((t.clone(), ret.clone(), f.span));
                    }
                });
            }
            extras.len()
        };
        for (ty, ret, span) in wants {
            if is_future(&ctx, &ret) {
                if !out.holds.contains_key(&(ret.clone(), ty.clone())) {
                    let id = hold_fn(&ctx, &ret, &ty, span);
                    out.holds.insert((ret, ty), id);
                }
            } else {
                out.drops
                    .entry(ty)
                    .or_insert_with_key(|ty| drop_fn(&ctx, ty, span));
            }
        }
        if n == env.sink.extras.borrow().len() && seen == n {
            return out;
        }
        seen = n;
    }
}

fn drop_fn(ctx: &LowerCtx<'_>, ty: &HirTy, span: Span) -> FunctionId {
    let id = fresh(ctx);
    let mut c = LowerCtx::with_subst(ctx.env, std::borrow::Cow::default(), None, span);
    let p = param(&mut c, "#v", ty);
    let v = crate::lower::expr::hir_local(p.local, ty, span);
    let stmts = crate::lower::expr::drop_glue(&mut c, v, span, 0);
    let body = HirBlock {
        stmts,
        trailing: None,
        label: None,
    };
    let f = thunk(id, vec![p], c.into_locals(), HirTy::Unit, body, span);
    ctx.env.sink.extras.borrow_mut().push(f);
    id
}

fn hold_fn(ctx: &LowerCtx<'_>, future: &HirTy, ty: &HirTy, span: Span) -> FunctionId {
    let id = fresh(ctx);
    let mut c = LowerCtx::with_subst(ctx.env, std::borrow::Cow::default(), None, span);
    let params = vec![
        param(&mut c, "#f", future),
        param(&mut c, "#o", &HirTy::Prim(PrimTy::Bool)),
        param(&mut c, "#v", ty),
    ];
    let f = crate::lower::expr::hir_local(params[0].local, future, span);
    let args = ["#o", "#v"].map(|n| nabic_ast::CallArg::Positional(path_expr(n, span)));
    let v = crate::lower::expr::method_call_on(&mut c, f, "holding", &args, Span::DUMMY);
    let body = HirBlock {
        stmts: Vec::new(),
        trailing: Some(v),
        label: None,
    };
    let f = thunk(id, params, c.into_locals(), future.clone(), body, span);
    ctx.env.sink.extras.borrow_mut().push(f);
    id
}

/// What each call of a function value in `b` gives, in the order `each_*`
/// visits them.
pub(crate) fn in_order(
    ctx: &LowerCtx<'_>,
    b: &HirBlock,
    gifts: &HashMap<usize, Gifts>,
) -> Vec<Gifts> {
    let mut out = Vec::new();
    crate::each_block(b, &mut |e| {
        if called(ctx, e) {
            out.push(gifts.get(&addr(e)).cloned().unwrap_or_default());
        }
    });
    out
}

/// `e` calls a function value that takes the bits.
fn called(ctx: &LowerCtx<'_>, e: &HirExpr) -> bool {
    match &e.kind {
        HirExprKind::CallIndirect { callee, .. } => marked_fn(ctx, &callee.ty).is_some(),
        HirExprKind::CallClosure { arg_tys, .. } => arg_tys.iter().any(|t| marked(ctx, t)),
        _ => false,
    }
}

const fn usize_of(v: i128) -> HirExpr {
    HirExpr {
        kind: HirExprKind::Const(ConstVal::Int {
            value: v,
            ty: PrimTy::Usize,
        }),
        ty: HirTy::Prim(PrimTy::Usize),
        span: Span::DUMMY,
    }
}

fn op(op: PrimOp, lhs: HirExpr, rhs: HirExpr, ty: PrimTy) -> HirExpr {
    HirExpr {
        kind: HirExprKind::PrimBinOp {
            op,
            lhs: Box::new(lhs),
            rhs: Box::new(rhs),
        },
        ty: HirTy::Prim(ty),
        span: Span::DUMMY,
    }
}

const fn block(stmts: Vec<HirStmt>, trailing: Option<HirExpr>) -> HirBlock {
    HirBlock {
        stmts,
        trailing,
        label: None,
    }
}

fn when(cond: HirExpr, then: HirBlock, els: Option<HirExpr>) -> HirExpr {
    let ty = els.as_ref().map_or(HirTy::Unit, |e| e.ty.clone());
    HirExpr {
        kind: HirExprKind::If {
            cond: Box::new(cond),
            then_block: Box::new(then),
            else_branch: els.map(Box::new),
        },
        ty,
        span: Span::DUMMY,
    }
}

/// The bits of `gifts`, whose flags are clear from here on.
fn bits(gifts: &Gifts, locals: &mut Vec<HirLocal>) -> HirExpr {
    let flag = |l| crate::lower::expr::hir_local(l, &HirTy::Prim(PrimTy::Bool), Span::DUMMY);
    let each = gifts.iter().map(|&(i, l)| {
        let set = block(Vec::new(), Some(usize_of(1 << i)));
        when(flag(l), set, Some(usize_of(0)))
    });
    let Some(all) = each.reduce(|a, b| op(PrimOp::BitOr, a, b, PrimTy::Usize)) else {
        return usize_of(0);
    };
    let m = LocalId(u32::try_from(locals.len()).expect("too many locals"));
    locals.push(HirLocal {
        id: m,
        name: None,
        ty: HirTy::Prim(PrimTy::Usize),
        boxed: false,
    });
    let mut stmts = vec![HirStmt::Let {
        local: m,
        init: all,
    }];
    stmts.extend(gifts.iter().map(|&(_, l)| HirStmt::Assign {
        local: l,
        value: flag_value(false, Span::DUMMY),
    }));
    let v = crate::lower::expr::hir_local(m, &HirTy::Prim(PrimTy::Usize), Span::DUMMY);
    HirExpr {
        kind: HirExprKind::Block(Box::new(block(stmts, Some(v)))),
        ty: HirTy::Prim(PrimTy::Usize),
        span: Span::DUMMY,
    }
}

/// Makes the thunks and passes the bits. `gifts`: per function, as
/// `in_order` had them.
pub(crate) struct Thunks<'h> {
    pub(crate) helpers: &'h Helpers,
    /// Function -> its parameters (without an environment) and result.
    pub(crate) sigs: HashMap<FunctionId, Sig>,
    pub(crate) sums: Sums,
    made: HashMap<FunctionId, FunctionId>,
    out: Vec<HirFunction>,
}

pub(crate) struct Sig {
    env: Option<HirTy>,
    params: Vec<(HirTy, bool)>,
    ret: HirTy,
    span: Span,
}

impl Sig {
    pub(crate) fn of(f: &HirFunction) -> Self {
        let env = f.params.first().filter(|p| is_env(p));
        Self {
            env: env.map(|p| p.ty.clone()),
            params: f.params[usize::from(env.is_some())..]
                .iter()
                .map(|p| (p.ty.clone(), p.by_ref))
                .collect(),
            ret: f.ret_ty.clone(),
            span: f.span,
        }
    }
}

fn is_env(p: &HirParam) -> bool {
    p.name == "__env" || p.name == "#env"
}

impl<'h> Thunks<'h> {
    pub(crate) fn new(helpers: &'h Helpers, sigs: HashMap<FunctionId, Sig>, sums: Sums) -> Self {
        Self {
            helpers,
            sigs,
            sums,
            made: HashMap::default(),
            out: Vec::new(),
        }
    }

    pub(crate) fn finish(self) -> Vec<HirFunction> {
        self.out
    }

    pub(crate) fn body(&mut self, ctx: &LowerCtx<'_>, f: &mut HirFunction, gifts: Vec<Gifts>) {
        let Some(body) = &mut f.body else { return };
        let locals = &mut f.locals;
        let mut gifts = gifts.into_iter();
        crate::each_block_mut(body, &mut |e| {
            if called(ctx, e) {
                let mask = bits(&gifts.next().unwrap_or_default(), locals);
                if let HirExprKind::CallIndirect { args, .. }
                | HirExprKind::CallClosure { args, .. } = &mut e.kind
                {
                    args.push(mask);
                }
                return;
            }
            let Some(id) = made(ctx, e) else { return };
            let by = self.of(ctx, id);
            if let HirExprKind::FnRef(id) | HirExprKind::ClosureValue { fn_id: id, .. } =
                &mut e.kind
            {
                *id = by;
            }
        });
    }

    /// The thunk of `id`.
    fn of(&mut self, ctx: &LowerCtx<'_>, id: FunctionId) -> FunctionId {
        if let Some(t) = self.made.get(&id) {
            return *t;
        }
        let Some(sig) = self.sigs.get(&id) else {
            return id;
        };
        let by = fresh(ctx);
        self.made.insert(id, by);
        let span = sig.span;
        let first = usize::from(sig.env.is_some());
        let mut c = LowerCtx::with_subst(ctx.env, std::borrow::Cow::default(), None, span);
        let mut params: Vec<HirParam> = Vec::new();
        params.extend(sig.env.iter().map(|t| param(&mut c, "#env", t)));
        for (i, (t, by_ref)) in sig.params.iter().enumerate() {
            let mut p = param(&mut c, &format!("#a{i}"), t);
            p.by_ref = *by_ref;
            params.push(p);
        }
        let local = |p: &HirParam| crate::lower::expr::hir_local(p.local, &p.ty, span);
        let args: Vec<HirExpr> = params.iter().map(local).collect();
        let given = param(&mut c, "#given", &HirTy::Prim(PrimTy::Usize));
        let call = |callee, args, ty: &HirTy| HirExpr {
            kind: HirExprKind::Call { callee, args },
            ty: ty.clone(),
            span,
        };
        let mut v = call(id, args, &sig.ret);
        let ret = &sig.ret;
        let mut stmts = Vec::new();
        let mut ends = Vec::new();
        for (i, (t, by_ref)) in sig.params.iter().enumerate() {
            let at = u32::try_from(i + first).unwrap_or(u32::MAX);
            if *by_ref || i > 31 || self.sums.keeps(id, at) || !marked(ctx, t) {
                continue;
            }
            let owned = op(
                PrimOp::Ne,
                op(
                    PrimOp::BitAnd,
                    local(&given),
                    usize_of(1 << i),
                    PrimTy::Usize,
                ),
                usize_of(0),
                PrimTy::Bool,
            );
            let x = local(&params[i + first]);
            if is_future(ctx, ret) {
                if let Some(&h) = self.helpers.holds.get(&(ret.clone(), t.clone())) {
                    v = call(h, vec![v, owned, x], ret);
                }
            } else if apart(ctx, ret)
                && let Some(&d) = self.helpers.drops.get(t)
            {
                let end = call(d, vec![x], &HirTy::Unit);
                let end = block(vec![HirStmt::Expr(end)], None);
                ends.push(HirStmt::Expr(when(owned, end, None)));
            }
        }
        let trailing = if ends.is_empty() || *ret == HirTy::Never {
            Some(v)
        } else if *ret == HirTy::Unit {
            stmts.push(HirStmt::Expr(v));
            None
        } else {
            let r = c.declare(None, ret.clone());
            stmts.push(HirStmt::Let { local: r, init: v });
            Some(crate::lower::expr::hir_local(r, ret, span))
        };
        stmts.extend(ends);
        params.push(given);
        let body = block(stmts, trailing);
        self.out.push(thunk(
            by,
            params,
            c.into_locals(),
            sig.ret.clone(),
            body,
            span,
        ));
        by
    }
}

/// A result of type `ty` holds on to no argument: a value with an owner of
/// its own may be a view of one, which the caller still uses.
fn apart(ctx: &LowerCtx<'_>, ty: &HirTy) -> bool {
    match ty {
        HirTy::Throws { ok, err } => apart(ctx, ok) && apart(ctx, err),
        HirTy::Tuple(ts) | HirTy::Sum(ts) => ts.iter().all(|t| apart(ctx, t)),
        t => affine(ctx, t).is_none() && !is_future(ctx, t),
    }
}
