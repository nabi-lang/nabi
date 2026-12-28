//! `nabi test --cross-check=<backend>`: the harness built twice, by
//! nabic's own code generator and by another (`-C codegen-backend`), each
//! case run from both builds and every difference a failure.
//!
//! Two runs of a case agree when they end alike (passed; failed with the
//! same exit status, signal or reason; ignored; timed out) and print the
//! same bytes to stdout and to stderr, each stream on its own. Only what
//! two correct builds legitimately differ in is set aside:
//!
//! - each executable's own path reads `<exe>`: the builds live in
//!   different directories;
//! - neither run gets `NABI_BACKTRACE`: a backtrace's frames follow the
//!   inlining and layout each code generator chose;
//! - the output of two runs that both timed out is not compared: each was
//!   cut where the kill found it.
//!
//! Nothing else is: a test printing addresses, times or anything else
//! that varies from run to run diverges here as it would between two runs
//! of one build (leave it out with `--skip`).

use crate::test::{self, Case, End};
use crate::{Manifest, RunOptions, test_threads, test_timeout};
use nabic_core::term::{self, Role, Stream};
use std::io::Write;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, PoisonError};
use std::time::Instant;

/// The code generator every other one is compared with.
pub const NATIVE: &str = "native";

/// Whether `--cross-check` can go with the other runner options, and
/// names a code generator to compare.
///
/// # Errors
/// The first such option.
pub fn conflicts(o: &RunOptions) -> Result<(), String> {
    if o.cross_check.as_deref() == Some(NATIVE) {
        return Err(format!(
            "`--cross-check` takes a code generator to compare with {NATIVE}, not {NATIVE} \
             itself: `--cross-check=llvm`"
        ));
    }
    let (flag, why) = if o.list {
        ("--list", "it runs nothing to compare")
    } else if o.coverage {
        ("--coverage", "it counts one build's lines, not two")
    } else if o.json || o.junit {
        ("--format", "its reports hold one build's runs")
    } else {
        return Ok(());
    };
    Err(format!(
        "give at most one of `--cross-check` and `{flag}`: {why}"
    ))
}

/// One run of a case: how it ended and what it printed.
struct Run {
    end: End,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
}

/// A case's two runs: the native build's, then the other's.
struct Pair<'a> {
    case: &'a Case,
    runs: [Run; 2],
}

/// Run the cases of harness manifests `native` (built by nabic's own code
/// generator) and `other` (by `backend`) from both builds and compare
/// them; the exit code (0: every case passed and the runs agree).
pub fn run(native: &str, other: &str, backend: &str, o: &RunOptions, out: &mut dyn Write) -> i32 {
    let names = [NATIVE, backend];
    let ms = [Manifest::parse(native), Manifest::parse(other)];
    if let Some(why) = ms.iter().find_map(|m| m.no_runner.as_ref()) {
        error(out, why);
        return 1;
    }
    if ms[0].harnesses.len() != ms[1].harnesses.len() {
        error(
            out,
            &format!(
                "the builds diverge: {} test executables from {NATIVE}, {} from {backend}",
                ms[0].harnesses.len(),
                ms[1].harnesses.len()
            ),
        );
        return 1;
    }
    let skip = o.skip.clone();
    let select = test::Options {
        filter: ms[0].filter.as_deref(),
        exact: o.exact,
        skip: &skip,
        ignored: o.ignored,
        threads: test_threads(o),
        show_output: o.show_output,
        timeout: test_timeout(o),
        runs: o.runs.unwrap_or(crate::inputs::RUNS),
        seed: crate::seed(o),
        ..test::Options::default()
    };
    let opts = [
        test::Options {
            runner: &ms[0].runner,
            ..select
        },
        test::Options {
            runner: &ms[1].runner,
            ..select
        },
    ];
    for ((a, ca), (b, cb)) in ms[0].harnesses.iter().zip(&ms[1].harnesses) {
        if let Some(why) = cases_differ(ca, cb, names) {
            error(out, &format!("the builds diverge: {why}"));
            return 1;
        }
        let passed = pairs(
            [a.as_path(), b.as_path()],
            ca,
            &opts,
            names,
            o.show_output,
            out,
        );
        let _ = out.flush();
        // A failing run (the library's, when it is first) ends it.
        if !passed {
            return 1;
        }
    }
    0
}

fn error(out: &mut dyn Write, why: &str) {
    let _ = writeln!(
        out,
        "nabi: {} {why}",
        term::label(Stream::Stderr, Role::Error)
    );
}

/// Where the case lists of one executable's two builds differ, if they do.
fn cases_differ(a: &[Case], b: &[Case], names: [&str; 2]) -> Option<String> {
    if a == b {
        return None;
    }
    let [na, nb] = names;
    for (x, y) in a.iter().zip(b) {
        if x != y {
            return Some(format!(
                "case `{}` from {na} is {x:?} from {nb} {y:?}",
                x.name
            ));
        }
    }
    Some(format!(
        "{} cases from {na}, {} from {nb}",
        a.len(),
        b.len()
    ))
}

/// Run the selected `cases` from both executables `exes` and report;
/// whether every case passed in both and the runs agree.
fn pairs(
    exes: [&Path; 2],
    cases: &[Case],
    opts: &[test::Options<'_>; 2],
    names: [&str; 2],
    show_output: bool,
    out: &mut dyn Write,
) -> bool {
    let started = Instant::now();
    let selected: Vec<&Case> = cases.iter().filter(|c| opts[0].selects(c)).collect();
    let filtered_out = cases.len() - selected.len();
    let _ = writeln!(
        out,
        "\nrunning {} test{}, each built by {} and by {}",
        selected.len(),
        if selected.len() == 1 { "" } else { "s" },
        names[0],
        names[1]
    );
    let next = AtomicUsize::new(0);
    let results: Mutex<Vec<Pair<'_>>> = Mutex::new(Vec::new());
    std::thread::scope(|s| {
        for _ in 0..opts[0].threads.clamp(1, selected.len().max(1)) {
            s.spawn(|| {
                while let Some(&case) = selected.get(next.fetch_add(1, Ordering::Relaxed)) {
                    let runs = [0, 1].map(|i| run_one(exes[i], case, &opts[i]));
                    results
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .push(Pair { case, runs });
                }
            });
        }
    });
    let mut results = results.into_inner().unwrap_or_else(PoisonError::into_inner);
    results.sort_by(|a, b| test::natural(&a.case.name, &b.case.name));

    let mut diverged = Vec::new();
    let mut failed = Vec::new();
    let mut passed = Vec::new();
    let mut ignored = 0;
    for p in &results {
        let diffs = differences(&p.runs, names);
        let shown = if diffs.is_empty() {
            match &p.runs[0].end {
                End::Passed => {
                    passed.push(p);
                    "ok".to_owned()
                }
                End::Ignored(why) => {
                    ignored += 1;
                    if why.is_empty() {
                        "ignored".to_owned()
                    } else {
                        format!("ignored, {why}")
                    }
                }
                End::Failed(_) | End::TimedOut(_) => {
                    failed.push(p);
                    "FAILED".to_owned()
                }
            }
        } else {
            diverged.push((p, diffs));
            "DIVERGED".to_owned()
        };
        let _ = writeln!(out, "test {} ... {shown}", p.case.name);
    }
    if show_output {
        section(out, "successes", &passed);
    }
    section(out, "failures", &failed);
    if !diverged.is_empty() {
        let _ = writeln!(out, "\ndivergences:");
        for (p, diffs) in &diverged {
            let _ = writeln!(out, "\n---- {} ----", p.case.name);
            let width = names[0].len().max(names[1].len()) + 1;
            for (name, r) in names.iter().zip(&p.runs) {
                let _ = writeln!(out, "{:width$}  {}", format!("{name}:"), ending(r));
            }
            for d in diffs {
                let _ = writeln!(out, "{d}");
            }
        }
        let _ = writeln!(out, "\ndivergences:");
        for (p, _) in &diverged {
            let _ = writeln!(out, "    {}", p.case.name);
        }
    }
    let ok = failed.is_empty() && diverged.is_empty();
    let _ = writeln!(
        out,
        "\ntest result: {}. {} passed; {} failed; {ignored} ignored; {} diverged; \
         {filtered_out} filtered out; finished in {:.2}s\n",
        if ok { "ok" } else { "FAILED" },
        passed.len(),
        failed.len(),
        diverged.len(),
        started.elapsed().as_secs_f64()
    );
    ok
}

/// Run `case` from `exe`, stdout and stderr apart, its own path `<exe>`.
fn run_one(exe: &Path, case: &Case, opts: &test::Options<'_>) -> Run {
    if let Some(end) = test::settled(case, opts) {
        return Run {
            end,
            stdout: Vec::new(),
            stderr: Vec::new(),
        };
    }
    let mut c = test::command_for(exe, case, opts);
    c.env_remove("NABI_BACKTRACE");
    let (end, stdout, stderr) = test::run_case(c, exe, case, opts, true);
    let stdout = if case.inputs {
        crate::inputs::plain(&stdout, end != End::Passed, opts)
    } else {
        stdout
    };
    let path = exe.display().to_string();
    let end = match end {
        End::Failed(why) => End::Failed(why.replace(&path, "<exe>")),
        e => e,
    };
    Run {
        end,
        stdout: replace(&stdout, path.as_bytes(), b"<exe>"),
        stderr: replace(&stderr, path.as_bytes(), b"<exe>"),
    }
}

/// `text` with every `from` replaced by `to`.
fn replace(text: &[u8], from: &[u8], to: &[u8]) -> Vec<u8> {
    if from.is_empty() {
        return text.to_vec();
    }
    let mut out = Vec::with_capacity(text.len());
    let mut i = 0;
    while i < text.len() {
        if text[i..].starts_with(from) {
            out.extend_from_slice(to);
            i += from.len();
        } else {
            out.push(text[i]);
            i += 1;
        }
    }
    out
}

/// How a run ended, for the divergences list.
fn ending(r: &Run) -> String {
    let panic = panic_message(&r.stderr).map_or_default(|m| format!(", panicked: {m}"));
    match &r.end {
        End::Passed => "ok".to_owned(),
        End::Ignored(why) if why.is_empty() => "ignored".to_owned(),
        End::Ignored(why) => format!("ignored, {why}"),
        End::Failed(why) if why.is_empty() => format!("FAILED{panic}"),
        End::Failed(why) => format!("FAILED ({why}){panic}"),
        End::TimedOut(t) => format!("FAILED ({}){panic}", test::timed_out(*t)),
    }
}

/// The message of the first panic in `stderr`: the line after
/// `thread '<name>' panicked[ at <at>]:`.
fn panic_message(stderr: &[u8]) -> Option<String> {
    let text = String::from_utf8_lossy(stderr);
    let mut lines = text.lines();
    lines.find(|l| l.starts_with("thread '") && l.contains("' panicked"))?;
    Some(lines.next().unwrap_or_default().to_owned())
}

/// What tells the two runs apart, a line each; none when they agree.
fn differences(runs: &[Run; 2], names: [&str; 2]) -> Vec<String> {
    let [a, b] = runs;
    let mut out = Vec::new();
    let timed_out = |r: &Run| matches!(r.end, End::TimedOut(_));
    if a.end != b.end {
        out.push("they end differently".to_owned());
    }
    if timed_out(a) && timed_out(b) {
        return out;
    }
    for (stream, x, y) in [
        ("stdout", &a.stdout, &b.stdout),
        ("stderr", &a.stderr, &b.stderr),
    ] {
        if x != y {
            out.push(first_difference(stream, x, y, names));
        }
    }
    out
}

/// The first line where `x` and `y`, a stream of the two runs, differ.
fn first_difference(stream: &str, x: &[u8], y: &[u8], names: [&str; 2]) -> String {
    let split = |b: &[u8]| -> Vec<Vec<u8>> {
        b.split_inclusive(|&c| c == b'\n')
            .map(<[u8]>::to_vec)
            .collect()
    };
    let (xs, ys) = (split(x), split(y));
    let at = xs
        .iter()
        .zip(&ys)
        .position(|(l, r)| l != r)
        .unwrap_or_else(|| xs.len().min(ys.len()));
    let show = |l: Option<&Vec<u8>>| {
        l.map_or_else(
            || "(end of output)".to_owned(),
            |l| format!("{:?}", String::from_utf8_lossy(l)),
        )
    };
    let width = names[0].len().max(names[1].len()) + 1;
    format!(
        "{stream} differs at line {}:\n{:width$}  {}\n{:width$}  {}",
        at + 1,
        format!("{}:", names[0]),
        show(xs.get(at)),
        format!("{}:", names[1]),
        show(ys.get(at)),
    )
}

/// The native runs of `rows`, as `nabi test` shows them.
fn section(out: &mut dyn Write, title: &str, rows: &[&Pair<'_>]) {
    if rows.is_empty() {
        return;
    }
    let _ = writeln!(out, "\n{title}:");
    for p in rows {
        let r = &p.runs[0];
        let _ = writeln!(out, "\n---- {} ----", p.case.name);
        let _ = out.write_all(&r.stdout);
        let _ = out.write_all(&r.stderr);
        match &r.end {
            End::Failed(why) if !why.is_empty() => {
                let _ = writeln!(out, "({why})");
            }
            End::TimedOut(t) => {
                let _ = writeln!(out, "({})", test::timed_out(*t));
            }
            _ => {}
        }
    }
    let _ = writeln!(out, "\n{title}:");
    for p in rows {
        let _ = writeln!(out, "    {}", p.case.name);
    }
}

#[cfg(test)]
mod tests {
    use super::{Run, differences, replace};
    use crate::test::End;

    fn run(end: End, stdout: &str, stderr: &str) -> Run {
        Run {
            end,
            stdout: stdout.into(),
            stderr: stderr.into(),
        }
    }

    #[test]
    fn agreeing_runs() {
        let a = run(End::Passed, "1\n2\n", "");
        let b = run(End::Passed, "1\n2\n", "");
        assert_eq!(differences(&[a, b], ["native", "x"]), Vec::<String>::new());
    }

    #[test]
    fn first_differing_line() {
        let a = run(End::Passed, "1\n2\n3\n", "");
        let b = run(End::Passed, "1\n4\n3\n", "");
        assert_eq!(
            differences(&[a, b], ["native", "x"]),
            ["stdout differs at line 2:\nnative:  \"2\\n\"\nx:       \"4\\n\""]
        );
        let a = run(End::Passed, "1\n", "");
        let b = run(End::Failed("exit 3".into()), "1\n2\n", "");
        assert_eq!(
            differences(&[a, b], ["native", "llvm"]),
            [
                "they end differently",
                "stdout differs at line 2:\nnative:  (end of output)\nllvm:    \"2\\n\""
            ]
        );
    }

    #[test]
    fn timed_out_output_is_not_compared() {
        let t = End::TimedOut(std::time::Duration::from_secs(1));
        let a = run(t.clone(), "1\n2\n", "");
        let b = run(t, "1\n", "");
        assert_eq!(differences(&[a, b], ["native", "x"]), Vec::<String>::new());
    }

    #[test]
    fn exe_path_replaced() {
        assert_eq!(
            replace(b"/a/b-test x /a/b-test", b"/a/b-test", b"<exe>"),
            b"<exe> x <exe>"
        );
    }
}
