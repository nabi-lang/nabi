//! `nabi.nabion` and `nabi.lock` buffers: completion of their keys at
//! each level, of dependency names, version requirements and features
//! from the cached index, and hover on a dependency.
//!
//! The text is scanned, not parsed: a buffer being typed rarely parses.

use crate::registry::{Index, Package};
use nabi_manifest::manifest::{DEP_FLAGS, FIELDS, PROFILES};
use nabic_diagnostic::Json;
use nabic_tools::lint::{Group, LINTS};
use nabils_protocol::range;
use std::fmt::Write as _;

/// Package names offered at once.
const MAX_NAMES: usize = 200;

const WORKSPACE: [&str; 1] = ["members"];
const LIB: [&str; 2] = ["kind", "xcframework"];
const LIB_KINDS: [&str; 4] = ["nabi", "cdylib", "staticlib", "plugin"];
const C: [&str; 6] = ["sources", "include", "define", "std", "flags", "target"];
const JS: [&str; 1] = ["modules"];
const C_STDS: [&str; 10] = [
    "c89", "c99", "c11", "c17", "c23", "gnu89", "gnu99", "gnu11", "gnu17", "gnu23",
];
const DEPLOYMENT: [&str; 2] = ["macos", "ios"];
const PROFILE: [&str; 1] = ["overflow_checks"];
const LEVELS: [&str; 3] = ["allow", "warn", "deny"];
const SYSTEM: [&str; 7] = [
    "pkg_config",
    "brew",
    "vcpkg",
    "apt",
    "libs",
    "static",
    "target",
];
const NATIVE: [&str; 4] = ["registry", "url", "sha256", "target"];
const LOCK: [&str; 3] = ["version", "packages", "natives"];
const LOCKED: [&str; 5] = ["name", "version", "source", "commit", "tree"];
const LOCKED_NATIVE: [&str; 4] = ["name", "version", "source", "sha256"];
const DEP_KINDS: [&str; 3] = ["Dep::version", "Dep::path", "Dep::git"];
const NATIVE_KINDS: [&str; 3] = ["Dep::native", "Dep::system", "Dep::framework"];
const LOCK_KINDS: [&str; 2] = ["Dep::registry", "Dep::git"];
/// Arguments that take `true` or `false`.
const FLAGS: [&str; 6] = [
    "optional",
    "default_features",
    "plugin",
    "bundle",
    "xcframework",
    "overflow_checks",
];

/// LSP `CompletionItemKind`s.
const MODULE: u32 = 9;
const PROPERTY: u32 = 10;
const VALUE: u32 = 12;
const KEYWORD: u32 = 14;
const ENUM_MEMBER: u32 = 20;
const CONSTRUCTOR: u32 = 4;

#[derive(Clone, Debug, PartialEq)]
enum Tok {
    /// A name or a path: `deps`, `Dep::git`.
    Ident(String),
    /// Unescaped; `closed: false` when the line ends first.
    Str {
        value: String,
        closed: bool,
    },
    Punct(char),
    Other,
}

#[derive(Clone, Debug)]
struct Token {
    tok: Tok,
    start: usize,
    end: usize,
}

const fn is_name(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

/// Tokens of `text`, comments left out.
fn lex(text: &str) -> Vec<Token> {
    let b = text.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        let start = i;
        if c.is_ascii_whitespace() {
            i += 1;
        } else if text[i..].starts_with("//") {
            i = text[i..].find('\n').map_or(b.len(), |n| i + n);
        } else if text[i..].starts_with("/*") {
            let mut depth = 0;
            while i < b.len() {
                if text[i..].starts_with("/*") {
                    depth += 1;
                    i += 2;
                } else if text[i..].starts_with("*/") {
                    depth -= 1;
                    i += 2;
                    if depth == 0 {
                        break;
                    }
                } else {
                    i += 1;
                }
            }
        } else if c == b'"' {
            let mut value = String::new();
            let mut closed = false;
            let mut end = b.len();
            let mut chars = text[start + 1..].char_indices();
            while let Some((n, ch)) = chars.next() {
                match ch {
                    '"' => {
                        closed = true;
                        end = start + n + 2;
                        break;
                    }
                    '\n' => {
                        end = start + n + 1;
                        break;
                    }
                    '\\' => {
                        if let Some((_, e)) = chars.next() {
                            value.push(match e {
                                'n' => '\n',
                                't' => '\t',
                                e => e,
                            });
                        }
                    }
                    ch => value.push(ch),
                }
            }
            i = end;
            out.push(Token {
                tok: Tok::Str { value, closed },
                start,
                end,
            });
        } else if c.is_ascii_alphabetic() || c == b'_' {
            while i < b.len() {
                if is_name(b[i] as char) {
                    i += 1;
                } else if text[i..].starts_with("::") {
                    i += 2;
                } else {
                    break;
                }
            }
            out.push(Token {
                tok: Tok::Ident(text[start..i].to_owned()),
                start,
                end: i,
            });
        } else if matches!(c, b'{' | b'}' | b'[' | b']' | b'(' | b')' | b':' | b',') {
            i += 1;
            out.push(Token {
                tok: Tok::Punct(c as char),
                start,
                end: i,
            });
        } else {
            i += text[i..].chars().next().map_or(1, char::len_utf8);
            out.push(Token {
                tok: Tok::Other,
                start,
                end: i,
            });
        }
    }
    out
}

/// An open `{`, `[` or `(` and where in it the scan is.
#[derive(Clone, Debug, Default)]
struct Frame {
    open: char,
    /// Its token's index.
    at: usize,
    /// The record or variant name before it: `Package`, `Dep::git`.
    head: Option<String>,
    /// The key of the parent entry it is the value of.
    slot: Option<String>,
    /// The key of the entry being written, after its `:`.
    key: Option<String>,
    /// A key-like token, before a `:` makes it the key.
    pending: Option<String>,
    /// Entries before this one.
    arg: usize,
    /// Keys written so far.
    keys: Vec<String>,
    /// `key: "string"` entries so far.
    strings: Vec<(String, String)>,
}

/// Fold `tokens` into the open frames.
fn frames(tokens: &[Token]) -> Vec<Frame> {
    let mut stack = Vec::new();
    for at in 0..tokens.len() {
        step(&mut stack, tokens, at);
    }
    stack
}

/// Fold token `at` into `stack`.
fn step(stack: &mut Vec<Frame>, tokens: &[Token], at: usize) {
    let prev = at.checked_sub(1).map(|p| &tokens[p].tok);
    match &tokens[at].tok {
        Tok::Ident(s) => {
            if let Some(f) = stack.last_mut().filter(|f| f.key.is_none()) {
                f.pending = Some(s.clone());
            }
        }
        Tok::Str { value, .. } => {
            if let Some(f) = stack.last_mut() {
                match &f.key {
                    Some(k) => f.strings.push((k.clone(), value.clone())),
                    None => f.pending = Some(value.clone()),
                }
            }
        }
        Tok::Punct(':') => {
            if let Some(f) = stack.last_mut()
                && let Some(k) = f.pending.take()
            {
                f.keys.push(k.clone());
                f.key = Some(k);
            }
        }
        Tok::Punct(',') => {
            if let Some(f) = stack.last_mut() {
                f.key = None;
                f.pending = None;
                f.arg += 1;
            }
        }
        Tok::Punct(c @ ('{' | '[' | '(')) => {
            let head = match prev {
                Some(Tok::Ident(s)) => Some(s.clone()),
                _ => None,
            };
            let slot = stack.last_mut().and_then(|f| {
                f.pending = None;
                if f.open == '[' {
                    f.slot.clone()
                } else {
                    f.key.clone()
                }
            });
            stack.push(Frame {
                open: *c,
                at,
                head,
                slot,
                ..Frame::default()
            });
        }
        Tok::Punct('}' | ']' | ')') => {
            stack.pop();
        }
        Tok::Punct(_) | Tok::Other => {}
    }
}

/// Where in an entry the cursor is.
#[derive(Clone, Debug, PartialEq)]
enum Role {
    /// Outside every value.
    Top,
    /// A key of a record or dict, a named argument.
    Key,
    /// The value of `key`.
    Value(String),
    /// The first positional argument of a call.
    First,
    /// A list item.
    Item,
}

fn role(stack: &[Frame], quoted: bool) -> Role {
    let Some(f) = stack.last() else {
        return Role::Top;
    };
    if let Some(k) = &f.key {
        return Role::Value(k.clone());
    }
    match f.open {
        '[' => Role::Item,
        '(' if quoted && f.arg == 0 => Role::First,
        _ => Role::Key,
    }
}

/// Which file a buffer is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum File {
    Manifest,
    Lock,
}

fn file(name: &str) -> Option<File> {
    match name {
        "nabi.nabion" => Some(File::Manifest),
        "nabi.lock" => Some(File::Lock),
        _ => None,
    }
}

/// What may go at the cursor.
#[derive(Clone, Debug, PartialEq)]
enum Want {
    /// Record keys or named arguments, the written ones left out.
    Keys(Vec<&'static str>),
    /// Dict keys, written quoted.
    Strings(Vec<String>),
    /// Variant constructors.
    Kinds(&'static [&'static str]),
    /// `true` / `false`.
    Bool,
    /// Package names of the index.
    Names,
    /// Requirements on the versions of a package.
    Versions(String),
    /// A package's features.
    Features(String),
    /// A package feature list's entries: `dep:<d>`, `<d>/<feature>`.
    Enables,
    /// The top-level record.
    Root(File),
}

fn unwritten(all: &[&'static str], f: &Frame) -> Want {
    Want::Keys(
        all.iter()
            .copied()
            .filter(|k| !f.keys.iter().any(|w| w == k))
            .collect(),
    )
}

/// The dependency a `Dep::..(..)` frame is of: its `package`, else its key.
fn dep_of(f: &Frame, tokens: &[Token]) -> Option<String> {
    package_in(tokens, f.at).or_else(|| f.slot.clone())
}

/// The `package: ".."` argument of the call opened at token `open`,
/// wherever in it, the cursor's side or not.
fn package_in(tokens: &[Token], open: usize) -> Option<String> {
    let mut depth = 0usize;
    let rest = tokens.get(open + 1..)?;
    for (i, t) in rest.iter().enumerate() {
        match &t.tok {
            Tok::Punct('(' | '{' | '[') => depth += 1,
            Tok::Punct(')' | '}' | ']') if depth == 0 => break,
            Tok::Punct(')' | '}' | ']') => depth -= 1,
            Tok::Ident(k) if depth == 0 && k == "package" => {
                if let [colon, value, ..] = &rest[i + 1..]
                    && let (Tok::Punct(':'), Tok::Str { value, .. }) = (&colon.tok, &value.tok)
                {
                    return Some(value.clone());
                }
            }
            _ => {}
        }
    }
    None
}

fn is_deps(f: &Frame) -> bool {
    f.open == '{' && matches!(f.slot.as_deref(), Some("deps" | "dev_deps"))
}

fn want(kind: File, stack: &[Frame], role: &Role, tokens: &[Token]) -> Option<Want> {
    if *role == Role::Top {
        return Some(Want::Root(kind));
    }
    let head = stack.first()?.head.as_deref();
    let slot = |i: usize| stack.get(i).and_then(|f| f.slot.as_deref());
    let last = stack.last()?;
    if kind == File::Lock {
        return match (stack.len(), slot(1), role) {
            (1, _, Role::Key) => Some(unwritten(&LOCK, last)),
            (3, Some("packages"), Role::Key) => Some(unwritten(&LOCKED, last)),
            (3, Some("natives"), Role::Key) => Some(unwritten(&LOCKED_NATIVE, last)),
            (3, Some("packages" | "natives"), Role::Value(k)) if k == "source" => {
                Some(Want::Kinds(&LOCK_KINDS))
            }
            (3, Some("packages" | "natives"), Role::Value(k)) if k == "name" => Some(Want::Names),
            _ => None,
        };
    }
    if head == Some("Workspace") {
        return (stack.len() == 1 && *role == Role::Key).then(|| unwritten(&WORKSPACE, last));
    }
    if matches!(role, Role::Value(k) if FLAGS.contains(&k.as_str())) {
        return Some(Want::Bool);
    }
    match (stack.len(), slot(1), role) {
        (1, _, Role::Key) => Some(unwritten(&FIELDS, last)),
        (1, _, Role::Value(k)) if k == "publish" => Some(Want::Bool),
        (2, Some("deps" | "dev_deps"), Role::Key) => Some(Want::Names),
        (2, Some("deps" | "dev_deps"), Role::Value(k)) => Some(Want::Versions(k.clone())),
        (2, Some("profile"), Role::Key) => Some(Want::Strings(strings(&PROFILES))),
        (2, Some("lib"), Role::Key) => Some(unwritten(&LIB, last)),
        (2, Some("lib"), Role::Value(k)) if k == "kind" => Some(Want::Strings(strings(&LIB_KINDS))),
        (2, Some("c"), Role::Key) => Some(unwritten(&C, last)),
        (2, Some("c"), Role::Value(k)) if k == "std" => Some(Want::Strings(strings(&C_STDS))),
        (2, Some("js"), Role::Key) => Some(unwritten(&JS, last)),
        // `c: [{ .. }, ..]`: a list of blocks.
        (3, Some("c"), Role::Key) if stack[1].open == '[' => Some(unwritten(&C, last)),
        (3, Some("c"), Role::Value(k)) if stack[1].open == '[' && k == "std" => {
            Some(Want::Strings(strings(&C_STDS)))
        }
        (2, Some("deployment_target"), Role::Key) => Some(unwritten(&DEPLOYMENT, last)),
        (2, Some("lints"), Role::Key) => Some(Want::Strings(lint_names())),
        (2, Some("lints"), Role::Value(_)) => Some(Want::Strings(strings(&LEVELS))),
        (2, Some("native"), Role::Value(_)) => Some(Want::Kinds(&NATIVE_KINDS)),
        (3, Some("features"), Role::Item) => Some(Want::Enables),
        (3, Some("profile"), Role::Key) => Some(unwritten(&PROFILE, last)),
        (3, Some("native"), Role::Key) => match last.head.as_deref() {
            Some("Dep::system") => Some(unwritten(&SYSTEM, last)),
            Some("Dep::native") => Some(unwritten(&NATIVE, last)),
            Some("Dep::framework") => Some(unwritten(&["target"], last)),
            _ => None,
        },
        (3, _, _) if is_deps(&stack[1]) && last.open == '(' => {
            let dep = dep_of(last, tokens)?;
            match role {
                Role::First if last.head.as_deref() == Some("Dep::version") => {
                    Some(Want::Versions(dep))
                }
                Role::Key => {
                    let own: &[&'static str] = match last.head.as_deref() {
                        Some("Dep::version") => &["registry"],
                        Some("Dep::git") => &["rev", "tag", "branch"],
                        Some("Dep::path") => &["version"],
                        _ => return None,
                    };
                    let all: Vec<&'static str> = own.iter().chain(&DEP_FLAGS).copied().collect();
                    Some(unwritten(&all, last))
                }
                Role::Value(k) if k == "package" => Some(Want::Names),
                Role::Value(k) if k == "version" => Some(Want::Versions(dep)),
                _ => None,
            }
        }
        (4, _, Role::Item) if is_deps(&stack[1]) && last.slot.as_deref() == Some("features") => {
            Some(Want::Features(dep_of(&stack[2], tokens)?))
        }
        _ => None,
    }
}

fn strings(all: &[&str]) -> Vec<String> {
    all.iter().map(|s| (*s).to_owned()).collect()
}

/// Lint and lint group names, for `lints`.
fn lint_names() -> Vec<String> {
    let mut out: Vec<String> = Group::ALL.iter().map(|g| g.name().to_owned()).collect();
    out.extend(LINTS.iter().map(|l| l.name.to_owned()));
    out
}

/// The dependencies `deps` names in the whole of `text`.
fn declared(text: &str) -> Vec<String> {
    let tokens = lex(text);
    let mut stack = Vec::new();
    let mut out = Vec::new();
    for at in 0..tokens.len() {
        let key = match (at.checked_sub(1).map(|p| &tokens[p].tok), &tokens[at].tok) {
            (Some(Tok::Str { value, .. }), Tok::Punct(':')) => Some(value.clone()),
            _ => None,
        };
        if let Some(k) = key.filter(|_| stack.len() == 2 && is_deps(&stack[1]))
            && stack[1].slot.as_deref() == Some("deps")
        {
            out.push(k);
        }
        step(&mut stack, &tokens, at);
    }
    out
}

/// The token around or just before `off`.
fn at(tokens: &[Token], off: usize) -> Option<usize> {
    tokens.iter().position(|t| match &t.tok {
        Tok::Str { closed, .. } => t.start < off && (off < t.end || !closed && off == t.end),
        Tok::Ident(_) => t.start < off && off <= t.end,
        _ => false,
    })
}

/// One completion, written in place of the token at the cursor.
struct Choice {
    label: String,
    kind: u32,
    detail: Option<String>,
    /// A string value, quoted outside a string.
    string: bool,
    /// A key: `: ` follows when none does.
    key: bool,
}

impl Choice {
    fn new(label: impl Into<String>, kind: u32) -> Self {
        Self {
            label: label.into(),
            kind,
            detail: None,
            string: true,
            key: false,
        }
    }
}

/// `textDocument/completion` in buffer `name` (`nabi.nabion` /
/// `nabi.lock`) with text `text` at `off`; `None` for any other file.
pub(crate) fn complete(
    name: &str,
    text: &str,
    off: usize,
    index: Option<&mut (dyn Index + '_)>,
) -> Option<Json> {
    let kind = file(name)?;
    let tokens = lex(text);
    // The token the cursor is in, replaced whole; else none.
    let (before, edit, quoted) = match at(&tokens, off) {
        Some(i) => match tokens[i].tok {
            Tok::Str { closed, .. } => {
                let t = &tokens[i];
                let end = if closed { t.end - 1 } else { t.end };
                (i, (t.start + 1, end), Some(closed))
            }
            _ => (i, (tokens[i].start, tokens[i].end), None),
        },
        None => (
            tokens.iter().take_while(|t| t.end <= off).count(),
            (off, off),
            None,
        ),
    };
    let stack = frames(&tokens[..before]);
    let role = role(&stack, quoted.is_some());
    let prefix = &text[edit.0..off.max(edit.0)];
    let mut incomplete = false;
    let choices: Vec<Choice> = match want(kind, &stack, &role, &tokens) {
        None => Vec::new(),
        Some(Want::Root(File::Manifest)) => vec![record("Package"), record("Workspace")],
        Some(Want::Root(File::Lock)) => vec![record("Lock")],
        Some(Want::Keys(keys)) => keys
            .into_iter()
            .map(|k| Choice {
                string: false,
                key: true,
                ..Choice::new(k, PROPERTY)
            })
            .collect(),
        Some(Want::Strings(all)) => {
            let key = !matches!(role, Role::Value(_));
            all.into_iter()
                .map(|s| Choice {
                    key,
                    ..Choice::new(s, if key { PROPERTY } else { ENUM_MEMBER })
                })
                .collect()
        }
        Some(Want::Kinds(all)) => all
            .iter()
            .map(|k| Choice {
                string: false,
                ..Choice::new(*k, CONSTRUCTOR)
            })
            .collect(),
        Some(Want::Bool) => ["true", "false"]
            .into_iter()
            .map(|b| Choice {
                string: false,
                ..Choice::new(b, KEYWORD)
            })
            .collect(),
        Some(Want::Names) => {
            // Filtered here: the client asks again as the name grows.
            incomplete = true;
            index
                .map_or_default(|i| names(i, prefix))
                .into_iter()
                .map(|n| Choice {
                    key: role == Role::Key,
                    ..Choice::new(n, MODULE)
                })
                .collect()
        }
        Some(Want::Versions(dep)) => {
            let mut out: Vec<Choice> = index
                .and_then(|i| i.package(&dep))
                .map_or_default(|p| versions(&p));
            // Outside a string, a dependency may be any kind.
            if quoted.is_none() && stack.len() == 2 {
                out.extend(DEP_KINDS.iter().map(|k| Choice {
                    string: false,
                    ..Choice::new(*k, CONSTRUCTOR)
                }));
            }
            out
        }
        Some(Want::Features(dep)) => index
            .and_then(|i| i.package(&dep))
            .and_then(|p| p.latest().map(|r| r.features.clone()))
            .unwrap_or_default()
            .into_iter()
            .filter(|f| f != "default")
            .map(|f| Choice::new(f, ENUM_MEMBER))
            .collect(),
        Some(Want::Enables) => {
            let mut index = index;
            let mut out = Vec::new();
            for d in declared(text) {
                out.push(Choice::new(format!("dep:{d}"), ENUM_MEMBER));
                let features = (index.as_deref_mut())
                    .and_then(|i| i.package(&d))
                    .and_then(|p| p.latest().map(|r| r.features.clone()))
                    .unwrap_or_default();
                out.extend(
                    features
                        .into_iter()
                        .filter(|f| f != "default")
                        .map(|f| Choice::new(format!("{d}/{f}"), ENUM_MEMBER)),
                );
            }
            out
        }
    };
    Some(list(text, edit, choices, quoted, incomplete))
}

fn record(name: &str) -> Choice {
    Choice {
        string: false,
        ..Choice::new(name, KEYWORD)
    }
}

/// The index's names like `prefix` (`-` and `_` alike, any case), those
/// starting with it first, at most `MAX_NAMES`.
fn names(index: &mut (dyn Index + '_), prefix: &str) -> Vec<String> {
    let norm = |s: &str| s.to_ascii_lowercase().replace('_', "-");
    let p = norm(prefix);
    let mut found: Vec<String> = index
        .names()
        .into_iter()
        .filter(|n| norm(n).contains(&p))
        .collect();
    found.sort_by(|a, b| (!norm(a).starts_with(&p), a).cmp(&(!norm(b).starts_with(&p), b)));
    found.dedup();
    found.truncate(MAX_NAMES);
    found
}

/// `^<version>` for each version not yanked, newest first.
fn versions(p: &Package) -> Vec<Choice> {
    let mut out: Vec<Choice> = p
        .releases
        .iter()
        .filter(|r| !r.yanked)
        .map(|r| Choice::new(format!("^{}", r.version), VALUE))
        .collect();
    if let Some(first) = out.first_mut() {
        first.detail = Some("latest".to_owned());
    }
    out
}

/// The completion list: each choice replaces `edit` (byte range);
/// `quoted`: the cursor is in a string, `Some(closed)`.
fn list(
    text: &str,
    edit: (usize, usize),
    choices: Vec<Choice>,
    quoted: Option<bool>,
    incomplete: bool,
) -> Json {
    let colon = text[edit.1..]
        .trim_start_matches([' ', '\t'])
        .starts_with(':');
    let items = choices
        .into_iter()
        .enumerate()
        .map(|(i, c)| {
            let q = nabic_nabion::quote(&c.label);
            let mut new = match (c.string, quoted) {
                (true, None) => q,
                // Inside the quotes, escaped as in them; an open one closed.
                (true, Some(true)) => q[1..q.len() - 1].to_owned(),
                (true, Some(false)) => q[1..].to_owned(),
                (false, _) => c.label.clone(),
            };
            if c.key && !colon && quoted != Some(true) {
                new.push_str(": ");
            }
            let mut fields = vec![
                ("label".to_owned(), Json::str(&c.label)),
                ("kind".to_owned(), Json::num(c.kind)),
                ("sortText".to_owned(), Json::Str(format!("{i:05}"))),
                ("filterText".to_owned(), Json::str(&c.label)),
                (
                    "textEdit".to_owned(),
                    Json::obj([
                        ("range", range(text, edit.0, edit.1)),
                        ("newText", Json::Str(new)),
                    ]),
                ),
            ];
            if let Some(d) = c.detail {
                fields.push(("detail".to_owned(), Json::Str(d)));
            }
            Json::Obj(fields)
        })
        .collect();
    Json::obj([
        ("isIncomplete", Json::Bool(incomplete)),
        ("items", Json::Arr(items)),
    ])
}

/// `textDocument/hover` in buffer `name` at `off`: on a dependency, its
/// latest version and description from the cached index.
pub(crate) fn hover(
    name: &str,
    text: &str,
    off: usize,
    index: Option<&mut (dyn Index + '_)>,
) -> Option<Json> {
    if file(name)? != File::Manifest {
        return None;
    }
    let tokens = lex(text);
    let i = tokens
        .iter()
        .position(|t| matches!(t.tok, Tok::Str { .. }) && t.start <= off && off < t.end)?;
    let Tok::Str { value, .. } = &tokens[i].tok else {
        return None;
    };
    let stack = frames(&tokens[..i]);
    let dep = match role(&stack, true) {
        Role::Key if stack.len() == 2 && is_deps(&stack[1]) => {
            // A renamed dependency: its `package`.
            let call = matches!(
                tokens.get(i + 1..i + 4),
                Some([c, Token { tok: Tok::Ident(h), .. }, p])
                    if c.tok == Tok::Punct(':') && h.starts_with("Dep::") && p.tok == Tok::Punct('(')
            );
            let renamed = if call {
                package_in(&tokens, i + 3)
            } else {
                None
            };
            renamed.unwrap_or_else(|| value.clone())
        }
        Role::Value(k) if k == "package" && stack.len() == 3 && is_deps(&stack[1]) => value.clone(),
        // A requirement: whose it is.
        Role::Value(_) if stack.len() == 2 && is_deps(&stack[1]) => stack[1].key.clone()?,
        Role::First if stack.len() == 3 && is_deps(&stack[1]) => dep_of(&stack[2], &tokens)?,
        _ => return None,
    };
    let p = index?.package(&dep)?;
    let mut md = format!("**{}**", p.name);
    if let Some(r) = p.latest() {
        let _ = write!(md, " {} (latest)", r.version);
    }
    if let Some(d) = &p.description {
        md.push_str("\n\n");
        md.push_str(d);
    }
    let t = &tokens[i];
    Some(Json::obj([
        (
            "contents",
            Json::obj([("kind", Json::str("markdown")), ("value", Json::Str(md))]),
        ),
        ("range", range(text, t.start, t.end)),
    ]))
}
