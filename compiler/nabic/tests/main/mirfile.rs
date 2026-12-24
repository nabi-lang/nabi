//! The nabi-mir file a separately installed code generator reads
//! (`nabic_mirfile`, `-C codegen-backend`) holds everything a unit's code
//! depends on: for corpus cases on every object format, each unit's object
//! made from its file read back is the object nabic makes in process, and
//! the file read back writes the same bytes again. Then a few cases built
//! end to end through `nabic-codegen-roundtrip` (`compiler/nabic_roundtrip`)
//! run as they do natively, and mixed with the native code generator
//! (`-C codegen-backend-mix`) link the native program.

use crate::common::*;
use nabic_interface::{BuildOptions, Session};
use std::path::PathBuf;
use std::process::Command;

/// The targets whose objects are compared: every object format and
/// instruction set the native backend writes.
const TARGETS: [&str; 14] = [
    "x86_64-unknown-linux-gnu",
    "aarch64-unknown-linux-gnu",
    "aarch64-apple-darwin",
    "x86_64-pc-windows-msvc",
    "aarch64-pc-windows-msvc",
    "i686-unknown-linux-gnu",
    "i686-pc-windows-msvc",
    "armv7-unknown-linux-gnueabihf",
    "wasm32-wasip2",
    "wasm32-wasip1-threads",
    "wasm32-unknown-unknown",
    "riscv64gc-unknown-linux-gnu",
    "powerpc64le-unknown-linux-gnu",
    "s390x-unknown-linux-gnu",
];

/// Cases compared on every target: coroutines, atomics, statics, C
/// declarations, unions and sums, `any` values, byte strings.
const ON_ALL: [&str; 7] = [
    "async_cancel_cleanup",
    "std_205_cmp_examples",
    "extern_static",
    "gc_live_objects",
    "local_heap_values",
    "107_5_byte_strings",
    "float_basic",
];

/// Cases per target besides `ON_ALL`, spread over the corpus.
const PER_TARGET: usize = 10;

/// The single-file cases that build and run anywhere.
fn cases() -> Vec<PathBuf> {
    let dir = workspace().join("tests/cases");
    let mut out: Vec<PathBuf> = std::fs::read_dir(&dir)
        .unwrap()
        .filter_map(|e| Some(e.ok()?.path()))
        .filter(|p| p.extension().is_some_and(|x| x == "nabi"))
        .filter(|p| {
            let s = std::fs::read_to_string(p).unwrap_or_default();
            parse_expect_exit(&s).is_some()
                && [
                    "needs:",
                    "only-target:",
                    "skip-target",
                    "nabic-arg:",
                    "wasm-plug:",
                ]
                .iter()
                .all(|d| directive(&s, d).is_none())
        })
        .collect();
    out.sort();
    out
}

/// One comparison: a case, a target, an `-O` level, `-g`.
struct Job {
    case: PathBuf,
    target: &'static str,
    opt: &'static str,
    debug: bool,
}

fn jobs() -> Vec<Job> {
    let all = cases();
    let mut jobs = Vec::new();
    let step = (all.len() / (PER_TARGET * TARGETS.len())).max(1);
    for (t, target) in TARGETS.iter().enumerate() {
        let picked = all
            .iter()
            .skip(t * PER_TARGET * step)
            .step_by(step)
            .take(PER_TARGET);
        for (k, case) in picked.enumerate() {
            jobs.push(Job {
                case: case.clone(),
                target,
                opt: if k % 2 == 0 { "0" } else { "2" },
                debug: k % 3 == 0,
            });
        }
        for name in ON_ALL {
            let case = all
                .iter()
                .find(|p| p.file_stem().is_some_and(|s| s == name))
                .unwrap_or_else(|| panic!("no case {name}"));
            jobs.push(Job {
                case: case.clone(),
                target,
                opt: "2",
                debug: true,
            });
        }
    }
    jobs
}

/// The units compared, or why none could be (the case does not build
/// for the target); an `Err` from the comparison is a failure.
fn compare(env: &Env, job: &Job) -> Result<Option<usize>, String> {
    let spec = nabic_interface::TargetSpec::builtin(job.target).expect("a built-in target");
    let mut session = Session::new();
    for tier in ["core", "std", "bare"] {
        session.add_bootstrap_file(env.workspace.join(format!("library/{tier}/src/lib.nabi")));
    }
    if job.opt == "0" {
        session.add_cfg("debug_assertions".to_owned());
    }
    session.set_target(&spec);
    let r = session.compile_file(&job.case);
    let Some(module) = r.modules.first().filter(|_| r.errors.is_empty()) else {
        return Ok(None);
    };
    let opts = BuildOptions {
        opt_level: job.opt.to_owned(),
        debug: job.debug,
        ..BuildOptions::default()
    };
    let mir = nabic_driver::codegen::mir(module, &opts);
    let sources = &r.source_map;
    if nabic_codegen_native::unsupported(&mir).is_some() {
        return Ok(None);
    }
    let plan = nabic_codegen::units::plan(
        &mir,
        &nabic_codegen::units::PlanOptions {
            salt: "mirfile",
            debug: job.debug,
            sources,
        },
    );
    let native = nabic_codegen_native::Options {
        opt_level: nabic_codegen_native::OptLevel::parse(job.opt).unwrap(),
        overflow_checks: opts.overflow_checks,
        debug: job.debug,
        ..nabic_codegen_native::Options::default()
    };
    let options = nabic_mirfile::Options {
        opt_level: job.opt.to_owned(),
        overflow_checks: opts.overflow_checks,
        load_barrier: false,
        debug: job.debug,
    };
    let mut compared = 0;
    for (i, u) in plan.units.iter().enumerate().filter(|(_, u)| !u.glue) {
        let at = |what: &str| format!("unit `{}`: {what}", u.name);
        let want = nabic_codegen_native::compile_unit(&mir, &native, sources, &plan, i)
            .map_err(|d| at(&format!("in process: {}", d.message)))?
            .object;
        let input = nabic_mirfile::Input {
            module: &mir,
            plan: &plan,
            unit: i,
            options: &options,
            sources,
            producer: "nabic test",
        };
        let file = nabic_mirfile::write(&input).map_err(|e| at(&e))?;
        let back = nabic_mirfile::read(&file).map_err(|e| at(&e.to_string()))?;
        if back.options != options || back.name != u.name {
            return Err(at("the options or name read back differ"));
        }
        let again = nabic_mirfile::write(&nabic_mirfile::Input {
            module: &back.module,
            plan: &back.plan,
            unit: 0,
            options: &back.options,
            sources: &back.sources,
            producer: &back.producer,
        })
        .map_err(|e| at(&e))?;
        if again != file {
            return Err(at("the file read back writes other bytes"));
        }
        let got =
            nabic_codegen_native::compile_unit(&back.module, &native, &back.sources, &back.plan, 0)
                .map_err(|d| at(&format!("from the file: {}", d.message)))?
                .object;
        if got != want {
            let first = got.iter().zip(&want).position(|(a, b)| a != b);
            return Err(at(&format!(
                "the object from the file differs ({} bytes, in process {}; first at {first:?})",
                got.len(),
                want.len()
            )));
        }
        compared += 1;
    }
    Ok(Some(compared))
}

#[test]
fn units_compile_alike_from_their_file() {
    let env = setup();
    let jobs = jobs();
    let results = par_map(
        &jobs,
        |j| format!("{} {}", j.target, j.case.display()),
        |j| {
            // The front end and codegen recurse deeply, as on nabic's
            // compile thread.
            std::thread::scope(|s| {
                std::thread::Builder::new()
                    .stack_size(256 << 20)
                    .spawn_scoped(s, || compare(&env, j))
                    .expect("spawn")
                    .join()
                    .unwrap_or_else(|_| Err("panicked".to_owned()))
            })
        },
    );
    let mut failures = Vec::new();
    let mut per_target = std::collections::BTreeMap::<&str, usize>::new();
    for (j, r) in jobs.iter().zip(results) {
        match r {
            Ok(n) => *per_target.entry(j.target).or_default() += n.unwrap_or(0),
            Err(e) => failures.push(format!(
                "{} -O{}{} on {}: {e}",
                j.case.display(),
                j.opt,
                if j.debug { " -g" } else { "" },
                j.target
            )),
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
    println!("units compared: {per_target:?}");
    for t in TARGETS {
        assert!(
            per_target.get(t).copied().unwrap_or(0) > 0,
            "no unit compared on {t}"
        );
    }
}

#[test]
fn cases_run_through_a_component() {
    if test_target().is_some() {
        return;
    }
    let env = setup();
    let exe = roundtrip_component(&env);
    let v = Command::new(&exe).arg("--version").output().unwrap();
    assert_eq!(
        text(&v.stdout),
        format!(
            "nabic-codegen-roundtrip {}\nmir: {}\n",
            env!("CARGO_PKG_VERSION"),
            nabic_mirfile::version()
        )
    );
    let dir = scratch("roundtrip");
    let cases: Vec<PathBuf> = ON_ALL
        .iter()
        .map(|n| workspace().join(format!("tests/cases/{n}.nabi")))
        .collect();
    let results = par_map(
        &cases,
        |c| c.display().to_string(),
        |case| -> Result<(), String> {
            let source = std::fs::read_to_string(case).unwrap();
            if skipped_on_target(&source) {
                return Ok(());
            }
            let name = case.file_stem().unwrap().to_string_lossy().into_owned();
            let out = dir.join(exe_name(&name));
            for opt in ["-O0", "-O2"] {
                let b = Command::new(NABIC)
                    .current_dir(&env.workspace)
                    .args(["build", "-q", opt, "-C", "codegen-backend=roundtrip"])
                    .arg(case)
                    .arg("--bootstrap")
                    .arg(&env.bootstrap)
                    .arg("--bootstrap")
                    .arg(env.workspace.join("library/std/src/lib.nabi"))
                    .arg("--bootstrap")
                    .arg(env.workspace.join("library/bare/src/lib.nabi"))
                    .arg("--nabir")
                    .arg(&env.nabir)
                    .arg("-o")
                    .arg(&out)
                    .output()
                    .unwrap();
                if !b.status.success() {
                    return Err(format!("{name} {opt}: {}", text(&b.stderr)));
                }
                let r = run_command(&out).output().unwrap();
                let want = parse_expect_exit(&source).unwrap();
                let got = r.status.code().unwrap_or(-1);
                if !exit_matches(got, want) {
                    return Err(format!("{name} {opt}: exit {got}, want {want}"));
                }
                if let Some(s) = parse_expect_stdout(&source)
                    && text(&r.stdout).trim_end() != s.trim_end()
                {
                    return Err(format!("{name} {opt}: stdout {:?}", text(&r.stdout)));
                }
            }
            Ok(())
        },
    );
    let failures: Vec<String> = results.into_iter().filter_map(Result::err).collect();
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// `-C codegen-backend-mix=roundtrip`: about half the units through the
/// component, whose objects are the native ones, so the program is the
/// native build's byte for byte. A pure build's units are not reused, a
/// second mixed build's are.
#[test]
fn a_mixed_build_is_the_native_build() {
    if test_target().is_some() {
        return;
    }
    let env = setup();
    roundtrip_component(&env);
    let dir = scratch("mix");
    let (mut by, mut native) = (0, 0);
    for name in ON_ALL {
        let case = workspace().join(format!("tests/cases/{name}.nabi"));
        if skipped_on_target(&std::fs::read_to_string(&case).unwrap()) {
            continue;
        }
        for opt in ["-O0", "-O2"] {
            // The same output, so the program's own paths agree.
            let target = dir.join(format!("{name}{opt}"));
            let out = target.join(exe_name(name));
            let build = |mix: bool| {
                let o = Command::new(NABIC)
                    .current_dir(&env.workspace)
                    .env("NABI_FN_CACHE", "0")
                    .args(["build", "-vv", opt])
                    .args(if mix { MIX } else { &[] })
                    .arg(&case)
                    .arg("--bootstrap")
                    .arg(&env.bootstrap)
                    .arg("--bootstrap")
                    .arg(env.workspace.join("library/std/src/lib.nabi"))
                    .arg("--bootstrap")
                    .arg(env.workspace.join("library/bare/src/lib.nabi"))
                    .arg("--nabir")
                    .arg(&env.nabir)
                    .arg("--target-dir")
                    .arg(&target)
                    .arg("-o")
                    .arg(&out)
                    .output()
                    .unwrap();
                assert_exit(&o, 0);
                let log = text(&o.stderr);
                let units: Vec<String> = log
                    .lines()
                    .filter_map(|l| Some(l.split_once("Compiled unit ")?.1.to_owned()))
                    .collect();
                (std::fs::read(&out).unwrap(), units)
            };
            let (pure, all) = build(false);
            let (mixed, units) = build(true);
            assert!(pure == mixed, "{name} {opt}: the mixed build differs");
            assert_eq!(units.len(), all.len(), "{name} {opt}: {units:?}");
            for u in units.iter().filter(|u| !u.starts_with("<glue>")) {
                if u.ends_with(" by roundtrip") {
                    by += 1;
                } else {
                    native += 1;
                }
            }
            let (again, units) = build(true);
            assert!(
                again == mixed && units.is_empty(),
                "{name} {opt}: {units:?}"
            );
        }
    }
    assert!(
        by > 0 && native > 0,
        "{by} units by roundtrip, {native} native"
    );
}

/// A mixed build's options (`a_mixed_build_is_the_native_build`).
const MIX: &[&str] = &["-C", "codegen-backend-mix=roundtrip"];

#[test]
fn mix_options_say_what_to_write() {
    let src = scratch("mixopts").join("a.nabi");
    put(&src, "fn main() {}\n").unwrap();
    for (args, want) in [
        (
            &["-C", "codegen-backend-mix=native"][..],
            "`-C codegen-backend-mix=native` mixes nabic's own code generator with itself",
        ),
        (
            &["-C", "codegen-backend-mix=nonesuch"][..],
            "codegen backend `nonesuch` is not installed",
        ),
        (
            &["-C", "codegen-backend=x", "-C", "codegen-backend-mix=y"][..],
            "give one of `-C codegen-backend` and `-C codegen-backend-mix`",
        ),
    ] {
        let out = Command::new(NABIC)
            .arg("build")
            .args(args)
            .arg(&src)
            .output()
            .unwrap();
        assert_exit(&out, 2);
        assert!(text(&out.stderr).contains(want), "{}", text(&out.stderr));
    }
}

#[test]
fn a_missing_backend_says_what_to_install() {
    let src = scratch("nobackend").join("a.nabi");
    put(&src, "fn main() {}\n").unwrap();
    let out = Command::new(NABIC)
        .args(["build", "-C", "codegen-backend=nonesuch"])
        .arg(&src)
        .output()
        .unwrap();
    assert_exit(&out, 2);
    assert!(
        text(&out.stderr).contains(
            "codegen backend `nonesuch` is not installed; run `nabi component add codegen-nonesuch`"
        ),
        "{}",
        text(&out.stderr)
    );
}
