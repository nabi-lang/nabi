//! Differential fuzzing of the optimizer and back end: random well-typed
//! programs (`program.rs`) built at `-O0` and at each of `NABI_FUZZ_OPTS`
//! (default `-O2` and one of `-O1`, `-O3`, `-Os` and `-O2 -g` in turn):
//! exit status, stdout and stderr must agree.

use crate::common::{Env, NABIC, output_within};
use std::path::Path;
use std::process::Command;
use std::time::Duration;

/// One build and run: `(exit, stdout, stderr)`, or why it failed.
type Run = Result<(Option<i32>, String, String), String>;

const LIMIT: Duration = Duration::from_secs(120);

fn build_run(env: &Env, dir: &Path, opt: &str, src: &str) -> Run {
    let tag: String = opt.chars().filter(char::is_ascii_alphanumeric).collect();
    // One name at every level, given relative: panic locations name the
    // file as the command line does.
    let dir = dir.join(&tag);
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let file = dir.join("p.nabi");
    let exe = dir.join("p");
    std::fs::write(&file, src).map_err(|e| e.to_string())?;
    let mut c = Command::new(NABIC);
    c.current_dir(&dir)
        .args(["-q", "--color=never", "build", "p.nabi"])
        .args(["--bootstrap"])
        .arg(&env.bootstrap)
        .arg("--bootstrap")
        .arg(env.workspace.join("library/std/src/lib.nabi"))
        .arg("--bootstrap")
        .arg(env.workspace.join("library/bare/src/lib.nabi"))
        .arg("--nabir")
        .arg(&env.nabir)
        .args(opt.split_whitespace())
        .arg("--target-dir")
        .arg(dir.join("target"))
        .arg("-o")
        .arg(&exe);
    let b = output_within(&mut c, LIMIT)?;
    if !b.status.success() {
        let err = String::from_utf8_lossy(&b.stderr);
        let first = err
            .lines()
            .find(|l| l.contains("error"))
            .unwrap_or("")
            .to_owned();
        return Err(format!("build: {}", crate::fuzz::mask(&first)));
    }
    let r = output_within(&mut Command::new(&exe), LIMIT)?;
    Ok((
        r.status.code(),
        String::from_utf8_lossy(&r.stdout).into_owned(),
        String::from_utf8_lossy(&r.stderr).into_owned(),
    ))
}

const TURNS: [&str; 4] = ["-O1", "-O3", "-Os", "-O2 -g"];

/// The levels compared against `-O0`: for program `i`, or all of them.
pub fn levels(i: Option<usize>) -> Vec<String> {
    let set = std::env::var("NABI_FUZZ_OPTS").unwrap_or_default();
    if !set.trim().is_empty() {
        return set.split(',').map(|x| x.trim().to_owned()).collect();
    }
    let turns = match i {
        Some(i) => &TURNS[i % TURNS.len()..=i % TURNS.len()],
        None => &TURNS[..],
    };
    std::iter::once("-O2")
        .chain(turns.iter().copied())
        .map(str::to_owned)
        .collect()
}

/// `Err(signature)` when a level disagrees with `-O0`, or a build fails
/// at one level only or without a diagnostic; `Ok(Some(error))` for a
/// program the checker rejects.
pub fn compare(
    env: &Env,
    dir: &Path,
    src: &str,
    levels: &[String],
) -> Result<Option<String>, String> {
    let base = match build_run(env, dir, "-O0", src) {
        Err(e) if e.starts_with("build: error[E") => return Ok(Some(e)),
        Err(e) => return Err(format!("-O0 {e}")),
        Ok(r) => r,
    };
    for opt in levels {
        let other = build_run(env, dir, opt, src).map_err(|e| format!("{opt} {e}"))?;
        if base.0 != other.0 {
            return Err(format!("{opt}: exit {:?}, -O0 exit {:?}", other.0, base.0));
        }
        for (what, a, b) in [("stdout", &base.1, &other.1), ("stderr", &base.2, &other.2)] {
            if a != b {
                return Err(format!("{opt}: {what} differs from -O0"));
            }
        }
    }
    Ok(None)
}
