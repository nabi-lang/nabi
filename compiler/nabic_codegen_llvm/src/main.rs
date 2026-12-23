//! `nabic-codegen-llvm`: the optional LLVM code generator (spec 8.11).
//!
//! nabic lowers the unit as for its own backend (`foreign`): layouts,
//! conventions, GC frames, barriers, polls and checks are decided there.
//! This component turns that LIR into LLVM IR, optimizes it and writes
//! the object with the statically linked LLVM of `llvm-version`.
//!
//! The component interface (spec 8.11.13): `<unit>.nabimir -o <unit>.o`,
//! diagnostics as JSON lines on stdout, exit 0 / 1 / 2 / 70, and
//! `--version`.

#![cfg_attr(not(llvm), allow(dead_code, unused_imports))]

#[cfg(llvm)]
mod abi;
#[cfg(llvm)]
mod body;
#[cfg(llvm)]
mod emit;
#[cfg(llvm)]
mod ir;
#[cfg(llvm)]
mod lines;
#[cfg(llvm)]
mod sys;
#[cfg(llvm)]
mod target;

use nabic_codegen_native::{OptLevel, Options};
use std::process::ExitCode;

const NAME: &str = "nabic-codegen-llvm";

fn main() -> ExitCode {
    // An internal error is status 70, not an abort.
    std::panic::set_hook(Box::new(|info| {
        eprintln!("{NAME}: internal error: {info}");
        std::process::exit(70);
    }));
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.as_slice() {
        [v] if v == "--version" => {
            println!("{NAME} {}", env!("CARGO_PKG_VERSION"));
            println!("mir: {}", nabic_mirfile::version());
            println!("llvm: {}", llvm_version());
            ExitCode::SUCCESS
        }
        [input, o, output] if o == "-o" => compile(input, output),
        _ => {
            eprintln!("usage: {NAME} <unit>.nabimir -o <unit>.o");
            ExitCode::from(2)
        }
    }
}

/// The LLVM it links, from `llvm-version`; `none` for the stub.
fn llvm_version() -> &'static str {
    if cfg!(not(llvm)) {
        return "none";
    }
    include_str!("../../../llvm-version")
        .lines()
        .find(|l| !l.starts_with('#') && !l.trim().is_empty())
        .and_then(|l| l.split_whitespace().next())
        .unwrap_or("")
}

fn compile(input: &str, output: &str) -> ExitCode {
    let bytes = match std::fs::read(input) {
        Ok(b) => b,
        Err(e) => {
            eprintln!("{NAME}: cannot read {input}: {e}");
            return ExitCode::from(2);
        }
    };
    let unit = match nabic_mirfile::read(&bytes) {
        Ok(u) => u,
        Err(e) => {
            eprintln!("{NAME}: {input}: {e}");
            return ExitCode::from(2);
        }
    };
    let opts = Options {
        opt_level: OptLevel::parse(&unit.options.opt_level).unwrap_or_default(),
        overflow_checks: unit.options.overflow_checks,
        load_barrier: unit.options.load_barrier,
        debug: unit.options.debug,
        ..Options::default()
    };
    match generate(&unit, &opts) {
        Ok(o) => match std::fs::write(output, o) {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("{NAME}: cannot write {output}: {e}");
                ExitCode::from(70)
            }
        },
        Err(d) => {
            for d in d.into_all() {
                println!("{}", unit.sources.json(&d));
            }
            ExitCode::from(1)
        }
    }
}

#[cfg(llvm)]
fn generate(
    unit: &nabic_mirfile::Unit,
    opts: &Options,
) -> Result<Vec<u8>, nabic_diagnostic::NabiDiagnostic> {
    let m = &unit.module;
    if let Some(why) = nabic_codegen_native::unsupported(m) {
        return Err(nabic_diagnostic::NabiDiagnostic::error(
            nabic_diagnostic::Code::UNSUPPORTED,
            nabic_diagnostic::Span::DUMMY,
            why,
        ));
    }
    let lowered = nabic_codegen_native::foreign::lower_unit(m, opts, &unit.sources, &unit.plan, 0)?;
    target::object(
        &m.target,
        &lowered,
        &unit.name,
        &unit.options.opt_level,
        &unit.sources,
    )
}

/// Built without LLVM (`build.rs` found none): every unit is an internal
/// error that says so.
#[cfg(not(llvm))]
fn generate(
    _: &nabic_mirfile::Unit,
    _: &Options,
) -> Result<Vec<u8>, nabic_diagnostic::NabiDiagnostic> {
    Err(nabic_diagnostic::NabiDiagnostic::error(
        nabic_diagnostic::Code::INTERNAL,
        nabic_diagnostic::Span::DUMMY,
        format!("{NAME} was built without LLVM (scripts/dist/llvm.sh builds the one it links)"),
    ))
}
