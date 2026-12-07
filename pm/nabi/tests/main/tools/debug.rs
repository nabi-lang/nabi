//! `nabi debug`: the debug adapter, driven as an editor drives it.

// The sessions run only on unix; the helpers they use sit idle elsewhere.
#![cfg_attr(not(unix), allow(dead_code))]

#[allow(clippy::wildcard_imports)]
use crate::tools::*;
use nabils_protocol::{read_message, write_message};
use std::sync::mpsc::{Receiver, RecvTimeoutError};

#[test]
fn debug_takes_its_options_only() {
    let dir = scratch("debug-options");
    let out = nabi_in(None, &dir, &["debug", "main.nabi"]);
    assert_exit(&out, 2);
    assert!(
        text(&out.stderr).contains("`nabi debug` takes no program"),
        "{}",
        text(&out.stderr)
    );
    let out = nabi_in(None, &dir, &["debug", "--debugger", "windbg"]);
    assert_exit(&out, 2);
    assert!(text(&out.stderr).contains("takes lldb or gdb"));
    let out = nabi_in(None, &dir, &["debug", "--adapter", "/opt/x/gdb", "--check"]);
    assert_exit(&out, 0);
    assert_eq!(text(&out.stdout).trim(), "gdb /opt/x/gdb");
}

const DEBUGGEE: &str = "enum Shape {
    Circle(f64),
    Rect(i64, i64),
}

struct Point {
    x: i64;
    y: i64;
}

#[inline(never)]
fn show(s: str, xs: List<i64>, m: Dict<str, i64>, p: Point, sh: Shape, o: i64 | none, n: i64 | none) -> i64 {
    let total = xs.len() as i64 + p.x;
    println(f\"{s} {total} {m.len()} {o == none} {n == none}\");
    return total;
}

fn boom(k: i64) -> i64 {
    let xs: List<i64> = [1, 2];
    return xs[k as usize];
}

fn main() {
    let xs: List<i64> = [1, 2, 3];
    let m: Dict<str, i64> = Dict::new();
    m.insert(\"a\", 1);
    let p = Point { x: 4, y: 5 };
    let sh = Shape::Rect(3, 4);
    let t = show(\"hi\", xs, m, p, sh, none, 7);
    println(f\"{t}\");
    println(f\"{boom(5)}\");
}
";

/// An editor's side of a session: requests out, messages in.
struct Client {
    child: std::process::Child,
    input: Option<std::process::ChildStdin>,
    rx: Receiver<Json>,
    seq: u32,
    /// Messages read that no wait took yet: an adapter may send an
    /// event before the response to the request that caused it (lldb-dap
    /// a step's `stopped` before the response to `next`).
    held: Vec<Json>,
    /// Every message read, for the failure messages.
    log: Vec<String>,
}

const WAIT: Duration = Duration::from_secs(60);

impl Client {
    fn start(dir: &Path, debugger: &str) -> Self {
        build_nabic();
        let mut child = Command::new(NABI)
            .args(["debug", "--debugger", debugger])
            .current_dir(dir)
            .env("NABI_HOME", tool_home())
            .env_remove("NABI_ENV")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let input = child.stdin.take();
        let mut out = BufReader::new(child.stdout.take().unwrap());
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            while let Some(m) = read_message(&mut out) {
                if tx.send(m).is_err() {
                    break;
                }
            }
        });
        Self {
            child,
            input,
            rx,
            seq: 0,
            held: Vec::new(),
            log: Vec::new(),
        }
    }

    fn send(&mut self, command: &str, args: Json) -> u32 {
        self.seq += 1;
        let msg = Json::obj([
            ("seq", Json::num(self.seq)),
            ("type", Json::str("request")),
            ("command", Json::str(command)),
            ("arguments", args),
        ]);
        write_message(self.input.as_mut().unwrap(), &msg);
        self.seq
    }

    /// The first message `want` takes, held or next; `None` after `WAIT`
    /// without one. The others are held for later waits.
    fn wait(&mut self, want: impl Fn(&Json) -> bool) -> Option<Json> {
        if let Some(i) = self.held.iter().position(&want) {
            return Some(self.held.remove(i));
        }
        let end = Instant::now() + WAIT;
        loop {
            let left = end.saturating_duration_since(Instant::now());
            match self.rx.recv_timeout(left) {
                Ok(m) => {
                    self.log.push(m.to_string());
                    if want(&m) {
                        return Some(m);
                    }
                    self.held.push(m);
                }
                Err(RecvTimeoutError::Timeout | RecvTimeoutError::Disconnected) => return None,
            }
        }
    }

    /// The response to request `command`; panics on a failure.
    #[track_caller]
    fn call(&mut self, command: &str, args: Json) -> Json {
        let seq = self.send(command, args);
        let r = self
            .wait(|m| {
                m.get("type").as_str() == Some("response")
                    && m.get("request_seq").as_u32() == Some(seq)
            })
            .unwrap_or_else(|| panic!("no response to `{command}`:\n{}", self.log.join("\n")));
        assert_eq!(
            r.get("success"),
            &Json::Bool(true),
            "`{command}` failed: {r}\n{}",
            self.log.join("\n")
        );
        r.get("body").clone()
    }

    fn stopped(&mut self) -> Option<Json> {
        self.wait(|m| m.get("event").as_str() == Some("stopped"))
            .map(|m| m.get("body").clone())
    }

    /// The stop after `what` on `thread`; none: panics with the session
    /// and, paused, where the thread is.
    #[track_caller]
    fn stop(&mut self, thread: u32, what: &str) -> Json {
        if let Some(stop) = self.stopped() {
            return stop;
        }
        self.send("pause", Json::obj([("threadId", Json::num(thread))]));
        let at = match self.stopped() {
            Some(_) => format!("{:?}", self.frames(thread)),
            None => "(no stop after pause either)".to_owned(),
        };
        panic!(
            "no stop after {what}; paused at {at}\n{}",
            self.log.join("\n")
        )
    }

    /// The stopped thread's frames.
    fn frames(&mut self, thread: u32) -> Vec<Json> {
        let body = self.call(
            "stackTrace",
            Json::obj([("threadId", Json::num(thread)), ("levels", Json::num(20))]),
        );
        match body.get("stackFrames") {
            Json::Arr(f) => f.clone(),
            _ => Vec::new(),
        }
    }

    /// `reference`'s variables: name, value and children's reference.
    fn variables(&mut self, reference: u32) -> Vec<(String, String, u32)> {
        let body = self.call(
            "variables",
            Json::obj([("variablesReference", Json::num(reference))]),
        );
        let Json::Arr(vars) = body.get("variables") else {
            return Vec::new();
        };
        vars.iter()
            .map(|v| {
                (
                    v.get("name").as_str().unwrap_or_default().to_owned(),
                    v.get("value").as_str().unwrap_or_default().to_owned(),
                    v.get("variablesReference").as_u32().unwrap_or(0),
                )
            })
            .collect()
    }

    /// The locals of frame `frame`.
    fn locals(&mut self, frame: u32) -> Vec<(String, String, u32)> {
        let body = self.call("scopes", Json::obj([("frameId", Json::num(frame))]));
        let Json::Arr(scopes) = body.get("scopes") else {
            return Vec::new();
        };
        let r = scopes[0].get("variablesReference").as_u32().unwrap();
        self.variables(r)
    }

    fn evaluate(&mut self, frame: u32, expr: &str) -> String {
        let body = self.call(
            "evaluate",
            Json::obj([
                ("expression", Json::str(expr)),
                ("frameId", Json::num(frame)),
                ("context", Json::str("watch")),
            ]),
        );
        body.get("result").as_str().unwrap_or_default().to_owned()
    }
}

impl Drop for Client {
    /// The end of the editor's input ends the adapter, and the debugger
    /// under it (a killed `nabi debug` would leave lldb-dap running).
    fn drop(&mut self) {
        self.input.take();
        let end = Instant::now() + Duration::from_secs(20);
        while matches!(self.child.try_wait(), Ok(None)) && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(50));
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn var<'a>(vars: &'a [(String, String, u32)], name: &str) -> &'a (String, String, u32) {
    vars.iter()
        .find(|v| v.0 == name)
        .unwrap_or_else(|| panic!("no variable `{name}` in {vars:?}"))
}

fn name(f: &Json) -> &str {
    f.get("name").as_str().unwrap_or_default()
}

/// `(name, value)` of each variable.
fn shown(vars: &[(String, String, u32)]) -> Vec<(&str, &str)> {
    vars.iter().map(|v| (v.0.as_str(), v.1.as_str())).collect()
}

/// A session on lldb, where there is an lldb-dap that runs programs:
/// a line and a function breakpoint, step in, over and out, the
/// parameters of each kind, evaluate, and a panic as an exception stop.
#[cfg(unix)]
#[test]
fn debug_session_on_lldb() {
    session("lldb");
}

/// The same session on gdb 14 or later, where there is one.
#[cfg(unix)]
#[test]
fn debug_session_on_gdb() {
    session("gdb");
}

fn session(debugger: &str) {
    if cfg!(target_os = "macos") && std::env::consts::ARCH != "aarch64" {
        return; // Rosetta processes take no debugger
    }
    setup();
    let dir = scratch(&format!("debug-{debugger}"));
    let src = dir.join("main.nabi");
    std::fs::write(&src, DEBUGGEE).unwrap();
    let check = nabi_in(None, &dir, &["debug", "--debugger", debugger, "--check"]);
    if check.status.code() != Some(0) {
        eprintln!("skipped: no {debugger}: {}", text(&check.stderr));
        return;
    }
    let mut c = Client::start(&dir, debugger);
    let Some(thread) = start(&mut c, &dir, &src) else {
        return;
    };
    let f = c.frames(thread);
    assert_eq!(name(&f[0]), "main", "{f:?}");
    assert_eq!(f[0].get("line").as_u32(), Some(29));
    let f = step_in(&mut c, thread);
    values(&mut c, debugger, f[0].get("id").as_u32().unwrap());
    step_over_and_out(&mut c, thread, f[0].get("line").as_u32().unwrap());
    panics(&mut c, thread);
    c.call(
        "disconnect",
        Json::obj([("terminateDebuggee", Json::Bool(true))]),
    );
}

/// Initialize, launch the source (built first), set the breakpoints and
/// run to the first; the stopped thread. `None`: the debugger cannot run
/// programs here (macOS without developer mode asks for a password),
/// which is no failure of the adapter.
fn start(c: &mut Client, dir: &Path, src: &Path) -> Option<u32> {
    let init = c.call(
        "initialize",
        Json::obj([
            ("adapterID", Json::str("nabi")),
            ("linesStartAt1", Json::Bool(true)),
            ("columnsStartAt1", Json::Bool(true)),
            ("pathFormat", Json::str("path")),
        ]),
    );
    let filters = init.get("exceptionBreakpointFilters").to_string();
    assert!(filters.contains(r#""filter":"panic""#), "{filters}");
    let launch = c.send(
        "launch",
        Json::obj([
            ("program", Json::str("main.nabi")),
            ("cwd", Json::str(dir.display().to_string())),
        ]),
    );
    let failed = move |m: &Json| {
        m.get("request_seq").as_u32() == Some(launch) && m.get("success") == &Json::Bool(false)
    };
    // lldb answers `launch` before `initialized`, gdb after
    // `configurationDone`.
    match c.wait(|m| m.get("event").as_str() == Some("initialized") || failed(m)) {
        Some(m) if failed(&m) => panic!("launch failed: {m}\n{}", c.log.join("\n")),
        Some(_) => {}
        None => {
            eprintln!("skipped: the debugger never started:\n{}", c.log.join("\n"));
            return None;
        }
    }
    let path = Json::str(src.display().to_string());
    c.call(
        "setBreakpoints",
        Json::obj([
            ("source", Json::obj([("path", path)])),
            (
                "breakpoints",
                Json::Arr(vec![Json::obj([("line", Json::num(29))])]),
            ),
        ]),
    );
    c.call(
        "setFunctionBreakpoints",
        Json::obj([(
            "breakpoints",
            Json::Arr(vec![Json::obj([("name", Json::str("boom"))])]),
        )]),
    );
    c.call(
        "setExceptionBreakpoints",
        Json::obj([("filters", Json::Arr(vec![Json::str("panic")]))]),
    );
    c.call("configurationDone", Json::obj([]));
    let Some(stop) = c.stopped() else {
        eprintln!("skipped: the program never stopped:\n{}", c.log.join("\n"));
        return None;
    };
    assert_eq!(stop.get("reason").as_str(), Some("breakpoint"), "{stop}");
    stop.get("threadId").as_u32()
}

/// Step into `show`; its frames.
fn step_in(c: &mut Client, thread: u32) -> Vec<Json> {
    c.call("stepIn", Json::obj([("threadId", Json::num(thread))]));
    let stop = c.stop(thread, "stepIn");
    assert_eq!(stop.get("reason").as_str(), Some("step"), "{stop}");
    let f = c.frames(thread);
    assert_eq!(name(&f[0]), "show", "{f:?}");
    let path = f[0].get("source").get("path").as_str().unwrap();
    assert!(path.ends_with("main.nabi"), "{f:?}");
    assert_eq!(name(&f[1]), "main", "{f:?}");
    f
}

/// The parameters of `show`, each kind, and evaluate. lldb's formatters
/// give each value a summary; gdb's DAP shows a struct or a sum only as
/// its children (a sum's: the active variant).
fn values(c: &mut Client, debugger: &str, frame: u32) {
    let vars = c.locals(frame);
    assert_eq!(var(&vars, "s").1, "\"hi\"");
    let xs = var(&vars, "xs").clone();
    assert_eq!(xs.1, "size=3");
    let items = c.variables(xs.2);
    assert_eq!(shown(&items), [("[0]", "1"), ("[1]", "2"), ("[2]", "3")]);
    let map = var(&vars, "m").clone();
    assert_eq!(map.1, "size=1");
    let entries = c.variables(map.2);
    let point = var(&vars, "p").clone();
    assert_eq!(shown(&c.variables(point.2)), [("x", "4"), ("y", "5")]);
    let sh = var(&vars, "sh").clone();
    let none = var(&vars, "o").clone();
    let seven = var(&vars, "n").clone();
    assert_eq!(c.evaluate(frame, "p.x"), "4");
    if debugger == "gdb" {
        assert_eq!(shown(&entries), [("[0]", "\"a\""), ("[1]", "1")]);
        assert_eq!(c.variables(sh.2)[0].0, "Rect");
        assert_eq!(c.variables(none.2)[0].0, "none");
        assert_eq!(c.variables(seven.2)[0].0, "i64");
        return;
    }
    assert_eq!(shown(&entries), [("[\"a\"]", "1")]);
    assert_eq!(point.1, "{x:4, y:5}");
    assert_eq!(sh.1, "Rect");
    assert_eq!(shown(&c.variables(sh.2)), [("0", "3"), ("1", "4")]);
    assert_eq!(none.1, "none");
    assert_eq!(seven.1, "7");
    assert_eq!(c.evaluate(frame, "xs[1]"), "2");
}

/// Over the first line of `show` (at `line`), then out to `main`.
fn step_over_and_out(c: &mut Client, thread: u32, line: u32) {
    c.call("next", Json::obj([("threadId", Json::num(thread))]));
    let stop = c.stop(thread, "next");
    assert_eq!(stop.get("reason").as_str(), Some("step"), "{stop}");
    let f = c.frames(thread);
    assert_eq!(name(&f[0]), "show");
    assert!(f[0].get("line").as_u32().unwrap() > line, "{f:?}");
    c.call("stepOut", Json::obj([("threadId", Json::num(thread))]));
    c.stop(thread, "stepOut");
    let f = c.frames(thread);
    assert_eq!(name(&f[0]), "main", "{f:?}");
}

/// The function breakpoint, then the panic as an exception stop.
fn panics(c: &mut Client, thread: u32) {
    c.call("continue", Json::obj([("threadId", Json::num(thread))]));
    let stop = c.stop(thread, "continue to `boom`");
    assert_eq!(stop.get("reason").as_str(), Some("breakpoint"), "{stop}");
    assert_eq!(name(&c.frames(thread)[0]), "boom");
    c.call("continue", Json::obj([("threadId", Json::num(thread))]));
    let stop = c.stop(thread, "continue to the panic");
    assert_eq!(stop.get("reason").as_str(), Some("exception"), "{stop}");
    assert_eq!(stop.get("description").as_str(), Some("panic"));
    let want = "panicked at main.nabi:20:12: index 5 out of bounds for length 2";
    assert_eq!(stop.get("text").as_str(), Some(want), "{stop}");
    let info = c.call(
        "exceptionInfo",
        Json::obj([("threadId", Json::num(thread))]),
    );
    assert_eq!(info.get("exceptionId").as_str(), Some("panic"));
    assert_eq!(info.get("description").as_str(), Some(want));
    // The runtime's frames are subtle; `boom` is where it panicked.
    let f = c.frames(thread);
    assert_eq!(
        f[0].get("presentationHint").as_str(),
        Some("subtle"),
        "{f:?}"
    );
    let boom = f
        .iter()
        .find(|f| name(f) == "boom")
        .expect("no `boom` frame");
    assert_eq!(boom.get("line").as_u32(), Some(20));
    assert_eq!(boom.get("presentationHint"), &Json::Null);
}
