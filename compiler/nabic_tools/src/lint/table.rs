//! The lint table, lint groups and command-line levels.

#[allow(clippy::wildcard_imports)]
use crate::lint::*;
use std::fmt::Write as _;

/// What kind of code a lint finds. Every lint is in exactly one, and
/// the group sets its default level.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Group {
    /// Code that is wrong (deny).
    Correctness,
    /// Code that is most likely a mistake (warn).
    Suspicious,
    /// Code that does nothing, or something simple in a roundabout way
    /// (warn).
    Complexity,
    /// Code that does needless work at run time (warn).
    Perf,
    /// Code not written the usual way (warn).
    Style,
    /// Stricter checks some code wants and most does not (allow).
    Pedantic,
}

impl Group {
    pub const ALL: [Self; 6] = [
        Self::Correctness,
        Self::Suspicious,
        Self::Complexity,
        Self::Perf,
        Self::Style,
        Self::Pedantic,
    ];

    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Correctness => "correctness",
            Self::Suspicious => "suspicious",
            Self::Complexity => "complexity",
            Self::Perf => "perf",
            Self::Style => "style",
            Self::Pedantic => "pedantic",
        }
    }

    /// The default level of the group's lints.
    #[must_use]
    pub const fn level(self) -> Level {
        match self {
            Self::Correctness => Level::Deny,
            Self::Pedantic => Level::Allow,
            _ => Level::Warn,
        }
    }

    #[must_use]
    pub const fn desc(self) -> &'static str {
        match self {
            Self::Correctness => "code that is wrong",
            Self::Suspicious => "code that is most likely a mistake",
            Self::Complexity => "code that does nothing, or something simple in a roundabout way",
            Self::Perf => "code that does needless work at run time",
            Self::Style => "code not written the usual way",
            Self::Pedantic => "stricter checks most code does not want",
        }
    }
}

pub struct Lint {
    pub name: &'static str,
    pub group: Group,
    /// The group's level.
    pub default: Level,
    pub desc: &'static str,
    /// The release that added it (`lint --list` shows it).
    pub since: &'static str,
}

impl Lint {
    /// The same lint, added in release `v`.
    pub(crate) const fn since(self, v: &'static str) -> Self {
        Self { since: v, ..self }
    }
}

/// A lint of the first release in `group`, at the group's level.
pub(crate) const fn lint(group: Group, name: &'static str, desc: &'static str) -> Lint {
    Lint {
        name,
        group,
        default: group.level(),
        desc,
        since: "0.1.0",
    }
}

/// Every lint, by group.
pub const LINTS: &[Lint] = &[
    lint(
        Group::Correctness,
        "nan_comparison",
        "comparing with NaN is always false (`!=`: true)",
    ),
    lint(Group::Correctness, "self_assignment", "`x = x;`"),
    lint(
        Group::Suspicious,
        "unreachable_code",
        "statements after `return` / `break` / `continue` / `throw` / `panic`",
    ),
    lint(
        Group::Suspicious,
        "unused_must_use",
        "the result of a `#[must_use]` function is discarded",
    ),
    lint(
        Group::Suspicious,
        "unused_result",
        "a statement drops a value other than `()` or `none`: use it, or write `_ = expr;`",
    ),
    lint(
        Group::Suspicious,
        "ignored_error",
        "a `try? f();` statement silently drops the error",
    ),
    lint(
        Group::Suspicious,
        "closed_type_switch",
        "an `if T is ..` chain whose fallback panics: a trait fits a closed set of types",
    ),
    lint(
        Group::Suspicious,
        "deprecated",
        "use of a `#[deprecated]` function, method, field, type, constant or static",
    ),
    lint(
        Group::Suspicious,
        "deprecated_safe",
        "a call of a `#[deprecated_safe]` function outside `unsafe`",
    ),
    lint(
        Group::Suspicious,
        "confusable_idents",
        "identifiers that look alike",
    ),
    lint(
        Group::Suspicious,
        "hidden_chars",
        "an invisible or unassigned character written directly in a string or comment",
    ),
    lint(
        Group::Suspicious,
        "missing_f_prefix",
        "a plain string holds `{name}` of a local in scope: it needs `f\"..\"`",
    ),
    lint(
        Group::Suspicious,
        "literal_spread_mismatch",
        "`f(..[a, b, c])` or `f(..{\"k\": v})` whose literal cannot fill the parameters: the call panics",
    ),
    lint(
        Group::Suspicious,
        "assoc_type_shadowing",
        "an associated type named like an outer type, which it hides inside its trait or impl",
    ),
    lint(
        Group::Suspicious,
        "borrowed_ref_call",
        "a `ref self` method called on a `Drop` parameter the function only borrows: the change is lost",
    )
    .since("0.1.9"),
    lint(
        Group::Suspicious,
        "spawn_borrows",
        "`task::spawn(f(x))` where `f` only borrows a `Drop` value and the task outlives its scope",
    )
    .since("0.2.19"),
    lint(
        Group::Suspicious,
        "resize_while_iterating",
        "`for x in xs` whose body pushes to or removes from `xs`: the loop sees the new length",
    ),
    lint(
        Group::Suspicious,
        nabic_core::lint::UNKNOWN_CFG,
        "a `cfg` test that never holds: a `target_*` key or value no target has, a target value without its key, or a misspelt flag or key",
    )
    .since("0.2.18"),
    lint(
        Group::Complexity,
        "unused_variables",
        "a local or parameter that is never read",
    ),
    lint(
        Group::Complexity,
        "unused_imports",
        "a `use` whose name the module never mentions",
    ),
    lint(
        Group::Complexity,
        "dead_code",
        "a non-`pub` function nothing calls",
    ),
    lint(
        Group::Complexity,
        "unused_fields",
        "a private struct field that is set but never read",
    )
    .since("0.1.9"),
    lint(
        Group::Complexity,
        "bool_comparison",
        "comparing a `bool` with `true` / `false`",
    ),
    lint(
        Group::Complexity,
        "redundant_cast",
        "`x as T` where `x` already has type `T`",
    ),
    lint(
        Group::Complexity,
        "needless_bool",
        "`if c { true } else { false }`: write `c`",
    )
    .since("0.1.14"),
    lint(
        Group::Complexity,
        "identity_op",
        "`x + 0`, `x - 0`, `x * 1` or `x / 1` on an integer: write `x`",
    )
    .since("0.1.14"),
    lint(
        Group::Perf,
        "redundant_clone",
        "`.clone()` of a primitive value",
    ),
    lint(
        Group::Perf,
        "needless_format",
        "`f\"{s}\"` of a `str` `s` copies it: write `s`",
    )
    .since("0.1.14"),
    lint(
        Group::Style,
        "while_true",
        "`while true` instead of `loop`",
    ),
    lint(
        Group::Style,
        "non_snake_case",
        "functions, locals, parameters and modules are snake_case",
    ),
    lint(
        Group::Style,
        "non_camel_case_types",
        "types, traits and variants are UpperCamelCase",
    ),
    lint(
        Group::Style,
        "non_upper_case_globals",
        "`const` / `static` names are UPPER_SNAKE_CASE",
    ),
    lint(
        Group::Style,
        "sup_path",
        "a `sup::` path or `pub(sub)` outside an inline `mod x { }`: write `pkg::..` or `pub(pkg)`",
    ),
    lint(
        Group::Style,
        "local_use",
        "a `use` inside a function body: move it to the top of the file",
    ),
    lint(
        Group::Style,
        "unused_doc_comments",
        "a doc comment on what is not documented (a statement, an expression, a match arm)",
    ),
    lint(
        Group::Style,
        "plain_module_doc",
        "a library's root or `pub` module file that starts with `//` lines but has no `//!` doc",
    ),
    lint(
        Group::Pedantic,
        "needless_return",
        "`return x;` as a function's last statement: end the body with `x`",
    )
    .since("0.1.14"),
    lint(
        Group::Pedantic,
        "missing_docs",
        "a `pub` item, method or module without a `///` doc comment",
    ),
    lint(
        Group::Pedantic,
        "too_many_params",
        "a function with more than 7 parameters: group them in a struct",
    )
    .since("0.1.14"),
];

/// The most parameters `too_many_params` lets a function take.
pub(crate) const MAX_PARAMS: usize = 7;

/// Lint groups usable wherever a lint name is, besides the `Group`s
/// (`all`: every lint; `warnings`: every warning-level lint, later ones
/// included). A lint is in one `Group` and in any of these.
pub(crate) const GROUPS: &[(&str, &[&str])] = &[
    (
        "unused",
        &[
            "unused_variables",
            "unused_imports",
            "dead_code",
            "unused_fields",
            "unreachable_code",
            "unused_must_use",
            "unused_result",
            "unused_doc_comments",
        ],
    ),
    (
        "nonstandard_style",
        &[
            "non_snake_case",
            "non_camel_case_types",
            "non_upper_case_globals",
            "sup_path",
            "local_use",
        ],
    ),
];

/// The lints `name` stands for (a lint, a `Group`, a group, `all`,
/// `warnings`), or
/// `None` for an unknown name.
#[must_use]
pub fn expand(name: &str) -> Option<Vec<&'static str>> {
    expand_in(LINTS, name)
}

pub(crate) fn expand_in(lints: &'static [Lint], name: &str) -> Option<Vec<&'static str>> {
    match name {
        "all" => return Some(lints.iter().map(|l| l.name).collect()),
        "warnings" => {
            return Some(
                lints
                    .iter()
                    .filter(|l| l.default == Level::Warn)
                    .map(|l| l.name)
                    .collect(),
            );
        }
        _ => {}
    }
    if let Some(l) = lints.iter().find(|l| l.name == name) {
        return Some(vec![l.name]);
    }
    if let Some(g) = Group::ALL.iter().find(|g| g.name() == name) {
        return Some(
            lints
                .iter()
                .filter(|l| l.group == *g)
                .map(|l| l.name)
                .collect(),
        );
    }
    GROUPS
        .iter()
        .find(|(g, _)| *g == name)
        .map(|(_, ls)| ls.to_vec())
}

/// "unknown lint `name`" with a did-you-mean and where the list is.
pub(crate) fn unknown(name: &str, at: &str) -> String {
    let names = LINTS
        .iter()
        .map(|l| l.name)
        .chain(Group::ALL.iter().map(|g| g.name()))
        .chain(GROUPS.iter().map(|(g, _)| *g))
        .chain(["all", "warnings"]);
    format!(
        "unknown lint `{name}`{at}{} (`nabi lint --list` shows every lint and group)",
        nabic_core::cli::did_you_mean(name, names, &[])
    )
}

/// Levels set outside the source: `-A/-W/-D` in order. The first
/// `manifest.1` of them are `nabi.nabion` `lints`, from the manifest at
/// `manifest.0`.
#[derive(Clone, Debug, Default)]
pub struct Levels {
    pub flags: Vec<(Level, String)>,
    pub manifest: Option<(String, usize)>,
    /// `--check-library`: the library's own files are linted too, at
    /// the library's levels (`LIBRARY_LEVELS`) under the flags.
    pub library: bool,
}

impl From<Vec<(Level, String)>> for Levels {
    fn from(flags: Vec<(Level, String)>) -> Self {
        Self {
            flags,
            ..Self::default()
        }
    }
}

/// The library's lint levels: its manifest, were it a package.
pub(crate) const LIBRARY_LEVELS: &[(Level, &str)] = &[(Level::Deny, "missing_docs")];

/// `nabi lint --list` text.
#[must_use]
pub fn list() -> String {
    let mut s = String::from("lints by group (default level, release that added it):\n");
    for g in Group::ALL {
        let _ = writeln!(s, "{} ({}): {}", g.name(), g.level().name(), g.desc());
        for l in LINTS.iter().filter(|l| l.group == g) {
            let _ = writeln!(
                s,
                "  {:<24} {:<5} {:<6} {}",
                l.name,
                l.default.name(),
                l.since,
                l.desc
            );
        }
    }
    s.push_str("other groups: all (every lint), warnings (every warning-level lint)");
    for (g, ls) in GROUPS {
        let _ = write!(s, ", {g} ({})", ls.join(", "));
    }
    s.push('\n');
    s
}

/// Each lint's default level; with `library` the library's levels on top.
pub(crate) fn defaults(library: bool) -> HashMap<&'static str, Vec<Set>> {
    let mut base: HashMap<&'static str, Vec<Set>> = LINTS
        .iter()
        .map(|l| (l.name, vec![(l.default, None)]))
        .collect();
    for &(lvl, name) in LIBRARY_LEVELS.iter().filter(|_| library) {
        if let Some(sets) = base.get_mut(name) {
            let from = format!("`{name}` is {} in the library", lvl.name());
            sets.push((lvl, Some(from)));
        }
    }
    base
}
