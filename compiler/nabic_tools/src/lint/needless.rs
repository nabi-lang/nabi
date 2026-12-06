//! Roundabout code: `needless_bool`, `needless_return`, `too_many_params`,
//! and the candidates `identity_op` / `needless_format` confirm from HIR
//! types.

#[allow(clippy::wildcard_imports)]
use crate::lint::*;

/// `(file, start, end)`: a span to match a HIR node's exactly.
pub(crate) const fn whole(s: Span) -> (u32, u32, u32) {
    (s.file, s.start, s.end)
}

/// `t` reads as one operand: it needs no parentheses after `!` or in
/// place of a larger expression.
pub(crate) fn plain(t: &str) -> bool {
    t.chars()
        .all(|c| c.is_alphanumeric() || "_.:()".contains(c))
}

/// `t` is one `( .. )`: its first `(` closes at its end.
fn parenthesized(t: &str) -> bool {
    let mut depth = 0usize;
    for (i, c) in t.char_indices() {
        match c {
            '(' => depth += 1,
            ')' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return i + 1 == t.len();
                }
            }
            _ if depth == 0 => return false,
            _ => {}
        }
    }
    false
}

/// `!t`, in parentheses unless plain.
fn negated(t: &str) -> String {
    if plain(t) {
        format!("!{t}")
    } else {
        format!("!({t})")
    }
}

impl Cx<'_> {
    /// An `if` with an `else`: `needless_bool`, unless it is itself the
    /// `else` of another `if`.
    pub(crate) fn if_else(&mut self, e: &Expr, cond: &Expr, then: &Block, other: &Expr) {
        if matches!(other.kind, ExprKind::If { .. }) {
            self.else_ifs.insert(key(other.span));
        }
        if !self.else_ifs.contains(&key(e.span)) {
            self.needless_bool(e, cond, then, other);
        }
    }

    /// `if c { true } else { false }` at `e`: write `c` (`!c` for the
    /// other order).
    fn needless_bool(&mut self, e: &Expr, cond: &Expr, then: &Block, other: &Expr) {
        fn value(b: &Block) -> Option<bool> {
            match (b.stmts.as_slice(), b.trailing.as_deref(), &b.label) {
                (
                    [],
                    Some(Expr {
                        kind: ExprKind::Literal(Literal::Bool(v)),
                        ..
                    }),
                    None,
                ) => Some(*v),
                _ => None,
            }
        }
        let ExprKind::Block(b) = &other.kind else {
            return;
        };
        let (Some(a), Some(b)) = (value(then), value(b)) else {
            return;
        };
        let Some(c) = self.src(cond.span).filter(|_| a != b) else {
            return;
        };
        let text = if a { c.to_owned() } else { negated(c) };
        let fix = self
            .src(e.span)
            .filter(|t| t.starts_with("if") && t.ends_with('}'))
            .map(|_| (e.span, text.clone(), format!("write `{text}`")));
        let what = if a { "condition" } else { "negated condition" };
        self.hit_fix(
            "needless_bool",
            e.span,
            format!("this `if` gives the {what} as a `bool`: write `{text}`"),
            fix,
        );
    }

    /// `return x;` ending a function body: end it with `x`.
    pub(crate) fn needless_return(&mut self, f: &FnDef) {
        let Some(body) = f.body.as_ref().filter(|_| !f.is_generator) else {
            return;
        };
        if body.trailing.is_some() {
            return;
        }
        let Some(s) = body.stmts.last() else {
            return;
        };
        let StmtKind::Return(Some(v)) = &s.kind else {
            return;
        };
        let Some(x) = self.src(v.span) else {
            return;
        };
        let x = x.to_owned();
        // `return` up to the value, and nothing but a `;` after it.
        let head = self.src(Span {
            end: v.span.start,
            ..s.span
        });
        let tail = self.src(Span {
            start: v.span.end,
            end: s.span.end.max(v.span.end),
            ..s.span
        });
        let semi = self
            .src(Span {
                start: v.span.end,
                end: v.span.end + 1,
                ..s.span
            })
            .is_some_and(|t| t == ";");
        let fix = (head.is_some_and(|h| h.trim_end() == "return")
            && tail.is_some_and(|t| t.trim().is_empty() || t.trim() == ";"))
        .then(|| {
            let at = Span {
                end: v.span.end + u32::from(semi),
                ..s.span
            };
            (at, x.clone(), format!("write `{x}`"))
        });
        let shown = if x.len() <= 40 { x.as_str() } else { ".." };
        self.hit_fix(
            "needless_return",
            s.span,
            format!("`return` as the last statement: end the body with `{shown}`, without `return` and `;`"),
            fix,
        );
    }

    /// A function taking more than `MAX_PARAMS` parameters without a
    /// default.
    pub(crate) fn too_many_params(&mut self, f: &FnDef) {
        let n = f
            .params
            .iter()
            .filter(|p| p.name != "self" && p.default.is_none())
            .count();
        if n <= MAX_PARAMS {
            return;
        }
        let span = word_after(self.texts, f.span, "fn", &f.name).unwrap_or(f.span);
        self.hit(
            "too_many_params",
            span,
            format!(
                "`{}` takes {n} parameters without a default, more than {MAX_PARAMS}",
                f.name
            ),
        );
        if let Some(f) = self.findings.last_mut() {
            f.notes.push(
                "help: group related parameters in a struct and pass that, or give the rarely \
                 changed ones a default (`name: T = value`) so callers pass them by name"
                    .to_owned(),
            );
        }
    }

    /// `x + 0`, `0 + x`, `x - 0`, `x * 1`, `1 * x`, `x / 1`: kept for the
    /// HIR pass, which reports it when the operands are integers.
    pub(crate) fn identity_candidate(&mut self, e: &Expr, op: &str, lhs: &Expr, rhs: &Expr) {
        let lit =
            |x: &Expr, v: &str| matches!(&x.kind, ExprKind::Literal(Literal::Int(t)) if t == v);
        let kept = match op {
            "+" | "-" if lit(rhs, "0") => lhs,
            "*" | "/" if lit(rhs, "1") => lhs,
            "+" if lit(lhs, "0") => rhs,
            "*" if lit(lhs, "1") => rhs,
            _ => return,
        };
        self.identities.insert(whole(e.span), kept.span);
    }

    /// `f"{x}"`: one hole, no spec, no text. Kept for the HIR pass, which
    /// reports it when `x` is a `str`.
    pub(crate) fn format_candidate(&mut self, e: &Expr, parts: &[FStringPart]) {
        let mut holes = parts
            .iter()
            .filter(|p| !matches!(p, FStringPart::Lit(t) if t.is_empty()));
        if let (Some(FStringPart::Hole { expr, spec }), None) = (holes.next(), holes.next()) {
            if spec.is_empty() {
                self.formats.insert(whole(expr.span), e.span);
            }
        }
    }

    /// `identity_op` at `e`, whose operand at `kept` is the value.
    pub(crate) fn identity_op(&mut self, e: Span, kept: Span) {
        let fix = self
            .src(kept)
            .filter(|x| plain(x) || parenthesized(x))
            .map(|x| (e, x.to_owned(), format!("write `{x}`")));
        let x = self.src(kept).filter(|x| x.len() <= 40).unwrap_or("..");
        let msg = format!("this operation leaves the value as it is: write `{x}`");
        self.hit_fix("identity_op", e, msg, fix);
    }

    /// `needless_format` at the f-string `e`, whose one hole is the `str`
    /// at `hole`.
    pub(crate) fn needless_format(&mut self, e: Span, hole: Span) {
        let Some(x) = self.src(hole) else {
            return;
        };
        let text = if plain(x) {
            x.to_owned()
        } else {
            format!("({x})")
        };
        let fix = self
            .src(e)
            .filter(|t| t.starts_with("f\"") && t.ends_with('"'))
            .map(|_| (e, text.clone(), format!("write `{text}`")));
        let shown = if text.len() <= 40 {
            text.as_str()
        } else {
            ".."
        };
        let msg =
            format!("this f-string copies a `str` into a new one: write `{shown}` to use it as is");
        self.hit_fix("needless_format", e, msg, fix);
    }
}
