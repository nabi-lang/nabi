//! `#[bits(..)]`: struct fields that are bits of one integer.

#[allow(clippy::wildcard_imports)]
use crate::lower::collect::*;
use crate::{BitLayout, BitSpan};
use nabic_diagnostic::{NabiDiagnostic, Span};

type Bad = (Span, String, Option<String>);

/// The bits `s`'s fields are; `None` for a struct laid out as usual.
/// Field types are checked later (`check_bit_fields`).
pub(crate) fn bits_of(s: &AstStructDef) -> Result<Option<BitLayout>, Bad> {
    let named: &[_] = match &s.kind {
        AstStructKind::Named(fs) => fs,
        AstStructKind::Tuple(_) | AstStructKind::Unit => &[],
    };
    let of = |f: &nabic_ast::NamedField| f.attrs.iter().find(|a| a.name() == "bits").cloned();
    let int = repr_of(&s.attrs).ok().and_then(|r| r.int);
    let Some(ty) = int else {
        return match named.iter().find_map(of) {
            Some(a) => Err((
                a.span,
                format!("`#[bits]` needs `{}` to have an integer `#[repr]`", s.name),
                Some("write the integer the bits are in above the struct: `#[repr(u8)]`".into()),
            )),
            None => Ok(None),
        };
    };
    let at = s.attrs.iter().find(|a| a.name() == "repr");
    let at = at.map_or(s.span, |a| a.span);
    let name = ty.name();
    if ty.is_signed_int() {
        return Err((
            at,
            format!("a struct of bits is an unsigned integer, not `{name}`"),
            Some(format!("write `#[repr(u{})]`", ty.bit_width(64))),
        ));
    }
    if named.is_empty() || !s.generics.params.is_empty() {
        return Err((
            at,
            format!(
                "`#[repr({name})]` goes on an enum, or on a struct with named fields and no type \
                 parameters"
            ),
            None,
        ));
    }
    let width = ty.bit_width(64);
    let mut fields: Vec<BitSpan> = Vec::new();
    for f in named {
        let Some(a) = of(f) else {
            return Err((
                f.span,
                format!(
                    "field `{}` of `#[repr({name})]` struct `{}` has no `#[bits]`",
                    f.name, s.name
                ),
                Some(
                    "say which bits it is, bit 0 the lowest: `#[bits(3)]`, `#[bits(0..3)]`".into(),
                ),
            ));
        };
        let Some(b) = span_of(&a.body) else {
            return Err((
                a.span,
                "`#[bits]` takes one bit or a range of bits".to_owned(),
                Some("write `#[bits(3)]`, `#[bits(0..3)]` or `#[bits(0..=2)]`".into()),
            ));
        };
        if b.lo + b.len > width {
            return Err((
                a.span,
                format!(
                    "bit {} of field `{}` is outside `{name}`, whose bits are 0 to {}",
                    b.lo + b.len - 1,
                    f.name,
                    width - 1
                ),
                None,
            ));
        }
        if let Some(k) = fields.iter().position(|o| o.mask() & b.mask() != 0) {
            let both = fields[k].mask() & b.mask();
            return Err((
                a.span,
                format!(
                    "fields `{}` and `{}` both have bit {}",
                    named[k].name,
                    f.name,
                    both.trailing_zeros()
                ),
                None,
            ));
        }
        fields.push(b);
    }
    Ok(Some(BitLayout { ty, fields }))
}

/// `(3)`, `(0..3)`, `(0..=2)`.
fn span_of(body: &AttrBody) -> Option<BitSpan> {
    let AttrBody::Args(args) = body else {
        return None;
    };
    let int = |a: &AttrArg| match a {
        AttrArg::Lit(Literal::Int(t)) => crate::lower::expr::parse_int_literal(t)
            .and_then(|(v, _)| u32::try_from(v).ok())
            .filter(|v| *v <= 64),
        _ => None,
    };
    let (lo, end) = match args.as_slice() {
        [AttrArg::Range { lo, hi, inclusive }] => {
            let hi = int(hi.as_deref()?)?;
            (int(lo.as_deref()?)?, hi + u32::from(*inclusive))
        }
        [a] => int(a).map(|v| (v, v + 1))?,
        _ => return None,
    };
    let len = end.checked_sub(lo).filter(|n| (1..=64).contains(n))?;
    (lo < 64).then_some(BitSpan { lo, len })
}

/// Placement of `#[bits]`, before the types are known.
pub(crate) fn check_bits_attrs(program: &nabic_ast::Program, diags: &mut Vec<NabiDiagnostic>) {
    for item in &program.items {
        let Item::Struct(s) = item else { continue };
        if let Err((span, msg, help)) = bits_of(s) {
            let d = NabiDiagnostic::error(Code::INVALID_REPR, span, msg);
            diags.push(match help {
                Some(h) => d.with_help(h),
                None => d,
            });
        }
    }
}

/// Each field of bits has a type its bits can hold.
pub(crate) fn check_bit_fields(env: &Env<'_>, decls: &[(StructId, &AstStructDef)]) {
    let none = HashMap::default();
    for &(id, decl) in decls {
        let AstStructKind::Named(named) = &decl.kind else {
            continue;
        };
        let def = env.defs.struct_at(id);
        let Some(l) = &def.bits else { continue };
        for ((f, at), ast) in def.fields.iter().zip(&l.fields).zip(named) {
            let mut ctx = LowerCtx::new(env, &none, None, ast.span);
            ctx.current_module = module_of(&decl.name);
            if let Some((msg, help)) = unfit(&ctx, &f.name, &f.ty, at.len) {
                ctx.emit_error(Code::INVALID_REPR, msg);
                ctx.help_last(help);
            }
        }
    }
}

/// Why a field of type `ty` cannot be `len` bits.
fn unfit(ctx: &LowerCtx<'_>, name: &str, ty: &HirTy, len: u32) -> Option<(String, Option<String>)> {
    let shown = ctx.ty_name(ty);
    match ty {
        HirTy::Unknown => None,
        HirTy::Prim(PrimTy::Bool) => (len != 1).then(|| {
            (
                format!("field `{name}` is a `bool`, which is one bit, not {len}"),
                Some("give it one bit, or a type such as `u8`".to_owned()),
            )
        }),
        HirTy::Prim(p) if p.is_int() && !matches!(p, PrimTy::Usize | PrimTy::Isize) => {
            let w = p.bit_width(64);
            (len > w).then(|| {
                (
                    format!("field `{name}` has {len} bits, but `{shown}` has {w}"),
                    None,
                )
            })
        }
        HirTy::Enum(id) => {
            let def = ctx.enum_def(*id);
            if def.variants.iter().any(|v| v.payload_ty.is_some()) {
                return Some((
                    format!("field `{name}` is bits, but `{shown}` has variants with data"),
                    None,
                ));
            }
            // Any bits read must be some variant.
            let n = 1u128 << len;
            let all = |t: i128| u128::try_from(t).is_ok_and(|t| t < n);
            if def.variants.len() as u128 == n && def.variants.iter().all(|v| all(v.tag)) {
                return None;
            }
            Some((
                format!(
                    "`{shown}` does not name every value of the {len} bit{} of field `{name}`",
                    if len == 1 { "" } else { "s" }
                ),
                Some(format!(
                    "give `{shown}` a variant for each of 0 to {}, or make the field an integer",
                    n - 1
                )),
            ))
        }
        _ => Some((
            format!("field `{name}` is bits, which `{shown}` cannot be"),
            Some("a field of bits is a `bool`, an integer of fixed size or an enum".to_owned()),
        )),
    }
}
