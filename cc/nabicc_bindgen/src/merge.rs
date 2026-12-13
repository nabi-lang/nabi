//! One file of bindings for several targets: each target's output, with
//! the items all of them agree on once and the rest under `#[cfg(..)]`.
//!
//! An item is known by its name (a skip comment by the name it skips), so
//! a type that is an alias on one target and a struct on another gets
//! one cfg'd variant each. A variant's cfg is the simplest that holds on
//! exactly the targets that have it: one `target_os` / `target_arch` /
//! `target_env` value, its negation, several values of one key, two keys,
//! or the targets one by one. The C wrappers of `--c-shim` merge the same
//! way, under `#if` on the C compiler's predefined macros.

use std::collections::HashMap;
use std::fmt::Write as _;

/// A target's cfg values (empty: the target has none).
#[derive(Clone, Copy, Debug)]
pub struct Target<'a> {
    pub name: &'a str,
    pub os: &'a str,
    pub arch: &'a str,
    pub env: &'a str,
    pub abi: &'a str,
}

impl Target<'_> {
    const fn get(&self, k: Key) -> &str {
        match k {
            Key::Os => self.os,
            Key::Arch => self.arch,
            Key::Env => self.env,
            Key::Abi => self.abi,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Key {
    Os,
    Arch,
    Env,
    Abi,
}

impl Key {
    const fn name(self) -> &'static str {
        match self {
            Self::Os => "target_os",
            Self::Arch => "target_arch",
            Self::Env => "target_env",
            Self::Abi => "target_abi",
        }
    }
}

/// The keys a cfg is chosen from, simplest first; `target_abi` only
/// tells targets apart in the last resort.
const KEYS: [Key; 3] = [Key::Os, Key::Arch, Key::Env];

#[derive(Clone, PartialEq, Eq, Debug)]
enum Pred {
    Eq(Key, String),
    Not(Box<Self>),
    Any(Vec<Self>),
    All(Vec<Self>),
}

impl Pred {
    fn holds(&self, t: &Target<'_>) -> bool {
        match self {
            Self::Eq(k, v) => t.get(*k) == v,
            Self::Not(p) => !p.holds(t),
            Self::Any(ps) => ps.iter().any(|p| p.holds(t)),
            Self::All(ps) => ps.iter().all(|p| p.holds(t)),
        }
    }

    fn nabi(&self) -> String {
        let list = |ps: &[Self]| ps.iter().map(Self::nabi).collect::<Vec<_>>().join(", ");
        match self {
            Self::Eq(k, v) => format!("{} = \"{v}\"", k.name()),
            Self::Not(p) => format!("not({})", p.nabi()),
            Self::Any(ps) => format!("any({})", list(ps)),
            Self::All(ps) => format!("all({})", list(ps)),
        }
    }

    /// The `#if` expression of the C compiler's predefined macros.
    fn c(&self) -> Result<String, String> {
        let list = |ps: &[Self], op: &str| -> Result<String, String> {
            let v: Result<Vec<_>, _> = ps.iter().map(Self::c).collect();
            Ok(format!("({})", v?.join(op)))
        };
        match self {
            Self::Eq(k, v) => c_macro(*k, v).map(str::to_owned).ok_or_else(|| {
                format!(
                    "the C wrappers cannot tell `{} = \"{v}\"` apart: no predefined macro says \
                     it; run `--c-shim` once per target instead",
                    k.name()
                )
            }),
            Self::Not(p) => Ok(format!("!{}", p.c()?)),
            Self::Any(ps) => list(ps, " || "),
            Self::All(ps) => list(ps, " && "),
        }
    }
}

/// The C test of one cfg value, as nabicc and clang predefine it.
fn c_macro(k: Key, v: &str) -> Option<&'static str> {
    Some(match (k, v) {
        (Key::Os, "linux") => "(defined(__linux__) && !defined(__ANDROID__))",
        (Key::Os, "android") => "defined(__ANDROID__)",
        (Key::Os, "macos") => "(defined(__APPLE__) && !TARGET_OS_IPHONE)",
        (Key::Os, "ios") => "(defined(__APPLE__) && TARGET_OS_IPHONE)",
        (Key::Os, "windows") => "defined(_WIN32)",
        (Key::Os, "freebsd") => "defined(__FreeBSD__)",
        (Key::Os, "wasi") => "defined(__wasi__)",
        (Key::Arch, "x86_64") => "(defined(__x86_64__) || defined(_M_X64))",
        (Key::Arch, "aarch64") => "(defined(__aarch64__) || defined(_M_ARM64))",
        (Key::Arch, "x86") => "(defined(__i386__) || defined(_M_IX86))",
        (Key::Arch, "arm") => "defined(__arm__)",
        (Key::Arch, "wasm32") => "defined(__wasm32__)",
        (Key::Arch, "riscv64") => "(defined(__riscv) && __riscv_xlen == 64)",
        (Key::Arch, "riscv32") => "(defined(__riscv) && __riscv_xlen == 32)",
        (Key::Arch, "powerpc64") => "defined(__powerpc64__)",
        (Key::Arch, "s390x") => "defined(__s390x__)",
        (Key::Env, "msvc") => "defined(_MSC_VER)",
        (Key::Env, "musl") => "defined(__musl__)",
        (Key::Env, "gnu") => "(defined(__gnu_linux__) && !defined(__musl__))",
        (Key::Abi, "sim") => "TARGET_OS_SIMULATOR",
        (Key::Abi, "eabihf") => "defined(__ARM_PCS_VFP)",
        _ => return None,
    })
}

/// The simplest predicate true on exactly `set` of `all`: the fewest
/// keys, then the shortest, a set or its complement's negation.
fn narrowest(all: &[Target<'_>], set: &[bool]) -> Result<Pred, String> {
    let not: Vec<bool> = set.iter().map(|x| !x).collect();
    let neg = |p: Pred| Pred::Not(Box::new(p));
    let best = |a: Option<(usize, Pred)>, b: Option<(usize, Pred)>| match (a, b) {
        (Some(a), Some(b)) if (b.0, b.1.nabi().len()) < (a.0, a.1.nabi().len()) => Some(b),
        (Some(a), _) => Some(a),
        (None, b) => b,
    };
    let tier = best(
        by_keys(all, set),
        by_keys(all, &not).map(|(n, p)| (n, neg(p))),
    );
    if let Some((_, p)) = tier {
        return Ok(p);
    }
    let one = by_target(all, set)?;
    let other = neg(by_target(all, &not)?);
    Ok(if other.nabi().len() < one.nabi().len() {
        other
    } else {
        one
    })
}

/// `set` by one value of a key, several of one key, or one each of two
/// keys, with the number of keys.
fn by_keys(all: &[Target<'_>], set: &[bool]) -> Option<(usize, Pred)> {
    let exact = |p: &Pred| all.iter().zip(set).all(|(t, &on)| p.holds(t) == on);
    let values = |k: Key| -> Option<Vec<&str>> {
        let mut v: Vec<&str> = Vec::new();
        for (t, _) in all.iter().zip(set).filter(|(_, on)| **on) {
            if t.get(k).is_empty() {
                return None;
            }
            if !v.contains(&t.get(k)) {
                v.push(t.get(k));
            }
        }
        Some(v)
    };
    let eq = |k: Key, v: &str| Pred::Eq(k, v.to_owned());
    for k in KEYS {
        if let Some([v]) = values(k).as_deref() {
            let p = eq(k, v);
            if exact(&p) {
                return Some((1, p));
            }
        }
    }
    for k in KEYS {
        if let Some(v) = values(k).filter(|v| v.len() > 1) {
            let p = Pred::Any(v.iter().map(|v| eq(k, v)).collect());
            if exact(&p) {
                return Some((1, p));
            }
        }
    }
    for (i, &a) in KEYS.iter().enumerate() {
        for &b in &KEYS[i + 1..] {
            if let (Some([x]), Some([y])) = (values(a).as_deref(), values(b).as_deref()) {
                let p = Pred::All(vec![eq(a, x), eq(b, y)]);
                if exact(&p) {
                    return Some((2, p));
                }
            }
        }
    }
    None
}

/// `set` target by target.
fn by_target(all: &[Target<'_>], set: &[bool]) -> Result<Pred, String> {
    let mut one = Vec::new();
    for (t, _) in all.iter().zip(set).filter(|(_, on)| **on) {
        one.push(full(all, t)?);
    }
    Ok(if one.len() == 1 {
        one.remove(0)
    } else {
        Pred::Any(one)
    })
}

/// The predicate of `t` alone among `all`: the fewest of its values
/// that no other target shares all of.
fn full(all: &[Target<'_>], t: &Target<'_>) -> Result<Pred, String> {
    let keys: Vec<Key> = [Key::Os, Key::Arch, Key::Env, Key::Abi]
        .into_iter()
        .filter(|&k| !t.get(k).is_empty())
        .collect();
    let eq = |k: Key| Pred::Eq(k, t.get(k).to_owned());
    let mut masks: Vec<u32> = (1..1u32 << keys.len()).collect();
    masks.sort_by_key(|m| (m.count_ones(), *m));
    let mine = |ps: &[Pred]| -> Vec<&Target<'_>> {
        all.iter()
            .filter(|u| u.name != t.name && ps.iter().all(|p| p.holds(u)))
            .collect()
    };
    let pick = |m: u32| -> Vec<Pred> {
        (0..keys.len())
            .filter(|i| m & 1 << i != 0)
            .map(|i| eq(keys[i]))
            .collect()
    };
    let mut ps = if let Some(&m) = masks.iter().find(|&&m| mine(&pick(m)).is_empty()) {
        pick(m)
    } else {
        let mut ps: Vec<Pred> = keys.iter().map(|&k| eq(k)).collect();
        // Another has a value where `t` has none.
        for u in mine(&ps) {
            let k = [Key::Os, Key::Arch, Key::Env, Key::Abi]
                .into_iter()
                .find(|&k| t.get(k).is_empty() && !u.get(k).is_empty())
                .ok_or_else(|| {
                    format!(
                        "{} and {} have the same cfg values; bind them separately",
                        t.name, u.name
                    )
                })?;
            ps.push(Pred::Not(Box::new(Pred::Eq(k, u.get(k).to_owned()))));
        }
        ps
    };
    Ok(if ps.len() == 1 {
        ps.remove(0)
    } else {
        Pred::All(ps)
    })
}

/// Where an item goes: top level, or an `extern "<abi>"` block.
type Section = Option<String>;

/// The variants of one named item, in order, each with the targets that
/// have it.
struct Item {
    variants: Vec<(Section, String, Vec<bool>)>,
}

/// Items in first-seen order, a target's new items placed after the item
/// it had before them.
struct Merger<'a> {
    targets: &'a [Target<'a>],
    order: Vec<String>,
    items: HashMap<String, Item>,
}

impl<'a> Merger<'a> {
    fn new(targets: &'a [Target<'a>]) -> Self {
        Self {
            targets,
            order: Vec::new(),
            items: HashMap::new(),
        }
    }

    fn add(&mut self, target: usize, items: Vec<(String, Section, String)>) {
        let mut seen: HashMap<String, usize> = HashMap::new();
        let mut at = 0;
        for (key, section, text) in items {
            // The same name twice in one output: the n-th of each target
            // match.
            let n = seen.entry(key.clone()).or_default();
            *n += 1;
            let key = if *n == 1 { key } else { format!("{key}#{n}") };
            if let Some(i) = self.order.iter().position(|k| *k == key) {
                at = i + 1;
            } else {
                self.order.insert(at, key.clone());
                at += 1;
            }
            let item = self.items.entry(key).or_insert(Item {
                variants: Vec::new(),
            });
            if let Some(v) = item
                .variants
                .iter_mut()
                .find(|(s, t, _)| *s == section && *t == text)
            {
                v.2[target] = true;
            } else {
                let mut on = vec![false; self.targets.len()];
                on[target] = true;
                item.variants.push((section, text, on));
            }
        }
    }

    /// Each variant, with its cfg when not every target has it.
    fn each(
        &self,
        mut f: impl FnMut(&Section, &str, Option<&Pred>) -> Result<(), String>,
    ) -> Result<(), String> {
        for key in &self.order {
            for (section, text, on) in &self.items[key].variants {
                if on.iter().all(|x| *x) {
                    f(section, text, None)?;
                } else {
                    f(section, text, Some(&narrowest(self.targets, on)?))?;
                }
            }
        }
        Ok(())
    }
}

/// The bindings `outputs` (one per target, `nabi bindgen`'s text) as one
/// file.
///
/// # Errors
///
/// Two targets no cfg tells apart.
pub fn bindings(targets: &[Target<'_>], outputs: &[String]) -> Result<String, String> {
    let mut m = Merger::new(targets);
    let mut uses = Merger::new(targets);
    let mut head = None;
    for (i, out) in outputs.iter().enumerate() {
        let parsed = parse(out);
        head.get_or_insert(parsed.head);
        uses.add(
            i,
            parsed
                .uses
                .into_iter()
                .map(|u| (u.clone(), None, u))
                .collect(),
        );
        m.add(i, parsed.items);
    }
    let names: Vec<&str> = targets.iter().map(|t| t.name).collect();
    let head = head.unwrap_or_default();
    let head = head.rsplit_once(" for ").map_or(head.as_str(), |(h, _)| h);
    let mut out = format!(
        "{head} for {}.\n#![allow(nonstandard_style)]\n\n",
        names.join(", ")
    );
    let mut any_use = false;
    uses.each(|_, text, cfg| {
        any_use = true;
        out.push_str(&with_cfg(text, cfg));
        Ok(())
    })?;
    if any_use {
        out.push('\n');
    }
    let mut blocks: Vec<(String, String)> = Vec::new();
    m.each(|section, text, cfg| {
        let text = with_cfg(text, cfg);
        match section {
            None => out.push_str(&text),
            Some(abi) => match blocks.iter_mut().find(|(a, _)| a == abi) {
                Some((_, b)) => b.push_str(&text),
                None => blocks.push((abi.clone(), text)),
            },
        }
        Ok(())
    })?;
    for (abi, body) in blocks {
        let _ = write!(out, "\nextern \"{abi}\" {{\n{body}}}\n");
    }
    Ok(out)
}

/// The C wrappers `shims` (one per target, `--c-shim`'s text) as one
/// file, a target's own under `#if`.
///
/// # Errors
///
/// A cfg the C preprocessor cannot test.
pub fn shims(targets: &[Target<'_>], shims: &[String]) -> Result<String, String> {
    let mut m = Merger::new(targets);
    for (i, s) in shims.iter().enumerate() {
        let lines = s
            .lines()
            .filter(|l| !l.starts_with(SHIM_HEAD))
            .map(|l| {
                let key = l
                    .split_once(" nabi_shim_")
                    .and_then(|(_, r)| r.split('(').next())
                    .unwrap_or(l)
                    .to_owned();
                (key, None, format!("{l}\n"))
            })
            .collect();
        m.add(i, lines);
    }
    let names: Vec<&str> = targets.iter().map(|t| t.name).collect();
    let mut out = format!("{SHIM_HEAD} for {}.\n", names.join(", "));
    m.each(|_, text, cfg| {
        match cfg {
            None => out.push_str(text),
            Some(p) => {
                let _ = write!(out, "#if {}\n{text}#endif\n", p.c()?);
            }
        }
        Ok(())
    })?;
    Ok(out)
}

/// The first line of `--c-shim`'s file, before ` for <target>.`.
const SHIM_HEAD: &str = "// Generated by `nabi bindgen --c-shim`";

/// The target a file of `nabi bindgen` (bindings or C wrappers) was made
/// for, as its first line says.
#[must_use]
pub fn target_of(text: &str) -> Option<&str> {
    let first = text.lines().next()?;
    let rest = first
        .strip_prefix(SHIM_HEAD)
        .or_else(|| first.strip_prefix("//! Generated by `nabi bindgen` from "))?;
    let (_, t) = rest.rsplit_once(" for ")?;
    let t = t.split(" (").next()?.trim_end_matches('.');
    (!t.is_empty() && !t.contains(", ")).then_some(t)
}

/// `text` under `cfg`: the attribute before its first line of code, or,
/// for a comment alone, said in the comment.
fn with_cfg(text: &str, cfg: Option<&Pred>) -> String {
    let Some(p) = cfg else {
        return text.to_owned();
    };
    let mut out = String::new();
    let mut done = false;
    for line in text.lines() {
        let body = line.trim_start();
        if !done && !body.starts_with("//") {
            let indent = &line[..line.len() - body.len()];
            let _ = writeln!(out, "{indent}#[cfg({})]", p.nabi());
            done = true;
        }
        out.push_str(line);
        out.push('\n');
    }
    if done {
        return out;
    }
    // `// skipped fn `f`: why` -> `// skipped fn `f` for cfg(..): why`.
    let cut = text
        .strip_prefix("// skipped ")
        .filter(|r| r.lines().count() == 1)
        .and_then(|r| r.find("`: "))
        .map(|i| i + "// skipped ".len() + 1);
    match cut {
        Some(i) => format!("{} for cfg({}){}", &text[..i], p.nabi(), &text[i..]),
        None => format!("// cfg({}):\n{text}", p.nabi()),
    }
}

/// One target's output, in pieces.
struct Parsed {
    /// The `//!` line.
    head: String,
    uses: Vec<String>,
    /// `(name, section, text)`.
    items: Vec<(String, Section, String)>,
}

fn parse(out: &str) -> Parsed {
    let mut p = Parsed {
        head: String::new(),
        uses: Vec::new(),
        items: Vec::new(),
    };
    let mut cur = String::new();
    let mut depth = 0i32;
    let mut section: Section = None;
    for line in out.lines() {
        let body = line.trim_start();
        if cur.is_empty() && depth == 0 {
            if body.is_empty() || body.starts_with("#![") {
                continue;
            }
            if section.is_none() {
                if let Some(h) = line.strip_prefix("//!") {
                    if p.head.is_empty() {
                        p.head = format!("//!{h}");
                    }
                    continue;
                }
                if line.starts_with("use ") {
                    p.uses.push(format!("{line}\n"));
                    continue;
                }
                if let Some(abi) = line
                    .strip_prefix("extern \"")
                    .and_then(|r| r.strip_suffix("\" {"))
                    .filter(|a| matches!(*a, "C" | "system"))
                {
                    section = Some(abi.to_owned());
                    continue;
                }
            } else if line == "}" {
                section = None;
                continue;
            }
            if body.starts_with("// skipped ") {
                p.items
                    .push((name(line), section.clone(), format!("{line}\n")));
                continue;
            }
        }
        cur.push_str(line);
        cur.push('\n');
        if body.starts_with("//") || body.starts_with("#[") && depth == 0 && body.ends_with(']') {
            continue;
        }
        depth += braces(body);
        if depth == 0 && (body.ends_with(';') || body.ends_with('}')) {
            let text = std::mem::take(&mut cur);
            p.items.push((name(&text), section.clone(), text));
        }
    }
    if !cur.is_empty() {
        p.items.push((cur.clone(), section, cur));
    }
    p
}

/// `{` less `}` outside string literals.
fn braces(line: &str) -> i32 {
    let mut n = 0;
    let mut quoted = false;
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        match c {
            '\\' if quoted => {
                chars.next();
            }
            '"' => quoted = !quoted,
            '{' if !quoted => n += 1,
            '}' if !quoted => n -= 1,
            _ => {}
        }
    }
    n
}

/// An item's name, with its namespace: `type x` or `value x`; the whole
/// text when it has none.
fn name(text: &str) -> String {
    let first = text
        .lines()
        .map(str::trim_start)
        .find(|l| !(l.starts_with("//") || l.starts_with("#[")) || l.starts_with("// skipped "));
    let Some(line) = first else {
        return text.to_owned();
    };
    if let Some(r) = line.strip_prefix("// skipped ") {
        let mut w = r.splitn(2, ' ');
        let (what, rest) = (w.next().unwrap_or(""), w.next().unwrap_or(""));
        let n = rest.trim_start_matches('`').split('`').next().unwrap_or("");
        let ns = if matches!(what, "struct" | "union" | "enum" | "type") {
            "type"
        } else {
            "value"
        };
        return format!("{ns} {n}");
    }
    let r = line.strip_prefix("pub ").unwrap_or(line);
    let mut w = r.split_whitespace();
    let ns = match w.next() {
        Some("struct" | "union" | "enum" | "type") => "type",
        Some("const" | "fn") => "value",
        Some("static") => {
            let n = w.next().unwrap_or("");
            if n != "mut" {
                return format!("value {}", n.trim_end_matches(':'));
            }
            "value"
        }
        _ => return text.to_owned(),
    };
    let n: String = w
        .next()
        .unwrap_or("")
        .chars()
        .take_while(|c| c.is_alphanumeric() || *c == '_')
        .collect();
    format!("{ns} {n}")
}

#[cfg(test)]
mod tests {
    use super::*;

    const fn t<'a>(name: &'a str, os: &'a str, arch: &'a str, env: &'a str) -> Target<'a> {
        Target {
            name,
            os,
            arch,
            env,
            abi: "",
        }
    }

    const MAC: Target<'static> = t("aarch64-apple-darwin", "macos", "aarch64", "");
    const LINUX: Target<'static> = t("x86_64-unknown-linux-gnu", "linux", "x86_64", "gnu");
    const ARM: Target<'static> = t("aarch64-unknown-linux-gnu", "linux", "aarch64", "gnu");
    const WIN: Target<'static> = t("x86_64-pc-windows-msvc", "windows", "x86_64", "msvc");

    fn cfg(all: &[Target<'_>], on: &[bool]) -> String {
        narrowest(all, on).unwrap().nabi()
    }

    #[test]
    fn picks_the_narrowest_cfg() {
        let bsd = t("x86_64-unknown-freebsd", "freebsd", "x86_64", "");
        let all = [MAC, LINUX, ARM, WIN, bsd];
        assert_eq!(
            cfg(&all, &[false, true, true, false, false]),
            "target_os = \"linux\""
        );
        assert_eq!(
            cfg(&all, &[true, false, true, false, false]),
            "target_arch = \"aarch64\""
        );
        assert_eq!(
            cfg(&all, &[true, true, true, false, true]),
            "not(target_os = \"windows\")"
        );
        assert_eq!(
            cfg(&all, &[true, false, false, true, false]),
            "any(target_os = \"macos\", target_os = \"windows\")"
        );
        assert_eq!(
            cfg(&all, &[false, true, false, false, false]),
            "all(target_os = \"linux\", target_arch = \"x86_64\")"
        );
        // Target by target, each by the fewest values.
        let all = [MAC, LINUX, ARM, WIN];
        assert_eq!(
            cfg(&all, &[true, true, false, false]),
            "any(target_os = \"macos\", all(target_os = \"linux\", target_arch = \"x86_64\"))"
        );
        let musl = t("x86_64-unknown-linux-musl", "linux", "x86_64", "musl");
        let all = [LINUX, musl, ARM];
        assert_eq!(cfg(&all, &[false, true, false]), "target_env = \"musl\"");
        assert_eq!(cfg(&all, &[true, false, true]), "target_env = \"gnu\"");
    }

    #[test]
    fn tells_targets_apart_by_abi() {
        let dev = Target {
            name: "aarch64-apple-ios",
            os: "ios",
            arch: "aarch64",
            env: "",
            abi: "",
        };
        let sim = Target {
            abi: "sim",
            name: "aarch64-apple-ios-sim",
            ..dev
        };
        let all = [dev, sim];
        assert_eq!(cfg(&all, &[false, true]), "target_abi = \"sim\"");
        assert_eq!(cfg(&all, &[true, false]), "not(target_abi = \"sim\")");
        let twin = Target {
            name: "twin",
            ..dev
        };
        assert!(narrowest(&[dev, twin], &[true, false]).is_err());
    }

    const MAC_OUT: &str = "//! Generated by `nabi bindgen` from a.h for aarch64-apple-darwin \
                           (arm64-apple-macosx).\n#![allow(nonstandard_style)]\n\n\
                           use bare::ptr::CPtr;\n\n\
                           pub const A_ONE: i32 = 1;\n\
                           pub type va_list = CPtr<c_char>;\n\
                           #[repr(u32)]\npub enum a_mode {\n    A_X = 0,\n}\n\
                           // skipped fn `a_inl`: static or inline\n\
                           pub const A_STR: &str = \"{\";\n\
                           \nextern \"C\" {\n    pub fn a_open(l: va_list) -> c_int;\n\
                           \x20   #[link_name = \"a_close$X\"]\n    pub fn a_close();\n}\n";

    const LINUX_OUT: &str = "//! Generated by `nabi bindgen` from a.h for x86_64-unknown-linux-gnu \
                             (x86_64-unknown-linux-gnu).\n#![allow(nonstandard_style)]\n\n\
                             use bare::ptr::CPtr;\n\n\
                             pub const A_ONE: i32 = 1;\n\
                             #[repr(C)]\npub struct __va_list_tag {\n    pub gp: u32,\n}\n\
                             pub type va_list = CPtr<__va_list_tag>;\n\
                             #[repr(u32)]\npub enum a_mode {\n    A_X = 0,\n}\n\
                             pub const A_STR: &str = \"{\";\n\
                             \nextern \"C\" {\n    pub fn a_open(l: va_list) -> c_int;\n\
                             \x20   pub fn a_linux_only();\n    pub fn a_close();\n}\n";

    #[test]
    fn merges_outputs() {
        assert_eq!(target_of(MAC_OUT), Some(MAC.name));
        assert_eq!(
            target_of("//! Generated by `nabi bindgen` from a.h for a, b.\n"),
            None
        );
        let out = bindings(&[MAC, LINUX], &[MAC_OUT.to_owned(), LINUX_OUT.to_owned()]).unwrap();
        let want = "//! Generated by `nabi bindgen` from a.h for aarch64-apple-darwin, \
                    x86_64-unknown-linux-gnu.\n#![allow(nonstandard_style)]\n\n\
                    use bare::ptr::CPtr;\n\n\
                    pub const A_ONE: i32 = 1;\n\
                    #[cfg(target_os = \"linux\")]\n#[repr(C)]\npub struct __va_list_tag {\n    \
                    pub gp: u32,\n}\n\
                    #[cfg(target_os = \"macos\")]\npub type va_list = CPtr<c_char>;\n\
                    #[cfg(target_os = \"linux\")]\npub type va_list = CPtr<__va_list_tag>;\n\
                    #[repr(u32)]\npub enum a_mode {\n    A_X = 0,\n}\n\
                    // skipped fn `a_inl` for cfg(target_os = \"macos\"): static or inline\n\
                    pub const A_STR: &str = \"{\";\n\
                    \nextern \"C\" {\n    pub fn a_open(l: va_list) -> c_int;\n\
                    \x20   #[cfg(target_os = \"linux\")]\n    pub fn a_linux_only();\n\
                    \x20   #[cfg(target_os = \"macos\")]\n    #[link_name = \"a_close$X\"]\n    \
                    pub fn a_close();\n\
                    \x20   #[cfg(target_os = \"linux\")]\n    pub fn a_close();\n}\n";
        assert_eq!(out, want);
    }

    #[test]
    fn merges_shims() {
        let head = |t: &str| format!("{SHIM_HEAD} for {t}.\n#include \"a.h\"\n");
        let mac = format!(
            "{}int nabi_shim_f(void) {{ return f(); }}\n",
            head(MAC.name)
        );
        let linux = format!(
            "{}int nabi_shim_f(void) {{ return f(); }}\nint nabi_shim_g(void) {{ return g(); }}\n",
            head(LINUX.name)
        );
        assert_eq!(target_of(&linux), Some(LINUX.name));
        let out = shims(&[MAC, LINUX], &[mac, linux]).unwrap();
        assert_eq!(
            out,
            format!(
                "{}int nabi_shim_f(void) {{ return f(); }}\n\
                 #if (defined(__linux__) && !defined(__ANDROID__))\n\
                 int nabi_shim_g(void) {{ return g(); }}\n#endif\n",
                head("aarch64-apple-darwin, x86_64-unknown-linux-gnu")
            )
        );
        let odd = t("x", "haiku", "x86_64", "");
        let e = shims(
            &[MAC, odd],
            &[head("a"), format!("{}int nabi_shim_g(void);\n", head("b"))],
        );
        assert!(e.unwrap_err().contains("target_os = \"haiku\""));
    }
}
