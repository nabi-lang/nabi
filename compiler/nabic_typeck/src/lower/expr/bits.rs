//! Values stored in fields of bits.

#[allow(clippy::wildcard_imports)]
use crate::lower::expr::*;
use nabic_ir_common::PrimOp;

/// `value` for field `k` of struct `id`: where the field has fewer bits
/// than its type, a value too big for them is an error, or a panic at run
/// time.
pub(crate) fn fit_bits(ctx: &mut LowerCtx<'_>, id: StructId, k: usize, value: HirExpr) -> HirExpr {
    let def = ctx.struct_def(id);
    let Some(at) = def.bits.as_ref().map(|b| b.fields[k]) else {
        return value;
    };
    let ty = def.fields[k].ty.clone();
    let HirTy::Prim(p) = ty else { return value };
    if !p.is_int() || at.len >= p.bit_width(64) || value.ty != ty {
        return value;
    }
    let span = value.span;
    let (lo, hi) = if p.is_signed_int() {
        let h = 1i128 << (at.len - 1);
        (-h, h - 1)
    } else {
        (0, (1i128 << at.len) - 1)
    };
    let (name, n) = (&def.fields[k].name, at.len);
    let bits = if n == 1 { "bit" } else { "bits" };
    let known = match &value.kind {
        HirExprKind::Const(ConstVal::Int { value, .. }) => Some(*value),
        HirExprKind::Const(ConstVal::UInt { value, .. }) => i128::try_from(*value).ok(),
        _ => None,
    };
    if let Some(v) = known {
        if !(lo..=hi).contains(&v) {
            let e = ctx.error_expr(
                Code::LITERAL_OUT_OF_RANGE,
                span,
                format!("`{v}` does not fit in the {n} {bits} of field `{name}`"),
            );
            ctx.help_last(Some(format!("it holds {lo} to {hi}")));
            return e;
        }
        return value;
    }
    let local = ctx.declare(None, ty.clone());
    let mut stmts = vec![HirStmt::Let { local, init: value }];
    let bound = |v: i128| HirExpr {
        kind: HirExprKind::Const(ConstVal::Int { value: v, ty: p }),
        ty: ty.clone(),
        span,
    };
    let mut tests = vec![(PrimOp::Gt, hi)];
    if lo != 0 {
        tests.push((PrimOp::Lt, lo));
    }
    for (op, v) in tests {
        let msg = format!("value does not fit in the {n} {bits} of field `{name}`");
        let panic = crate::lower::throws::hook_call(ctx, "nabi_panic_at", &msg, span);
        let panic = HirStmt::Panic(panic);
        stmts.push(HirStmt::Expr(HirExpr {
            kind: HirExprKind::If {
                cond: Box::new(HirExpr {
                    kind: HirExprKind::PrimBinOp {
                        op,
                        lhs: Box::new(hir_local(local, &ty, span)),
                        rhs: Box::new(bound(v)),
                    },
                    ty: HirTy::Prim(PrimTy::Bool),
                    span,
                }),
                then_block: Box::new(HirBlock {
                    stmts: vec![panic],
                    trailing: None,
                    label: None,
                }),
                else_branch: None,
            },
            ty: HirTy::Unit,
            span,
        }));
    }
    HirExpr {
        kind: HirExprKind::Block(Box::new(HirBlock {
            stmts,
            trailing: Some(hir_local(local, &ty, span)),
            label: None,
        })),
        ty,
        span,
    }
}

/// `nabi.bits_cast`: a struct of bits as its integer, or back.
pub(crate) fn bits_cast(
    ctx: &mut LowerCtx<'_>,
    targs: &[Ty],
    args: &[CallArg],
    span: nabic_diagnostic::Span,
) -> HirExpr {
    let (Some(to), [CallArg::Positional(x)]) = (targs.get(1), args) else {
        discard_args(ctx, args);
        return poison(span);
    };
    let to = ctx.resolve_ast_ty(to);
    let from = ctx.resolve_ast_ty(&targs[0]);
    let x = lower_expected(ctx, x, from.clone());
    HirExpr {
        kind: HirExprKind::Cast {
            operand: Box::new(x),
            from_ty: from,
            to_ty: to.clone(),
        },
        ty: to,
        span,
    }
}
