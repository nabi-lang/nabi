//! Literal and range patterns on `int`.

use crate::lower::bignum::{Big, big_of, path_expr};
#[allow(clippy::wildcard_imports)]
use crate::lower::*;
use crate::{BigInt, IntPattern};
use nabic_ast::CallArg;
use nabic_diagnostic::Span;

pub(crate) fn is_int(ctx: &LowerCtx<'_>, ty: &HirTy) -> bool {
    big_of(ctx, ty) == Some(Big::Int)
}

/// An unsuffixed integer literal's value; no other literal is an `int`.
pub(crate) fn int_value(lit: &AstLit) -> Option<BigInt> {
    match lit {
        AstLit::Int(t) if !has_int_suffix(t) => BigInt::parse(t),
        _ => None,
    }
}

/// `lit` on an `int`.
pub(crate) fn int_literal(
    ctx: &mut LowerCtx<'_>,
    lit: &AstLit,
    ty: &HirTy,
    span: Span,
) -> Option<HirPattern> {
    let v = int_value(lit)?;
    let hi = v.succ();
    Some(int_pattern(ctx, Some(v), Some(hi), ty, span))
}

/// `start..end` on an `int`; `None` when a bound is no `int` literal.
pub(crate) fn int_range(
    ctx: &mut LowerCtx<'_>,
    (start, end): (Option<&AstLit>, Option<&AstLit>),
    inclusive: bool,
    ty: &HirTy,
    span: Span,
) -> Option<HirPattern> {
    let bound = |l: Option<&AstLit>| match l {
        None => Some(None),
        Some(l) => int_value(l).map(Some),
    };
    let (lo, hi) = (bound(start)?, bound(end)?);
    let hi = hi.map(|h| if inclusive { h.succ() } else { h });
    Some(int_pattern(ctx, lo, hi, ty, span))
}

fn int_pattern(
    ctx: &mut LowerCtx<'_>,
    lo: Option<BigInt>,
    hi: Option<BigInt>,
    ty: &HirTy,
    span: Span,
) -> HirPattern {
    let whole = ctx.declare(None, ty.clone());
    let test = test(ctx, whole, lo.as_ref(), hi.as_ref(), ty, span);
    HirPattern::Int(Box::new(IntPattern {
        whole,
        lo,
        hi,
        test,
    }))
}

fn both(op: PrimOp, l: HirExpr, r: HirExpr, span: Span) -> HirExpr {
    crate::lower::expr::hir_binop(op, l, r, HirTy::Prim(PrimTy::Bool), span)
}

const fn truth(b: bool, span: Span) -> HirExpr {
    HirExpr {
        kind: HirExprKind::Const(ConstVal::Bool(b)),
        ty: HirTy::Prim(PrimTy::Bool),
        span,
    }
}

/// Whether the `int` in `whole` is in `lo..hi`. A value that fits `i64`
/// is `small`, with `big` `none`: bounds that fit compare `small`, and
/// only a value past `i64` is compared with a literal past it.
fn test(
    ctx: &mut LowerCtx<'_>,
    whole: LocalId,
    lo: Option<&BigInt>,
    hi: Option<&BigInt>,
    ty: &HirTy,
    span: Span,
) -> HirExpr {
    let last = hi.map(BigInt::pred);
    if let (Some(lo), Some(last)) = (lo, &last)
        && lo > last
    {
        return truth(false, span);
    }
    let small = |ctx: &LowerCtx<'_>, op: PrimOp, v: i64| {
        let i64_ = HirTy::Prim(PrimTy::I64);
        let v = crate::lower::expr::hir_int(i128::from(v), PrimTy::I64, span);
        both(op, field(ctx, whole, "small", &i64_, ty, span), v, span)
    };
    let ends = (lo.map(BigInt::to_i64), last.as_ref().map(BigInt::to_i64));
    if let (Some(Some(a)), Some(Some(b))) = ends {
        let fits = is_small(ctx, whole, true, ty, span);
        let within = if a == b {
            small(ctx, PrimOp::Eq, a)
        } else {
            both(
                PrimOp::LogicalAnd,
                small(ctx, PrimOp::Ge, a),
                small(ctx, PrimOp::Le, b),
                span,
            )
        };
        return both(PrimOp::LogicalAnd, fits, within, span);
    }
    if let (Some(a), Some(b)) = (lo, &last)
        && a == b
    {
        let past = is_small(ctx, whole, false, ty, span);
        let eq = cmp(ctx, whole, PrimOp::Eq, a, ty, span);
        return both(PrimOp::LogicalAnd, past, eq, span);
    }
    let mut out: Option<HirExpr> = None;
    for (op, v) in [(PrimOp::Ge, lo), (PrimOp::Le, last.as_ref())] {
        let Some(v) = v else { continue };
        // `fits` and `small`'s answer, or past `i64` and the sign's or
        // the digits'.
        let below = op == PrimOp::Le;
        let one = if let Some(v) = v.to_i64() {
            let fits = is_small(ctx, whole, true, ty, span);
            let near = both(PrimOp::LogicalAnd, fits, small(ctx, op, v), span);
            let past = is_small(ctx, whole, false, ty, span);
            let bool_ = HirTy::Prim(PrimTy::Bool);
            let neg = field(ctx, whole, "neg", &bool_, ty, span);
            let sign = both(PrimOp::Eq, neg, truth(below, span), span);
            let far = both(PrimOp::LogicalAnd, past, sign, span);
            both(PrimOp::LogicalOr, near, far, span)
        } else {
            let c = cmp(ctx, whole, op, v, ty, span);
            // Every `i64` is on the same side of `v`.
            let inside = v.is_negative() != below;
            let fits = is_small(ctx, whole, inside, ty, span);
            let join = if inside {
                PrimOp::LogicalOr
            } else {
                PrimOp::LogicalAnd
            };
            both(join, fits, c, span)
        };
        out = Some(match out {
            Some(l) => both(PrimOp::LogicalAnd, l, one, span),
            None => one,
        });
    }
    out.unwrap_or_else(|| truth(true, span))
}

/// `whole.name`, of type `field_ty`.
fn field(
    ctx: &LowerCtx<'_>,
    whole: LocalId,
    name: &str,
    field_ty: &HirTy,
    ty: &HirTy,
    span: Span,
) -> HirExpr {
    let HirTy::Struct(id) = ty else {
        unreachable!("`int` is a struct")
    };
    let def = ctx.struct_def(*id);
    let i = def.fields.iter().position(|f| f.name == name);
    HirExpr {
        kind: HirExprKind::FieldRead {
            target: Box::new(crate::lower::expr::hir_local(whole, ty, span)),
            struct_id: *id,
            field_index: u32::try_from(i.expect("a field of `int`")).expect("field overflow"),
            field_ty: field_ty.clone(),
        },
        ty: field_ty.clone(),
        span,
    }
}

/// Whether `whole` fits `i64` (`hit`), or does not.
fn is_small(ctx: &mut LowerCtx<'_>, whole: LocalId, hit: bool, ty: &HirTy, span: Span) -> HirExpr {
    let HirTy::Struct(id) = ty else {
        unreachable!("`int` is a struct")
    };
    let def = ctx.struct_def(*id);
    let big = def.fields.iter().find(|f| f.name == "big");
    let big_ty = big.expect("a field of `int`").ty.clone();
    let big = field(ctx, whole, "big", &big_ty, ty, span);
    let none = AstPattern {
        kind: AstPatternKind::Literal(AstLit::None),
        span,
    };
    crate::lower::expr::lower_is_on(ctx, big, &none, hit, span)
}

/// `whole op v` for a `v` past `i64`.
fn cmp(
    ctx: &mut LowerCtx<'_>,
    whole: LocalId,
    op: PrimOp,
    v: &BigInt,
    ty: &HirTy,
    span: Span,
) -> HirExpr {
    let lit = |l: AstLit| Expr {
        kind: ExprKind::Literal(l),
        span,
    };
    let x = crate::lower::expr::hir_local(whole, ty, span);
    let x = crate::lower::expr::splice(ctx, x);
    let call = Expr {
        kind: ExprKind::Call {
            callee: Box::new(path_expr(ctx.lang("int_type"), "cmp_hex", span)),
            args: [
                x,
                lit(AstLit::Bool(v.is_negative())),
                lit(AstLit::Str(v.hex())),
            ]
            .map(CallArg::Positional)
            .into(),
            trailing_closure: None,
        },
        span,
    };
    let c = lower_expected(ctx, &call, HirTy::Prim(PrimTy::I32));
    let zero = crate::lower::expr::hir_int(0, PrimTy::I32, span);
    both(op, c, zero, span)
}
