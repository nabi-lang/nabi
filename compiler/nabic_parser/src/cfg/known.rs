//! The `unknown_cfg` warning: a cfg test nothing can make true.

use crate::cfg::CfgEnv;
use nabic_ast::{AttrArg, AttrBody, Attribute};
use nabic_core::lint::{Level, UNKNOWN_CFG, UNKNOWN_CFG_GROUPS};
use nabic_core::suggest::edit_distance;
use nabic_diagnostic::{Code, NabiDiagnostic};
use nabic_lexer::{Token, TokenKind};
use std::collections::BTreeSet;

/// The keys whose values are names nobody would give a flag of their own
/// (unlike `big`, `gnu` or `sim`).
const NAMES: [&str; 3] = ["target_arch", "target_family", "target_os"];

/// The flags nabic sets itself.
const FLAGS: [&str; 2] = ["debug_assertions", "test"];
/// The key whose values are the package's.
const FEATURE: &str = "feature";

/// The `target_*` pairs some target has.
#[derive(Debug, Default)]
pub struct Known {
    pairs: BTreeSet<(String, String)>,
}

impl Known {
    /// From the cfg of every target.
    #[must_use]
    pub fn new(targets: impl IntoIterator<Item = CfgEnv>) -> Self {
        Self {
            pairs: targets.into_iter().flat_map(|e| e.pairs).collect(),
        }
    }

    fn keys(&self) -> impl Iterator<Item = &str> {
        let keys: BTreeSet<&str> = self.pairs.iter().map(|(k, _)| k.as_str()).collect();
        keys.into_iter()
    }

    fn values(&self, key: &str) -> Vec<&str> {
        let of_key = self.pairs.iter().filter(|(k, _)| k == key);
        of_key.map(|(_, v)| v.as_str()).collect()
    }
}

/// The candidate `name` is most likely a slip of the pen for: one edit
/// away, two for a long name, or another case. A name of up to four
/// letters with one replaced (`text`, `test`) is a name of its own.
fn near<'a>(name: &str, cands: impl IntoIterator<Item = &'a str>) -> Option<&'a str> {
    let len = name.chars().count();
    let distance = |c: &str| {
        if c.eq_ignore_ascii_case(name) {
            return Some(0);
        }
        let swapped = || {
            let sorted = |s: &str| {
                let mut v: Vec<char> = s.chars().collect();
                v.sort_unstable();
                v
            };
            sorted(c) == sorted(name)
        };
        let d = edit_distance(name, c);
        let near = d <= if len < 8 { 1 } else { 2 }
            && (c.len() > 4 || c.chars().count() != len || swapped());
        near.then_some(d)
    };
    cands
        .into_iter()
        .filter(|c| *c != name)
        .filter_map(|c| Some((distance(c)?, c)))
        .min_by_key(|(d, _)| *d)
        .map(|(_, c)| c)
}

fn list(key: &str, values: &[&str]) -> String {
    let quoted: Vec<String> = values.iter().map(|v| format!("`\"{v}\"`")).collect();
    match quoted.as_slice() {
        [one] => format!("the only value of `{key}` is {one}"),
        _ => format!("the values of `{key}` are {}", quoted.join(", ")),
    }
}

/// Why the test `name` or `name = "value"` never holds, and what to write.
fn problem(env: &CfgEnv, name: &str, value: Option<&str>) -> Option<(String, String)> {
    let known = env.known.as_deref()?;
    let test = value.map_or_else(|| name.to_owned(), |v| format!("{name} = \"{v}\""));
    // What `--cfg` sets is known.
    let set = match value {
        None => env.flags.contains(name),
        Some(v) => env.pairs.contains(&(name.to_owned(), v.to_owned())),
    };
    if set {
        return None;
    }
    let target = name.starts_with("target_");
    if known.keys().any(|k| k == name) {
        let values = known.values(name);
        let Some(v) = value else {
            return Some((
                format!("the cfg key `{name}` is tested without a value, which never holds"),
                format!("write `{name} = \"..\"`: {}", list(name, &values)),
            ));
        };
        if values.contains(&v) {
            return None;
        }
        return Some((
            format!("no target has the cfg `{test}`, so it never holds"),
            near(v, values.iter().copied()).map_or_else(
                || list(name, &values),
                |n| format!("write `{name} = \"{n}\"`"),
            ),
        ));
    }
    if target && !env.pairs.iter().any(|(k, _)| k == name) {
        let keys: Vec<String> = known.keys().map(|k| format!("`{k}`")).collect();
        return Some((
            format!("no target has a cfg key `{name}`, so `{test}` never holds"),
            near(name, known.keys()).map_or_else(
                || format!("the keys of a target are {}", keys.join(", ")),
                |n| format!("write `{n}{}`", &test[name.len()..]),
            ),
        ));
    }
    if value.is_none() && name == FEATURE {
        return Some((
            format!("the cfg key `{name}` is tested without a value, which never holds"),
            format!("name the feature: `{name} = \"..\"`"),
        ));
    }
    if value.is_some() && FLAGS.contains(&name) {
        return Some((
            format!("the cfg flag `{name}` is tested with a value, which never holds"),
            format!("write `{name}`"),
        ));
    }
    if FLAGS.contains(&name) || name == FEATURE || env.pairs.iter().any(|(k, _)| k == name) {
        return None;
    }
    if value.is_none()
        && let Some((k, v)) = known.pairs.iter().find(|(k, v)| {
            v == name && NAMES.contains(&k.as_str()) && !["none", "unknown"].contains(&name)
        })
    {
        return Some((
            format!("this build does not set the cfg flag `{name}`, a value of the key `{k}`"),
            format!("write `{k} = \"{v}\"`, or set the flag with `--cfg {name}`"),
        ));
    }
    let n = near(name, known.keys().chain([FEATURE]).chain(FLAGS))?;
    let (what, write, set) = match value {
        _ if FLAGS.contains(&n) => ("flag", n.to_owned(), name.to_owned()),
        Some(v) => ("key", format!("{n} = \"{v}\""), format!("{name}={v}")),
        None => ("key", format!("{n} = \"..\""), name.to_owned()),
    };
    Some((
        format!("this build does not set the cfg `{test}`, a name close to the {what} `{n}`"),
        format!("write `{write}`, or set `{name}` with `--cfg {set}`"),
    ))
}

/// The warnings for the predicate `toks` holds.
fn predicate(env: &CfgEnv, toks: &[Token], out: &mut Vec<NabiDiagnostic>) {
    let kind = |i: usize| toks.get(i).map(|t| &t.kind);
    for (i, t) in toks.iter().enumerate() {
        let TokenKind::Ident(name) = &t.kind else {
            continue;
        };
        // A template's `@x`.
        if i > 0 && toks[i - 1].kind == TokenKind::At {
            continue;
        }
        let (value, at) = match (kind(i + 1), kind(i + 2)) {
            (Some(TokenKind::Eq), Some(TokenKind::StrLit(v) | TokenKind::RawStrLit(v))) => {
                (Some(v.as_str()), toks[i + 2].span)
            }
            (Some(TokenKind::LParen | TokenKind::ColonColon | TokenKind::Eq), _) => continue,
            _ => (None, t.span),
        };
        if let Some((msg, help)) = problem(env, name, value) {
            // At the value when only that is wrong.
            let known = env.known.as_deref();
            let key = known.is_some_and(|k| k.keys().any(|k| k == name));
            let span = if key { at } else { t.span };
            out.push(
                NabiDiagnostic::warning(Code::LINT, span, msg)
                    .with_lint(UNKNOWN_CFG)
                    .with_help(help),
            );
        }
    }
}

/// The warnings for `toks`, from the `cfg` or `cfg_attr` of an attribute
/// or of `cfg!` on.
pub(crate) fn unknown(env: &CfgEnv, toks: &[Token], out: &mut Vec<NabiDiagnostic>) {
    if env.known.is_none() {
        return;
    }
    // `cfg (` or `cfg ! (`.
    let head = &toks[..toks.len().min(3)];
    let Some(open) = head.iter().position(|t| t.kind == TokenKind::LParen) else {
        return;
    };
    // The arguments, split at the commas outside nested parentheses.
    let (mut depth, mut from) = (0usize, open + 1);
    let mut args = Vec::new();
    for (i, t) in toks.iter().enumerate().skip(open + 1) {
        match t.kind {
            TokenKind::LParen => depth += 1,
            TokenKind::RParen if depth == 0 => {
                args.push(&toks[from..i]);
                break;
            }
            TokenKind::RParen => depth -= 1,
            TokenKind::Comma if depth == 0 => {
                args.push(&toks[from..i]);
                from = i + 1;
            }
            _ => {}
        }
    }
    let Some((first, rest)) = args.split_first() else {
        return;
    };
    predicate(env, first, out);
    let is_cfg = |a: &&&[Token]| matches!(a.first().map(|t| &t.kind), Some(TokenKind::Ident(n)) if n == "cfg" || n == "cfg_attr");
    for a in rest.iter().filter(is_cfg) {
        unknown(env, a, out);
    }
}

/// Whether the `allow` / `warn` / `deny` among `attrs` leave the warning
/// off: what they are on may be dropped, and its levels with it.
pub(crate) fn allowed(attrs: &[Attribute]) -> bool {
    let names = |a: &Attribute| {
        matches!(&a.body, AttrBody::Args(args) if args.iter().any(|x| matches!(
            x,
            AttrArg::Word(w) if w == UNKNOWN_CFG || UNKNOWN_CFG_GROUPS.contains(&w.as_str())
        )))
    };
    let mut levels = attrs.iter().rev().filter(|a| names(a));
    levels.find_map(|a| Level::parse(a.name())) == Some(Level::Allow)
}

#[cfg(test)]
mod tests {
    use super::near;

    #[test]
    fn near_names() {
        let c = ["debug_assertions", "feature", "test", "target_os"];
        for (name, want) in [
            ("debug_assertion", Some("debug_assertions")),
            ("debug_asertion", Some("debug_assertions")),
            ("featur", Some("feature")),
            ("features", Some("feature")),
            ("Test", Some("test")),
            ("tests", Some("test")),
            ("tset", Some("test")),
            ("targt_os", Some("target_os")),
            ("test", None),
            ("text", None),
            ("best", None),
            ("future", None),
            ("unix", None),
        ] {
            assert_eq!(near(name, c), want, "{name}");
        }
    }
}
