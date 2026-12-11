//! The `nabi bench` runner.
//!
//! Each benchmark runs in its own process with inherited stdout, so the
//! library builds a `core::bench::Bench` from the arguments and the
//! measured code prints itself: calibration, sampling, statistics and
//! formatting all live in the library. This runner only selects the
//! benchmarks, passes the sampling options, the output form and the name
//! width, and reports which ran. Its own lines go to `out`. For `format
//! json` it reads each child's stdout instead: the `#nabibench` line
//! becomes a record, and the rest goes to `out` with the runner's lines.

use crate::baseline::{self, Baseline, Change, Stats};
use crate::{command, count, ms, re_match, record};
use nabic_core::term::{self, Role, Stream};
use nabic_diagnostic::Json;
use std::fmt::Write as _;
use std::io::Write;
use std::path::Path;
use std::process::{ExitStatus, Stdio};
use std::time::Instant;

/// A benchmark process's exit code when it never called `b.iter`.
const MEASURED_NOTHING: i32 = 3;

pub struct Options<'a> {
    pub filter: Option<&'a str>,
    /// Calls per sample; `None`: the library calibrates (passed as 0).
    pub iters: Option<u64>,
    pub samples: u64,
    /// `--format=nabibench`: `#nabibench` lines instead of the human ones.
    pub nabibench: bool,
    /// What runs the executable (a non-host target's); empty: itself.
    pub runner: &'a [String],
}

/// Run `benches` from `exe`, each in its own process with inherited stdout
/// so the library prints directly; whether all ran. The runner's own lines
/// go to `out`.
pub fn run(exe: &Path, benches: &[String], opts: &Options<'_>, out: &mut dyn Write) -> bool {
    run_to(exe, benches, opts, out, None)
}

/// [`run`]; with `records`, a `format json` record per benchmark and a
/// summary go there, and everything else the children print goes to
/// `out`.
pub fn run_to(
    exe: &Path,
    benches: &[String],
    opts: &Options<'_>,
    out: &mut dyn Write,
    records: Option<&mut (dyn Write + '_)>,
) -> bool {
    run_compare(exe, benches, opts, out, records, None)
}

/// A `--baseline` / `--save-baseline` run: what it compares with and
/// what it measured.
pub struct Compare<'a> {
    /// The harness's unit, which keys its results.
    pub unit: String,
    /// `--baseline`'s results.
    pub against: Option<&'a Baseline>,
    /// `--noise-threshold`, in percent.
    pub noise: f64,
    /// This run's results.
    pub measured: Baseline,
}

/// [`run_to`]; with `cmp`, each result is kept there and compared with
/// its baseline. The library then prints the `#nabibench` line, which
/// this reads, and the human line is this runner's.
pub fn run_compare(
    exe: &Path,
    benches: &[String],
    opts: &Options<'_>,
    out: &mut dyn Write,
    mut records: Option<&mut (dyn Write + '_)>,
    mut cmp: Option<&mut Compare<'_>>,
) -> bool {
    let started = Instant::now();
    let selected: Vec<&String> = benches
        .iter()
        .filter(|b| opts.filter.is_none_or(|f| re_match(f, b)))
        .collect();
    let width = selected.iter().map(|b| b.len()).max().unwrap_or(0);
    let _ = writeln!(
        out,
        "\nbenchmarking {} bench{}",
        selected.len(),
        if selected.len() == 1 { "" } else { "es" }
    );
    let iters = opts.iters.unwrap_or(0).to_string();
    let samples = opts.samples.to_string();
    let width_s = width.to_string();
    let machine = opts.nabibench || records.is_some() || cmp.is_some();
    // Where `out` goes, for its colour.
    let stream = if records.is_some() {
        Stream::Stderr
    } else {
        Stream::Stdout
    };
    let mut failed = 0usize;
    let mut idle = 0usize;
    for name in &selected {
        // The child inherits stdout; flush ours so lines stay in order.
        let _ = out.flush();
        let t = Instant::now();
        let mut c = command(opts.runner, exe);
        nabic_core::strip_handoffs(&mut c);
        c.args([
            name.as_str(),
            iters.as_str(),
            samples.as_str(),
            if machine { "0" } else { "1" },
            width_s.as_str(),
        ]);
        let mut line = None;
        let status = if records.is_some() || cmp.is_some() {
            c.stdout(Stdio::piped())
                .stderr(Stdio::inherit())
                .output()
                .map(|o| {
                    line = protocol(&String::from_utf8_lossy(&o.stdout), out);
                    o.status
                })
        } else {
            c.status()
        };
        let change = if let (Some(cmp), Some((raw, stats)), Ok(true)) = (
            cmp.as_deref_mut(),
            line.as_ref(),
            status.as_ref().map(ExitStatus::success),
        ) {
            let now = Stats {
                median_ns: stat(stats, "median_ns"),
                mad_ns: stat(stats, "mad_ns"),
            };
            let key = (cmp.unit.clone(), (*name).clone());
            let then = cmp.against.map(|b| b.stats.get(&key).copied());
            let ch = then.map(|t| baseline::compare(now, t, cmp.noise));
            cmp.measured.stats.insert(key, now);
            if records.is_none() {
                if opts.nabibench {
                    let _ = writeln!(out, "{raw}");
                    if let Some(ch) = ch {
                        let _ = writeln!(out, "  {name:<width$}  {}", ch.shown());
                    }
                } else {
                    let _ = writeln!(out, "{}", human(name, width, stats, ch));
                }
            }
            ch
        } else {
            None
        };
        let result = match status {
            Ok(s) if s.success() => "ok",
            Ok(s) if s.code() == Some(MEASURED_NOTHING) => {
                idle += 1;
                let _ = writeln!(
                    out,
                    "  {name:<width$}  {} measured nothing: time the code with `b.iter(|| ..)`",
                    term::label(stream, Role::Warning)
                );
                "ignored"
            }
            Ok(s) => {
                failed += 1;
                let _ = writeln!(out, "  {name:<width$}  FAILED ({})", how(s));
                "failed"
            }
            Err(e) => {
                failed += 1;
                let _ = writeln!(out, "  {name:<width$}  FAILED ({e})");
                "failed"
            }
        };
        if let Some(rec) = records.as_deref_mut() {
            let mut fields = vec![
                ("name", Json::str(*name)),
                ("result", Json::str(result)),
                ("ms", ms(t.elapsed())),
            ];
            if result == "ok" {
                let stats = line.iter().flat_map(|(_, s)| s);
                fields.extend(stats.map(|(k, v)| (*k, Json::num(*v))));
                if let Some(ch) = change {
                    fields.push(("change", Json::str(ch.word())));
                    if let Some(p) = ch.pct() {
                        fields.push(("change_pct", Json::num((p * 100.0).round() / 100.0)));
                    }
                }
            }
            record(rec, "case", "bench", fields);
        }
    }
    let idle_s = if idle > 0 {
        format!("{idle} measured nothing; ")
    } else {
        String::new()
    };
    let ran = selected.len() - failed - idle;
    let filtered_out = benches.len() - selected.len();
    let _ = writeln!(
        out,
        "\nbench result: {}. {ran} run; {failed} failed; {idle_s}{filtered_out} filtered out; \
         finished in {:.2}s\n",
        if failed == 0 { "ok" } else { "FAILED" },
        started.elapsed().as_secs_f64()
    );
    if let Some(rec) = records {
        let result = if failed == 0 { "ok" } else { "failed" };
        record(
            rec,
            "summary",
            "bench",
            vec![
                ("result", Json::str(result)),
                ("run", count(ran)),
                ("failed", count(failed)),
                ("ignored", count(idle)),
                ("filtered_out", count(filtered_out)),
                ("ms", ms(started.elapsed())),
            ],
        );
    }
    failed == 0
}

fn how(s: ExitStatus) -> String {
    s.code()
        .map_or_else(|| "signal".to_owned(), |c| format!("exit {c}"))
}

/// The `#nabibench` fields a record carries; `name` comes from the runner.
const STATS: [&str; 7] = [
    "median_ns",
    "mad_ns",
    "samples",
    "outliers",
    "gc",
    "bytes",
    "items",
];

/// A child's last `#nabibench` line and its statistics; every other line
/// goes to `out`.
fn protocol(stdout: &str, out: &mut dyn Write) -> Option<(String, Vec<(&'static str, f64)>)> {
    let lines: Vec<&str> = stdout.lines().collect();
    let last = lines.iter().rposition(|l| l.starts_with("#nabibench "));
    for (i, l) in lines.iter().enumerate() {
        if Some(i) != last {
            let _ = writeln!(out, "{l}");
        }
    }
    let line = lines[last?];
    let mut stats = Vec::new();
    for pair in line.split_whitespace().skip(1) {
        let Some((k, v)) = pair.split_once('=') else {
            continue;
        };
        if let (Some(k), Ok(v)) = (STATS.iter().find(|s| **s == k), v.parse::<f64>()) {
            stats.push((*k, v));
        }
    }
    Some((line.to_owned(), stats))
}

fn stat(stats: &[(&str, f64)], key: &str) -> f64 {
    stats
        .iter()
        .find(|(k, _)| *k == key)
        .map_or(0.0, |(_, v)| *v)
}

/// The library's human line (`core::bench`'s `print_human`), and the
/// change from the baseline.
fn human(name: &str, width: usize, stats: &[(&str, f64)], change: Option<Change>) -> String {
    /// A time in a unit that reads naturally.
    fn unit(ns: f64) -> (f64, &'static str) {
        match ns {
            n if n < 1e3 => (n, "ns"),
            n if n < 1e6 => (n / 1e3, "us"),
            n if n < 1e9 => (n / 1e6, "ms"),
            n => (n / 1e9, "s"),
        }
    }
    let median = stat(stats, "median_ns");
    let (mv, mu) = unit(median);
    let (dv, du) = unit(stat(stats, "mad_ns"));
    let mut line = format!("  {name:<width$}  {mv:>9.2} {mu} +/- {dv:.2} {du}");
    let (bytes, items) = (stat(stats, "bytes"), stat(stats, "items"));
    if bytes > 0.0 {
        let per_s = bytes / (median / 1e9);
        let _ = write!(line, "   {:.0} MiB/s", per_s / 1_048_576.0);
    } else if items > 0.0 {
        let per_s = items / (median / 1e9);
        let _ = write!(line, "   {:.1} Melem/s", per_s / 1e6);
    }
    let (outliers, gc) = (stat(stats, "outliers"), stat(stats, "gc"));
    if outliers > 0.0 || gc > 0.0 {
        let _ = write!(line, "   [{outliers} outliers, {gc} gc]");
    }
    if let Some(ch) = change {
        let _ = write!(line, "   {}", ch.shown());
    }
    line
}
