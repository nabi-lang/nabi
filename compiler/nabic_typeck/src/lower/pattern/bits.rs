//! Bit patterns: `0b01_ddd_sss` on a fixed-width integer.

use crate::BitsPattern;
use crate::lower::expr::{hir_binop, hir_int, hir_local};
#[allow(clippy::wildcard_imports)]
use crate::lower::*;
use nabic_core::bits::{BitField, Bits};
use nabic_diagnostic::{Code, Span};

/// The bits of the fixed-width integer `p`. `usize` and `isize` have as
/// many as the target says.
pub(crate) const fn int_width(p: PrimTy) -> Option<u32> {
    Some(match p {
        PrimTy::I8 | PrimTy::U8 => 8,
        PrimTy::I16 | PrimTy::U16 => 16,
        PrimTy::I32 | PrimTy::U32 => 32,
        PrimTy::I64 | PrimTy::U64 => 64,
        _ => return None,
    })
}

/// Can `text` be a pattern on a `ty`?
pub(crate) fn bits_fit(text: &str, ty: &HirTy) -> bool {
    matches!(ty, HirTy::Prim(p) if int_width(*p)
        .is_some_and(|w| Bits::parse(text).is_some_and(|b| b.width == w)))
}

/// `bits` as a value of `p`.
fn constant(p: PrimTy, bits: u64, span: Span) -> HirExpr {
    let v = match p {
        PrimTy::I8 => i128::from(bits as u8 as i8),
        PrimTy::I16 => i128::from(bits as u16 as i16),
        PrimTy::I32 => i128::from(bits as u32 as i32),
        PrimTy::I64 => i128::from(bits.cast_signed()),
        _ => i128::from(bits),
    };
    hir_int(v, p, span)
}

/// `n` low bits.
const fn low(n: u32) -> u64 {
    if n >= 64 { u64::MAX } else { (1 << n) - 1 }
}

/// The bits `f` names in `whole`, its runs joined, highest first.
fn field(f: &BitField, whole: &HirExpr, p: PrimTy, width: u32, span: Span) -> HirExpr {
    let ty = &whole.ty;
    let op =
        |o: PrimOp, l: HirExpr, n: u64| hir_binop(o, l, constant(p, n, span), ty.clone(), span);
    let mut at: u32 = f.runs.iter().map(|r| r.1).sum();
    let mut out: Option<HirExpr> = None;
    for &(lo, len) in &f.runs {
        at -= len;
        let mut part = whole.clone();
        if lo > at {
            part = op(PrimOp::Shr, part, u64::from(lo - at));
        } else if lo < at {
            part = op(PrimOp::Shl, part, u64::from(at - lo));
        }
        // An unsigned run at the top has nothing above it.
        if (p.is_signed_int() || at > 0 || lo + len < width) && len < width {
            part = op(PrimOp::BitAnd, part, low(len) << at);
        }
        out = Some(match out {
            None => part,
            Some(l) => hir_binop(PrimOp::BitOr, l, part, ty.clone(), span),
        });
    }
    out.expect("a field has a run")
}

/// The pattern `text`, with `fields` its bindings, on a `ty`; `None`
/// when that is no fixed-width integer.
pub(crate) fn bits_pattern(
    ctx: &mut LowerCtx<'_>,
    text: &str,
    fields: &[AstPattern],
    ty: &HirTy,
    span: Span,
) -> Option<HirPattern> {
    let HirTy::Prim(p) = *ty else { return None };
    let width = int_width(p)?;
    let bits = Bits::parse(text)?;
    if bits.width != width {
        let (n, name) = (bits.width, p.name());
        ctx.emit_error_at(
            Code::PATTERN_TYPE,
            span,
            format!("bit pattern `{text}` has {n} bits, but `{name}` has {width}"),
        );
        ctx.help_last(Some(if n < width {
            format!(
                "write all {width} bits: `?` for one that may be either, `0` for one that must \
                 be clear"
            )
        } else {
            format!("a pattern on `{name}` has {width} bits; `_` between them doesn't count")
        }));
        return Some(HirPattern::Wildcard);
    }
    let whole = ctx.declare(None, ty.clone());
    let x = hir_local(whole, ty, span);
    let masked = if bits.mask == low(width) {
        x.clone()
    } else {
        hir_binop(
            PrimOp::BitAnd,
            x.clone(),
            constant(p, bits.mask, span),
            ty.clone(),
            span,
        )
    };
    let test = hir_binop(
        PrimOp::Eq,
        masked,
        constant(p, bits.value, span),
        HirTy::Prim(PrimTy::Bool),
        span,
    );
    let fields = bits
        .fields
        .iter()
        .zip(fields)
        .filter_map(|(f, pat)| {
            let AstPatternKind::Binding { name, .. } = &pat.kind else {
                return None;
            };
            let read = field(f, &x, p, width, span);
            let local = ctx.declare_bound(name, ty.clone(), pat.span);
            let bind = HirPattern::Binding {
                local,
                ty: ty.clone(),
            };
            Some((read, bind))
        })
        .collect();
    Some(HirPattern::Bits(Box::new(BitsPattern {
        whole,
        prim: p,
        mask: bits.mask,
        value: bits.value,
        test,
        fields,
    })))
}
