//! `nabi run --hot`: the program runs while its sources change; an edit
//! is applied in place, a compile error keeps the old code, and the
//! refusals say what to write. `nabi run --watch`: an edit restarts it.

#[allow(clippy::wildcard_imports)]
use crate::tools::*;
use std::sync::{Arc, Mutex};
use std::time::Instant;

/// A game loop: a bounded one, so a leaked program still ends.
const GAME: &str = r#"use core::time::Duration;

struct Player {
    name: str;
    hp: i32;
}

fn tick(p: Player) -> str {
    f"tick one {p.hp}"
}

fn main() {
    let p = Player { name: "ann", hp: 7 };
    let i = 0;
    while i < 3000 {
        println(tick(p));
        std::thread::sleep(Duration::ms(50));
        i += 1;
    }
}
"#;

/// Output read by a thread, for polling.
struct Captured(Arc<Mutex<String>>);

impl Captured {
    fn start(r: impl Read + Send + 'static) -> Self {
        let buf = Arc::new(Mutex::new(String::new()));
        let b = Arc::clone(&buf);
        std::thread::spawn(move || {
            let mut r = BufReader::new(r);
            let mut line = String::new();
            while matches!(r.read_line(&mut line), Ok(n) if n > 0) {
                b.lock().unwrap().push_str(&line);
                line.clear();
            }
        });
        Self(buf)
    }

    fn text(&self) -> String {
        self.0.lock().unwrap().clone()
    }
}

/// Wait up to `secs` for `pred` over (stdout, stderr).
fn until(out: &Captured, err: &Captured, secs: u64, what: &str, pred: &dyn Fn(&str, &str) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(secs);
    loop {
        let (o, e) = (out.text(), err.text());
        if pred(&o, &e) {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "no {what} after {secs}s\nstdout: {}\nstderr: {e}",
            o.lines().rev().take(5).collect::<Vec<_>>().join("\n")
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Save `text` to `path` as editors do: write a file beside it, then
/// rename it over. A plain write empties the file first, and a test
/// stalled between the two looks like a save of an empty file.
fn save(path: &Path, text: &str) {
    let tmp = path.with_extension("nabi.tmp");
    put(&tmp, text).unwrap();
    std::fs::rename(&tmp, path).unwrap();
}

/// Ask `nabi run` to end (it reaps the program), then reap it.
fn stop(child: &mut Reaped) {
    #[cfg(unix)]
    {
        // SAFETY: a signal to our own child.
        unsafe {
            libc::kill(child.id() as i32, libc::SIGTERM);
        }
        let st = wait_within(child, 20, &|| "nabi run after SIGTERM".to_owned());
        assert_eq!(st.code(), Some(130));
    }
    #[cfg(not(unix))]
    {
        let _ = child.kill();
        let _ = child.wait();
    }
}

/// `nabi run <how..>` in `dir`, its output piped.
fn run_child(env: &Env, dir: &Path, how: &[&str]) -> Reaped {
    build_nabic();
    let mut c = Command::new(crate::NABI);
    c.current_dir(dir)
        .env("NABI_HOME", tool_home())
        .env_remove("NABI_ENV")
        .env_remove("CLICOLOR_FORCE")
        .arg("run")
        .args(how)
        .arg("--nabir")
        .arg(&env.nabir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    Reaped(c.spawn().unwrap())
}

/// What `nabi run --hot` / `--watch` refuse before they build anything.
#[test]
fn hot_and_watch_refusals() {
    let dir = scratch("hot-refuses");
    let app = dir.join("app");
    put(app.join("src/main.nabi"), "fn main() {}\n").unwrap();
    let out = nabi_in(None, &app, &["run", "--hot", "--watch"]);
    assert_exit(&out, 1);
    let e = text(&out.stderr);
    assert!(
        e.contains("`--hot` already watches files; drop `--watch`"),
        "{e}"
    );
    let out = nabi_in(None, &app, &["run", "--hot", "--target", "x"]);
    assert!(text(&out.stderr).contains("drop `--target`"));
    let out = nabi_in(None, &app, &["run", "--hot", "--bin", "other"]);
    assert!(
        text(&out.stderr).contains("`app` has one executable, `app`, not `other`"),
        "{}",
        text(&out.stderr)
    );
    let lib = dir.join("lib");
    put(lib.join("src/lib.nabi"), "pub fn f() {}\n").unwrap();
    let plain = text(&nabi_in(None, &lib, &["run"]).stderr);
    assert!(plain.contains("is a library package"), "{plain}");
    for how in ["--hot", "--watch"] {
        let out = nabi_in(None, &lib, &["run", how]);
        assert_exit(&out, 1);
        let e = text(&out.stderr);
        assert!(
            e.contains("is a library package (`src/lib.nabi`); there is nothing to run"),
            "{e}"
        );
    }
    let ws = dir.join("ws");
    put(
        ws.join("nabi.nabion"),
        "Workspace { members: [\"a\", \"b\"] }\n",
    )
    .unwrap();
    for m in ["a", "b"] {
        put(
            ws.join(m).join("nabi.nabion"),
            format!("Package {{ name: \"{m}\" }}\n"),
        )
        .unwrap();
        put(ws.join(m).join("src/main.nabi"), "fn main() {}\n").unwrap();
    }
    let plain = text(&nabi_in(None, &ws, &["run"]).stderr);
    assert!(plain.contains("`nabi run` runs one package"), "{plain}");
    for how in ["--hot", "--watch"] {
        let e = text(&nabi_in(None, &ws, &["run", how]).stderr);
        assert!(e.contains("`nabi run` runs one package"), "{e}");
    }
}

/// Hot builds need plugins, and COFF hot builds are not done yet.
fn hot_supported() -> bool {
    nabild::links_plugin(nabic_target::TargetSpec::host()) && !cfg!(windows)
}

/// The program runs; an edit of a function body is applied in place and
/// the program goes on with its state; a compile error keeps the old code.
fn applies_an_edit(name: &str, how: &[&str]) {
    let env = setup();
    let dir = scratch(name);
    let app = dir.join("game");
    put(app.join("nabi.nabion"), "Package { name: \"game\" }\n").unwrap();
    let main = app.join("src/main.nabi");
    put(&main, GAME).unwrap();
    let mut child = run_child(&env, &app, how);
    let out = Captured::start(child.stdout.take().unwrap());
    let err = Captured::start(child.stderr.take().unwrap());
    until(&out, &err, 180, "first tick", &|o, _| {
        o.contains("tick one 7")
    });
    // A compile error: the old code keeps running.
    save(
        &main,
        &GAME.replace("f\"tick one {p.hp}\"", "f\"tick {p.nope}\""),
    );
    until(&out, &err, 120, "kept", &|_, e| e.contains("Kept"));
    save(&main, &GAME.replace("tick one", "tick two"));
    until(&out, &err, 120, "applied edit", &|o, e| {
        o.contains("tick two 7") && e.contains("Applied")
    });
    let e = err.text();
    assert_eq!(e.contains("Optimized"), how.contains(&"--release"), "{e}");
    // Only `tick` changed.
    assert!(e.contains(": 1 function\n"), "{e}");
    assert!(!e.contains("Restarting"), "{e}");
    stop(&mut child);
}

#[test]
fn hot_applies_an_edit() {
    if hot_supported() {
        applies_an_edit("hot-applies", &["--hot"]);
    }
}

/// The same with the release profile's optimizations.
#[test]
fn hot_release_applies_an_edit() {
    if hot_supported() {
        applies_an_edit("hot-release-applies", &["--release", "--hot"]);
    }
}

/// `--watch`: an edit ends the program and starts the new build.
#[test]
fn watch_restarts_on_an_edit() {
    let env = setup();
    let dir = scratch("watch-restarts");
    let app = dir.join("game");
    put(app.join("nabi.nabion"), "Package { name: \"game\" }\n").unwrap();
    let main = app.join("src/main.nabi");
    put(&main, GAME).unwrap();
    let mut child = run_child(&env, &app, &["--watch"]);
    let out = Captured::start(child.stdout.take().unwrap());
    let err = Captured::start(child.stderr.take().unwrap());
    until(&out, &err, 180, "first tick", &|o, _| {
        o.contains("tick one 7")
    });
    save(&main, &GAME.replace("tick one", "tick two"));
    until(&out, &err, 180, "restarted run", &|o, e| {
        o.contains("tick two 7") && e.contains("Restarting")
    });
    // A fresh process: the old one printed nothing after the new one.
    let o = out.text();
    let at = o.find("tick two").unwrap();
    assert!(!o[at..].contains("tick one"), "{o}");
    stop(&mut child);
}
