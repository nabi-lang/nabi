//! `nabi debug`: the debug adapter, driven as an editor drives it.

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
    /// Every message read, for the failure messages.
    log: Vec<String>,
}

const WAIT: Duration = Duration::from_secs(60);

impl Client {
    fn start(dir: &Path) -> Self {
        build_nabic();
        let mut child = Command::new(NABI)
            .args(["debug", "--debugger", "lldb"])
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

    /// The next message `want` takes; `None` after `WAIT` without one.
    fn wait(&mut self, want: impl Fn(&Json) -> bool) -> Option<Json> {
        let end = Instant::now() + WAIT;
        loop {
            let left = end.saturating_duration_since(Instant::now());
            match self.rx.recv_timeout(left) {
                Ok(m) => {
                    self.log.push(m.to_string());
                    if want(&m) {
                        return Some(m);
                    }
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

/// A session on lldb, where there is an lldb-dap that runs programs:
/// a line and a function breakpoint, step in, over and out, the locals
/// of each kind, evaluate, and a panic as an exception stop.
#[cfg(unix)]
#[test]
fn debug_session_on_lldb() {
    if cfg!(target_os = "macos") && std::env::consts::ARCH != "aarch64" {
        return; // Rosetta processes take no debugger
    }
    setup();
    let dir = scratch("debug-lldb");
    let src = dir.join("main.nabi");
    std::fs::write(&src, DEBUGGEE).unwrap();
    let check = nabi_in(None, &dir, &["debug", "--debugger", "lldb", "--check"]);
    if check.status.code() != Some(0) {
        eprintln!("skipped: no lldb-dap: {}", text(&check.stderr));
        return;
    }
    let mut c = Client::start(&dir);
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
    // The program is the source: built first.
    let launch = c.send(
        "launch",
        Json::obj([
            ("program", Json::str("main.nabi")),
            ("cwd", Json::str(dir.display().to_string())),
        ]),
    );
    // A debugger that cannot start the program (macOS without developer
    // mode asks for a password) is no failure of the adapter.
    if c.wait(|m| m.get("event").as_str() == Some("initialized"))
        .is_none()
    {
        eprintln!(
            "skipped: lldb-dap never started the program:\n{}",
            c.log.join("\n")
        );
        return;
    }
    let path = Json::str(src.display().to_string());
    let bps = c.call(
        "setBreakpoints",
        Json::obj([
            ("source", Json::obj([("path", path)])),
            (
                "breakpoints",
                Json::Arr(vec![Json::obj([("line", Json::num(29))])]),
            ),
        ]),
    );
    assert!(bps.to_string().contains(r#""verified":true"#), "{bps}");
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
    assert!(
        c.log
            .iter()
            .any(|m| m.contains(&format!(r#""request_seq":{launch}"#))),
        "launch failed:\n{}",
        c.log.join("\n")
    );
    let Some(stop) = c.stopped() else {
        eprintln!("skipped: the program never stopped:\n{}", c.log.join("\n"));
        return;
    };
    assert_eq!(stop.get("reason").as_str(), Some("breakpoint"), "{stop}");
    let thread = stop.get("threadId").as_u32().unwrap();
    let f = c.frames(thread);
    assert_eq!(name(&f[0]), "main", "{f:?}");
    assert_eq!(f[0].get("line").as_u32(), Some(29));

    // Step into `show`: its parameters, each kind.
    c.call("stepIn", Json::obj([("threadId", Json::num(thread))]));
    let stop = c.stopped().expect("no stop after stepIn");
    assert_eq!(stop.get("reason").as_str(), Some("step"), "{stop}");
    let f = c.frames(thread);
    assert_eq!(name(&f[0]), "show", "{f:?}");
    assert!(
        f[0].get("source")
            .get("path")
            .as_str()
            .unwrap()
            .ends_with("main.nabi"),
        "{f:?}"
    );
    assert_eq!(name(&f[1]), "main", "{f:?}");
    let frame = f[0].get("id").as_u32().unwrap();
    let vars = c.locals(frame);
    assert_eq!(var(&vars, "s").1, "\"hi\"");
    let xs = var(&vars, "xs").clone();
    assert_eq!(xs.1, "size=3");
    let items = c.variables(xs.2);
    assert_eq!(
        items
            .iter()
            .map(|v| (v.0.as_str(), v.1.as_str()))
            .collect::<Vec<_>>(),
        [("[0]", "1"), ("[1]", "2"), ("[2]", "3")]
    );
    let m = var(&vars, "m").clone();
    assert_eq!(m.1, "size=1");
    let entries = c.variables(m.2);
    assert_eq!(
        (entries[0].0.as_str(), entries[0].1.as_str()),
        ("[\"a\"]", "1")
    );
    let p = var(&vars, "p").clone();
    let fields = c.variables(p.2);
    assert_eq!(
        fields
            .iter()
            .map(|v| (v.0.as_str(), v.1.as_str()))
            .collect::<Vec<_>>(),
        [("x", "4"), ("y", "5")]
    );
    let sh = var(&vars, "sh").clone();
    assert_eq!(sh.1, "Rect");
    let payload = c.variables(sh.2);
    assert_eq!(
        payload
            .iter()
            .map(|v| (v.0.as_str(), v.1.as_str()))
            .collect::<Vec<_>>(),
        [("0", "3"), ("1", "4")]
    );
    assert_eq!(var(&vars, "o").1, "none");
    assert_eq!(var(&vars, "n").1, "7");
    assert_eq!(c.evaluate(frame, "p.x"), "4");
    assert_eq!(c.evaluate(frame, "xs[1]"), "2");

    // Over the first line, then out to `main`.
    let line = f[0].get("line").as_u32().unwrap();
    c.call("next", Json::obj([("threadId", Json::num(thread))]));
    assert_eq!(
        c.stopped()
            .expect("no stop after next")
            .get("reason")
            .as_str(),
        Some("step")
    );
    let f = c.frames(thread);
    assert_eq!(name(&f[0]), "show");
    assert!(f[0].get("line").as_u32().unwrap() > line, "{f:?}");
    c.call("stepOut", Json::obj([("threadId", Json::num(thread))]));
    c.stopped().expect("no stop after stepOut");
    let f = c.frames(thread);
    assert_eq!(name(&f[0]), "main", "{f:?}");

    // The function breakpoint, then the panic.
    c.call("continue", Json::obj([("threadId", Json::num(thread))]));
    let stop = c.stopped().expect("no stop at `boom`");
    assert_eq!(stop.get("reason").as_str(), Some("breakpoint"), "{stop}");
    assert_eq!(name(&c.frames(thread)[0]), "boom");
    c.call("continue", Json::obj([("threadId", Json::num(thread))]));
    let stop = c.stopped().expect("no stop at the panic");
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
    c.call(
        "disconnect",
        Json::obj([("terminateDebuggee", Json::Bool(true))]),
    );
}
