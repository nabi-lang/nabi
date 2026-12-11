//! Extract variable: the selected expression into a `let` before its
//! statement. Extract function: the selected statements into a new
//! function, its parameters the locals they read, its result the one
//! local they declare that is used after them.

use crate::Shape;
use crate::actions::{Buf, Edit, action};
use crate::scope::{Entry, Scopes, within};
use nabic_ast::{FnDef, ImplItem, Item, Program};
use nabic_diagnostic::{Json, Span};
use nabic_tools::analysis::{Analysis, ty_name};
use nabic_tools::cursor::is_ident_char;
use std::fmt::Write as _;

/// The selection `from..to` with surrounding blanks dropped.
fn trim(text: &str, from: usize, to: usize) -> Option<(usize, usize)> {
    let piece = text.get(from..to)?;
    let s = from + piece.len() - piece.trim_start().len();
    let e = from + piece.trim_end().len();
    (s < e).then_some((s, e))
}

/// A name no word of `text` is: `base`, else `base2`, ...
fn fresh(text: &str, base: &str) -> String {
    let taken = |n: &str| {
        text.match_indices(n).any(|(i, _)| {
            let before = text[..i].chars().next_back().is_some_and(is_ident_char);
            let after = text[i + n.len()..]
                .chars()
                .next()
                .is_some_and(is_ident_char);
            !before && !after
        })
    };
    let mut name = base.to_owned();
    let mut n = 1;
    while taken(&name) {
        n += 1;
        name = format!("{base}{n}");
    }
    name
}

/// The blanks before `at` on its line, when nothing else is.
fn indent_at(text: &str, at: usize) -> Option<&str> {
    let line = text[..at].rfind('\n').map_or(0, |i| i + 1);
    let lead = &text[line..at];
    lead.chars().all(|c| c == ' ' || c == '\t').then_some(lead)
}

/// The innermost statement-list entry holding `s..e`.
fn entry_around(sc: &Scopes, s: usize, e: usize) -> Option<&Entry> {
    sc.lists
        .iter()
        .filter(|l| !l.made)
        .flat_map(|l| &l.entries)
        .filter(|en| en.start <= s && e <= en.end)
        .max_by_key(|en| en.start)
}

/// Extract the expression selected as `from..to` into a `let`.
pub(crate) fn variable(b: &Buf<'_>, sc: &Scopes, from: usize, to: usize) -> Option<Json> {
    let text = b.text;
    let (s, e) = trim(text, from, to)?;
    let expr = sc
        .exprs
        .iter()
        .copied()
        .find(|x| x.start as usize == s && x.end as usize == e)?;
    // Not a place assigned to.
    if sc
        .places
        .iter()
        .any(|p| within(expr, *p) && p.start == expr.start)
    {
        return None;
    }
    let entry = entry_around(sc, s, e)?;
    if sc.fenced(expr, entry.start) {
        return None;
    }
    // Every local it reads is bound before its statement.
    let late = sc
        .uses
        .iter()
        .filter(|u| within(u.0, expr))
        .any(|u| sc.binds[u.1].1.start as usize >= entry.start);
    if late {
        return None;
    }
    let name = fresh(text, "value");
    let edits: Vec<Edit> = if entry.start == s && text[e..].trim_start().starts_with(';') {
        // The whole statement: bind its value.
        vec![(s, s, format!("let {name} = "))]
    } else {
        let sep = indent_at(text, entry.start).map_or_else(|| " ".to_owned(), |i| format!("\n{i}"));
        let code = &text[s..e];
        vec![
            (
                entry.start,
                entry.start,
                format!("let {name} = {code};{sep}"),
            ),
            (s, e, name),
        ]
    };
    Some(action(
        b,
        "extract into a variable",
        "refactor.extract",
        Vec::new(),
        edits,
    ))
}

/// Where a function cut out of a body goes.
enum Host<'p> {
    /// After the item holding the body.
    After(&'p Item),
    /// At the end of a script, out of its top-level statements.
    End,
    /// Nowhere: a generic function, whose type parameters it would need.
    Generic,
}

/// The host of a function cut out at `at`.
fn host<'p>(shape: &Shape<'_>, items: &'p [Item], at: usize) -> Host<'p> {
    let holds = |f: &FnDef| {
        let (from, to) = shape.extent(f.span.start as usize);
        f.body.is_some() && from <= at && at <= to
    };
    let plain = |found: bool, item| {
        if found {
            Host::After(item)
        } else {
            Host::Generic
        }
    };
    for item in items {
        match item {
            Item::Mod(m) => {
                let found = m.items.as_deref().map_or(Host::End, |i| host(shape, i, at));
                if !matches!(found, Host::End) {
                    return found;
                }
            }
            Item::Fn(f) if holds(f) => return plain(f.generics.params.is_empty(), item),
            Item::Impl(i) => {
                let method = i.items.iter().find_map(|ii| match ii {
                    ImplItem::Method(f) if holds(f) => Some(f),
                    _ => None,
                });
                if let Some(f) = method {
                    let none = f.generics.params.is_empty() && i.generics.params.is_empty();
                    return plain(none, item);
                }
            }
            _ => {}
        }
    }
    Host::End
}

/// The type of the local read at `at`, as source.
fn ty_at(a: &Analysis, key: &str, at: Span) -> Option<String> {
    let hir = a.hir.as_ref()?;
    let e = a.find_expr(key, |s| s.start == at.start && s.end == at.end, false)?;
    let t = ty_name(hir, &e.ty);
    (!t.contains(['{', '}', '?'])).then_some(t)
}

/// Extract the statements selected as `from..to` into a function.
pub(crate) fn function(
    buf: &Buf<'_>,
    program: &Program,
    sc: &Scopes,
    checked: &Analysis,
    from: usize,
    to: usize,
) -> Option<Json> {
    let text = buf.text;
    let (s, e) = trim(text, from, to)?;
    // Whole statements of one list, from its first selected one.
    let (list, first) = sc.lists.iter().filter(|l| !l.made).find_map(|l| {
        let i = l.entries.iter().position(|en| en.start == s)?;
        Some((l, i))
    })?;
    let count = list.entries[first..]
        .iter()
        .take_while(|en| en.end <= e)
        .count();
    let picked = list.entries.get(first..first + count)?;
    if picked.last()?.end != e || picked.iter().any(|en| !en.plain) {
        return None;
    }
    let sel = Span {
        start: u32::try_from(s).ok()?,
        end: u32::try_from(e).ok()?,
        ..Span::default()
    };
    let inside = |x: Span| sel.start <= x.start && x.end <= sel.end;
    if sc.escapes.iter().any(|x| inside(*x)) {
        return None;
    }
    // Parameters: locals bound before, read inside, in order of first
    // read; none written inside.
    let mut params: Vec<(usize, Span)> = Vec::new();
    for &(u, bind) in sc.uses.iter().filter(|u| inside(u.0)) {
        if inside(sc.binds[bind].1) {
            continue;
        }
        if sc.writes.iter().any(|w| w.1 == bind && inside(w.0)) {
            return None;
        }
        if !params.iter().any(|p| p.0 == bind) {
            params.push((bind, u));
        }
    }
    params.sort_by_key(|p| p.1.start);
    // The result: the one local bound inside and read after, by a plain
    // `let`.
    let mut out: Vec<(usize, Span)> = Vec::new();
    for &(u, bind) in &sc.uses {
        if u.start >= sel.end && inside(sc.binds[bind].1) && !out.iter().any(|o| o.0 == bind) {
            out.push((bind, u));
        }
    }
    let result = match out.as_slice() {
        [] => None,
        [one] if sc.lets.iter().any(|l| l.span == sc.binds[one.0].1) => Some(*one),
        _ => return None,
    };
    let (toks, _) = nabic_lexer::Lexer::new(text, buf.key.to_owned()).lex_all();
    let shape = Shape { text, toks };
    let host = host(&shape, &program.items, s);
    let mut sig = Vec::new();
    for (bind, u) in &params {
        sig.push(format!(
            "{}: {}",
            sc.binds[*bind].0,
            ty_at(checked, buf.key, *u)?
        ));
    }
    let ret = match result {
        Some((_, u)) => format!(" -> {}", ty_at(checked, buf.key, u)?),
        None => String::new(),
    };
    let name = fresh(text, "extracted");
    // After the item holding the selection, at its indent.
    let (at, outer) = match host {
        Host::After(item) => {
            let (from, to) = shape.extent(item.span().start as usize);
            (to, indent_at(text, from).unwrap_or("").to_owned())
        }
        Host::End => (text.trim_end().len(), String::new()),
        Host::Generic => return None,
    };
    let inner = format!("{outer}    ");
    let old = indent_at(text, s).unwrap_or("");
    let mut body = String::new();
    for (i, line) in text[s..e].split('\n').enumerate() {
        let line = if i == 0 {
            line
        } else {
            line.strip_prefix(old).unwrap_or_else(|| line.trim_start())
        };
        if line.trim().is_empty() {
            body.push('\n');
        } else {
            let _ = writeln!(body, "{inner}{line}");
        }
    }
    let args: Vec<&str> = params
        .iter()
        .map(|(bind, _)| sc.binds[*bind].0.as_str())
        .collect();
    let call = format!("{name}({})", args.join(", "));
    let call = match result {
        Some((bind, _)) => {
            let local = &sc.binds[bind].0;
            let _ = writeln!(body, "{inner}{local}");
            format!("let {local} = {call};")
        }
        None => format!("{call};"),
    };
    let def = format!(
        "\n\n{outer}fn {name}({}){ret} {{\n{body}{outer}}}",
        sig.join(", ")
    );
    Some(action(
        buf,
        "extract into a function",
        "refactor.extract",
        Vec::new(),
        vec![(s, e, call), (at, at, def)],
    ))
}
