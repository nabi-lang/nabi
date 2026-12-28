//! What a backend builds on: calling conventions (`abi`), symbols
//! (`mangle`), codegen units (`units`), MIR analyses (`analysis`) and REPL
//! cell reuse (`repl`). Backend-neutral: no backend's IR in here.

pub mod abi;
pub mod analysis;
pub mod mangle;
pub mod names;
pub mod repl;
pub mod units;

pub use mangle::{Demangled, demangle, pkg_hash, pkg_sha256};
pub use repl::{ReplCell, ReplFn};

use nabic_diagnostic::{Code, NabiDiagnostic, Span};

/// What codegen says about a module, besides its code.
#[derive(Clone, Debug, Default)]
pub struct CodegenOutput {
    /// Number of GC type ids used.
    pub gc_types: u32,
    /// A REPL cell: every `ScanTable` of the session so far (the next
    /// cell's `ReplCell::gc_tables`).
    pub gc_tables: Vec<Vec<u32>>,
    /// A REPL cell: the exported symbols it defines anew (`repl::reuse`).
    pub fresh: Vec<String>,
    /// A REPL cell: the functions it defines anew.
    pub fns: Vec<ReplFn>,
    /// A REPL cell: how many functions it takes from earlier cells.
    pub reused: usize,
}

/// A construct codegen cannot compile for this target (`E0129`).
#[must_use]
pub fn unsupported(at: Span, message: impl Into<String>) -> NabiDiagnostic {
    NabiDiagnostic::error(Code::UNSUPPORTED, at, message)
}

/// A state codegen should never reach: an internal compiler error.
#[must_use]
pub fn internal(at: Span, what: &str) -> NabiDiagnostic {
    NabiDiagnostic::error(
        Code::INTERNAL,
        at,
        format!("internal compiler error: {what} - please report"),
    )
    .with_help(format!(
        "this is a compiler bug; please report the code at {}",
        nabic_core::ISSUES
    ))
}

/// Codegen's errors as one `Result` error: the first, carrying the
/// rest (`NabiDiagnostic::more`), each at its own span.
#[must_use]
pub fn codegen_error(errors: Vec<NabiDiagnostic>) -> Option<NabiDiagnostic> {
    let mut errors = errors.into_iter();
    let first = errors.next()?;
    Some(first.with_more(errors.collect()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_error_keeps_its_span_and_code() {
        let at = |line| Span {
            line,
            col: 1,
            ..Span::default()
        };
        assert!(codegen_error(Vec::new()).is_none());
        let d = codegen_error(vec![
            unsupported(at(1), "a"),
            internal(at(2), "b"),
            unsupported(at(3), "c").with_help("h"),
        ])
        .unwrap();
        let all = d.into_all();
        let got: Vec<(Code, u32)> = all
            .iter()
            .map(|d| (d.code, d.primary.as_ref().unwrap().span.line))
            .collect();
        assert_eq!(
            got,
            [
                (Code::UNSUPPORTED, 1),
                (Code::INTERNAL, 2),
                (Code::UNSUPPORTED, 3)
            ]
        );
        assert!(all[1].message.starts_with("internal compiler error: b"));
        assert_eq!(all[2].notes, ["help: h"]);
    }
}
