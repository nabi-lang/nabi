//! Timing-leak check of `core::crypto` (`tests/timing.nabi`): each
//! probe times an operation on two classes of secret input, built at -O2
//! and -O3, and fails above a Welch |t| of `NABI_TIMING_LIMIT` (10, the
//! dudect "definitely not constant time" mark). The `control` probe, an
//! early-exit compare, must exceed it. A probe above the limit is timed
//! again in a fresh run and fails only if it stays above: a shared
//! runner puts a single probe past 10 now and then with unchanged code,
//! while a real leak shows in both runs. A probe of `FIXED` must also be
//! off by `FIXED_SIZE`. On a CPU with AES or SHA-256
//! instructions the AES-GCM, SHA-256, HMAC and PBKDF2 probes run a second
//! time with `NABI_CRYPTO_SOFT=1` (as `soft <probe>`), so the software
//! paths are timed there too. Ignored by default,
//! since timing is noisy on a loaded machine: run with `--ignored` on a
//! quiet host. `NABI_TIMING_SCALE` multiplies the sample counts.

use crate::common::{NABIC, emulated, exe_name, run_command, scratch, setup, test_target, text};
use std::path::Path;
use std::process::Command;

/// The probes that time one fixed input against random ones. AMD Zen 3
/// and 4 run the same instructions up to 0.3% faster or slower for one
/// input than for another, which many samples show as |t| 10 to 40;
/// Apple M6 runs a scalar's zero digits 0.3% faster (|t| 20). The AES
/// key probes: under 0.1% on Zen 3 and 4 for a zero or a random fixed key
/// (|t| up to 17), with the same instructions in the same order.
const FIXED: [&str; 8] = [
    "aes128gcm_seal_key",
    "aes256gcm_seal_key",
    "sha256_data",
    "sha256_hmac_key",
    "blake3_keyed",
    "blake2b_keyed",
    "pbkdf2_sha256",
    "ecdh_p256",
];

/// The difference that is a leak in a `FIXED` probe, in 1/1000 of its
/// time. One branch on each byte of a key costs over 1%, a skipped digit
/// of a scalar 1.5%.
const FIXED_SIZE: f64 = 8.0;

/// What a probe measured.
struct Probe {
    name: String,
    t: f64,
    /// The difference of the means, in 1/1000.
    size: f64,
    line: String,
}

impl Probe {
    fn leaks(&self, limit: f64) -> bool {
        let name = self.name.strip_prefix("soft ").unwrap_or(&self.name);
        self.t > limit && (self.size > FIXED_SIZE || !FIXED.contains(&name))
    }
}

/// The CPU's name, where the system tells it.
fn cpu() -> String {
    std::fs::read_to_string("/proc/cpuinfo")
        .ok()
        .and_then(|s| {
            let l = s.lines().find(|l| l.starts_with("model name"))?;
            Some(l.split_once(": ")?.1.to_owned())
        })
        .unwrap_or_else(|| std::env::consts::ARCH.to_owned())
}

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
            let over: Vec<_> = first.into_iter().filter(|p| p.leaks(limit)).collect();
            if over.is_empty() {
                continue;
            }
            println!(
                "{level}: {} probe(s) above {limit}, timing again",
                over.len()
            );
            let again = measure(&exe, &scale, level, limit, soft).0;
            for p in over {
                let t2 = again.iter().find(|q| q.name == p.name);
                if t2.is_none_or(|q| q.leaks(limit)) {
                    let t2 = t2.map_or(f64::INFINITY, |q| q.t);
                    leaks.push(format!("{level} {}, again {t2:.2}", p.line));
                }
            }
        }
    }
    assert!(probes > 0, "timing.nabi printed no probe");
    assert!(
        leaks.is_empty(),
        "|t| above {limit} on {} (timing depends on secret input, or the machine is busy: rerun alone):\n  {}",
        cpu(),
        leaks.join("\n  ")
    );
}

/// Run the probe program once (`soft`: the AES and SHA-256 probes on
/// the software paths): each probe's name, |t| and output line, and
/// whether the CPU ran some primitive in hardware. Checks the control
/// here, so every run must still see its leak.
fn measure(exe: &Path, scale: &str, level: &str, limit: f64, soft: bool) -> (Vec<Probe>, bool) {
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
        let (name, t, size) = line
            .rsplit_once(" (sink")
            .and_then(|(l, _)| {
                let (l, size) = l.rsplit_once(' ')?;
                let (name, t) = l.rsplit_once(' ')?;
                Some((name, t.parse::<f64>().ok()?, size.parse::<f64>().ok()?))
            })
            .unwrap_or_else(|| panic!("bad probe line {line:?}"));
        if name.strip_prefix("soft ").unwrap_or(name) == "control" {
            assert!(
                t > limit,
                "{level}: the leaky control shows |t| {t}, not above {limit}: the measurement cannot see a leak"
            );
            continue;
        }
        probes.push(Probe {
            name: name.to_owned(),
            t,
            size,
            line: line.to_owned(),
        });
    }
    (probes, hw)
}
