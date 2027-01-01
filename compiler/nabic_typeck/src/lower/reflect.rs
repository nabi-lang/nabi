//! `Reflect`: every type has it without an impl. Calls nothing else
//! answers land here: `T::type_name()` / `size()` / `align()` are
//! constants; `x.type_name_of_val()` / `x.size_of_val()` switch on an
//! `any` or sum's held variant. Also `nabi.any_cast`, `nabi.method_table`,
//! `nabi.field_table` and `nabi.type_desc`, behind `#[derive(Inspect)]`.

pub(crate) mod attrs;
pub(crate) mod desc;

use crate::lower::expr::{any_dispatcher, discard_args, enum_base_name, hir_local};
#[allow(clippy::wildcard_imports)]
use crate::lower::*;
use nabic_diagnostic::Code;
use std::fmt::Write as _;

/// The trait key of `Reflect`.
pub(crate) const REFLECT: &str = "core::reflect::Reflect";

/// The trait key of `Inspect`.
pub const INSPECT: &str = "core::reflect::Inspect";

const INTS: [PrimTy; 10] = [
    PrimTy::I8,
    PrimTy::I16,
    PrimTy::I32,
    PrimTy::I64,
    PrimTy::Isize,
    PrimTy::U8,
    PrimTy::U16,
    PrimTy::U32,
    PrimTy::U64,
    PrimTy::Usize,
];

/// `ty`'s `type_name`: no module paths (`List<i64>`), block-local items by
/// their own name.
pub(crate) fn type_name(ctx: &LowerCtx<'_>, ty: &HirTy) -> String {
    let full = ctx.ty_name(ty);
    let full = nabic_core::local::unmangle(&full);
    let mut out = String::with_capacity(full.len());
    let mut word = String::new();
    let mut chars = full.chars().peekable();
    while let Some(c) = chars.next() {
        if c.is_alphanumeric() || c == '_' {
            word.push(c);
        } else if c == ':' && chars.peek() == Some(&':') {
            chars.next();
            word.clear();
        } else {
            out.push_str(&word);
            word.clear();
            out.push(c);
        }
    }
    out + &word
}

/// Help for a missing `method` on `ty` when `Inspect` declares it and
/// `ty` is a struct or enum without the derive.
pub(crate) fn inspect_help(ctx: &LowerCtx<'_>, ty: &HirTy, method: &str) -> Option<String> {
    let declares = ctx
        .env
        .trait_of(INSPECT)
        .is_some_and(|t| t.methods.iter().any(|m| m == method));
    if !declares {
        return None;
    }
    derive_inspect_help(ctx, ty).map(|h| format!("{h} to use `{method}`"))
}

/// "add `#[derive(Inspect)]` to `Point`" for a struct or enum lacking it.
pub fn derive_inspect_help(ctx: &LowerCtx<'_>, ty: &HirTy) -> Option<String> {
    if !matches!(ty, HirTy::Struct(_) | HirTy::Enum(_)) || ctx.has_trait(ty, INSPECT) {
        return None;
    }
    let name = type_name(ctx, ty);
    let base = name.split('<').next().unwrap_or(&name);
    Some(format!("add `#[derive(Inspect)]` to `{base}`"))
}

/// The trait a `#[test]`'s parameters implement.
pub const GENERATE: &str = "std::test::Generate";

/// The function the test harness makes a parameter's value with.
pub const TEST_ARG: &str = "std::test::Gen__arg";

/// What to write for a test parameter whose type `ty` lacks `tr`
/// (`Generate` or `Debug`).
pub fn test_arg_help(ctx: &LowerCtx<'_>, ty: &HirTy, tr: &str) -> String {
    /// `ty`, or the part of it that lacks `tr`: `P` of `List<P>`.
    fn lacking(ctx: &LowerCtx<'_>, ty: &HirTy, tr: &str) -> HirTy {
        let parts = match ty {
            HirTy::Struct(id) => {
                let d = ctx.struct_def(*id);
                if !nabic_core::in_toolchain(&d.name) {
                    return ty.clone();
                }
                d.generic_args
            }
            HirTy::Sum(ts) if ts.iter().any(HirTy::is_none) && ts.len() == 2 => ts.clone(),
            HirTy::Tuple(ts) => ts.clone(),
            HirTy::Array(t, _) => vec![(**t).clone()],
            _ => return ty.clone(),
        };
        parts
            .iter()
            .find(|t| !t.is_none() && !ctx.has_trait(t, tr))
            .map_or_else(|| ty.clone(), |t| lacking(ctx, t, tr))
    }
    let ty = lacking(ctx, ty, tr);
    let name = type_name(ctx, &ty);
    let base = name.split('<').next().unwrap_or(&name);
    let own = match &ty {
        HirTy::Struct(id) => !nabic_core::in_toolchain(&ctx.struct_def(*id).name),
        HirTy::Enum(id) => !nabic_core::in_toolchain(&ctx.enum_def(*id).name),
        _ => false,
    };
    if own && tr == GENERATE {
        return format!(
            "`nabi test` makes a value for each parameter: add `#[derive(Generate)]` to `{base}`, \
             or write `impl Generate for {base}` with `use std::test::{{Gen, Generate}};`"
        );
    }
    if own {
        return format!(
            "`nabi test` prints the values a test fails with: add `#[derive(Debug)]` to `{base}`"
        );
    }
    format!(
        "`nabi test` makes a value for each parameter, but cannot make a `{name}`: take what it \
         is made from as parameters and make it in the test"
    )
}

/// `inspect_help` for a type named by its key (`pkg::Point`).
pub(crate) fn inspect_help_key(ctx: &LowerCtx<'_>, key: &str, method: &str) -> Option<String> {
    let ty = ctx
        .lookup_struct(key)
        .map(HirTy::Struct)
        .or_else(|| ctx.lookup_enum(key).map(HirTy::Enum))?;
    inspect_help(ctx, &ty, method)
}

/// "no associated function" on `ty`, with the `Inspect` derive help.
pub(crate) fn no_assoc_fn(
    ctx: &LowerCtx<'_>,
    ty: &HirTy,
    method: &str,
    span: nabic_diagnostic::Span,
) -> HirExpr {
    let e = ctx.error_expr(
        Code::NO_METHOD,
        span,
        format!("no associated function `{method}` on `{}`", ctx.ty_name(ty)),
    );
    ctx.help_last(inspect_help(ctx, ty, method));
    e
}

const fn str_const(s: String, span: nabic_diagnostic::Span) -> HirExpr {
    HirExpr {
        kind: HirExprKind::Const(ConstVal::Str(s)),
        ty: HirTy::Prim(PrimTy::Str),
        span,
    }
}

/// `type_name` / `size` / `align` (and the instance forms on a value
/// whose type is fixed) of `ty`.
fn constant(ctx: &LowerCtx<'_>, ty: &HirTy, method: &str, span: nabic_diagnostic::Span) -> HirExpr {
    // The name is a constant now: open literals take their defaults.
    let ty = &crate::lower::infer::fix_literals(ctx, ty);
    match method {
        "type_name" | "type_name_of_val" => str_const(type_name(ctx, ty), span),
        _ => HirExpr {
            kind: HirExprKind::SizeOf {
                ty: ty.clone(),
                align: method == "align",
            },
            ty: HirTy::Prim(PrimTy::Usize),
            span,
        },
    }
}

/// `T::type_name()` / `T::size()` / `T::align()`; `None` for any other call.
pub(crate) fn static_call(
    ctx: &LowerCtx<'_>,
    ty: &HirTy,
    method: &str,
    args: &[CallArg],
    span: nabic_diagnostic::Span,
) -> Option<HirExpr> {
    (args.is_empty() && matches!(method, "type_name" | "size" | "align"))
        .then(|| constant(ctx, ty, method, span))
}

/// `recv.type_name_of_val()` / `recv.size_of_val()`; `None` for any other call.
// Err hands an expression back, as large as Ok.
#[allow(clippy::result_large_err)]
pub(crate) fn method_call(
    ctx: &mut LowerCtx<'_>,
    recv: HirExpr,
    method: &str,
    args: &[CallArg],
) -> Result<HirExpr, HirExpr> {
    if !args.is_empty() || !matches!(method, "type_name_of_val" | "size_of_val") {
        return Err(recv);
    }
    Ok(dynamic(ctx, recv, method))
}

/// `Reflect::type_name_of_val(x)` / `Reflect::type_name()`: the trait
/// named as the path.
pub(crate) fn trait_call(
    ctx: &mut LowerCtx<'_>,
    self_ty: &HirTy,
    recv: Option<HirExpr>,
    method: &str,
    args: &[CallArg],
    span: nabic_diagnostic::Span,
) -> Option<HirExpr> {
    match recv {
        Some(r) => method_call(ctx, r, method, args).ok(),
        None => static_call(ctx, self_ty, method, args, span),
    }
}

/// The instance value: a switch over what a sum / `any` holds, else the
/// constant (after evaluating `recv`).
pub(crate) fn dynamic(ctx: &mut LowerCtx<'_>, recv: HirExpr, method: &str) -> HirExpr {
    let span = recv.span;
    let ret = if method == "type_name_of_val" {
        HirTy::Prim(PrimTy::Str)
    } else {
        HirTy::Prim(PrimTy::Usize)
    };
    match recv.ty.clone() {
        HirTy::Sum(members) => {
            let mut arms = Vec::new();
            for (i, m) in members.iter().enumerate() {
                let index = u32::try_from(i).expect("variant overflow");
                let (binder, payload_ty, body) = if m.is_none() {
                    (None, None, constant(ctx, m, method, span))
                } else {
                    let x = ctx.declare(None, m.clone());
                    let body = dynamic(ctx, hir_local(x, m, span), method);
                    (Some(x), Some(m.clone()), body)
                };
                arms.push(HirMatchArm {
                    pat: HirPattern::SumVariant {
                        sum_ty: recv.ty.clone(),
                        variant_index: index,
                        binder,
                        payload_ty,
                    },
                    guard: None,
                    body,
                });
            }
            HirExpr {
                kind: HirExprKind::Match {
                    scrutinee: Box::new(recv),
                    arms,
                },
                ty: ret,
                span,
            }
        }
        HirTy::AnyTrait(_) => {
            let sig = FnSig {
                id: FunctionId(u32::MAX),
                ret_ty: ret.clone(),
                param_defaults: vec![None],
                param_tys: vec![recv.ty.clone()],
                param_names: vec!["#0".to_owned()],
                param_refs: Vec::new(),
                variadic: false,
                pack: false,
            };
            let id = any_dispatcher(ctx, &recv.ty, REFLECT, method, &sig, span);
            HirExpr {
                kind: HirExprKind::Call {
                    callee: id,
                    args: vec![recv],
                },
                ty: ret,
                span,
            }
        }
        t => {
            let value = constant(ctx, &t, method, span);
            HirExpr {
                kind: HirExprKind::Block(Box::new(HirBlock {
                    stmts: vec![HirStmt::Expr(recv)],
                    trailing: Some(value),
                    label: None,
                })),
                ty: ret,
                span,
            }
        }
    }
}

/// `nabi.method_table` / `nabi.field_table` / `nabi.type_name` / `nabi.any_cast`
/// (`core/reflect.nabi`) and `nabi.shown` (`core/fmt.nabi`), called as
/// `name`.
pub(crate) fn intrinsic(
    ctx: &mut LowerCtx<'_>,
    op: crate::lower::collect::Intrinsic,
    name: &str,
    targs: &[Ty],
    args: &[CallArg],
    span: nabic_diagnostic::Span,
) -> HirExpr {
    let Some(t) = targs.first().filter(|_| targs.len() == 1) else {
        discard_args(ctx, args);
        return ctx.error_expr(
            Code::BUILTIN_CALL,
            span,
            format!("`{name}` is called as `{name}::<T>(..)`"),
        );
    };
    let t = ctx.resolve_ast_ty(t);
    if op == crate::lower::collect::Intrinsic::TypeDesc {
        discard_args(ctx, args);
        let index = desc::describe(ctx, &t, span);
        return HirExpr {
            kind: HirExprKind::TypeDesc(index),
            ty: HirTy::Prim(PrimTy::Usize),
            span,
        };
    }
    let table = match op {
        crate::lower::collect::Intrinsic::MethodTable => Some(method_table(ctx, &t)),
        crate::lower::collect::Intrinsic::FieldTable => Some(field_table(ctx, &t)),
        crate::lower::collect::Intrinsic::TypeName => Some(type_name(ctx, &t)),
        _ => None,
    };
    if let Some(table) = table {
        discard_args(ctx, args);
        return str_const(table, span);
    }
    let [CallArg::Positional(arg)] = args else {
        discard_args(ctx, args);
        return ctx.error_expr(
            Code::BUILTIN_CALL,
            span,
            format!("`{name}` takes one value"),
        );
    };
    if op == crate::lower::collect::Intrinsic::Shown {
        return shown(ctx, arg, &t, span);
    }
    let any = HirTy::AnyTrait(Vec::new());
    let v = lower_expected(ctx, arg, any.clone());
    let v = coerce(ctx, &any, v, &|| format!("the value of `{name}`"));
    any_cast(ctx, v, &t, span)
}

/// `{x:?}` when `T: Debug`, else `"<T>"` (the value still evaluated).
fn shown(ctx: &mut LowerCtx<'_>, arg: &Expr, t: &HirTy, span: nabic_diagnostic::Span) -> HirExpr {
    let v = lower_expected(ctx, arg, t.clone());
    let v = coerce(ctx, t, v, &|| "the value of `__shown`".to_owned());
    if ctx.has_trait(t, ctx.lang("debug_trait")) {
        return crate::lower::throws::format_value(ctx, v, true, span);
    }
    let text = str_const(format!("<{}>", type_name(ctx, t)), span);
    HirExpr {
        kind: HirExprKind::Block(Box::new(HirBlock {
            stmts: vec![HirStmt::Expr(v)],
            trailing: Some(text),
            label: None,
        })),
        ty: HirTy::Prim(PrimTy::Str),
        span,
    }
}

/// The `Reflect` dispatcher `cast` calls for a value stored as a sum.
pub(crate) const CAST: &str = "__cast";

/// `match v { x: T => x, x: I => x as T if it fits (integers), _ => none }`.
/// A sum `T` also takes one of its members. A value stored whole as a
/// sum that holds a `T` (a boxed `T | none` field) is opened by the
/// `CAST` dispatcher, built once every stored type is known.
fn any_cast(
    ctx: &mut LowerCtx<'_>,
    v: HirExpr,
    t: &HirTy,
    span: nabic_diagnostic::Span,
) -> HirExpr {
    let out = HirTy::sum([t.clone(), HirTy::None]);
    // An argument that failed to type (already reported) has no `any`
    // to dispatch on.
    if !matches!(out, HirTy::Sum(_)) || !matches!(v.ty, HirTy::AnyTrait(_)) {
        return poison(span);
    }
    let any = v.ty.clone();
    let mut arms = Vec::new();
    if let HirTy::Sum(ws) = t {
        let whole = ctx.declare(None, any.clone());
        let alts = std::iter::once(t)
            .chain(ws)
            .map(|w| HirPattern::SumVariant {
                sum_ty: any.clone(),
                variant_index: ctx.any_tag(w),
                binder: None,
                payload_ty: None,
            })
            .collect();
        let value = resum(ctx, hir_local(whole, &any, span), t);
        arms.push(HirMatchArm {
            pat: HirPattern::At {
                local: whole,
                ty: any.clone(),
                sub: Box::new(HirPattern::Or(alts)),
            },
            guard: None,
            body: some(ctx, value, &out),
        });
    } else {
        let x = ctx.declare(None, t.clone());
        arms.push(HirMatchArm {
            pat: HirPattern::SumVariant {
                sum_ty: any.clone(),
                variant_index: ctx.any_tag(t),
                binder: Some(x),
                payload_ty: Some(t.clone()),
            },
            guard: None,
            body: some(ctx, hir_local(x, t, span), &out),
        });
    }
    // An integer of another type, when it fits (the one integer member
    // of a sum `T`).
    let taken: &[HirTy] = match t {
        HirTy::Sum(ws) => ws,
        _ => std::slice::from_ref(t),
    };
    let ints: Vec<PrimTy> = taken
        .iter()
        .filter_map(|w| match w {
            HirTy::Prim(p) if p.is_int() => Some(*p),
            _ => None,
        })
        .collect();
    if let [to] = ints[..] {
        for from in INTS.iter().filter(|p| !taken.contains(&HirTy::Prim(**p))) {
            let from_ty = HirTy::Prim(*from);
            let x = ctx.declare(None, from_ty.clone());
            let xv = hir_local(x, &from_ty, span);
            let fits = int_fits(xv.clone(), *from, to, span);
            let value = some(ctx, wrap_into_sum(t, cast(xv, *from, to, span)), &out);
            arms.push(HirMatchArm {
                pat: HirPattern::SumVariant {
                    sum_ty: any.clone(),
                    variant_index: ctx.any_tag(&from_ty),
                    binder: Some(x),
                    payload_ty: Some(from_ty),
                },
                guard: None,
                body: HirExpr {
                    kind: HirExprKind::If {
                        cond: Box::new(fits),
                        then_block: Box::new(HirBlock {
                            stmts: Vec::new(),
                            trailing: Some(value),
                            label: None,
                        }),
                        else_branch: Some(Box::new(none_of(&out, span))),
                    },
                    ty: out.clone(),
                    span,
                },
            });
        }
    }
    // A generic body's check has no stored types yet: each instance
    // makes its own dispatcher. The rest is bound by the arm, not a `let`:
    // the cast reads `v` as a `match` does, so a handle to a value handed
    // over may still be cast (using what comes out is the error).
    let (pat, rest) = if t.is_none() || crate::lower::bounds::has_param(ctx, t) {
        (HirPattern::Wildcard, none_of(&out, span))
    } else {
        let sig = FnSig {
            id: FunctionId(u32::MAX),
            ret_ty: out.clone(),
            param_defaults: vec![None],
            param_tys: vec![any.clone()],
            param_names: vec!["#0".to_owned()],
            param_refs: Vec::new(),
            variadic: false,
            pack: false,
        };
        let id = any_dispatcher(ctx, &any, REFLECT, CAST, &sig, span);
        let held = ctx.declare(None, any.clone());
        let call = HirExpr {
            kind: HirExprKind::Call {
                callee: id,
                args: vec![hir_local(held, &any, span)],
            },
            ty: out.clone(),
            span,
        };
        (
            HirPattern::Binding {
                local: held,
                ty: any,
            },
            call,
        )
    };
    arms.push(HirMatchArm {
        pat,
        guard: None,
        body: rest,
    });
    HirExpr {
        kind: HirExprKind::Match {
            scrutinee: Box::new(v),
            arms,
        },
        ty: out,
        span,
    }
}

/// `value` (of the cast's `T`) as `T | none`: a sum `T` the result
/// spreads is re-tagged.
fn some(ctx: &mut LowerCtx<'_>, value: HirExpr, out: &HirTy) -> HirExpr {
    match out {
        HirTy::Sum(ms) if !ms.contains(&value.ty) && matches!(value.ty, HirTy::Sum(_)) => {
            resum(ctx, value, out)
        }
        _ => wrap_into_sum(out, value),
    }
}

/// The `none` of `out`.
fn none_of(out: &HirTy, span: nabic_diagnostic::Span) -> HirExpr {
    let none = HirExpr {
        kind: HirExprKind::Const(ConstVal::None),
        ty: HirTy::None,
        span,
    };
    wrap_into_sum(out, none)
}

/// The `T` of a cast whose result is `out` (`T | none`).
pub(crate) fn cast_target(out: &HirTy) -> HirTy {
    let HirTy::Sum(ms) = out else {
        return out.clone();
    };
    if let Some(w) = ms.iter().find(|m| matches!(m, HirTy::Sum(_))) {
        return w.clone();
    }
    let mut rest: Vec<HirTy> = ms.iter().filter(|m| !m.is_none()).cloned().collect();
    if rest.len() == 1 {
        return rest.remove(0);
    }
    HirTy::Sum(rest)
}

/// The `CAST` dispatcher's arm for a stored sum `x`: the member it holds
/// as `out` (`T | none`) when `T` has it, else `none`.
pub(crate) fn unsum(ctx: &mut LowerCtx<'_>, x: HirExpr, out: &HirTy) -> HirExpr {
    let span = x.span;
    let (HirTy::Sum(ms), HirTy::Sum(os)) = (x.ty.clone(), out) else {
        return none_of(out, span);
    };
    let mut arms = Vec::new();
    for (i, m) in ms.iter().enumerate() {
        let (binder, payload_ty, y) = if m.is_none() {
            let none = HirExpr {
                kind: HirExprKind::Const(ConstVal::None),
                ty: HirTy::None,
                span,
            };
            (None, None, none)
        } else {
            let b = ctx.declare(None, m.clone());
            (Some(b), Some(m.clone()), hir_local(b, m, span))
        };
        let body = if let Some(w) = os.iter().find(|o| nested_fits(o, m)) {
            wrap_into_sum(out, wrap_into_sum(w, y))
        } else if !m.is_none() && os.contains(m) {
            wrap_into_sum(out, y)
        } else {
            none_of(out, span)
        };
        arms.push(HirMatchArm {
            pat: HirPattern::SumVariant {
                sum_ty: x.ty.clone(),
                variant_index: u32::try_from(i).expect("variant overflow"),
                binder,
                payload_ty,
            },
            guard: None,
            body,
        });
    }
    HirExpr {
        kind: HirExprKind::Match {
            scrutinee: Box::new(x),
            arms,
        },
        ty: out.clone(),
        span,
    }
}

fn cast(x: HirExpr, from: PrimTy, to: PrimTy, span: nabic_diagnostic::Span) -> HirExpr {
    HirExpr {
        kind: HirExprKind::Cast {
            operand: Box::new(x),
            from_ty: HirTy::Prim(from),
            to_ty: HirTy::Prim(to),
        },
        ty: HirTy::Prim(to),
        span,
    }
}

fn bin(op: PrimOp, lhs: HirExpr, rhs: HirExpr, span: nabic_diagnostic::Span) -> HirExpr {
    HirExpr {
        kind: HirExprKind::PrimBinOp {
            op,
            lhs: Box::new(lhs),
            rhs: Box::new(rhs),
        },
        ty: HirTy::Prim(PrimTy::Bool),
        span,
    }
}

/// `x as to` round-trips and keeps its sign: `(x as to) as from == x &&
/// (x < 0) == ((x as to) < 0)` (every integer here is at most 64 bits).
fn int_fits(x: HirExpr, from: PrimTy, to: PrimTy, span: nabic_diagnostic::Span) -> HirExpr {
    let c = cast(x.clone(), from, to, span);
    let round = bin(PrimOp::Eq, cast(c.clone(), to, from, span), x.clone(), span);
    let negative = |e: HirExpr, p: PrimTy| {
        if p.is_signed_int() {
            bin(PrimOp::Lt, e, crate::lower::expr::hir_int(0, p, span), span)
        } else {
            HirExpr {
                kind: HirExprKind::Const(ConstVal::Bool(false)),
                ty: HirTy::Prim(PrimTy::Bool),
                span,
            }
        }
    };
    let same_sign = bin(PrimOp::Eq, negative(x, from), negative(c, to), span);
    bin(PrimOp::LogicalAnd, round, same_sign, span)
}

/// `ty`'s inherent methods (concrete and generic-impl ones), sorted by
/// name: `name \t static \t return \t args..` per line. A generic impl's
/// method shows its types as written (`T`).
fn method_table(ctx: &LowerCtx<'_>, ty: &HirTy) -> String {
    let mut rows: Vec<(String, String)> = Vec::new();
    let target = crate::lower::resolve::method_target_for(ty);
    for ((tgt, name), ids) in ctx.env.all_methods() {
        if Some(tgt) != target.as_ref() {
            continue;
        }
        for id in ids {
            if ctx
                .env
                .method_info(*id)
                .is_some_and(|i| i.trait_name.is_some())
            {
                continue;
            }
            let sig = ctx.sig_by_id(*id);
            let is_static = sig.param_names.first().map(String::as_str) != Some("self");
            let skip = usize::from(!is_static);
            let mut row = format!(
                "{name}\t{}\t{}",
                u8::from(is_static),
                type_name(ctx, &sig.ret_ty)
            );
            for p in &sig.param_tys[skip.min(sig.param_tys.len())..] {
                row.push('\t');
                row.push_str(&type_name(ctx, p));
            }
            rows.push((name.clone(), row));
        }
    }
    let base = match ty {
        HirTy::Struct(id) => Some(ctx.struct_name(*id)),
        HirTy::Enum(id) => Some(ctx.enum_name(*id)),
        _ => None,
    };
    if let Some(base) = base {
        let base = enum_base_name(&base).to_owned();
        for ((b, name), gms) in ctx.env.all_generic_methods() {
            if *b != base || rows.iter().any(|(n, _)| n == name) {
                continue;
            }
            for gm in gms.iter().filter(|g| g.info.trait_name.is_none()) {
                let params: Vec<&Param> = gm.def.params.iter().collect();
                let is_static = params.first().map(|p| p.name.as_str()) != Some("self");
                let mut row = format!(
                    "{name}\t{}\t{}",
                    u8::from(is_static),
                    crate::lower::collect::impl_def_display(&crate::lower::throws::sig_ret_ast(
                        &gm.def
                    ))
                );
                for p in params.iter().filter(|p| p.name != "self") {
                    row.push('\t');
                    row.push_str(
                        &p.ty.as_ref().map_or_else(
                            || "_".to_owned(),
                            crate::lower::collect::impl_def_display,
                        ),
                    );
                }
                rows.push((name.clone(), row));
            }
        }
    }
    rows.sort();
    rows.into_iter().map(|(_, r)| r + "\n").collect()
}

/// `ty`'s fields in declaration order, `name \t pub \t type` per line;
/// empty unless `ty` is a struct. A generic instance shows its argument
/// types (`f64`, not `T`).
fn field_table(ctx: &LowerCtx<'_>, ty: &HirTy) -> String {
    let HirTy::Struct(id) = ty else {
        return String::new();
    };
    let def = ctx.struct_def(*id);
    if def.union_kind.is_some() {
        return String::new();
    }
    let base = if def.generic_args.is_empty() {
        def.name.as_str()
    } else {
        def.name.split("__").next().unwrap_or(&def.name)
    };
    let vis = ctx.env.fields_vis(base);
    let mut out = String::new();
    for f in &def.fields {
        let is_pub = vis
            .and_then(|v| v.get(&f.name))
            .is_some_and(|r| r.vis == Visibility::Pub);
        let _ = writeln!(
            out,
            "{}\t{}\t{}",
            f.name,
            u8::from(is_pub),
            type_name(ctx, &f.ty)
        );
    }
    out
}
