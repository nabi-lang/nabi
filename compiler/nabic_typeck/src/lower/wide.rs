//! `i128` / `u128` are library structs of two words that the compiler
//! knows by lang slot. A literal in such a slot, or suffixed so, is its
//! words:
//!
//! ```text
//! let a: u128 = 5;       ==>  U128::from_words(0u64, 5u64)
//! let b = -1i128;        ==>  I128::from_words(18446744073709551615u64, ..)
//! ```
//!
//! `x as T` with one of them on either side is a conversion call.

use crate::lower::bignum::path_expr;
#[allow(clippy::wildcard_imports)]
use crate::lower::*;
use nabic_ast::{CallArg, PathSegment};
use nabic_diagnostic::{Code, Span};

const MODULE: &str = "core::num::wide";

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Wide {
    I128,
    U128,
}

impl Wide {
    const fn slot(self) -> &'static str {
        match self {
            Self::I128 => "i128_type",
            Self::U128 => "u128_type",
        }
    }

    const fn name(self) -> &'static str {
        match self {
            Self::I128 => "i128",
            Self::U128 => "u128",
        }
    }

    /// The least and the greatest value.
    pub(crate) fn ends(self) -> (crate::BigInt, crate::BigInt) {
        let (min, max) = match self {
            Self::I128 => (
                "-0x8000_0000_0000_0000_0000_0000_0000_0000",
                "0x7fff_ffff_ffff_ffff_ffff_ffff_ffff_ffff",
            ),
            Self::U128 => ("0", "0xffff_ffff_ffff_ffff_ffff_ffff_ffff_ffff"),
        };
        let big = |t| crate::BigInt::parse(t).expect("a literal");
        (big(min), big(max))
    }

    const fn path(self) -> &'static str {
        match self {
            Self::I128 => "core::num::wide::I128",
            Self::U128 => "core::num::wide::U128",
        }
    }

    /// The two's complement bits of `m`, negated if `neg`; `None` out of
    /// range.
    fn bits(self, neg: bool, m: u128) -> Option<u128> {
        let fits = match (self, neg) {
            (Self::U128, false) => true,
            (Self::U128, true) => m == 0,
            (Self::I128, false) => i128::try_from(m).is_ok(),
            (Self::I128, true) => m <= 1 << 127,
        };
        fits.then(|| if neg { m.wrapping_neg() } else { m })
    }
}

/// Which of `i128` / `u128` `ty` is.
pub(crate) fn wide_of(ctx: &LowerCtx<'_>, ty: &HirTy) -> Option<Wide> {
    let HirTy::Struct(id) = ty else { return None };
    [Wide::I128, Wide::U128]
        .into_iter()
        .find(|w| ctx.lookup_struct(ctx.lang(w.slot())) == Some(*id))
}

/// Whether an integer literal of value `v` fits wide type `ty`.
pub(crate) fn fits(ctx: &LowerCtx<'_>, ty: &HirTy, v: i128) -> bool {
    wide_of(ctx, ty).is_some_and(|w| w.bits(v < 0, v.unsigned_abs()).is_some())
}

/// The one wide member of an expected sum without another number type,
/// or the expected type itself.
fn expected_wide(ctx: &LowerCtx<'_>) -> Option<Wide> {
    match ctx.current_expected()? {
        HirTy::Sum(vs) => {
            let mut wides = vs.iter().filter_map(|v| wide_of(ctx, v));
            let one = wides.next()?;
            let others = vs.iter().any(|v| match v {
                HirTy::Prim(p) => p.is_int() || p.is_float(),
                v => crate::lower::bignum::big_of(ctx, v).is_some(),
            });
            (wides.next().is_none() && !others).then_some(one)
        }
        t => wide_of(ctx, t),
    }
}

/// An integer literal's magnitude, its suffix removed; `None` past
/// 2^128.
fn magnitude(digits: &str) -> Option<u128> {
    let t: String = digits.chars().filter(|c| *c != '_').collect();
    let radix = match t.as_bytes() {
        [b'0', b'x' | b'X', ..] => 16,
        [b'0', b'o' | b'O', ..] => 8,
        [b'0', b'b' | b'B', ..] => 2,
        _ => 10,
    };
    let t = if radix == 10 { &t[..] } else { &t[2..] };
    u128::from_str_radix(t, radix).ok()
}

fn call(w: Wide, method: &str, args: Vec<Expr>, span: Span) -> Expr {
    Expr {
        kind: ExprKind::Call {
            callee: Box::new(path_expr(w.path(), method, span)),
            args: args.into_iter().map(CallArg::Positional).collect(),
            trailing_closure: None,
        },
        span,
    }
}

/// An integer literal pattern's value on `w`, in range or not: one
/// without a suffix, or with `w`'s.
pub(crate) fn pattern_value(w: Wide, lit: &AstLit) -> Option<crate::BigInt> {
    let AstLit::Int(text) = lit else { return None };
    let digits = match text.strip_suffix(w.name()) {
        Some(d) => d,
        None if crate::lower::expr::has_int_suffix(text) => return None,
        None => text,
    };
    crate::BigInt::parse(digits)
}

/// `lit` (negated if `negate`) as its words; `None` when it is neither
/// in an `i128` / `u128` slot nor suffixed so.
pub(crate) fn literal(
    ctx: &mut LowerCtx<'_>,
    lit: &AstLit,
    negate: bool,
    span: Span,
) -> Option<HirExpr> {
    let AstLit::Int(text) = lit else { return None };
    let suffixed = [Wide::I128, Wide::U128]
        .into_iter()
        .find_map(|w| Some((w, text.strip_suffix(w.name())?)));
    let (w, digits) = match suffixed {
        Some(s) => s,
        None if !crate::lower::expr::has_int_suffix(text) => (expected_wide(ctx)?, text.as_str()),
        None => return None,
    };
    let Some(bits) = magnitude(digits).and_then(|m| w.bits(negate, m)) else {
        let sign = if negate { "-" } else { "" };
        let e = ctx.error_expr(
            Code::LITERAL_OUT_OF_RANGE,
            span,
            format!(
                "integer literal `{sign}{text}` out of range for `{}`",
                w.name()
            ),
        );
        ctx.help_last(Some("an `int` holds any size".to_owned()));
        return Some(e);
    };
    #[allow(clippy::cast_possible_truncation)]
    let word = |v: u128| Expr {
        kind: ExprKind::Literal(AstLit::Int(format!("{}u64", v as u64))),
        span,
    };
    let e = call(w, "from_words", vec![word(bits >> 64), word(bits)], span);
    Some(lower_expr(ctx, &e))
}

/// `operand as to` when either side is `i128` / `u128` (`from_ty` is the
/// operand's type).
pub(crate) fn cast(
    ctx: &mut LowerCtx<'_>,
    operand: &Expr,
    from_ty: &HirTy,
    to_ty: &HirTy,
    to: &nabic_ast::Ty,
    span: Span,
) -> HirExpr {
    if from_ty == to_ty {
        return lower_expr(ctx, operand);
    }
    let to_prim = |e: Expr, name: &str| Expr {
        kind: ExprKind::Cast(
            Box::new(e),
            nabic_ast::Ty {
                kind: nabic_ast::TyKind::Path(AstPath {
                    segments: vec![PathSegment {
                        name: name.to_owned(),
                        generics: Vec::new(),
                    }],
                    span,
                    origin: None,
                }),
                span,
            },
        ),
        span,
    };
    // A primitive as the widest of its kind, bare if it is that already.
    let as_ty = |e: Expr, name: &str| {
        if matches!(from_ty, HirTy::Prim(p) if p.name() == name) {
            e
        } else {
            to_prim(e, name)
        }
    };
    let method = |name: &str| Expr {
        kind: ExprKind::MethodCall {
            receiver: Box::new(operand.clone()),
            method: name.to_owned(),
            type_args: Vec::new(),
            args: Vec::new(),
            trailing_closure: None,
            origin: Some(MODULE.to_owned()),
            written: false,
        },
        span,
    };
    let e = match (wide_of(ctx, from_ty), wide_of(ctx, to_ty), from_ty, to_ty) {
        (Some(_), Some(Wide::I128), ..) => method("cast_signed"),
        (Some(_), Some(Wide::U128), ..) => method("cast_unsigned"),
        (Some(_), None, _, HirTy::Prim(PrimTy::F32)) => method("to_f32"),
        (Some(_), None, _, HirTy::Prim(PrimTy::F64)) => method("to_f64"),
        (Some(_), None, _, HirTy::Prim(p)) if p.is_int() => Expr {
            kind: ExprKind::Cast(Box::new(method("low")), to.clone()),
            span,
        },
        (None, Some(w), HirTy::Prim(p), _) if p.is_float() => {
            call(w, "from_f64", vec![as_ty(operand.clone(), "f64")], span)
        }
        (None, Some(w), HirTy::Prim(p), _)
            if p.is_unsigned_int() || matches!(p, PrimTy::Bool | PrimTy::Char) =>
        {
            call(w, "from_u64", vec![as_ty(operand.clone(), "u64")], span)
        }
        (None, Some(w), HirTy::Prim(p), _) if p.is_int() => {
            call(w, "from_i64", vec![as_ty(operand.clone(), "i64")], span)
        }
        (None, Some(w), HirTy::Enum(_), _) => {
            call(w, "from_i64", vec![as_ty(operand.clone(), "i64")], span)
        }
        _ => {
            let (from, to) = (ctx.ty_name(from_ty), ctx.ty_name(to_ty));
            let e = ctx.error_expr(
                Code::INVALID_CAST,
                span,
                format!("cannot cast `{from}` as `{to}`"),
            );
            ctx.help_last(Some(
                "`as` converts `i128` / `u128` to and from the integer and float primitives"
                    .to_owned(),
            ));
            return e;
        }
    };
    lower_expr(ctx, &e)
}
