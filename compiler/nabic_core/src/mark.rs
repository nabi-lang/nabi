//! Names a macro or meta template binds.
//!
//! Each expansion's own names carry
//! its mark, `x\u{1}<mark>:<module>\u{2}`, which no source name can hold:
//! they never meet a name of the caller or of another expansion.

use std::borrow::Cow;

const OPEN: char = '\u{1}';
const CLOSE: char = '\u{2}';
/// Before a name that is used, not bound (`used`).
const USED: char = '\u{3}';

/// `name` as bound by expansion `mark` of a template defined in `module`.
#[must_use]
pub fn marked(name: &str, mark: u32, module: &str) -> String {
    format!("{name}{OPEN}{mark}:{module}{CLOSE}")
}

/// `name` as a name no source wrote, told apart by `id`: what
/// `@field.binding` binds field `name` as.
#[must_use]
pub fn generated(name: &str, id: &str) -> String {
    format!("{name}{OPEN}{id}{CLOSE}")
}

/// The name and id `generated` made `name` of.
#[must_use]
pub fn generated_of(name: &str) -> Option<(&str, &str)> {
    let (name, tag) = name.strip_suffix(CLOSE)?.split_once(OPEN)?;
    (!tag.contains([':', '='])).then_some((name, tag))
}

/// The compiler's own name `name` for what the source writes as `text` (a
/// parameter `(a, b): T`).
#[must_use]
pub fn standing_for(name: &str, text: &str) -> String {
    format!("{name}{OPEN}={text}{CLOSE}")
}

/// `name` without its tag: as written, or the compiler's own.
#[must_use]
pub fn bare(name: &str) -> &str {
    name.split_once(OPEN).map_or(name, |(n, _)| n)
}

/// Whether an expansion or the compiler (`standing_for`) named `name`.
#[must_use]
pub fn is_marked(name: &str) -> bool {
    name.contains(OPEN)
}

/// The module of the template that bound `name`.
#[must_use]
pub fn module(name: &str) -> Option<&str> {
    let (_, tag) = name.strip_suffix(CLOSE)?.split_once(OPEN)?;
    Some(tag.split_once(':').filter(|_| !tag.starts_with('='))?.1)
}

/// The expansion and the module of the template that bound `name`.
#[must_use]
pub fn origin(name: &str) -> Option<(u32, &str)> {
    let module = module(name)?;
    let (_, tag) = name.split_once(OPEN)?;
    Some((tag.split_once(':')?.0.parse().ok()?, module))
}

/// `name` as what wrote `other` writes it.
#[must_use]
pub fn like(name: &str, other: &str) -> String {
    match origin(other) {
        Some((mark, module)) => marked(name, mark, module),
        None => name.to_owned(),
    }
}

/// `text` with every name as the source writes it.
#[must_use]
pub fn written(text: &str) -> Cow<'_, str> {
    if !is_marked(text) {
        return Cow::Borrowed(text);
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some((head, tail)) = rest.split_once(OPEN) {
        out.push_str(head);
        let Some((tag, next)) = tail.split_once(CLOSE) else {
            out.push(OPEN);
            rest = tail;
            continue;
        };
        if let Some(text) = tag.strip_prefix('=') {
            let own = |c: char| c.is_ascii_alphanumeric() || c == '_';
            out.truncate(out.trim_end_matches(own).len());
            out.push_str(text);
        }
        rest = next;
    }
    out.push_str(rest);
    Cow::Owned(out)
}

/// `name`, marked, where a path starts with it: for `plain`.
#[must_use]
pub fn used(name: &str) -> String {
    format!("{USED}{name}")
}

/// `text` as source: a name an expansion binds as `x__mac`, or `x__mac2`
/// where that is another's, and one it only uses (`used`) as written.
#[must_use]
pub fn plain(text: &str) -> String {
    /// The marked names in `text`: where each starts and ends.
    fn names(text: &str) -> Vec<(usize, usize)> {
        let mut out = Vec::new();
        let mut at = 0;
        while let Some(open) = text[at..].find(OPEN).map(|i| at + i) {
            let Some(end) = text[open..].find(CLOSE).map(|i| open + i + 1) else {
                break;
            };
            // What binds a name and `USED` are ASCII.
            let start = text[at..open]
                .rfind(|c: char| c.is_ascii() && !c.is_ascii_alphanumeric() && c != '_')
                .map_or(at, |i| at + i + 1);
            out.push((start, end));
            at = end;
        }
        out
    }
    let names = names(text);
    if names.is_empty() {
        return text.to_owned();
    }
    let mut shown: crate::HashMap<&str, String> = crate::HashMap::default();
    let mut taken: crate::HashSet<String> = crate::HashSet::default();
    for &(start, end) in &names {
        let name = &text[start..end];
        if text[..start].ends_with(USED) || shown.contains_key(name) {
            continue;
        }
        let tag = name.split_once(OPEN).map_or("", |(_, t)| t);
        let as_shown = if tag.starts_with('=') {
            bare(name).to_owned()
        } else if let Some((n, id)) = generated_of(name) {
            format!("{n}__meta{id}")
        } else {
            let mark = tag.split_once(':').and_then(|(m, _)| m.parse::<u32>().ok());
            let derive = mark.is_some_and(|m| m % 2 == 1);
            let base = format!("{}__{}", written(name), if derive { "meta" } else { "mac" });
            let mut n = base.clone();
            let mut k = 1;
            while taken.contains(&n) {
                k += 1;
                n = format!("{base}{k}");
            }
            n
        };
        taken.insert(as_shown.clone());
        shown.insert(name, as_shown);
    }
    let mut out = String::with_capacity(text.len());
    let mut at = 0;
    for (start, end) in names {
        let name = &text[start..end];
        out.push_str(text[at..start].trim_end_matches(USED));
        match shown.get(name) {
            Some(n) => out.push_str(n),
            None => out.push_str(&written(name)),
        }
        at = end;
    }
    out.push_str(&text[at..]);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_shows_names_apart() {
        let (mac, other, meta) = (marked("x", 2, ""), marked("x", 4, "m"), marked("x", 3, ""));
        let free = used(&marked("y", 2, ""));
        let text = format!(
            "let {mac} = {free}; let {other} = {}; let {meta} = {}; {}",
            used(&mac),
            used(&other),
            generated("r", "0_1"),
        );
        assert_eq!(
            plain(&text),
            "let x__mac = y; let x__mac2 = x__mac; let x__meta = x__mac2; r__meta0_1",
        );
        assert_eq!(plain("a b"), "a b");
        let param = standing_for("__destruct0", "P { x: a }");
        assert_eq!(plain(&format!("({param}: P)")), "(__destruct0: P)");
        assert_eq!(written(&format!("`f({param}: P)`")), "`f(P { x: a }: P)`");
        assert_eq!((module(&param), generated_of(&param)), (None, None));
        assert_eq!(bare(&param), "__destruct0");
    }

    #[test]
    fn a_marked_name_shows_as_written() {
        let x = marked("x", 12, "a::b");
        assert!(is_marked(&x) && !is_marked("x"));
        assert_ne!(x, marked("x", 13, "a::b"));
        assert_eq!(module(&x), Some("a::b"));
        assert_eq!(module("x"), None);
        assert_eq!(origin(&x), Some((12, "a::b")));
        assert_eq!(
            (like("y", &x), like("y", "z")),
            (marked("y", 12, "a::b"), "y".to_owned())
        );
        assert_eq!(written(&x), "x");
        assert_eq!(written(&format!("`{x}2` and `{x}.f`")), "`x2` and `x.f`");
        let f = generated("radius", "0");
        assert_eq!((written(&f).as_ref(), module(&f)), ("radius", None));
        assert_eq!(generated_of(&f), Some(("radius", "0")));
        assert_eq!(generated_of(&x), None);
        assert_eq!(written("plain"), "plain");
        assert_eq!(written("a\u{1}b"), "a\u{1}b");
    }
}
