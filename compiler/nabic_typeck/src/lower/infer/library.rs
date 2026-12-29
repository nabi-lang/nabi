//! Open literals a use fixes to a number type of the library (`int`,
//! `float`, `i128`, `f16`, ..).
//!
//! An operator on an open literal is lowered as the primitive one of its
//! default, but on these types it is a call: a body with such a literal
//! is lowered again with the literal's type known from the start.

use crate::lower::bignum::{Big, big_of};
use crate::lower::half::half_of;
#[allow(clippy::wildcard_imports)]
use crate::lower::infer::*;
use crate::lower::wide::wide_of;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    Int,
    Float,
}

/// What kind of number `t` is, of a primitive or of the library.
pub(crate) fn number_kind(ctx: &LowerCtx<'_>, t: &HirTy) -> Option<Kind> {
    match t {
        HirTy::Prim(p) if p.is_int() => Some(Kind::Int),
        HirTy::Prim(p) if p.is_float() => Some(Kind::Float),
        HirTy::Struct(_) => match big_of(ctx, t) {
            Some(Big::Int) => Some(Kind::Int),
            Some(Big::Float) => Some(Kind::Float),
            None if wide_of(ctx, t).is_some() => Some(Kind::Int),
            None => half_of(ctx, t).map(|_| Kind::Float),
        },
        _ => None,
    }
}

/// The one member of `ms` a literal of default `d` takes: a primitive of
/// its kind, or without one a library number.
pub(crate) fn number_member<'m>(
    ctx: &LowerCtx<'_>,
    ms: &'m [HirTy],
    d: &HirTy,
) -> Option<&'m HirTy> {
    let kind = number_kind(ctx, d);
    let (prims, others): (Vec<_>, Vec<_>) = ms
        .iter()
        .filter(|m| number_kind(ctx, m) == kind)
        .partition(|m| matches!(m, HirTy::Prim(_)));
    match (&prims[..], &others[..]) {
        ([one], _) | ([], [one]) => Some(*one),
        _ => None,
    }
}

/// The library types of a body's literals, by span and use; `EVERY` use
/// unless they differ (a template's literal in several expansions).
/// First: the body's first literal in `lit_vars`.
pub(crate) type LitTypes = (usize, HashMap<(Span, u32), HirTy>);

const EVERY: u32 = u32::MAX;

/// The literals from `first` on solved to a library number, if the body
/// was not lowered with all of them known.
pub(crate) fn library_literals(ctx: &LowerCtx<'_>, first: usize) -> Option<LitTypes> {
    let sink = &ctx.env.sink;
    if sink.implicit_depth.get() > 0 {
        return None;
    }
    let lits = sink.lit_vars.borrow();
    // `None`: open to the end.
    let fixed = |v: u32| {
        let r = root(ctx, v as usize);
        let vars = sink.infer_vars.borrow();
        vars[r].ty.clone().filter(|_| !vars[r].weak)
    };
    let library = |t: &HirTy| matches!(t, HirTy::Struct(_));
    if !lits[first..]
        .iter()
        .any(|(_, v)| fixed(*v).as_ref().is_some_and(library))
    {
        return None;
    }
    let mut uses: HashMap<Span, Vec<Option<HirTy>>> = HashMap::default();
    for (at, v) in &lits[first..] {
        uses.entry(*at).or_default().push(fixed(*v));
    }
    let known = sink.lit_types.borrow();
    let mut out = known.1.clone();
    for (at, tys) in uses {
        let mut set = tys.iter().flatten();
        let Some(one) = set.clone().find(|t| library(t)) else {
            continue;
        };
        if set.all(|t| t == one) {
            out.entry((at, EVERY)).or_insert_with(|| one.clone());
            continue;
        }
        for (i, t) in (0..).zip(tys) {
            if let Some(t) = t.filter(library) {
                out.entry((at, i)).or_insert(t);
            }
        }
    }
    (out.len() > known.1.len()).then_some((first, out))
}

/// `lower` until every literal it leaves to a library number had that
/// type from the start.
pub(crate) fn settle<'a, R>(
    ctx: &mut LowerCtx<'a>,
    mut lower: impl FnMut(&mut LowerCtx<'a>) -> (R, Option<LitTypes>),
) -> R {
    let sink = &ctx.env.sink;
    let outer = sink.lit_types.take();
    let mark = ctx.probe_mark();
    let mut first = Vec::new();
    let out = loop {
        let (out, again) = lower(ctx);
        let Some(types) = again else {
            break out;
        };
        let said = ctx.rollback(&mark);
        if first.is_empty() && said.iter().any(nabic_diagnostic::NabiDiagnostic::is_error) {
            first = said;
        }
        *sink.lit_types.borrow_mut() = types;
    };
    // An error in both: the first says it of the open literal
    // (`let_literal_conflict`).
    if !first.is_empty() && !ctx.probe_clean(&mark) {
        let last = ctx.rollback(&mark);
        let bad = last.iter().any(nabic_diagnostic::NabiDiagnostic::is_error);
        let said = if bad { first } else { last };
        sink.diagnostics.borrow_mut().extend(said);
    }
    *sink.lit_types.borrow_mut() = outer;
    out
}

/// The unsuffixed literal at `at` as the library number `settle` found it
/// to be.
pub(crate) fn settled_literal(
    ctx: &mut LowerCtx<'_>,
    lit: &AstLit,
    negate: bool,
    at: Span,
) -> Option<HirExpr> {
    let sink = &ctx.env.sink;
    let t = {
        let types = sink.lit_types.borrow();
        if types.1.is_empty() {
            return None;
        }
        let i = || {
            let lits = sink.lit_vars.borrow();
            let n = lits[types.0..].iter().filter(|(s, _)| *s == at).count();
            u32::try_from(n).expect("literal overflow")
        };
        let t = types.1.get(&(at, EVERY));
        t.or_else(|| types.1.get(&(at, i())))?.clone()
    };
    let v = {
        let mut vars = sink.infer_vars.borrow_mut();
        vars.push(Var {
            ty: Some(t.clone()),
            weak: false,
            neg: negate,
            fixed: at,
            conflict: None,
            lit: true,
            default_from: None,
        });
        u32::try_from(vars.len() - 1).expect("inference variable overflow")
    };
    sink.lit_vars.borrow_mut().push((at, v));
    ctx.expected_ty_stack.push(t);
    let e = library_literal(ctx, lit, negate, at);
    ctx.expected_ty_stack.pop();
    e
}

/// `lit` (negated if `negate`) where a number of the library is expected,
/// or suffixed as one.
pub(crate) fn library_literal(
    ctx: &mut LowerCtx<'_>,
    lit: &AstLit,
    negate: bool,
    span: Span,
) -> Option<HirExpr> {
    crate::lower::half::literal(ctx, lit, negate, span)
        .or_else(|| crate::lower::wide::literal(ctx, lit, negate, span))
        .or_else(|| crate::lower::bignum::literal(ctx, lit, negate, span))
}
