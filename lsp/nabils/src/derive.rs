//! Add derive: for a type of this buffer that lacks a trait a derive
//! gives (`Debug`, `PartialEq`, `Clone`, ...), add the trait to its
//! `#[derive(..)]`, or the attribute itself.

use crate::Shape;
use crate::actions::{Buf, action};
use nabic_ast::Item;
use nabic_diagnostic::{Json, NabiDiagnostic};

/// The traits `#[derive]` gives, each after those it needs.
const DERIVES: &[(&str, &[&str])] = &[
    ("Debug", &[]),
    ("Clone", &[]),
    ("Copy", &["Clone"]),
    ("PartialEq", &[]),
    ("Eq", &["PartialEq"]),
    ("PartialOrd", &["PartialEq"]),
    ("Ord", &["PartialEq", "Eq", "PartialOrd"]),
    ("Hash", &[]),
    ("Default", &[]),
    ("Inspect", &[]),
];

/// The method a derive gives, and its trait.
const METHODS: &[(&str, &str)] = &[
    ("clone", "Clone"),
    ("eq", "PartialEq"),
    ("ne", "PartialEq"),
    ("partial_cmp", "PartialOrd"),
    ("cmp", "Ord"),
    ("hash", "Hash"),
];

/// The backticked pieces of `s`.
fn quoted(s: &str) -> Vec<&str> {
    s.split('`').skip(1).step_by(2).collect()
}

/// The last segment of a type or trait path, without type arguments.
fn leaf(s: &str) -> &str {
    let s = s.split('<').next().unwrap_or(s);
    s.rsplit("::").next().unwrap_or(s)
}

/// `(type, trait)` a diagnostic says is missing.
fn wanted(d: &NabiDiagnostic) -> Option<(String, &'static str)> {
    let m = d.message.as_str();
    let q = quoted(m);
    let derivable = |t: &str| DERIVES.iter().map(|d| d.0).find(|d| *d == leaf(t));
    // "`T` cannot be formatted with `{:?}`: it does not implement `Debug`"
    if m.contains("cannot be formatted") && m.ends_with("does not implement `Debug`") {
        return Some(((*q.first()?).to_owned(), "Debug"));
    }
    // "operator `==` cannot be applied to `T`: it needs `impl ops::PartialEq for T`"
    if let Some(i) = q.iter().position(|x| x.starts_with("impl ")) {
        let (tr, ty) = q[i].strip_prefix("impl ")?.split_once(" for ")?;
        return Some((ty.to_owned(), derivable(tr)?));
    }
    // "no method `clone` found for type `T`"
    if m.starts_with("no method `") && q.len() >= 2 {
        let tr = METHODS.iter().find(|x| x.0 == q[0])?.1;
        return Some((q[1].to_owned(), tr));
    }
    // "type `T` does not satisfy trait bound `Tr` required by .."
    if m.starts_with("type `") && m.contains("does not satisfy trait bound") && q.len() >= 2 {
        return Some((q[0].to_owned(), derivable(q[1])?));
    }
    // "`T` does not implement `Tr`"
    let at = m.find("does not implement `")?;
    let ty = (*quoted(&m[..at]).last()?).to_owned();
    let tr = quoted(&m[at..]).first().copied()?;
    Some((ty, derivable(tr)?))
}

/// The start of the struct or enum `name` in `items` or a module.
fn type_at(items: &[Item], name: &str) -> Option<usize> {
    items.iter().find_map(|i| match i {
        Item::Struct(s) if s.name == name => Some(s.span.start as usize),
        Item::Enum(e) if e.name == name => Some(e.span.start as usize),
        Item::Mod(m) => type_at(m.items.as_deref().unwrap_or(&[]), name),
        _ => None,
    })
}

/// The add-derive action for diagnostic `d` (`diag` as published).
pub(crate) fn derive(b: &Buf<'_>, items: &[Item], diag: &Json, d: &NabiDiagnostic) -> Option<Json> {
    let text = b.text;
    let (ty, tr) = wanted(d)?;
    let start = type_at(items, leaf(&ty))?;
    let (toks, _) = nabic_lexer::Lexer::new(text, b.key.to_owned()).lex_all();
    let (from, _) = Shape { text, toks }.extent(start);
    let line = text[..from].rfind('\n').map_or(0, |i| i + 1);
    let indent = &text[line..from];
    if !indent.trim().is_empty() {
        return None;
    }
    // An existing `#[derive(..)]` line among the attributes above.
    let mut at = line;
    let mut found = None;
    while at > 0 {
        let prev = text[..at - 1].rfind('\n').map_or(0, |i| i + 1);
        let l = text[prev..at - 1].trim();
        if !(l.starts_with("#[") || l.starts_with("///") || l.starts_with("//")) {
            break;
        }
        if l.starts_with("#[derive(") && l.ends_with(")]") {
            let close = prev + text[prev..at - 1].rfind(")]")?;
            let open = prev + text[prev..at].find('(')? + 1;
            found = Some((open, close));
        }
        at = prev;
    }
    let have: Vec<&str> = found.map_or_else(Vec::new, |(o, c)| {
        text[o..c]
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .collect()
    });
    let needs = DERIVES.iter().find(|x| x.0 == tr)?.1;
    let add: Vec<&str> = needs
        .iter()
        .copied()
        .chain([tr])
        .filter(|t| !have.contains(t))
        .collect();
    if add.is_empty() {
        return None;
    }
    let (at, new) = match found {
        Some((o, c)) if o < c => (c, format!(", {}", add.join(", "))),
        Some((_, c)) => (c, add.join(", ")),
        None => (line, format!("{indent}#[derive({})]\n", add.join(", "))),
    };
    Some(action(
        b,
        &format!("derive `{tr}` for `{}`", leaf(&ty)),
        "quickfix",
        vec![diag.clone()],
        vec![(at, at, new)],
    ))
}
