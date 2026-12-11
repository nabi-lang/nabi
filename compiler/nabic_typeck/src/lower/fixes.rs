//! Fixes for an unknown name: the edits its help names, in the forms
//! the help builders write (`did you mean `x`?`, `write `x``, `add `use
//! p;``).

use nabic_diagnostic::{Fix, NabiDiagnostic, SourceMap, Span};
use nabic_lexer::TokenKind as K;

/// An edit a help names.
#[derive(Debug, PartialEq, Eq)]
enum Edit<'h> {
    /// Write this in place of the name.
    Write(&'h str),
    /// Add `use path;` to the file.
    Use(&'h str),
}

/// The text of a lone backticked piece.
fn quoted(s: &str) -> Option<&str> {
    let s = s.strip_prefix('`')?.strip_suffix('`')?;
    (!s.is_empty() && !s.contains('`')).then_some(s)
}

/// The path of a backticked `use path;`.
fn use_of(s: &str) -> Option<&str> {
    quoted(s)?.strip_prefix("use ")?.strip_suffix(';')
}

/// Every piece of `list` (split at `sep`) as an edit, or none.
fn all<'h>(list: &'h str, sep: &str, f: impl Fn(&'h str) -> Option<Edit<'h>>) -> Vec<Edit<'h>> {
    list.split(sep)
        .map(f)
        .collect::<Option<Vec<_>>>()
        .unwrap_or_default()
}

/// The edits of a name's help; several when it gives a choice, none
/// for any other form.
fn edits(help: &str) -> Vec<Edit<'_>> {
    if let Some(n) = help
        .strip_prefix("did you mean ")
        .and_then(|r| r.strip_suffix('?'))
        .and_then(quoted)
    {
        return vec![Edit::Write(n)];
    }
    if let Some(r) = help.strip_prefix("write ") {
        if let Some((w, u)) = r.split_once(", or add ") {
            return match (quoted(w), use_of(u)) {
                (Some(w), Some(u)) => vec![Edit::Write(w), Edit::Use(u)],
                _ => Vec::new(),
            };
        }
        return all(r, " or ", |p| quoted(p).map(Edit::Write));
    }
    if let Some(r) = help.strip_prefix("add one of ") {
        return all(r, ", ", |p| use_of(p).map(Edit::Use));
    }
    if let Some(r) = help.strip_prefix("add ") {
        let r = r.strip_suffix(" at the top of the file").unwrap_or(r);
        return use_of(r).map(Edit::Use).into_iter().collect();
    }
    // `tier_help`, `leading_colons_help`, `own_library_import`.
    let tail = |sep: &str| help.rsplit_once(sep).map(|(_, t)| t);
    if help.contains("` is not in `") {
        return tail(": write ")
            .and_then(quoted)
            .map(Edit::Write)
            .into_iter()
            .collect();
    }
    if help.starts_with("a leading `::`") {
        return tail(": write ")
            .and_then(|t| t.strip_suffix(" for an item of this package"))
            .and_then(quoted)
            .map(Edit::Write)
            .into_iter()
            .collect();
    }
    if help.starts_with("the library `src/lib.nabi` has ") {
        return tail(": add ")
            .and_then(use_of)
            .map(Edit::Use)
            .into_iter()
            .collect();
    }
    Vec::new()
}

/// The path written at the start of `text` (`a::b` of `a::b(1)`).
fn leading_path(text: &str) -> &str {
    let end = text
        .find(|c: char| !(c.is_alphanumeric() || c == '_' || c == ':'))
        .unwrap_or(text.len());
    text[..end].trim_end_matches(':')
}

/// The fixes `help` names for `name`, written at the start of `at`: a
/// `Write` replaces it, a `Use` adds its line to the file. None when
/// the text there is not `name` or its head (a macro wrote it).
pub(crate) fn name_fixes(files: &SourceMap, at: Span, name: &str, help: &str) -> Vec<Fix> {
    if at.is_dummy() {
        return Vec::new();
    }
    let Some((_, text)) = files.file(at.file) else {
        return Vec::new();
    };
    let Some(written) = text
        .get(at.start as usize..at.end as usize)
        .map(leading_path)
    else {
        return Vec::new();
    };
    let head = name
        .strip_prefix(written)
        .is_some_and(|r| r.is_empty() || r.starts_with("::"));
    if written.is_empty() || !head {
        return Vec::new();
    }
    let mut out = Vec::new();
    for e in edits(help) {
        match e {
            Edit::Write(w) if written == name && w != name => {
                let span = Span {
                    end: at.start + written.len() as u32,
                    ..at
                };
                out.push(fix(span, w.to_owned(), format!("write `{w}`")));
            }
            Edit::Write(_) => {}
            Edit::Use(p) => {
                let Some(line) = use_line(text, at.start as usize) else {
                    continue;
                };
                let lead = if line == text.len() && !text.is_empty() && !text.ends_with('\n') {
                    "\n"
                } else {
                    ""
                };
                let span = Span {
                    start: line as u32,
                    end: line as u32,
                    line: text[..line].matches('\n').count() as u32 + 1,
                    col: 1,
                    file: at.file,
                };
                out.push(fix(
                    span,
                    format!("{lead}use {p};\n"),
                    format!("add `use {p};`"),
                ));
            }
        }
    }
    out
}

/// `d` with `help` and the fixes it names for `name` at `at`.
pub(crate) fn with_name_help(
    mut d: NabiDiagnostic,
    files: &SourceMap,
    at: Span,
    name: &str,
    help: Option<String>,
) -> NabiDiagnostic {
    let Some(help) = help else { return d };
    for f in name_fixes(files, at, name, &help) {
        d.fixes.push(f);
    }
    d.with_help(help)
}

const fn fix(span: Span, text: String, title: String) -> Fix {
    Fix {
        span,
        text,
        title,
        sure: true,
    }
}

/// Where a `use` for the name at byte `at` goes: after the file's last
/// top-level `use`, else after its leading `//!` lines and inner
/// attributes. `None` inside an inline `mod` (its own `use`s) or in a
/// file that does not lex.
fn use_line(text: &str, at: usize) -> Option<usize> {
    let (tokens, errors) = nabic_lexer::Lexer::new(text, "").lex_all();
    if !errors.is_empty() {
        return None;
    }
    let mut depth = 0usize;
    // Depths at which open inline `mod` blocks started.
    let mut mods: Vec<usize> = Vec::new();
    let mut in_use = false;
    let mut after = None;
    let mut reached = false;
    for (i, t) in tokens.iter().enumerate() {
        if !reached && t.span.start as usize >= at {
            if !mods.is_empty() {
                return None;
            }
            reached = true;
        }
        match t.kind {
            K::LBrace | K::HoleStart => {
                let inline_mod = i >= 2
                    && matches!(tokens[i - 1].kind, K::Ident(_))
                    && tokens[i - 2].kind == K::Mod;
                if inline_mod {
                    mods.push(depth);
                }
                depth += 1;
            }
            K::RBrace | K::HoleEnd => {
                depth = depth.saturating_sub(1);
                if mods.last() == Some(&depth) {
                    mods.pop();
                }
            }
            K::Use if depth == 0 => in_use = true,
            K::Semi if depth == 0 && in_use => {
                in_use = false;
                let end = t.span.end as usize;
                after = Some(text[end..].find('\n').map_or(text.len(), |n| end + n + 1));
            }
            _ => {}
        }
    }
    if let Some(a) = after {
        return Some(a);
    }
    let mut head = 0;
    for line in text.split_inclusive('\n') {
        let t = line.trim_end();
        if !(t.starts_with("//!") || t.starts_with("#!")) {
            break;
        }
        head += line.len();
    }
    Some(head)
}

#[cfg(test)]
mod tests {
    use super::{Edit, edits, use_line};

    #[test]
    fn help_forms_give_their_edits() {
        assert_eq!(edits("did you mean `count`?"), [Edit::Write("count")]);
        assert_eq!(edits("write `task::sleep`"), [Edit::Write("task::sleep")]);
        assert_eq!(
            edits("write `A::x` or `B::x`"),
            [Edit::Write("A::x"), Edit::Write("B::x")]
        );
        assert_eq!(
            edits("write `w::f`, or add `use core::w::f;`"),
            [Edit::Write("w::f"), Edit::Use("core::w::f")]
        );
        assert_eq!(edits("add `use pkg::a::B;`"), [Edit::Use("pkg::a::B")]);
        assert_eq!(
            edits("add `use pkg::m;` at the top of the file"),
            [Edit::Use("pkg::m")]
        );
        assert_eq!(
            edits("add one of `use a::X;`, `use b::X;`"),
            [Edit::Use("a::X"), Edit::Use("b::X")]
        );
        assert_eq!(
            edits("`std::time::X` is not in `std`: write `core::time::X`"),
            [Edit::Write("core::time::X")]
        );
        assert_eq!(
            edits("Nabi has no `i128`; use `int` for integers of any size, or `i64`"),
            [] as [Edit<'_>; 0]
        );
        assert_eq!(
            edits(
                "`pkg::a::f` has that name, but it is private to module `a`: write `pub` \
                 before it, so this module can reach it, and add `use pkg::a::f;`"
            ),
            [] as [Edit<'_>; 0]
        );
        assert_eq!(
            edits("add `use pkg::geo::Point;` inside `mod inner`"),
            [] as [Edit<'_>; 0]
        );
    }

    #[test]
    fn use_goes_after_the_last_top_level_use() {
        let text = "//! doc\nuse a::b;\nuse c::{d, e};\n\nfn f() { use x::y; }\n";
        assert_eq!(use_line(text, 50), Some(text.find("\n\nfn").unwrap() + 1));
        assert_eq!(use_line("//! doc\nfn f() {}\n", 10), Some(8));
        let inline = "fn f() {}\nmod m {\n    fn g() { h() }\n}\n";
        assert_eq!(use_line(inline, inline.find("h()").unwrap()), None);
        assert_eq!(use_line(inline, 3), Some(0));
    }
}
