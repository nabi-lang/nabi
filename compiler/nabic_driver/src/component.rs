//! Separately installed code generators (`-C codegen-backend=<name>`):
//! `nabic-codegen-<name>` beside nabic compiles a unit from its
//! `.nabimir` (`nabic_mirfile`) into an object, one process per unit.
//!
//! The component's version is the toolchain's and the nabi-mir version
//! nabic writes; its identity (`--version` text, file stamp) goes into every
//! unit's key, so a new component recompiles what the old one did.

use nabic_diagnostic::{Code, Json, NabiDiagnostic, SourceMap, Span};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// nabic's own code generator, the default.
pub const NATIVE: &str = "native";

/// A code generator component found and checked.
#[derive(Clone, Debug)]
pub struct Component {
    pub name: String,
    pub exe: PathBuf,
    /// Its `--version` text and its file's stamp.
    pub identity: String,
}

/// The file of component `name`: `nabic-codegen-<name>` in nabic's own
/// directory (never `PATH`).
#[must_use]
pub fn path(name: &str) -> Option<PathBuf> {
    let exe = nabic_core::compiler_exe()?;
    Some(exe.with_file_name(format!(
        "nabic-codegen-{name}{}",
        std::env::consts::EXE_SUFFIX
    )))
}

/// Why `name` cannot be a backend: not installed, or not a name.
#[must_use]
pub fn missing(name: &str) -> Option<String> {
    let ok = !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
    if !ok {
        return Some(format!(
            "`{name}` is not a codegen backend name: lowercase letters, digits and `-`"
        ));
    }
    if name == NATIVE || path(name).is_some_and(|p| p.is_file()) {
        return None;
    }
    Some(format!(
        "codegen backend `{name}` is not installed; run `nabi component add codegen-{name}`"
    ))
}

/// Component `name`, checked once per process: installed, of this
/// toolchain's version, reading the nabi-mir version nabic writes.
pub fn find(name: &str) -> Result<Component, NabiDiagnostic> {
    static FOUND: std::sync::Mutex<Vec<(String, Result<Component, NabiDiagnostic>)>> =
        std::sync::Mutex::new(Vec::new());
    let mut found = FOUND
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some((_, c)) = found.iter().find(|(n, _)| n == name) {
        return c.clone();
    }
    let c = check(name);
    found.push((name.to_owned(), c.clone()));
    c
}

fn check(name: &str) -> Result<Component, NabiDiagnostic> {
    if let Some(why) = missing(name) {
        return Err(err(Code::INVALID_OPTION, why));
    }
    let exe = path(name).expect("an installed component has a path");
    let reinstall = format!("run `nabi component add codegen-{name}` to reinstall it");
    let out = Command::new(&exe)
        .arg("--version")
        .stdin(Stdio::null())
        .output()
        .map_err(|e| {
            err(
                Code::TOOL_FAILED,
                format!("cannot run {}: {e}", exe.display()),
            )
        })?;
    let text = String::from_utf8_lossy(&out.stdout);
    let mut lines = text.lines();
    let first = lines.next().unwrap_or_default().trim().to_owned();
    let want = format!("nabic-codegen-{name} {}", env!("CARGO_PKG_VERSION"));
    if !out.status.success() || first != want {
        let got = first
            .strip_prefix(&format!("nabic-codegen-{name} "))
            .unwrap_or(&first);
        return Err(err(
            Code::TOOL_FAILED,
            format!(
                "codegen backend `{name}` is version `{got}`, not this toolchain's {}; \
                 {reinstall}",
                env!("CARGO_PKG_VERSION")
            ),
        ));
    }
    let mir = nabic_mirfile::version();
    let reads = lines
        .find_map(|l| l.trim().strip_prefix("mir:"))
        .map_or("", str::trim);
    if reads != mir {
        return Err(err(
            Code::TOOL_FAILED,
            format!(
                "codegen backend `{name}` reads nabi-mir `{reads}`, but this nabic writes {mir}; \
                 {reinstall}"
            ),
        ));
    }
    // All it says of itself: a switch it reports there keys the units too.
    let identity = format!("{}\n{}", text.trim_end(), nabic_core::file_stamp(&exe));
    Ok(Component {
        name: name.to_owned(),
        exe,
        identity,
    })
}

/// Unit `input.unit`'s object by component `c`; its input stays in `dir`
/// (`--keep` keeps it). Its diagnostics are reported as nabic's: warnings
/// here, errors as the result.
pub fn compile(
    c: &Component,
    input: &nabic_mirfile::Input<'_>,
    dir: &Path,
) -> Result<Vec<u8>, NabiDiagnostic> {
    let unit = &input.plan.units[input.unit];
    let file = nabic_mirfile::write(input).map_err(|e| {
        err(
            Code::INTERNAL,
            format!("internal compiler error: unit `{}`: {e}", unit.name),
        )
    })?;
    let mir = dir.join(format!("unit{}.nabimir", input.unit));
    let obj = dir.join(format!("unit{}.o", input.unit));
    std::fs::write(&mir, file)
        .map_err(|e| err(Code::IO, format!("cannot write {}: {e}", mir.display())))?;
    let out = Command::new(&c.exe)
        .arg(&mir)
        .arg("-o")
        .arg(&obj)
        .stdin(Stdio::null())
        .stderr(Stdio::inherit())
        .output()
        .map_err(|e| {
            err(
                Code::TOOL_FAILED,
                format!("cannot run {}: {e}", c.exe.display()),
            )
        })?;
    let sources = input.sources;
    let mut errors = Vec::new();
    for line in String::from_utf8_lossy(&out.stdout).lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let d = diagnostic(line, sources).unwrap_or_else(|| {
            err(
                Code::TOOL_FAILED,
                format!("codegen backend `{}` printed `{line}`", c.name),
            )
        });
        if d.is_error() {
            errors.push(d);
        } else {
            sources.report(&d);
        }
    }
    let status = out.status.code();
    if status == Some(0) && errors.is_empty() {
        return std::fs::read(&obj)
            .map_err(|e| err(Code::IO, format!("cannot read {}: {e}", obj.display())));
    }
    if status == Some(1)
        && let Some(d) = nabic_codegen::codegen_error(errors)
    {
        return Err(d);
    }
    let why = match status {
        Some(1) => "reported errors, but printed none".to_owned(),
        Some(2) => "refused its input".to_owned(),
        Some(70) => "failed with an internal error".to_owned(),
        Some(s) => format!("exited with status {s}"),
        None => "was killed".to_owned(),
    };
    Err(err(
        Code::TOOL_FAILED,
        format!(
            "codegen backend `{}` {why} on unit `{}` ({})",
            c.name,
            unit.name,
            mir.display()
        ),
    ))
}

/// A `--message-format=json` line as a diagnostic, its spans in `sources`.
fn diagnostic(line: &str, sources: &SourceMap) -> Option<NabiDiagnostic> {
    let j = Json::parse(line).ok()?;
    let code = Code::parse(j.get("code").as_str()?)?;
    let message = j.get("message").as_str()?;
    let span = |s: &Json| {
        let file = s
            .get("file_name")
            .as_str()
            .and_then(|f| sources.id_of(f))
            .unwrap_or(0);
        Span {
            file,
            line: s.get("line_start").as_u32().unwrap_or(0),
            col: s.get("col_start").as_u32().unwrap_or(0),
            start: s.get("byte_start").as_u32().unwrap_or(0),
            end: s.get("byte_end").as_u32().unwrap_or(0),
        }
    };
    let mut d = match j.get("type").as_str()? {
        "warning" => NabiDiagnostic::warning(code, Span::DUMMY, message),
        _ => NabiDiagnostic::error(code, Span::DUMMY, message),
    };
    if let Json::Arr(spans) = j.get("spans") {
        for s in spans {
            let label = s.get("label").as_str().unwrap_or_default();
            if matches!(s.get("is_primary"), Json::Bool(true)) {
                d = d.with_span(span(s), label);
            } else {
                d = d.with_secondary(span(s), label);
            }
        }
    }
    for (key, help) in [("notes", false), ("help", true)] {
        if let Json::Arr(ns) = j.get(key) {
            for n in ns.iter().filter_map(Json::as_str) {
                d = if help { d.with_help(n) } else { d.with_note(n) };
            }
        }
    }
    Some(d)
}

fn err(code: Code, msg: String) -> NabiDiagnostic {
    NabiDiagnostic::error(code, Span::DUMMY, msg)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_lines_come_back_as_diagnostics() {
        let mut sources = SourceMap::new();
        let id = sources.add("a.nabi".to_owned(), "fn main() {}\n".to_owned());
        let at = Span {
            file: id,
            line: 1,
            col: 4,
            start: 3,
            end: 7,
        };
        let d = NabiDiagnostic::error(Code::UNSUPPORTED, at, "no `x` here")
            .with_secondary(at, "this")
            .with_note("n")
            .with_help("h");
        let back = diagnostic(&sources.json(&d), &sources).unwrap();
        assert_eq!(back, d);
        let w = NabiDiagnostic::warning(Code::UNSUPPORTED, Span::DUMMY, "w");
        assert_eq!(diagnostic(&sources.json(&w), &sources).unwrap(), w);
        assert!(diagnostic("not json", &sources).is_none());
    }

    #[test]
    fn names_say_what_to_install() {
        assert_eq!(missing(NATIVE), None);
        assert_eq!(
            missing("nonesuch").as_deref(),
            Some(
                "codegen backend `nonesuch` is not installed; run `nabi component add \
                 codegen-nonesuch`"
            )
        );
        assert!(
            missing("LLVM")
                .unwrap()
                .contains("not a codegen backend name")
        );
        assert!(missing("").is_some());
    }
}
