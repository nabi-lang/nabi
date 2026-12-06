//! Implement missing members: for an impl the check reports missing
//! trait methods, stubs with the trait's signatures that panic.

use crate::Shape;
use crate::actions::{Buf, action};
use nabic_ast::{GenericParam, Item, TraitDef, TraitItem};
use nabic_diagnostic::{Code, Json, NabiDiagnostic, Span};
use nabic_tools::analysis::Analysis;

/// The body of a stub, as the compiler's own fixes write it.
pub(crate) const TODO: &str = "panic(\"todo\")";

/// `(trait, method)` of a missing-method diagnostic.
fn missing(d: &NabiDiagnostic) -> Option<(&str, &str)> {
    if d.code != Code::MISSING_TRAIT_ITEM {
        return None;
    }
    let rest = d.message.strip_prefix("impl of trait `")?;
    let (tr, rest) = rest.split_once('`')?;
    let m = rest.split("is missing method `").nth(1)?;
    Some((tr, m.strip_suffix('`')?))
}

/// The `impl` item whose head starts at `at`, in `items` or a module.
fn impl_at(items: &[Item], at: u32) -> Option<&nabic_ast::ImplDef> {
    items.iter().find_map(|i| match i {
        Item::Impl(d) if d.span.start == at => Some(d),
        Item::Mod(m) => impl_at(m.items.as_deref().unwrap_or(&[]), at),
        _ => None,
    })
}

/// A trait named `name` (by its last segment).
fn trait_in<'a>(items: &'a [Item], name: &str) -> Option<&'a TraitDef> {
    let leaf = |n: &str| n.rsplit("::").next().unwrap_or(n).to_owned();
    items.iter().find_map(|i| match i {
        Item::Trait(t) if leaf(&t.name) == leaf(name) => Some(t),
        Item::Mod(m) => trait_in(m.items.as_deref().unwrap_or(&[]), name),
        _ => None,
    })
}

/// `name` replaced by `with` where it is a whole word of `s`.
fn subst(s: &str, name: &str, with: &str) -> String {
    let mut out = String::new();
    let mut word = String::new();
    let flush = |w: &mut String, out: &mut String| {
        out.push_str(if w == name { with } else { w });
        w.clear();
    };
    for c in s.chars() {
        if nabic_tools::cursor::is_ident_char(c) {
            word.push(c);
        } else {
            flush(&mut word, &mut out);
            out.push(c);
        }
    }
    flush(&mut word, &mut out);
    out
}

/// The stubs action for the missing-method diagnostic `d` (`diag` as
/// published): every method missing from its impl at once.
pub(crate) fn stubs(
    b: &Buf<'_>,
    items: &[Item],
    a: Option<&Analysis>,
    all: &[(Json, NabiDiagnostic)],
    d: &NabiDiagnostic,
) -> Option<Json> {
    let text = b.text;
    let (tr, _) = missing(d)?;
    let at: Span = d.primary.as_ref()?.span;
    let imp = impl_at(items, at.start)?;
    let mut lists: Vec<&[Item]> = vec![items];
    if let Some(a) = a {
        lists.extend(a.sources.iter().map(|f| f.items.as_slice()));
        lists.extend(a.library.map(|p| p.items.as_slice()));
    }
    let def = lists.iter().find_map(|l| trait_in(l, tr))?;
    let mine: Vec<(&Json, &str)> = all
        .iter()
        .filter(|(_, x)| x.primary.as_ref().is_some_and(|l| l.span == at))
        .filter_map(|(j, x)| Some((j, missing(x)?.1)))
        .collect();
    // `trait Tr<T>` for `impl Tr<X> for ..`: `T` is `X` in the stubs.
    let args = imp
        .trait_path
        .as_ref()
        .and_then(|p| p.segments.last())
        .map(|s| s.generics.clone())
        .unwrap_or_default();
    let params: Vec<&str> = def
        .generics
        .params
        .iter()
        .filter_map(|p| match p {
            GenericParam::Type { name, .. } => Some(name.as_str()),
            GenericParam::Const { .. } => None,
        })
        .collect();
    let (toks, _) = nabic_lexer::Lexer::new(text, b.key.to_owned()).lex_all();
    let shape = Shape { text, toks };
    let (from, to) = shape.extent(at.start as usize);
    let close = text[..to].rfind('}')?;
    let open = from + text[from..close].find('{')?;
    let line = text[..from].rfind('\n').map_or(0, |i| i + 1);
    let outer: String = text[line..from]
        .chars()
        .take_while(|c| c.is_whitespace())
        .collect();
    let inner = format!("{outer}    ");
    let mut stubs = Vec::new();
    for ti in &def.items {
        let TraitItem::Method(m) = ti else { continue };
        if !mine.iter().any(|x| x.1 == m.name) {
            continue;
        }
        let mut sig = nabic_ast::print::print_fn_sig(m);
        for (p, arg) in params.iter().zip(&args) {
            sig = subst(&sig, p, &nabic_ast::print::print_ty(arg));
        }
        stubs.push(format!("{inner}{sig} {{\n{inner}    {TODO}\n{inner}}}\n"));
    }
    if stubs.is_empty() {
        return None;
    }
    let body = &text[open + 1..close];
    let mut new = stubs.join("\n");
    if !body.trim().is_empty() {
        new.insert(0, '\n');
    }
    // Before the `}`: on its own line, else on a new one.
    let close_line = text[..close].rfind('\n').map_or(0, |i| i + 1);
    let (at, new) = if close_line > open && text[close_line..close].trim().is_empty() {
        (close_line, new)
    } else {
        (close, format!("\n{new}{outer}"))
    };
    let title = format!(
        "implement the missing method{} of `{tr}`",
        if stubs.len() == 1 { "" } else { "s" }
    );
    let diags = mine.iter().map(|x| x.0.clone()).collect();
    Some(action(b, &title, "quickfix", diags, vec![(at, at, new)]))
}
