//! Organize imports: drop the imports `unused_imports` reports, merge
//! the `use` items of one module path into one group, then sort as
//! `nabi fmt` does.
//!
//! Only private `use` items with no attribute and no comment are
//! rewritten; others stay as written.

use crate::actions::{Buf, Edit, action, line_cut};
use nabic_ast::{Item, UseDef, UseTree, UseTreeKind};
use nabic_core::Visibility;
use nabic_diagnostic::{Code, Json, NabiDiagnostic, Span};

/// One imported name: its module path, then the name as written
/// (`b`, `b as c`, `*`, `**`).
type Leaf = (Vec<String>, String);

/// The organize-imports action, when it changes anything.
pub(crate) fn organize(
    b: &Buf<'_>,
    items: &[Item],
    diags: &[(Json, NabiDiagnostic)],
) -> Option<Json> {
    let text = b.text;
    let unused: Vec<Span> = diags
        .iter()
        .filter(|(_, d)| d.code == Code::LINT && d.message.starts_with("unused import `"))
        .filter_map(|(_, d)| d.primary.as_ref().map(|l| l.span))
        .collect();
    let mut edits = Vec::new();
    rewrite(text, items, &unused, &mut edits);
    let mut new = text.to_owned();
    let mut sorted = edits.clone();
    sorted.sort_by_key(|e| std::cmp::Reverse(e.0));
    for (s, e, t) in &sorted {
        new.replace_range(*s..*e, t);
    }
    let new = nabic_tools::fmt::sort_uses(&new, b.key, &[]).ok()?;
    if new == text {
        return None;
    }
    Some(action(
        b,
        "organize imports",
        "source.organizeImports",
        Vec::new(),
        vec![changed(text, &new)],
    ))
}

/// One edit from `old` to `new`: the part between what they share at
/// either end, from a line start.
pub(crate) fn changed(old: &str, new: &str) -> Edit {
    let head = old
        .bytes()
        .zip(new.bytes())
        .take_while(|(a, b)| a == b)
        .count();
    let head = old[..head].rfind('\n').map_or(0, |i| i + 1);
    let mut tail = old[head..]
        .bytes()
        .rev()
        .zip(new[head..].bytes().rev())
        .take_while(|(a, b)| a == b)
        .count();
    while !(old.is_char_boundary(old.len() - tail) && new.is_char_boundary(new.len() - tail)) {
        tail -= 1;
    }
    (
        head,
        old.len() - tail,
        new[head..new.len() - tail].to_owned(),
    )
}

/// The edits for the `use` items of `items`, and of each inline module.
fn rewrite(text: &str, items: &[Item], unused: &[Span], edits: &mut Vec<Edit>) {
    let mut leaves: Vec<Leaf> = Vec::new();
    let mut first: Option<usize> = None;
    let mut cuts = Vec::new();
    for item in items {
        match item {
            Item::Use(u) => {
                let Some((s, e)) = plain(text, u) else {
                    continue;
                };
                first = Some(first.map_or(s, |f| f.min(s)));
                cuts.push((s, e));
                flatten(&u.tree, &mut Vec::new(), unused, &mut leaves);
            }
            Item::Mod(m) => rewrite(text, m.items.as_deref().unwrap_or(&[]), unused, edits),
            _ => {}
        }
    }
    let Some(at) = first else {
        return;
    };
    let line = text[..at].rfind('\n').map_or(0, |i| i + 1);
    let indent = &text[line..at];
    let mut lines = String::new();
    for u in merge(leaves) {
        lines.push_str(indent);
        lines.push_str(&u);
        lines.push('\n');
    }
    for (s, e) in cuts {
        let (s, e, _) = line_cut(text, s, e);
        let new = if s == line {
            lines.clone()
        } else {
            String::new()
        };
        edits.push((s, e, new));
    }
}

/// A `use` item to rewrite: private, no attribute, no comment, on lines
/// of its own; its start and the end past its `;`.
fn plain(text: &str, u: &UseDef) -> Option<(usize, usize)> {
    if u.vis != Visibility::Private || !u.attrs.is_empty() {
        return None;
    }
    let s = u.span.start as usize;
    if !text.get(s..)?.starts_with("use ") {
        return None;
    }
    let e = s + text[s..].find(';')? + 1;
    let line = text[..s].rfind('\n').map_or(0, |i| i + 1);
    let rest = text[e..].split('\n').next().unwrap_or("");
    let code = &text[s..e];
    let alone = text[line..s].trim().is_empty() && rest.trim().is_empty();
    (alone && !code.contains("//") && !code.contains("/*")).then_some((s, e))
}

/// The names of `t` under `prefix`, but those reported unused.
fn flatten(t: &UseTree, prefix: &mut Vec<String>, unused: &[Span], out: &mut Vec<Leaf>) {
    let n = prefix.len();
    prefix.extend(t.prefix.segments.iter().map(|s| s.name.clone()));
    match &t.kind {
        UseTreeKind::Simple(alias) => {
            let span = t.prefix.span;
            if !unused
                .iter()
                .any(|u| (u.start, u.end) == (span.start, span.end))
            {
                if let Some(last) = prefix.pop() {
                    let name = match alias {
                        Some(a) => format!("{last} as {a}"),
                        None => last.clone(),
                    };
                    out.push((prefix.clone(), name));
                    prefix.push(last);
                }
            }
        }
        UseTreeKind::Glob => out.push((prefix.clone(), "*".to_owned())),
        UseTreeKind::GlobRecursive => out.push((prefix.clone(), "**".to_owned())),
        UseTreeKind::Group(children) => {
            for c in children {
                flatten(c, prefix, unused, out);
            }
        }
    }
    prefix.truncate(n);
}

/// One `use` per module path, its names sorted and deduplicated.
fn merge(mut leaves: Vec<Leaf>) -> Vec<String> {
    leaves.sort();
    leaves.dedup();
    let mut out = Vec::new();
    for group in leaves.chunk_by(|a, b| a.0 == b.0) {
        let path = group[0].0.join("::");
        let names: Vec<&str> = group.iter().map(|l| l.1.as_str()).collect();
        match names.as_slice() {
            [one] if path.is_empty() => out.push(format!("use {one};")),
            [one] => out.push(format!("use {path}::{one};")),
            // At the root, no group to merge into.
            many if path.is_empty() => out.extend(many.iter().map(|n| format!("use {n};"))),
            many => out.push(format!("use {path}::{{{}}};", many.join(", "))),
        }
    }
    out
}
