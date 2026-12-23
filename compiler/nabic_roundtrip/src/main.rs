//! `nabic-codegen-roundtrip`: a code generator component that reads a
//! unit's `.nabimir` and compiles it with nabic's own backend. Tests only:
//! an object it writes is the one nabic writes in process exactly when
//! the file holds everything the unit's code depends on.
//!
//! The component interface (spec 8.11.13): `<unit>.nabimir -o <unit>.o`,
//! diagnostics as JSON lines on stdout, exit 0 / 1 / 2 / 70, and
//! `--version`.
//!
//! `NABIC_ROUNDTRIP_PERTURB=<from>=<to>` (as long as each other) makes it
//! a wrong code generator: every `<from>` in an object it writes, a string
//! constant's bytes say, becomes `<to>`, so a test can see a divergence
//! from nabic's own objects caught (`nabi test --cross-check`). Its
//! `--version` says so, which keys every unit it compiles apart.

use nabic_codegen_native::{OptLevel, Options};
use std::process::ExitCode;

const NAME: &str = "nabic-codegen-roundtrip";

/// The test-only switch that perturbs the objects.
const PERTURB: &str = "NABIC_ROUNDTRIP_PERTURB";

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
            if let Some(p) = std::env::var_os(PERTURB) {
                println!("perturb: {}", p.to_string_lossy());
            }
            ExitCode::SUCCESS
        }
        [input, o, output] if o == "-o" => compile(input, output),
        _ => {
            eprintln!("usage: {NAME} <unit>.nabimir -o <unit>.o");
            ExitCode::from(2)
        }
    }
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
    let m = &unit.module;
    let done = match nabic_codegen_native::unsupported(m) {
        Some(why) => Err(nabic_diagnostic::NabiDiagnostic::error(
            nabic_diagnostic::Code::UNSUPPORTED,
            nabic_diagnostic::Span::DUMMY,
            why,
        )),
        None => nabic_codegen_native::compile_unit(m, &opts, &unit.sources, &unit.plan, 0),
    };
    let perturb = match perturbation() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("{NAME}: {e}");
            return ExitCode::from(2);
        }
    };
    match done {
        Ok(mut o) => {
            if let Some((from, to)) = &perturb {
                replace(&mut o.object, from, to);
            }
            match std::fs::write(output, o.object) {
                Ok(()) => ExitCode::SUCCESS,
                Err(e) => {
                    eprintln!("{NAME}: cannot write {output}: {e}");
                    ExitCode::from(70)
                }
            }
        }
        Err(d) => {
            for d in d.into_all() {
                println!("{}", unit.sources.json(&d));
            }
            ExitCode::from(1)
        }
    }
}

/// What a perturbed object's bytes `from` become: `to`.
type Perturb = (Vec<u8>, Vec<u8>);

/// `NABIC_ROUNDTRIP_PERTURB`'s `<from>` and `<to>`, if it is set.
fn perturbation() -> Result<Option<Perturb>, String> {
    let Some(v) = std::env::var_os(PERTURB) else {
        return Ok(None);
    };
    let v = v.to_string_lossy();
    match v.split_once('=') {
        Some((f, t)) if !f.is_empty() && f.len() == t.len() => {
            Ok(Some((f.as_bytes().to_vec(), t.as_bytes().to_vec())))
        }
        _ => Err(format!(
            "{PERTURB} takes `<from>=<to>`, as long as each other, not `{v}`"
        )),
    }
}

/// Every `from` in `bytes` made `to`, of the same length.
fn replace(bytes: &mut [u8], from: &[u8], to: &[u8]) {
    let mut i = 0;
    while i + from.len() <= bytes.len() {
        if bytes[i..].starts_with(from) {
            bytes[i..i + from.len()].copy_from_slice(to);
            i += from.len();
        } else {
            i += 1;
        }
    }
}
