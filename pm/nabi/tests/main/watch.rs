//! `nabi watch`: a command run again on each change.

#[allow(clippy::wildcard_imports)]
use crate::*;
use std::sync::mpsc;
use std::time::Duration;

/// Wait for a line of `rx` holding `want`; the lines seen.
#[track_caller]
fn wait_for(rx: &mpsc::Receiver<String>, want: &str, seen: &mut Vec<String>) {
    loop {
        match rx.recv_timeout(Duration::from_secs(180)) {
            Ok(l) => {
                let hit = l.contains(want);
                seen.push(l);
                if hit {
                    return;
                }
            }
            Err(e) => panic!("no `{want}` ({e}) in:\n{}", seen.join("\n")),
        }
    }
}

#[test]
fn watch_reruns_on_change() {
    let root = scratch("watch");
    let home = root.join("home");
    let app = root.join("app");
    write(&app.join("src/main.nabi"), "println(\"x\");\n");
    write(&app.join("nabi.nabion"), "Package { name: \"app\" }\n");
    let mut child = nabi_cmd(&home, &app, &["watch", "--clear", "--debounce", "50"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let (tx, rx) = mpsc::channel();
    let err = child.stderr.take().unwrap();
    std::thread::spawn(move || {
        for l in BufReader::new(err).lines() {
            let Ok(l) = l else { break };
            if tx.send(l).is_err() {
                break;
            }
        }
    });
    let mut out = child.stdout.take().unwrap();
    let stdout = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = out.read_to_string(&mut s);
        s
    });
    let mut seen = Vec::new();
    wait_for(
        &rx,
        "`nabi check` succeeded; waiting for changes",
        &mut seen,
    );
    // An error, then its fix: a run each.
    write(&app.join("src/main.nabi"), "println(nope);\n");
    wait_for(&rx, "`nabi check` failed (exit status 1)", &mut seen);
    write(&app.join("src/main.nabi"), "println(\"y\");\n");
    wait_for(&rx, "`nabi check` succeeded", &mut seen);
    let _ = child.kill();
    let _ = child.wait();
    let runs = seen.iter().filter(|l| l.contains("Running")).count();
    // One run per save; a slow disk may split a save in two.
    assert!(runs >= 3, "{}", seen.join("\n"));
    // --clear: the screen before each run.
    assert!(stdout.join().unwrap().matches("\x1b[2J").count() >= 3);
}

#[test]
fn watch_usage() {
    let root = scratch("watch-usage");
    let home = root.join("home");
    let app = root.join("app");
    write(&app.join("src/main.nabi"), "println(\"x\");\n");
    fails(
        &nabi(&home, &app, &["watch", "watch"]),
        "`nabi watch watch` would never run anything",
    );
    fails(
        &nabi(&home, &app, &["watch", "biuld"]),
        "unknown command `biuld`; did you mean `build`?",
    );
    fails(
        &nabi(&home, &app, &["watch", "--debounce", "soon"]),
        "`--debounce` takes milliseconds, not `soon`",
    );
    fails(
        &nabi(&home, &root, &["watch"]),
        "`nabi watch` reruns a command on a package's changes",
    );
}
