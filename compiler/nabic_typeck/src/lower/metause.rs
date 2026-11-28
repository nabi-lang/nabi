//! Errors in what a derive or an attribute meta block generated point at
//! the template; each also gets the use (`in this #[derive(X)]`) and, when
//! it can be told, the field it came from (the `META_USE_ATTR` markers).

use nabic_ast::{AttrArg, AttrBody, Item, Literal, META_USE_ATTR};
use nabic_diagnostic::{Label, NabiDiagnostic, Span};

/// One use of a meta block.
pub(crate) struct Site {
    at: Span,
    label: String,
    body: Span,
    /// Name, type as written, the name's span and the field's extent.
    fields: Vec<(String, String, Span, Span)>,
}

/// The uses of meta blocks the generated `items` carry.
pub(crate) fn sites(items: &[Item]) -> Vec<Site> {
    let mut out: Vec<Site> = Vec::new();
    for i in items {
        let marks: Vec<_> = i
            .attrs()
            .iter()
            .filter(|a| a.path.first().is_some_and(|p| p == META_USE_ATTR))
            .collect();
        let Some((at, label)) = marks.iter().find_map(|a| match &a.body {
            AttrBody::Value(Literal::Str(l)) if a.path.len() == 1 => Some((a.span, l.clone())),
            _ => None,
        }) else {
            continue;
        };
        let Some(body) = marks
            .iter()
            .find(|a| a.path.len() == 2 && a.path[1] == "body")
        else {
            continue;
        };
        // One derive's items share one use.
        if out.iter().any(|s| s.at == at && s.body == body.span) {
            continue;
        }
        let fields = marks
            .iter()
            .filter(|a| a.path.len() == 2 && a.path[1] == "field")
            .filter_map(|a| match &a.body {
                AttrBody::Args(xs) => match xs.as_slice() {
                    [
                        AttrArg::Lit(Literal::Str(n)),
                        AttrArg::Lit(Literal::Str(t)),
                        AttrArg::Lit(Literal::Int(from)),
                        AttrArg::Lit(Literal::Int(to)),
                    ] => {
                        let extent = Span {
                            start: from.parse().ok()?,
                            end: to.parse().ok()?,
                            ..a.span
                        };
                        Some((n.clone(), t.clone(), a.span, extent))
                    }
                    _ => None,
                },
                _ => None,
            })
            .collect();
        out.push(Site {
            at,
            label,
            body: body.span,
            fields,
        });
    }
    out
}

const fn within(s: Span, outer: Span) -> bool {
    !s.is_dummy() && s.file == outer.file && outer.start <= s.start && s.start < outer.end
}

/// Add the use and the field to each diagnostic at a template of `sites`.
pub(crate) fn note(sites: &[Site], diags: &mut [NabiDiagnostic]) {
    if sites.is_empty() {
        return;
    }
    for d in diags {
        let Some(p) = d.primary.as_ref().map(|l| l.span) else {
            continue;
        };
        let at: Vec<&Site> = sites.iter().filter(|s| within(p, s.body)).collect();
        if at.is_empty()
            || d.secondary
                .iter()
                .any(|l| at.iter().any(|s| s.at == l.span))
        {
            continue;
        }
        // A span of the diagnostic inside a field (the value of its
        // attribute, its type), or the field type a `type `T` ..` error names.
        let spans: Vec<Span> = d
            .secondary
            .iter()
            .map(|l| l.span)
            .chain(d.fixes.iter().map(|f| f.span))
            .chain([p])
            .collect();
        let squash = |t: &str| t.chars().filter(|c| !c.is_whitespace()).collect::<String>();
        let found = at.iter().find_map(|s| {
            s.fields
                .iter()
                .find(|(_, _, _, f)| spans.iter().any(|x| within(*x, *f)))
                .map(|f| (*s, Some(f)))
        });
        let found = found.or_else(|| {
            let mut named = at.iter().flat_map(|s| {
                s.fields
                    .iter()
                    .filter(|(_, t, _, _)| {
                        !t.is_empty() && d.message.starts_with(&format!("type `{}` ", squash(t)))
                    })
                    .map(move |f| (*s, f))
            });
            match (named.next(), named.next()) {
                (Some((s, f)), None) => Some((s, Some(f))),
                _ => None,
            }
        });
        let Some((site, field)) = found.or_else(|| (at.len() == 1).then(|| (at[0], None))) else {
            continue;
        };
        d.secondary.push(Label {
            span: site.at,
            message: site.label.clone(),
        });
        if let Some((name, _, span, _)) = field {
            d.secondary.push(Label {
                span: *span,
                message: format!("for field `{name}`"),
            });
        }
    }
}
