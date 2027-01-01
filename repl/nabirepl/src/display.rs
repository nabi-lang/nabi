//! Diagnostics and values as the user sees them.

#[allow(clippy::wildcard_imports)]
use crate::*;

/// User text inside the generated session source, and where it shows.
pub(crate) struct Region {
    /// Byte offset and length in the session source.
    pub(crate) off: usize,
    pub(crate) len: usize,
    /// The file it shows in (registered id, path, text) and its offset there.
    pub(crate) file: u32,
    pub(crate) path: String,
    pub(crate) text: Arc<str>,
    pub(crate) at: usize,
    /// An earlier cell's item, as messages name it (`` `impl P` from cell
    /// 2 ``).
    pub(crate) owner: Option<String>,
}

/// How runtime locations name cell `n`'s text.
pub(crate) fn cell_path(n: CellNo) -> String {
    if n.is_none() {
        REPL_FILE.to_owned()
    } else {
        format!("<repl cell {n}>")
    }
}

/// 1-based line of byte `off` in `src`, and how many chars precede it
/// on that line.
pub(crate) fn line_col(src: &str, off: usize) -> (u32, u32) {
    let before = &src[..off];
    let start = before.rfind('\n').map_or(0, |i| i + 1);
    (
        u32::try_from(before.matches('\n').count() + 1).unwrap_or(0),
        u32::try_from(before[start..].chars().count()).unwrap_or(0),
    )
}

/// `d` as the user sees it: spans in the user's text move to their file
/// (`regions`); spans in the generated wrapper are dropped. Also the
/// owner of the region its primary span is in.
pub(crate) fn localize(
    d: &NabiDiagnostic,
    session: u32,
    path: &str,
    regions: &[Region],
) -> (NabiDiagnostic, Option<String>) {
    let mut d = d.clone();
    // A span touching a region's edge (the `(` around an expression cell)
    // snaps into it.
    let region = |s: Span| -> Option<&Region> {
        let start = s.start as usize;
        regions
            .iter()
            .find(|r| (r.off..r.off + r.len).contains(&start))
            .or_else(|| {
                regions
                    .iter()
                    .find(|r| start + 1 >= r.off && start <= r.off + r.len)
            })
    };
    // `None`: in the wrapper.
    let map = |s: Span| -> Option<Span> {
        if s.file != session {
            return Some(s);
        }
        let (start, end) = (s.start as usize, (s.end as usize).max(s.start as usize));
        let r = region(s)?;
        let shown = |b: usize| r.at + b.saturating_sub(r.off).min(r.len);
        let (start, end) = (shown(start), shown(end));
        let (line, col) = line_col(&r.text, start);
        Some(Span {
            start: u32::try_from(start).ok()?,
            end: u32::try_from(end).ok()?,
            line,
            col: col + 1,
            file: r.file,
        })
    };
    if d.file.as_deref() == Some(path) {
        d.file = None;
    }
    let owner = d
        .primary
        .as_ref()
        .filter(|p| p.span.file == session)
        .and_then(|p| region(p.span)?.owner.clone());
    if let Some(p) = d.primary.take() {
        d.primary = map(p.span).map(|span| Box::new(Label { span, ..*p }));
    }
    d.secondary = std::mem::take(&mut d.secondary)
        .into_iter()
        .filter_map(|l| {
            Some(Label {
                span: map(l.span)?,
                ..l
            })
        })
        .collect();
    d.message = d
        .message
        .replace(&format!("`let {VALUE}`"), "the expression")
        // A binding's type is fixed when its cell runs.
        .replace(
            "from its initializer or later uses - ",
            "from its cell (a later cell cannot fix it) - ",
        );
    (d, owner)
}

/// How a cell's value shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Fmt {
    /// `display(v)` under the kernel: its `RichDisplay` bundle goes out as
    /// `display_data`, nothing more is shown.
    Rich,
    Display,
    Debug,
    /// An iterator's type name, and how to see its items (`.collect()`
    /// would use it up); with `Debug`, its `Debug` form unless that is
    /// only a name (`Map`).
    Iter {
        debug: bool,
    },
    /// Its type name (an `any` or sum value's: the held type's), and
    /// that it has no `Debug` unless it is a function.
    Type,
}

impl Fmt {
    /// The text the host gets for value `n`.
    pub(crate) fn text(self, n: &str) -> String {
        match self {
            Self::Rich => format!("{{ display({n}); \"\" }}"),
            Self::Display => format!("f\"{{{n}}}\""),
            // `()` is not shown and stores nothing, so the host knows no
            // value follows; one held by an `any` is.
            Self::Debug => format!(
                "{{ fn __nabi_repl_ty<T>(_: T) -> str {{ T::type_name() }} \
                 if __nabi_repl_ty({n}) == \"()\" {{ \"\" }} else {{ f\"{{{n}:?}}\" }} }}"
            ),
            Self::Iter { debug } => {
                let named = format!(
                    "{n}.type_name_of_val() + \" (an iterator: `.collect()` gives its items)\""
                );
                let shown = if debug {
                    format!(
                        "let d = f\"{{{n}:?}}\"; \
                         if d.chars().all(|c| c.is_alphanumeric() || c == '_') {{ {named} }} \
                         else {{ d }}"
                    )
                } else {
                    named
                };
                format!(
                    "{{ fn __nabi_repl_iter<I: Iterator>(_: I) {{}} __nabi_repl_iter({n}); \
                     {shown} }}"
                )
            }
            // A bare `P` would read as the value. The note is for a type
            // of its own with no `Debug`, not a function or an `any` /
            // sum value (whose held type may have one).
            Self::Type => format!(
                "{{ fn __nabi_repl_ty<T>(_: T) -> str {{ T::type_name() }} \
                 let t = {n}.type_name_of_val(); \
                 if t.starts_with(\"fn(\") || t.starts_with(\"fn \") \
                 || t != __nabi_repl_ty({n}) {{ t }} \
                 else {{ t + \" (no `Debug`: `#[derive(Debug)]` on it shows the value)\" }} }}"
            ),
        }
    }
}

/// Whether the `errors` of a build showing the value with `fmt` say
/// only that the value's type lacks that trait; then how to show it
/// instead. `file` is the id of `src`, the session source.
pub(crate) fn unformattable(
    errors: &[NabiDiagnostic],
    src: &str,
    file: u32,
    fmt: Fmt,
) -> Option<Fmt> {
    let only = errors.iter().all(|d| {
        matches!(
            d.tag,
            Tag::NoDisplay | Tag::NoDisplayHasDebug | Tag::NoDebug
        ) && in_show(d, src, file)
    });
    // The type has no `RichDisplay`: the bound of `display` is all that
    // failed in the store.
    if fmt == Fmt::Rich && !errors.is_empty() && errors.iter().all(|d| in_show(d, src, file)) {
        return Some(Fmt::Display);
    }
    // Not an iterator: the bound of `__nabi_repl_iter` is all that failed.
    if let Fmt::Iter { debug } = fmt {
        let not_iter = !errors.is_empty() && errors.iter().all(|d| in_show(d, src, file));
        return not_iter.then_some(if debug { Fmt::Debug } else { Fmt::Type });
    }
    if errors.is_empty() || !only {
        return None;
    }
    // An adapter's `Debug` is its name alone (`Map`): an iterator says so.
    let debug = errors.iter().any(|d| d.tag == Tag::NoDisplayHasDebug);
    match fmt {
        Fmt::Rich | Fmt::Display => Some(Fmt::Iter { debug }),
        Fmt::Debug => Some(Fmt::Type),
        Fmt::Iter { .. } | Fmt::Type => None,
    }
}

/// Whether `d` is about the store of the shown value in `src`, the
/// session source (file id `file`).
pub(crate) fn in_show(d: &NabiDiagnostic, src: &str, file: u32) -> bool {
    let Some(store) = src.rfind(&format!("\n{SHOWN} = ")) else {
        return false;
    };
    d.primary
        .as_ref()
        .is_some_and(|p| p.span.file == file && p.span.start as usize > store)
}

/// What a failed cell's host reply `why` (`nabir/src/repl.rs`) tells
/// the user.
pub(crate) fn failure(why: &str) -> String {
    const SAME: &str = "the session is unchanged";
    if let Some(code) = why.strip_prefix("exit ") {
        return format!(
            "the cell called exit({code}); {SAME} (`exit` or `:quit` ends the session)"
        );
    }
    if let Some(t) = why.strip_prefix("throw\n") {
        let (at, t) = t.split_once('\n').unwrap_or(("", t));
        let (raised, value) = t.split_once('\n').unwrap_or(("", t));
        let mut m = format!("the cell threw `{value}`; {SAME}");
        if !at.is_empty() {
            let _ = write!(m, "\n  --> {at}");
        }
        if !raised.is_empty() {
            let _ = write!(m, "\n  raised at {raised}");
        }
        return m;
    }
    if let Some(c) = why.strip_prefix("crash ") {
        return crash(c);
    }
    match why {
        "interrupted" => format!("interrupted (Ctrl-C); {SAME}"),
        "compiling" => format!("interrupted (Ctrl-C) while compiling; {SAME}"),
        "panic" => format!("the cell panicked; {SAME}"),
        "link" => format!("the cell could not be linked (see the error above); {SAME}"),
        _ => format!("the cell's process died without saying why; {SAME}"),
    }
}

/// A `crash <what>\n<address>\n<symbol>\n<offset>` reply: the signal or
/// exception, the address a memory fault touched, and the symbol the
/// faulting instruction is in.
fn crash(c: &str) -> String {
    let mut l = c.split('\n');
    let (what, addr) = (l.next().unwrap_or(""), l.next().unwrap_or(""));
    let (sym, off) = (l.next().unwrap_or(""), l.next().unwrap_or(""));
    let kind = match what {
        "stack overflow" => "stack overflow".to_owned(),
        "SIGSEGV" | "SIGBUS" | "EXCEPTION_ACCESS_VIOLATION" | "EXCEPTION_IN_PAGE_ERROR" => {
            let at = if addr.is_empty() {
                String::new()
            } else {
                format!(" at {addr}")
            };
            format!("invalid memory access{at} ({what})")
        }
        "SIGILL" | "SIGTRAP" | "EXCEPTION_BREAKPOINT" | "EXCEPTION_ILLEGAL_INSTRUCTION" => {
            format!("a trap instruction ({what})")
        }
        "SIGFPE" | "EXCEPTION_INT_DIVIDE_BY_ZERO" => format!("an arithmetic fault ({what})"),
        "SIGABRT" => "aborted (SIGABRT)".to_owned(),
        w => w.to_owned(),
    };
    let mut m = format!("the cell crashed: {kind}; the session is unchanged");
    if !sym.is_empty() {
        let _ = write!(m, "\n  in {}", symbol_name(sym));
        if !off.is_empty() && off != "0x0" {
            let _ = write!(m, " + {off}");
        }
    }
    m
}

/// A session symbol as the user knows it: its source name when it is a
/// Nabi item (`Ptr::read`, as backtraces show it), without a later cell's
/// `.r<cell>` rename.
fn symbol_name(sym: &str) -> String {
    let sym = sym
        .strip_prefix('_')
        .filter(|s| s.starts_with("_Y"))
        .unwrap_or(sym);
    nabild::trace::demangle(sym).unwrap_or_else(|| {
        sym.rsplit_once(".r")
            .filter(|(_, n)| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
            .map_or(sym, |(b, _)| b)
            .to_owned()
    })
}
