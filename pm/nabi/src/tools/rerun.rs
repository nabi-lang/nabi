//! `nabi run --watch`: run the program, and on each saved change to the
//! package's sources or manifests (or the toolchain) end it, build it
//! again and start it again. Each run is a plain `nabi run` in a child
//! process, in the profile asked for; the program starts afresh.

use crate::Global;
use crate::tools::hot::ui;
use crate::tools::watch::{Changes, Kind, TICK, Watcher};
#[cfg(any(target_os = "linux", target_os = "freebsd"))]
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, ExitStatus};

/// How long a run asked to end may take before it is killed.
#[cfg(unix)]
const GRACE: std::time::Duration = std::time::Duration::from_secs(2);

/// `nabi run --watch [path] [options] [-- args]`; `path` is the one the
/// command line names.
pub(crate) fn cmd_rerun(g: &Global, path: Option<&str>) -> Result<i32, String> {
    let me = std::env::current_exe().map_err(|e| format!("cannot find this nabi: {e}"))?;
    let args = child_args(&g.argv);
    ui::catch_interrupt();
    let mut w = Watcher::new();
    watch(&mut w, path);
    if !g.quiet {
        ui::status("Watching", "a saved change runs it again (Ctrl-C to stop)");
    }
    loop {
        w.arm();
        let mut run = Run::start(&me, &args)?;
        let why = loop {
            if ui::interrupted() {
                run.stop();
                return Ok(130);
            }
            if let Some(st) = run.ended() {
                if !g.quiet {
                    let how = st
                        .code()
                        .map_or_else(|| "by a signal".to_owned(), |c| format!("with {c}"));
                    ui::status(
                        "Exited",
                        &format!("{how}; save a change to run it again (Ctrl-C to stop)"),
                    );
                }
            }
            let c = w.poll();
            if !c.is_empty() {
                break reason(&c);
            }
            std::thread::sleep(TICK);
        };
        run.stop();
        if !g.quiet {
            ui::status("Restarting", &why);
        }
    }
}

/// What a change restarts on: the package (or the file) `path` names, its
/// workspace members and path dependencies, and the toolchain.
fn watch(w: &mut Watcher, path: Option<&str>) {
    let p = Path::new(path.unwrap_or("."));
    match crate::package_dir(p) {
        Some(dir) if !p.is_file() || nabic_interface::discover(p).is_ok_and(|k| !k.anonymous) => {
            for d in crate::watch::watched(&dir) {
                w.tree(&d, Kind::Source(0));
                w.file(&d.join(crate::manifest::MANIFEST), Kind::Manifest);
            }
        }
        _ => w.file(p, Kind::Source(0)),
    }
    if let Ok(me) = std::env::current_exe() {
        w.file(&me, Kind::Toolchain);
    }
    if let Ok(c) = crate::toolchain::nabic_for() {
        w.file(&c, Kind::Toolchain);
    }
}

fn reason(c: &Changes) -> String {
    if c.toolchain {
        return "the toolchain changed".to_owned();
    }
    match c.manifests.first() {
        Some(m) => format!("{} changed", crate::shown(m)),
        None => "a source changed".to_owned(),
    }
}

/// `argv` without `--watch` and `--cwd` (the directory is the current
/// one), up to `--`.
fn child_args(argv: &[std::ffi::OsString]) -> Vec<std::ffi::OsString> {
    let mut out = Vec::new();
    let mut it = argv.iter();
    while let Some(a) = it.next() {
        let s = a.to_string_lossy();
        if s == "--" {
            out.push(a.clone());
            out.extend(it.cloned());
            break;
        }
        match s.as_ref() {
            "--watch" => {}
            "--cwd" => {
                it.next();
            }
            _ if s.starts_with("--cwd=") => {}
            _ => out.push(a.clone()),
        }
    }
    out
}

/// One `nabi run`, which ends with this process.
struct Run {
    child: Child,
    done: Option<ExitStatus>,
}

impl Run {
    fn start(me: &Path, args: &[std::ffi::OsString]) -> Result<Self, String> {
        let mut c = Command::new(me);
        c.args(args);
        #[cfg(any(target_os = "linux", target_os = "freebsd"))]
        {
            // SAFETY: async-signal-safe calls between fork and exec.
            unsafe {
                c.pre_exec(|| {
                    #[cfg(target_os = "linux")]
                    libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL);
                    #[cfg(target_os = "freebsd")]
                    {
                        let mut sig = libc::SIGKILL;
                        libc::procctl(
                            libc::P_PID,
                            0,
                            libc::PROC_PDEATHSIG_CTL,
                            (&raw mut sig).cast(),
                        );
                    }
                    Ok(())
                });
            }
        }
        let child = c
            .spawn()
            .map_err(|e| format!("cannot run {}: {e}", me.display()))?;
        Ok(Self { child, done: None })
    }

    /// How it ended, the first time it is seen ended.
    fn ended(&mut self) -> Option<ExitStatus> {
        if self.done.is_some() {
            return None;
        }
        self.done = self.child.try_wait().ok().flatten();
        self.done
    }

    /// End it: asked first (it passes that on to the program), then
    /// killed (its program dies with it).
    fn stop(&mut self) {
        if self.done.is_some() || self.child.try_wait().ok().flatten().is_some() {
            return;
        }
        #[cfg(unix)]
        {
            // SAFETY: a signal to our own child, not yet reaped.
            unsafe {
                libc::kill(self.child.id() as libc::pid_t, libc::SIGTERM);
            }
            let start = std::time::Instant::now();
            while start.elapsed() < GRACE {
                if self.child.try_wait().ok().flatten().is_some() {
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Drop for Run {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drops_watch_and_cwd() {
        let argv: Vec<std::ffi::OsString> =
            ["--cwd", "w", "run", "--watch", "--release", "--", "--watch"]
                .iter()
                .map(Into::into)
                .collect();
        assert_eq!(child_args(&argv), ["run", "--release", "--", "--watch"]);
    }

    #[test]
    fn says_why() {
        let mut c = Changes::default();
        c.sources.push(0);
        assert_eq!(reason(&c), "a source changed");
        c.manifests.push("/x/nabi.nabion".into());
        assert!(reason(&c).ends_with("nabi.nabion changed"));
        c.toolchain = true;
        assert_eq!(reason(&c), "the toolchain changed");
    }
}
