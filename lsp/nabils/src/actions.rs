//! `textDocument/codeAction`: quick fixes from a diagnostic's fixes, else
//! from its help lines (add `;`, add `use a::b;`, `nabi add x`), stubs
//! for missing trait methods and a missing derive; at the range, extract
//! and inline refactors; organize imports.
//! `workspace/executeCommand` runs the `nabi.add` they name.

use crate::Doc;
use crate::scope::Scopes;
use nabic_diagnostic::{Json, NabiDiagnostic};
use nabic_tools::cursor::parse_doc;
use nabils_protocol::{offset, range, uri_path};
use std::path::Path;
use std::process::Command;

/// The command a `nabi add` quick fix runs.
pub(crate) const NABI_ADD: &str = "nabi.add";

/// The code action kinds the server returns.
pub(crate) const KINDS: [&str; 4] = [
    "quickfix",
    "refactor.extract",
    "refactor.inline",
    "source.organizeImports",
];

/// A buffer an action edits.
pub(crate) struct Buf<'a> {
    pub(crate) uri: &'a str,
    pub(crate) text: &'a str,
    /// Its path, as the check names its file.
    pub(crate) key: &'a str,
}

/// A byte range of the buffer and its new text.
pub(crate) type Edit = (usize, usize, String);

/// The actions for `context` and range `at` of `doc`: quick fixes for
/// the diagnostics of `context` (the published ones, matched by range
/// and first line), or with none given, for those overlapping `at`;
/// then the refactors at `at`. `context.only` filters by kind.
pub(crate) fn code_actions(uri: &str, doc: &Doc, context: &Json, at: &Json) -> Vec<Json> {
    let text = doc.text.as_str();
    let key = uri_path(uri).display().to_string();
    let b = Buf {
        uri,
        text,
        key: &key,
    };
    let diags = &doc.diags;
    let mut out = quick_fixes(uri, text, diags, context, at);
    let program = parse_doc(text, &key);
    // The last check, of this text or not: trait definitions.
    let any = doc.partial.as_ref().or(doc.good.as_ref());
    let mut impls = Vec::new();
    for (j, d) in chosen(diags, context, at) {
        let span = d.primary.as_ref().map(|l| l.span);
        if !impls.contains(&span) {
            if let Some(a) = crate::members::stubs(&b, &program.items, any, diags, d) {
                impls.push(span);
                out.push(a);
            }
        }
        out.extend(crate::derive::derive(&b, &program.items, j, d));
    }
    let point = |p: &Json| {
        offset(
            text,
            p.get("line").as_u32().unwrap_or(0),
            p.get("character").as_u32().unwrap_or(0),
        )
    };
    let (from, to) = (point(at.get("start")), point(at.get("end")));
    let sc = Scopes::of(&program, text);
    // The check of this very text that type-checked: the types of an
    // extracted function.
    let good = doc.good.as_ref().filter(|a| a.text_of(&key) == Some(text));
    if from < to {
        out.extend(crate::extract::variable(&b, &sc, from, to));
        if let Some(a) = good {
            out.extend(crate::extract::function(&b, &program, &sc, a, from, to));
        }
    }
    out.extend(crate::inline::inline(&b, &sc, from));
    out.extend(crate::imports::organize(&b, &program.items, diags));
    let only: Vec<&str> = match context.get("only") {
        Json::Arr(v) => v.iter().filter_map(Json::as_str).collect(),
        _ => Vec::new(),
    };
    if !only.is_empty() {
        out.retain(|a| {
            let kind = a.get("kind").as_str().unwrap_or("");
            only.iter()
                .any(|o| kind == *o || kind.strip_prefix(o).is_some_and(|r| r.starts_with('.')))
        });
    }
    out
}

/// A code action of `kind` making `edits` (not overlapping) to the
/// buffer, for `diags`.
pub(crate) fn action(
    b: &Buf<'_>,
    title: &str,
    kind: &str,
    diags: Vec<Json>,
    edits: Vec<Edit>,
) -> Json {
    let edits = edits
        .into_iter()
        .map(|(s, e, new)| text_edit(b.text, s, e, &new))
        .collect();
    let mut fields = vec![("title", Json::str(title)), ("kind", Json::str(kind))];
    if !diags.is_empty() {
        fields.push(("diagnostics", Json::Arr(diags)));
    }
    fields.push((
        "edit",
        Json::obj([("changes", Json::obj([(b.uri, Json::Arr(edits))]))]),
    ));
    Json::Obj(fields.into_iter().map(|(k, v)| (k.to_owned(), v)).collect())
}

/// The removal of `start..end`: its whole line when nothing else is on
/// it, else with the blanks after it.
pub(crate) fn line_cut(text: &str, start: usize, end: usize) -> Edit {
    let line = text[..start].rfind('\n').map_or(0, |i| i + 1);
    let eol = text[end..].find('\n').map_or(text.len(), |i| end + i + 1);
    if text[line..start].trim().is_empty() && text[end..eol].trim().is_empty() {
        return (line, eol, String::new());
    }
    let blanks = text[end..].len() - text[end..].trim_start_matches([' ', '\t']).len();
    (start, end + blanks, String::new())
}

/// The published diagnostics an action request is about.
fn chosen<'d>(
    diags: &'d [(Json, NabiDiagnostic)],
    context: &Json,
    at: &Json,
) -> Vec<&'d (Json, NabiDiagnostic)> {
    let first = |j: &Json| {
        j.get("message")
            .as_str()
            .unwrap_or("")
            .lines()
            .next()
            .unwrap_or("")
            .to_owned()
    };
    let asked: Vec<&Json> = match context.get("diagnostics") {
        Json::Arr(v) if !v.is_empty() => v.iter().collect(),
        _ => Vec::new(),
    };
    diags
        .iter()
        .filter(|(j, _)| {
            if asked.is_empty() {
                overlaps(j.get("range"), at)
            } else {
                asked
                    .iter()
                    .any(|c| c.get("range") == j.get("range") && first(c) == first(j))
            }
        })
        .collect()
}

/// The quick fixes of the diagnostics asked about.
fn quick_fixes(
    uri: &str,
    text: &str,
    diags: &[(Json, NabiDiagnostic)],
    context: &Json,
    at: &Json,
) -> Vec<Json> {
    let mut out = Vec::new();
    for (j, d) in chosen(diags, context, at) {
        out.extend(fixes(uri, text, j, d));
    }
    out
}

/// LSP position as `(line, character)`.
fn pos(p: &Json) -> (u32, u32) {
    (
        p.get("line").as_u32().unwrap_or(0),
        p.get("character").as_u32().unwrap_or(0),
    )
}

fn overlaps(a: &Json, b: &Json) -> bool {
    pos(a.get("start")) <= pos(b.get("end")) && pos(b.get("start")) <= pos(a.get("end"))
}

fn edit_action(uri: &str, title: &str, diag: &Json, edits: Vec<Json>) -> Json {
    Json::obj([
        ("title", Json::str(title)),
        ("kind", Json::str("quickfix")),
        ("diagnostics", Json::Arr(vec![diag.clone()])),
        (
            "edit",
            Json::obj([("changes", Json::obj([(uri, Json::Arr(edits))]))]),
        ),
    ])
}

fn text_edit(text: &str, start: usize, end: usize, new: &str) -> Json {
    Json::obj([
        ("range", range(text, start, end)),
        ("newText", Json::str(new)),
    ])
}

/// The quick fixes of one diagnostic.
fn fixes(uri: &str, text: &str, diag: &Json, d: &NabiDiagnostic) -> Vec<Json> {
    let Some(primary) = d.primary.as_ref().map(|l| l.span) else {
        return Vec::new();
    };
    let own = d
        .fixes
        .iter()
        .filter(|f| !f.span.is_dummy() && f.span.file == primary.file)
        .filter(|f| f.span.end as usize <= text.len())
        .map(|f| {
            let edit = text_edit(text, f.span.start as usize, f.span.end as usize, &f.text);
            edit_action(uri, &f.title, diag, vec![edit])
        })
        .collect::<Vec<_>>();
    if !own.is_empty() {
        return own;
    }
    let mut out = Vec::new();
    for help in d.notes.iter().filter_map(|n| n.strip_prefix("help: ")) {
        // Text in backticks: the odd pieces.
        let quoted: Vec<&str> = help.split('`').skip(1).step_by(2).collect();
        if help.contains("add `;`") {
            let end = (primary.end as usize).min(text.len());
            let edit = text_edit(text, end, end, ";");
            out.push(edit_action(uri, "add `;`", diag, vec![edit]));
        }
        // `add `use a::b;`` / `add one of ..`; not into a nested module.
        if help.contains("add ") && !help.contains("inside `mod") {
            for u in quoted
                .iter()
                .filter(|q| q.starts_with("use ") && q.ends_with(';'))
            {
                let edit = use_edit(text, u);
                out.push(edit_action(uri, &format!("add `{u}`"), diag, vec![edit]));
            }
        }
        for q in &quoted {
            let Some(args) = q.strip_prefix("nabi add ") else {
                continue;
            };
            // `nabi add <name> [<file>]`: the file may hold spaces; a
            // script's `<file>` is this document.
            let (name, file) = args.split_once(' ').unwrap_or((args, ""));
            let path = uri_path(uri).display().to_string();
            let file = if file == "<file>" {
                path.as_str()
            } else {
                file
            };
            if name.contains('<') || file.contains('<') {
                continue;
            }
            let mut list = vec![Json::str(uri), Json::str(name)];
            if !file.is_empty() {
                list.push(Json::str(file));
            }
            out.push(Json::obj([
                ("title", Json::str(format!("run `nabi add {name}`"))),
                ("kind", Json::str("quickfix")),
                ("diagnostics", Json::Arr(vec![diag.clone()])),
                (
                    "command",
                    Json::obj([
                        ("title", Json::str(format!("nabi add {name}"))),
                        ("command", Json::str(NABI_ADD)),
                        ("arguments", Json::Arr(list)),
                    ]),
                ),
            ]));
        }
    }
    out
}

/// The edit adding line `u` (`use a::b;`) to `text` at `use_line`.
pub(crate) fn use_edit(text: &str, u: &str) -> Json {
    let at = use_line(text);
    let lead = if at == text.len() && !text.is_empty() && !text.ends_with('\n') {
        "\n"
    } else {
        ""
    };
    text_edit(text, at, at, &format!("{lead}{u}\n"))
}

/// Where a new `use` line goes: after the last top-level `use`, else
/// after the file's leading `//!` lines and inner attributes.
fn use_line(text: &str) -> usize {
    let mut after = None;
    let mut head = Some(0);
    let mut at = 0;
    let mut in_use = false;
    for line in text.split_inclusive('\n') {
        let next = at + line.len();
        let t = line.trim_end();
        if t.starts_with("use ") || t.starts_with("pub use ") {
            in_use = true;
        }
        if in_use {
            if t.ends_with(';') {
                in_use = false;
                after = Some(next);
            }
        } else if head == Some(at) && (t.starts_with("//!") || t.starts_with("#!")) {
            head = Some(next);
        }
        at = next;
    }
    after.or(head).unwrap_or(0)
}

/// `nabi add <args>` for the document `uri`, in its package's directory
/// (a script's own).
pub(crate) fn nabi_add(uri: &str, args: &[String]) -> Result<(), String> {
    if args.is_empty() || args.iter().any(|a| a.starts_with('-')) {
        return Err("`nabi.add` takes a package name".to_owned());
    }
    let path = uri_path(uri);
    let dir = nabic_interface::discover(&path)
        .ok()
        .filter(|p| !p.anonymous)
        .map(|p| p.dir)
        .or_else(|| path.parent().map(Path::to_path_buf))
        .ok_or("no directory for this document")?;
    let nabi = nabic_core::handoff_var("NABI").map_or_else(sibling_nabi, Into::into);
    let out = Command::new(&nabi)
        .arg("add")
        .args(args)
        .current_dir(&dir)
        .output()
        .map_err(|e| format!("cannot run `{}`: {e}", nabi.display()))?;
    if out.status.success() {
        return Ok(());
    }
    let err = String::from_utf8_lossy(&out.stderr);
    let err = err.trim();
    Err(if err.is_empty() {
        format!("`nabi add {}` failed", args.join(" "))
    } else {
        err.to_owned()
    })
}

/// `nabi` beside this server, else from `PATH`.
fn sibling_nabi() -> std::path::PathBuf {
    let name = format!("nabi{}", std::env::consts::EXE_SUFFIX);
    std::env::current_exe()
        .ok()
        .and_then(|e| Some(e.parent()?.join(&name)))
        .filter(|p| p.is_file())
        .unwrap_or_else(|| name.into())
}

#[cfg(test)]
mod tests {
    use super::use_line;

    #[test]
    fn new_use_goes_after_the_last_use() {
        assert_eq!(use_line("let a = 1;\n"), 0);
        assert_eq!(use_line("//! A tool.\n#![x]\nfn f() {}\n"), 18);
        let src = "use a::b;\nuse c::{\n    d,\n};\nfn f() {}\n";
        assert_eq!(use_line(src), src.find("fn").unwrap());
    }
}
