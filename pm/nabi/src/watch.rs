//! `nabi watch`: run a nabi command, then again after each change to the
//! package's sources, manifest or lock (polled, as `nabi run --watch`
//! does).

use crate::tools::watch::{Kind, TICK, Watcher};
#[allow(clippy::wildcard_imports)]
use crate::*;
use std::io::Write as _;
use std::time::{Duration, Instant};

/// How long the files must stay still after a change before the rerun.
const DEBOUNCE_MS: u64 = 200;

/// `nabi watch [--clear] [--debounce <ms>] [<command> [args..]]`.
pub(crate) fn cmd_watch(g: &Global, args: &[String]) -> Result<i32, String> {
    let (mut clear, mut debounce) = (false, Duration::from_millis(DEBOUNCE_MS));
    // Its own options come first; the command and its arguments follow.
    let mut at = 0;
    while let Some(a) = args.get(at) {
        let (name, inline) = match a.split_once('=') {
            Some((n, v)) if n.starts_with("--") => (n, Some(v.to_owned())),
            _ => (a.as_str(), None),
        };
        match name {
            "-c" | "--clear" => clear = true,
            "--debounce" => {
                let v = if let Some(v) = inline {
                    v
                } else {
                    at += 1;
                    args.get(at).cloned().ok_or("`--debounce` needs a value")?
                };
                let ms = v.parse::<u64>().map_err(|_| {
                    format!("`--debounce` takes milliseconds, not `{v}`: e.g. `--debounce 500`")
                })?;
                debounce = Duration::from_millis(ms);
            }
            "--" => {
                at += 1;
                break;
            }
            f if f.starts_with('-') => return Err(format!("unknown option `{f}`")),
            _ => break,
        }
        at += 1;
    }
    let mut cmd: Vec<String> = args[at.min(args.len())..].to_vec();
    if cmd.is_empty() {
        cmd.push("check".to_owned());
    }
    if cmd[0] == "watch" {
        return Err("`nabi watch watch` would never run anything: name another command".to_owned());
    }
    if help::find(&cmd[0]).is_none() {
        return Err(unknown_command(&cmd[0]));
    }
    let dir = package_dir(Path::new(".")).ok_or(
        "not inside a package (no src/main.nabi, src/lib.nabi or nabi.nabion here or above): \
         `nabi watch` reruns a command on a package's changes",
    )?;
    let me = std::env::current_exe().map_err(|e| format!("cannot find this nabi: {e}"))?;
    let shown_cmd = format!("nabi {}", cmd.join(" "));
    let mut watcher = Watcher::new();
    for d in watched(&dir) {
        watcher.tree(&d, Kind::Source(0));
        watcher.files_of(&d);
    }
    loop {
        if clear {
            // Screen and scrollback, cursor home.
            print!("\x1b[2J\x1b[3J\x1b[H");
            let _ = std::io::stdout().flush();
        }
        if !g.quiet {
            term::status("Running", &format!("`{shown_cmd}`"));
        }
        let mut run = Command::new(&me);
        run.args(global_args(g)).args(&cmd);
        let code = match child::status(&mut run) {
            Ok(s) => s.code(),
            Err(e) => return Err(format!("cannot run {}: {e}", me.display())),
        };
        // A signal ended it (Ctrl-C reaches both): stop too.
        let Some(code) = code else {
            return Ok(130);
        };
        // What the command itself wrote (a lock) is no change; what is
        // saved from here on is.
        watcher.arm();
        if !g.quiet {
            let how = if code == 0 {
                "succeeded".to_owned()
            } else {
                format!("failed (exit status {code})")
            };
            term::note(&format!(
                "`{shown_cmd}` {how}; waiting for changes (Ctrl-C to stop)"
            ));
        }
        while watcher.poll().is_empty() {
            std::thread::sleep(TICK);
        }
        let mut still = Instant::now();
        while still.elapsed() < debounce {
            std::thread::sleep(TICK.min(debounce));
            if !watcher.poll().is_empty() {
                still = Instant::now();
            }
        }
    }
}

/// The directories whose changes count: the package (or workspace root)
/// at `dir`, its workspace members and the path dependencies they name.
pub(crate) fn watched(dir: &Path) -> Vec<PathBuf> {
    let mut out = vec![nabic_core::real_path(dir).unwrap_or_else(|_| dir.to_path_buf())];
    let ws = if workspace::is_root(dir) {
        workspace::load(dir)
    } else {
        workspace::of(dir)
    };
    if let Ok(Some(ws)) = ws {
        out.extend(ws.members.into_iter().map(|m| m.dir));
    }
    let mut i = 0;
    while i < out.len() && i < 64 {
        let d = out[i].clone();
        i += 1;
        let Some(m) = manifest::find(&d).and_then(|f| manifest::load(&f).ok()) else {
            continue;
        };
        for dep in m.deps.iter().chain(&m.dev_deps) {
            if let Source::Path(p) = &dep.source {
                let Ok(p) = nabic_core::real_path(d.join(p)) else {
                    continue;
                };
                if !out.iter().any(|o| *o == p || p.starts_with(o)) {
                    out.push(p);
                }
            }
        }
    }
    out
}

/// The global options `g` holds, for the command it runs.
fn global_args(g: &Global) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(t) = &g.toolchain {
        out.push(format!("+{t}"));
    }
    if g.frozen {
        out.push("--frozen".to_owned());
    } else {
        if g.offline {
            out.push("--offline".to_owned());
        }
        if g.locked {
            out.push("--locked".to_owned());
        }
    }
    if let Some(e) = &g.env {
        out.push(format!("--env={e}"));
    }
    out.extend(g.color.clone());
    if g.quiet {
        out.push("-q".to_owned());
    }
    if g.verbose {
        out.push("-v".to_owned());
    }
    out
}
