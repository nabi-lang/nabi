//! Help for an unknown method: the names a type answers to.

#[allow(clippy::wildcard_imports)]
use crate::lower::*;

/// Names of the methods (taking `self`) a user calls on `ty`, sorted:
/// visible, and neither they nor their trait's declaration marked
/// `#[doc(hidden)]` or `#[internal]` (left out of completion and docs).
pub(crate) fn method_names(ctx: &LowerCtx<'_>, ty: &HirTy) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let drop_trait = ctx.lang("drop_method");
    let user = |name: &str, info: Option<&MethodInfo>, def: Option<&FnDef>| {
        let tr = info.and_then(|i| i.trait_name.as_deref());
        let hidden_decl = tr
            .and_then(|t| ctx.env.trait_of(t)?.decls.get(name))
            .is_some_and(|d| nabic_ast::doc_hidden(&d.attrs));
        // A method of a trait the caller cannot name, or `drop` (only the
        // compiler calls it), is not one to suggest.
        let callable = tr.is_none_or(|t| {
            t != drop_trait
                && ctx
                    .env
                    .names
                    .type_vis(t)
                    .is_none_or(|v| ctx.is_visible(&module_of(t), v))
        });
        info.is_none_or(|i| ctx.is_visible(&i.module, i.vis))
            && callable
            && !hidden_decl
            && def.is_none_or(|d| {
                !nabic_ast::doc_hidden(&d.attrs)
                    && d.params.first().is_some_and(|p| p.name == "self")
            })
    };
    if let Some(target) = resolve::method_target_for(ty) {
        for ((t, name), ids) in ctx.env.all_methods() {
            if *t == target
                && ids.iter().any(|id| {
                    let def = match ctx.env.decl(*id) {
                        Some(MethodOrFn::Fn(d)) => Some(*d),
                        Some(MethodOrFn::Method { fn_def, .. }) => Some(&**fn_def),
                        None => None,
                    };
                    user(name, ctx.env.method_info(*id), def)
                        && ctx.sig_by_id(*id).param_names.first().map(String::as_str)
                            == Some("self")
                })
            {
                out.push(name.clone());
            }
        }
    }
    if let Some(base) = generic_base(ctx, ty) {
        for ((b, name), gms) in ctx.env.all_generic_methods() {
            if *b == base
                && gms
                    .iter()
                    .any(|gm| user(name, Some(&gm.info), Some(&gm.def)))
            {
                out.push(name.clone());
            }
        }
    }
    let all = |_: &Impl| true;
    for (gi, _) in ctx.generic_impls(ty, Pick::Where(&all), 0) {
        for (name, gm) in &gi.methods {
            if user(name, Some(&gm.info), Some(&gm.def)) {
                out.push(name.clone());
            }
        }
    }
    out.retain(|n| !n.is_empty() && !n.starts_with("__") && !n.contains(['#', '/']));
    out.sort();
    out.dedup();
    out
}

/// The name generic impls of `ty` are filed under (`List__i32` gives
/// `List`).
fn generic_base(ctx: &LowerCtx<'_>, ty: &HirTy) -> Option<String> {
    let (name, generic_args) = match ty {
        HirTy::Struct(id) => {
            let d = ctx.struct_def(*id);
            (d.name, d.generic_args)
        }
        HirTy::Enum(id) => {
            let d = ctx.enum_def(*id);
            (d.name, d.generic_args)
        }
        HirTy::Prim(p) => (p.name().to_owned(), Vec::new()),
        HirTy::GcBuf(_) => (resolve::GC_BUF.to_owned(), Vec::new()),
        _ => return None,
    };
    Some(if generic_args.is_empty() {
        name
    } else {
        expr::enum_base_name(&name).to_owned()
    })
}

/// A type of the standard library or a primitive: never suggest an impl
/// on it.
fn is_std(ctx: &LowerCtx<'_>, ty: &HirTy) -> bool {
    match ty {
        HirTy::Struct(id) => nabic_core::in_toolchain(&ctx.struct_name(*id)),
        HirTy::Enum(id) => nabic_core::in_toolchain(&ctx.enum_name(*id)),
        HirTy::Prim(_) | HirTy::GcBuf(_) | HirTy::Array(..) => true,
        _ => false,
    }
}

/// The span of the first `name` after `recv` within the call `span`.
fn method_span(ctx: &LowerCtx<'_>, recv: Span, span: Span, name: &str) -> Option<Span> {
    let text = ctx.src(span)?;
    let from = recv.end.checked_sub(span.start)? as usize;
    let at = from + text.get(from..)?.find(name)?;
    ctx.sub_span(span, at, at + name.len())
}

/// `r.f(x)` where `f` is a field holding a function or a callable value:
/// a call through a field needs parentheses, `(r.f)(x)`, as a method call
/// never looks at fields.
fn callable_field_help(
    ctx: &LowerCtx<'_>,
    recv: &HirExpr,
    method: &str,
    recv_src: Option<&str>,
    span: Span,
) -> Option<String> {
    let HirTy::Struct(id) = &recv.ty else {
        return None;
    };
    let field = ctx
        .struct_def(*id)
        .fields
        .into_iter()
        .find(|f| f.name == method)?;
    let call = ctx.lang("call_trait");
    let callable = matches!(field.ty, HirTy::Fn(..) | HirTy::Closure { .. })
        || !call.is_empty() && ctx.has_trait(&field.ty, call);
    if !callable {
        return None;
    }
    let r = recv_src.unwrap_or("x");
    if let (Some(src), Some(at)) = (recv_src, method_span(ctx, recv.span, span, method)) {
        let whole = Span {
            start: recv.span.start,
            end: at.end,
            ..recv.span
        };
        ctx.fix_last(whole, format!("({src}.{method})"), "call the field");
    }
    Some(format!(
        "`{method}` is a field of `{}` of type `{}`, which is callable: call it as \
         `({r}.{method})(..)`",
        ctx.ty_name(&recv.ty),
        ctx.ty_name(&field.ty)
    ))
}

/// Help for `recv.method(..)`, which `recv`'s type lacks; a fix where
/// the help is a concrete replacement. Call right after the error.
pub(crate) fn no_method_help(
    ctx: &LowerCtx<'_>,
    recv: &HirExpr,
    method: &str,
    span: Span,
) -> String {
    let ty = &recv.ty;
    let shown = ctx.ty_name(ty);
    let names = method_names(ctx, ty);
    let has = |m: &str| names.iter().any(|n| n == m);
    let recv_src = ctx
        .src(recv.span)
        .filter(|_| recv.span.file == span.file && recv.span.end <= span.end);
    if let Some(h) = read_only_view_help(ctx, ty, method, recv_src) {
        return h;
    }
    if let Some(h) = callable_field_help(ctx, recv, method, recv_src, span) {
        return h;
    }
    let r = recv_src.unwrap_or("x");
    // A frozen collection never changes: what to change is a copy.
    if let Some(base) = ["FrozenList", "FrozenDict", "FrozenSet"]
        .into_iter()
        .find(|b| shown.starts_with(&format!("{b}<")))
        && !has(method)
    {
        let to = match base {
            "FrozenList" => "to_list",
            "FrozenDict" => "to_dict",
            _ => "to_set",
        };
        return format!(
            "a `{base}` never changes, so other threads can read it without a lock; to \
                 change the elements, make a copy that can: `let ys = {r}.{to}();`"
        );
    }
    if let Some((plain, help)) = twin_help(ctx, ty, method, &format!("{r}.")) {
        if let Some(at) = method_span(ctx, recv.span, span, method) {
            ctx.sure_fix_last(at, plain, format!("use `{plain}`"));
        }
        return help;
    }
    // `n.to_f64()`: a number converts with `as` (only floats have `to_f64`).
    if let (HirTy::Prim(p), Some(to)) = (ty, method.strip_prefix("to_")) {
        let num = |t: &PrimTy| t.is_int() || t.is_float();
        if num(p) && crate::ty::prim_named(to).is_some_and(|t| num(&t)) {
            return if p.is_int() && to.starts_with(['i', 'u']) {
                format!("convert with `{r} as {to}` (wraps), or `try {r}.try_into::<{to}>()`")
            } else {
                format!("a number converts with `as`: `{r} as {to}`")
            };
        }
    }
    let pick = nabic_diagnostic::suggest(method, names.iter().map(String::as_str));
    if let Some(s) = pick {
        if let Some(at) = method_span(ctx, recv.span, span, method) {
            ctx.sure_fix_last(at, s, format!("use `{s}`"));
        }
        return format!("did you mean `{s}`?");
    }
    if is_std(ctx, ty) {
        let mut close: Vec<&str> = names.iter().map(String::as_str).collect();
        close.sort_by_key(|n| nabic_diagnostic::edit_distance(method, n));
        close.truncate(6);
        if close.is_empty() {
            return format!("`{shown}` has no methods; pass it to a function instead");
        }
        let list: Vec<String> = close.iter().map(|n| format!("`{n}`")).collect();
        return format!(
            "`{shown}` is a standard type; call one of its methods, such as {}",
            list.join(", ")
        );
    }
    format!(
        "add `fn {method}(self, ..)` in an `impl {shown} {{ .. }}` block, or import a trait \
         that provides it"
    )
}

/// Help for `try_x` / `x_or_none`, which `ty` lacks while it has `x`: a
/// function has one failure channel and `try?` turns a throw into `none`,
/// so the plain name is the one to call. `owner` is what goes before the
/// name (`s.`, `Path::`). `None` when `x` is missing, or for `try_x` when
/// `x` does not throw (another meaning).
pub(crate) fn twin_help<'n>(
    ctx: &LowerCtx<'_>,
    ty: &HirTy,
    name: &'n str,
    owner: &str,
) -> Option<(&'n str, String)> {
    let (plain, try_form) = match name.strip_prefix("try_") {
        Some(p) => (p, true),
        None => (name.strip_suffix("_or_none")?, false),
    };
    if plain.is_empty() {
        return None;
    }
    let throws = |t: &nabic_ast::ThrowsKind| !matches!(t, nabic_ast::ThrowsKind::None);
    let throws = match crate::lower::expr::pick_method(ctx, ty, plain, None).ok()?? {
        crate::lower::expr::MethodPick::Concrete(id) => match ctx.env.decl(id)? {
            MethodOrFn::Fn(d) => throws(&d.throws),
            MethodOrFn::Method { fn_def, .. } => throws(&fn_def.throws),
        },
        crate::lower::expr::MethodPick::Generic(gm) => throws(&gm.def.throws),
    };
    let call = format!("{owner}{plain}(..)");
    let help = match (try_form, throws) {
        (true, true) => format!(
            "`{plain}` throws its error itself; there is no `try_` form: write `try {call}`"
        ),
        (true, false) => return None,
        (false, true) => format!("`try?` gives `none` for `{plain}`'s error: write `try? {call}`"),
        (false, false) => format!("`{plain}` gives `none` itself: write `{call}`"),
    };
    Some((plain, help))
}

/// Help for `Type::name(..)` (`display`), which type `full` lacks. Call
/// right after the error.
pub(crate) fn no_assoc_help(ctx: &LowerCtx<'_>, full: &str, name: &str, display: &str, span: Span) {
    if path_twin_help(ctx, full, name, display, span) {
        return;
    }
    if let Some(help) = crate::lower::reflect::inspect_help_key(ctx, full, name) {
        ctx.help_last(Some(help));
        return;
    }
    near_assoc_help(ctx, &assoc_fns(ctx, full), name, display, span);
}

/// `Type::name`, not called, where the type is in scope and has no such
/// constant or function: the error, naming the closest one it has.
/// `None` when the path before `name` is no type.
pub(crate) fn no_assoc_item(ctx: &LowerCtx<'_>, segs: &[&str], span: Span) -> Option<HirExpr> {
    let (name, owner) = segs.split_last()?;
    let bound = match owner {
        ["Self"] => ctx.self_ty.clone(),
        [one] => ctx.ty_subst.get(*one).cloned(),
        [] => return None,
        _ => None,
    };
    let full = match (&bound, owner) {
        (Some(t), _) => crate::lower::expr::const_owner(ctx, t)?,
        (None, [prim]) if crate::ty::prim_named(prim).is_some() => (*prim).to_owned(),
        _ => ctx.canon_type(owner)?,
    };
    let e = ctx.unknown_name(
        Code::UNRESOLVED_NAME,
        span,
        format!(
            "no associated constant or function `{name}` on `{}`",
            ctx.owner_name(&full)
        ),
        None,
    );
    let prefix = format!("{full}::");
    let from = ctx.access_module();
    let mut consts: Vec<String> = (ctx.env.consts.keys())
        .filter_map(|k| {
            let n = k.strip_prefix(&prefix).filter(|n| !n.contains("::"))?;
            let visible = (ctx.env.assoc_home(k))
                .is_none_or(|(m, vis)| crate::lower::visible_from(&from, m, *vis));
            visible.then(|| n.to_owned())
        })
        .collect();
    consts.sort();
    let names = [&consts[..], &assoc_fns(ctx, &full)].concat();
    let display = ctx.shown_path(segs);
    let near = near_assoc_help(ctx, &names, name, &display, span);
    if !near && !consts.is_empty() && consts.len() <= 8 {
        let list: Vec<String> = consts.iter().map(|c| format!("`{c}`")).collect();
        ctx.help_last(Some(format!("available constants: {}", list.join(", "))));
    }
    Some(e)
}

/// The functions a user writes after `Type::`, methods included.
fn assoc_fns(ctx: &LowerCtx<'_>, full: &str) -> Vec<String> {
    let ty = ctx
        .lookup_struct(full)
        .map(HirTy::Struct)
        .or_else(|| ctx.lookup_enum(full).map(HirTy::Enum))
        .or_else(|| crate::ty::prim_named(full).map(HirTy::Prim));
    let target = ty.as_ref().and_then(resolve::method_target_for);
    let user = |info: Option<&MethodInfo>, attrs: &[nabic_ast::Attribute]| {
        info.is_none_or(|i| ctx.is_visible(&i.module, i.vis)) && !nabic_ast::doc_hidden(attrs)
    };
    let attrs = |id: FunctionId| {
        ctx.env.decl(id).map_or_default(|d| match d {
            MethodOrFn::Fn(d) => d.attrs.clone(),
            MethodOrFn::Method { fn_def, .. } => fn_def.attrs.clone(),
        })
    };
    let concrete = (ctx.env.all_methods().iter())
        .filter(|((t, _), _)| Some(t) == target.as_ref())
        .filter(|(_, ids)| {
            ids.iter()
                .any(|id| user(ctx.env.method_info(*id), &attrs(*id)))
        })
        .map(|((_, n), _)| n.clone());
    let generic = (ctx.env.all_generic_methods().iter())
        .filter(|((b, _), _)| b == full)
        .filter(|(_, gms)| gms.iter().any(|g| user(Some(&g.info), &g.def.attrs)))
        .map(|((_, n), _)| n.clone());
    let mut out: Vec<String> = concrete.chain(generic).collect();
    out.retain(|n| !n.is_empty() && !n.starts_with("__") && !n.contains(['#', '/']));
    out.sort();
    out.dedup();
    out
}

/// "did you mean `Type::x`?" for the one of `names` closest to `name`,
/// with its fix, on the diagnostic just emitted.
fn near_assoc_help(
    ctx: &LowerCtx<'_>,
    names: &[String],
    name: &str,
    display: &str,
    span: Span,
) -> bool {
    let Some(near) = nabic_diagnostic::suggest(name, names.iter().map(String::as_str)) else {
        return false;
    };
    let owner = display.rsplit_once("::").map_or("", |(o, _)| o);
    ctx.help_last(Some(format!("did you mean `{owner}::{near}`?")));
    let at = ctx
        .src(span)
        .and_then(|t| t.find(&format!("::{name}")))
        .and_then(|i| ctx.sub_span(span, i + 2, i + 2 + name.len()));
    if let Some(at) = at {
        ctx.sure_fix_last(at, near, format!("use `{near}`"));
    }
    true
}

/// `twin_help` for `Type::name(..)`: the help and a fix naming the plain
/// function; false when there is none.
fn path_twin_help(ctx: &LowerCtx<'_>, full: &str, name: &str, display: &str, span: Span) -> bool {
    let Some(ty) = ctx
        .lookup_struct(full)
        .map(HirTy::Struct)
        .or_else(|| ctx.lookup_enum(full).map(HirTy::Enum))
    else {
        return false;
    };
    let owner = display
        .rsplit_once("::")
        .map_or(String::new(), |(o, _)| format!("{o}::"));
    let Some((plain, help)) = twin_help(ctx, &ty, name, &owner) else {
        return false;
    };
    let at = ctx
        .src(span)
        .and_then(|t| t.find(name))
        .and_then(|i| ctx.sub_span(span, i, i + name.len()));
    if let Some(at) = at {
        ctx.sure_fix_last(at, plain, format!("use `{plain}`"));
    }
    ctx.help_last(Some(help));
    true
}

/// Methods a `SliceMut` has and the read-only `Slice` lacks.
const VIEW_WRITES: &[&str] = &[
    "index_set",
    "fill",
    "swap",
    "reverse",
    "sort",
    "sort_by",
    "sort_by_key",
    "copy_from_slice",
];

/// `xs[a:b].sort()` / `s[i] = x` on a `Slice`: name the writable view.
fn read_only_view_help(
    ctx: &LowerCtx<'_>,
    ty: &HirTy,
    method: &str,
    recv_src: Option<&str>,
) -> Option<String> {
    let HirTy::Struct(id) = ty else {
        return None;
    };
    let def = ctx.struct_def(*id);
    if expr::enum_base_name(&def.name) != "core::collections::slice::Slice"
        || !VIEW_WRITES.contains(&method)
    {
        return None;
    }
    let elem = def
        .generic_args
        .first()
        .map_or_else(|| "T".to_owned(), |t| ctx.ty_name(t));
    let src = recv_src
        .filter(|s| s.contains('[') && s.ends_with(']'))
        .unwrap_or("xs[a:b]");
    Some(format!(
        "`{}` is a read-only view; a view that writes the list is a `SliceMut<{elem}>`: \
         `let s: SliceMut<{elem}> = {src};`",
        ctx.ty_name(ty)
    ))
}

/// `T` of `T | none` (a sum of the rest when there are more).
pub(crate) fn some_part(ty: &HirTy) -> Option<HirTy> {
    let HirTy::Sum(cases) = ty else {
        return None;
    };
    if !cases.contains(&HirTy::None) {
        return None;
    }
    let rest: Vec<HirTy> = cases
        .iter()
        .filter(|c| **c != HirTy::None)
        .cloned()
        .collect();
    match rest.as_slice() {
        [] => None,
        [t] => Some(t.clone()),
        _ => Some(HirTy::sum(rest)),
    }
}

/// A literal to write after `??` for a value of type `ty`.
pub(crate) const fn default_lit(ty: &HirTy) -> Option<&'static str> {
    let HirTy::Prim(p) = ty else {
        return None;
    };
    Some(match p {
        PrimTy::F32 | PrimTy::F64 => "0.0",
        PrimTy::Bool => "false",
        PrimTy::Char => "'\\0'",
        PrimTy::Str => "\"\"",
        PrimTy::CChar => return None,
        _ => "0",
    })
}

/// Source text of `span` short enough to quote in a help.
pub(crate) fn short_src<'c>(ctx: &'c LowerCtx<'_>, span: Span) -> Option<&'c str> {
    // A value a macro made is at the macro's name (`m!(..)`), which is
    // not the value.
    let after = Span {
        start: span.end,
        end: span.end + 2,
        ..span
    };
    if ctx
        .src(after)
        .is_some_and(|t| matches!(t, "!(" | "![" | "!{"))
    {
        return None;
    }
    ctx.src(span)
        .filter(|t| !t.is_empty() && t.len() <= 40 && !t.contains('\n'))
}

/// The ways to get the value out of `v: T | none`.
pub(crate) fn optional_forms(ctx: &LowerCtx<'_>, v: &str, some: &HirTy) -> String {
    let t = ctx.ty_name(some);
    let d = default_lit(some).unwrap_or("default");
    let x = if v == "x" { "y" } else { "x" };
    format!(
        "write `{v} ?? {d}`, `if let {x} = {v} {{ .. }}`, or \
         `match {v} {{ {x}: {t} => .., none => .. }}`"
    )
}
