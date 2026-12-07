//! Timing-leak check of `core::crypto` (`tests/timing.nabi`): each
//! probe times an operation on two classes of secret input, built at -O2
//! and -O3, and fails above a Welch |t| of `NABI_TIMING_LIMIT` (10, the
//! dudect "definitely not constant time" mark). The `control` probe, an
//! early-exit compare, must exceed it. A probe above the limit is timed
//! again in a fresh run and fails only if it stays above: a shared
//! runner puts a single probe past 10 now and then with unchanged code,
//! while a real leak shows in both runs. On a CPU with AES or SHA-256
//! instructions the AES-GCM, SHA-256, HMAC and PBKDF2 probes run a second
//! time with `NABI_CRYPTO_SOFT=1` (as `soft <probe>`), so the software
//! paths are timed there too. Ignored by default,
//! since timing is noisy on a loaded machine: run with `--ignored` on a
//! quiet host. `NABI_TIMING_SCALE` multiplies the sample counts.

use crate::common::{NABIC, emulated, exe_name, run_command, scratch, setup, test_target, text};
use std::path::Path;
use std::process::Command;

#[test]
#[ignore = "timing measurement: run alone with --ignored"]
fn crypto_runs_in_constant_time() {
    if test_target().is_some() || emulated() {
        eprintln!("timing: host only, skipped for NABI_TEST_TARGET");
        return;
    }
    let env = setup();
    let limit: f64 = std::env::var("NABI_TIMING_LIMIT")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(10.0);
    let scale = std::env::var("NABI_TIMING_SCALE").unwrap_or_else(|_| "1".into());
    let src = env.workspace.join("tests/timing.nabi");
    let mut leaks = Vec::new();
    let mut probes = 0;
    for level in ["-O2", "-O3"] {
        let dir = scratch(&format!("timing{level}"));
        let exe = dir.join(exe_name("timing"));
        let out = Command::new(NABIC)
            .arg("build")
            .arg(&src)
            .arg("--bootstrap")
            .arg(&env.bootstrap)
            .arg("--bootstrap")
            .arg(env.workspace.join("library/std/src/lib.nabi"))
            .arg("--bootstrap")
            .arg(env.workspace.join("library/bare/src/lib.nabi"))
            .arg("--nabir")
            .arg(&env.nabir)
            .arg(level)
            .arg("--target-dir")
            .arg(dir.join("target"))
            .arg("-o")
            .arg(&exe)
            .output()
            .unwrap();
        assert!(out.status.success(), "build {level}: {}", text(&out.stderr));
        let (first, hw) = measure(&exe, &scale, level, limit, false);
        let mut runs = vec![(false, first)];
        if hw {
            runs.push((true, measure(&exe, &scale, level, limit, true).0));
        }
        for (soft, first) in runs {
            probes += first.len();
            let over: Vec<_> = first.into_iter().filter(|(_, t, _)| *t > limit).collect();
            if over.is_empty() {
                continue;
            }
            println!(
                "{level}: {} probe(s) above {limit}, timing again",
                over.len()
            );
            let again = measure(&exe, &scale, level, limit, soft).0;
            for (name, _, line) in over {
                let t2 = again
                    .iter()
                    .find(|(n, _, _)| *n == name)
                    .map_or(f64::INFINITY, |(_, t, _)| *t);
                if t2 > limit {
                    leaks.push(format!("{level} {line}, again {t2:.2}"));
                }
            }
        }
    }
    assert!(probes > 0, "timing.nabi printed no probe");
    assert!(
        leaks.is_empty(),
        "|t| above {limit} (timing depends on secret input, or the machine is busy: rerun alone):\n  {}",
        leaks.join("\n  ")
    );
}

/// Run the probe program once (`soft`: the AES and SHA-256 probes on
/// the software paths): each probe's name, |t| and output line, and
/// whether the CPU ran some primitive in hardware. Checks the control
/// here, so every run must still see its leak.
fn measure(
    exe: &Path,
    scale: &str,
    level: &str,
    limit: f64,
    soft: bool,
) -> (Vec<(String, f64, String)>, bool) {
    let mut cmd = run_command(exe);
    cmd.arg(format!("scale={scale}"));
    if soft {
        cmd.arg("only=aes,aead,sha256,hmac,pbkdf2")
            .env("NABI_CRYPTO_SOFT", "1");
    }
    let out = cmd.output().unwrap();
    assert!(out.status.success(), "run {level}: {}", text(&out.stderr));
    let mut probes = Vec::new();
    let mut hw = false;
    for line in text(&out.stdout).lines() {
        if let Some(paths) = line.strip_prefix("hardware ") {
            hw = paths != "none";
            continue;
        }
        let line = if soft {
            format!("soft {line}")
        } else {
            line.to_owned()
        };
        let line = line.as_str();
        println!("{level} {line}");
        let (name, t) = line
            .rsplit_once(" (sink")
            .and_then(|(l, _)| l.rsplit_once(' '))
            .and_then(|(n, t)| Some((n, t.parse::<f64>().ok()?)))
            .unwrap_or_else(|| panic!("bad probe line {line:?}"));
        if name.strip_prefix("soft ").unwrap_or(name) == "control" {
            assert!(
                t > limit,
                "{level}: the leaky control shows |t| {t}, not above {limit}: the measurement cannot see a leak"
            );
            continue;
        }
        probes.push((name.to_owned(), t, line.to_owned()));
    }
    (probes, hw)
}
