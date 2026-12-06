//! Inline variable: a `let` used once, or whose initializer is pure,
//! replaced by its initializer at each use.

use crate::actions::{Buf, Edit, action, line_cut};
use crate::scope::{Scopes, within};
use nabic_diagnostic::{Json, Span};

/// The inline action for the `let` around `at`.
pub(crate) fn inline(b: &Buf<'_>, sc: &Scopes, at: usize) -> Option<Json> {
    let text = b.text;
    let l = sc
        .lets
        .iter()
        .filter(|l| l.span.start as usize <= at && at <= l.init.end as usize)
        .max_by_key(|l| l.span.start)?;
    if l.typed {
        return None;
    }
    let start = l.span.start as usize;
    let init_end = l.init.end as usize;
    // `let x = e;`, nothing after `e` but the `;`.
    let semi = init_end + text.get(init_end..)?.find(|c: char| !c.is_whitespace())?;
    if !text[semi..].starts_with(';') {
        return None;
    }
    let bind = sc.bind_of(l.span)?;
    if sc.written(bind) {
        return None;
    }
    let uses: Vec<Span> = sc.uses_of(bind).collect();
    if uses.is_empty() || (uses.len() > 1 && !l.pure) {
        return None;
    }
    let init = text.get(l.init.start as usize..init_end)?;
    // What the initializer reads must mean the same at each use: not
    // written, not shadowed before the last use.
    let last = uses.iter().map(|u| u.end).max()?;
    for &(_, r) in sc.uses.iter().filter(|u| within(u.0, l.init)) {
        let name = &sc.binds[r].0;
        let shadowed = sc
            .binds
            .iter()
            .enumerate()
            .any(|(i, (n, d))| i != r && n == name && d.start > l.span.start && d.start < last);
        if sc.written(r) || shadowed {
            return None;
        }
    }
    let mut edits: Vec<Edit> = vec![line_cut(text, start, semi + 1)];
    for u in &uses {
        // Evaluated other than once where the `let` is: only a pure one.
        if !l.pure && sc.fenced(*u, start) {
            return None;
        }
        let in_fstring = sc.fstrings.iter().any(|f| within(*u, *f));
        if in_fstring && init.contains(['"', '{', '}']) {
            return None;
        }
        let new = if l.atomic {
            init.to_owned()
        } else {
            format!("({init})")
        };
        let (s, e) = (u.start as usize, u.end as usize);
        let field = sc.shorthands.contains(u) && !text[..s].trim_end().ends_with(':');
        let new = if field {
            format!("{}: {new}", l.name)
        } else {
            new
        };
        edits.push((s, e, new));
    }
    Some(action(
        b,
        &format!("inline `{}`", l.name),
        "refactor.inline",
        Vec::new(),
        edits,
    ))
}
