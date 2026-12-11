//! The message pump between the editor (stdin/stdout) and the debug
//! adapter. Requests of its own (the panic breakpoint, the panic's text)
//! go to the adapter with sequence numbers from `OWN`; their responses
//! stay here.

use crate::debug::{Backend, Kind, member, prepare, set, take, uint};
use crate::tools::demangle_text;
use nabic_core::HashMap;
use nabic_diagnostic::Json;
use nabils_protocol::{read_message, write_message};
use std::io::{BufReader, Write};
use std::process::{ChildStdin, Stdio};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

/// The first sequence number of the proxy's own requests.
const OWN: u64 = 1 << 40;

/// The exception filter's id.
const PANIC: &str = "panic";

/// The runtime function every panic calls, and the text it leaves.
const PANIC_FN: &str = "nabi_debug_panic";
const PANIC_TEXT: &str = "(const char *)&nabi_debug_panic_message";

/// What a response to one of the proxy's own requests is for.
enum Pending {
    /// The panic breakpoint was set: its number.
    PanicBreakpoint,
    /// The panicking frame, for this held `stopped` event.
    PanicFrame(Json),
    /// The panic's text, for this held `stopped` event.
    PanicStop(Json),
    Ignore,
}

struct State {
    kind: Kind,
    /// The `panic` filter is on.
    panic_on: bool,
    /// The adapter's number of the panic breakpoint, once set.
    panic_bp: Option<u64>,
    next: u64,
    pending: HashMap<u64, Pending>,
    /// Threads stopped on a panic, and its text.
    panicked: HashMap<u64, String>,
    disconnecting: bool,
}

struct Shared {
    state: Mutex<State>,
    client: Mutex<std::io::Stdout>,
    adapter: Mutex<Option<ChildStdin>>,
}

impl Shared {
    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn to_client(&self, msg: &Json) {
        let mut out = self.client.lock().unwrap_or_else(PoisonError::into_inner);
        write_message(&mut *out, msg);
    }

    fn to_adapter(&self, msg: &Json) {
        let mut a = self.adapter.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(a) = a.as_mut() {
            write_message(a, msg);
        }
    }

    /// Send request `command` of the proxy's own.
    fn request(&self, command: &str, args: Json, why: Pending) {
        let seq = {
            let mut s = self.state();
            let seq = s.next;
            s.next += 1;
            s.pending.insert(seq, why);
            seq
        };
        self.to_adapter(&Json::obj([
            ("seq", Json::num(seq as f64)),
            ("type", Json::str("request")),
            ("command", Json::str(command)),
            ("arguments", args),
        ]));
    }

    /// A debugger command, through `evaluate` in the REPL context.
    fn command(&self, line: &str, why: Pending) {
        let kind = self.state().kind;
        let expr = match kind {
            Kind::Lldb => format!("`{line}"),
            Kind::Gdb => line.to_owned(),
        };
        self.request(
            "evaluate",
            Json::obj([
                ("expression", Json::str(expr)),
                ("context", Json::str("repl")),
            ]),
            why,
        );
    }

    /// Turn the panic breakpoint on or off, if it is set.
    fn toggle(&self) {
        let (bp, on, kind) = {
            let s = self.state();
            (s.panic_bp, s.panic_on, s.kind)
        };
        let Some(bp) = bp else { return };
        let verb = if on { "enable" } else { "disable" };
        let line = match kind {
            Kind::Lldb => format!("breakpoint {verb} {bp}"),
            Kind::Gdb => format!("{verb} {bp}"),
        };
        self.command(&line, Pending::Ignore);
    }

    /// A text line in the debug console.
    fn say(&self, text: &str) {
        self.to_client(&event(
            "output",
            Json::obj([
                ("category", Json::str("console")),
                ("output", Json::str(text)),
            ]),
        ));
    }
}

/// Serve the editor on stdio through `backend`; the exit code.
pub(crate) fn serve(backend: &Backend) -> i32 {
    let mut cmd = backend.command();
    let mut child = match cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).spawn() {
        Ok(c) => c,
        Err(e) => {
            eprintln!(
                "nabi debug: cannot start {}: {e}",
                cmd.get_program().display()
            );
            return 1;
        }
    };
    let shared = Arc::new(Shared {
        state: Mutex::new(State {
            kind: backend.kind,
            panic_on: true,
            panic_bp: None,
            next: OWN,
            pending: HashMap::default(),
            panicked: HashMap::default(),
            disconnecting: false,
        }),
        client: Mutex::new(std::io::stdout()),
        adapter: Mutex::new(child.stdin.take()),
    });
    let from = child.stdout.take().expect("piped");
    let pump = {
        let shared = Arc::clone(&shared);
        std::thread::spawn(move || from_adapter(&shared, &mut BufReader::new(from)))
    };
    let mut input = BufReader::new(std::io::stdin());
    while let Some(msg) = read_message(&mut input) {
        from_client(&shared, backend, msg);
    }
    // The editor is gone: so is the adapter's input.
    shared
        .adapter
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .take();
    let start = Instant::now();
    while matches!(child.try_wait(), Ok(None)) && start.elapsed() < Duration::from_secs(5) {
        std::thread::sleep(Duration::from_millis(20));
    }
    let _ = child.kill();
    let _ = child.wait();
    let _ = pump.join();
    0
}

/// A request or reply from the editor.
fn from_client(shared: &Shared, backend: &Backend, mut msg: Json) {
    if msg.get("type").as_str() != Some("request") {
        shared.to_adapter(&msg);
        return;
    }
    let command = msg.get("command").as_str().unwrap_or_default().to_owned();
    match command.as_str() {
        "launch" | "attach" => {
            let mut args = take(&mut msg, "arguments");
            let r = prepare(backend, &command, &mut args, &mut |t| shared.say(t));
            set(&mut msg, "arguments", args);
            match r {
                Ok(()) => shared.to_adapter(&msg),
                Err(e) => shared.to_client(&response(&msg, Err(e))),
            }
        }
        "setExceptionBreakpoints" => {
            let filters = msg.get("arguments").get("filters");
            let on = matches!(filters, Json::Arr(f) if f.iter().any(|f| f.as_str() == Some(PANIC)));
            shared.state().panic_on = on;
            shared.toggle();
            let verified = Json::obj([("verified", Json::Bool(true))]);
            let body = Json::obj([("breakpoints", Json::Arr(vec![verified; usize::from(on)]))]);
            shared.to_client(&response(&msg, Ok(body)));
        }
        "exceptionInfo" => {
            let thread = uint(msg.get("arguments").get("threadId"));
            let text = thread.and_then(|t| shared.state().panicked.get(&t).cloned());
            match text {
                Some(text) => {
                    let body = Json::obj([
                        ("exceptionId", Json::str(PANIC)),
                        ("description", Json::str(text)),
                        ("breakMode", Json::str("always")),
                    ]);
                    shared.to_client(&response(&msg, Ok(body)));
                }
                None => shared.to_adapter(&msg),
            }
        }
        "disconnect" | "terminate" => {
            shared.state().disconnecting = true;
            shared.to_adapter(&msg);
        }
        _ => shared.to_adapter(&msg),
    }
}

/// The adapter's messages, until it ends.
fn from_adapter(shared: &Shared, input: &mut impl std::io::BufRead) {
    while let Some(mut msg) = read_message(input) {
        match msg.get("type").as_str() {
            Some("response") => {
                let seq = uint(msg.get("request_seq")).unwrap_or(0);
                if seq >= OWN {
                    let why = shared.state().pending.remove(&seq);
                    if let Some(why) = why {
                        own_response(shared, why, &msg);
                    }
                    continue;
                }
                match msg.get("command").as_str() {
                    Some("initialize") => capabilities(&mut msg),
                    Some("stackTrace") => frames(&mut msg),
                    _ => {}
                }
                shared.to_client(&msg);
            }
            Some("event") => match msg.get("event").as_str() {
                Some("initialized") => {
                    shared.to_client(&msg);
                    let kind = shared.state().kind;
                    let line = match kind {
                        Kind::Lldb => format!("breakpoint set -n {PANIC_FN}"),
                        Kind::Gdb => format!("break {PANIC_FN}"),
                    };
                    shared.command(&line, Pending::PanicBreakpoint);
                }
                Some("stopped") if is_panic(&shared.state(), &msg) => {
                    // The text is read in the panicking frame: a debugger
                    // evaluates in no frame before it lists them.
                    let thread = msg.get("body").get("threadId").clone();
                    shared.request(
                        "stackTrace",
                        Json::obj([("threadId", thread), ("levels", Json::num(1))]),
                        Pending::PanicFrame(msg),
                    );
                }
                Some("continued") => {
                    shared.state().panicked.clear();
                    shared.to_client(&msg);
                }
                Some("breakpoint") if is_own_breakpoint(&shared.state(), &msg) => {}
                _ => shared.to_client(&msg),
            },
            _ => shared.to_client(&msg),
        }
    }
    // An adapter that ends without a `disconnect` crashed: end the session.
    if !shared.state().disconnecting {
        shared.say("nabi debug: the debug adapter exited\n");
        shared.to_client(&event("terminated", Json::obj([])));
    }
    let _ = shared
        .client
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .flush();
}

fn own_response(shared: &Shared, why: Pending, msg: &Json) {
    let result = msg.get("body").get("result").as_str().unwrap_or_default();
    match why {
        Pending::PanicBreakpoint => {
            // lldb: `Breakpoint 3: where = ..`; gdb: `Breakpoint 3 at ..`.
            let n = result.split_once("Breakpoint ").and_then(|(_, r)| {
                let d: String = r.chars().take_while(char::is_ascii_digit).collect();
                d.parse::<u64>().ok()
            });
            shared.state().panic_bp = n;
            if n.is_none() {
                shared.say(&format!(
                    "nabi debug: no breakpoint on panics ({PANIC_FN}): {}\n",
                    msg.get("message").as_str().unwrap_or(result)
                ));
            } else if !shared.state().panic_on {
                shared.toggle();
            }
        }
        Pending::PanicFrame(stop) => {
            let frame = match msg.get("body").get("stackFrames") {
                Json::Arr(f) => f.first().map(|f| f.get("id").clone()),
                _ => None,
            };
            let kind = shared.state().kind;
            // gdb parses in the frame's language, Rust in the runtime.
            let (expr, context) = match kind {
                Kind::Lldb => (PANIC_TEXT.to_owned(), "watch"),
                Kind::Gdb => (
                    format!("with language c -- with print elements 2000 -- print {PANIC_TEXT}"),
                    "repl",
                ),
            };
            let mut args = Json::obj([
                ("expression", Json::str(expr)),
                ("context", Json::str(context)),
            ]);
            if let Some(f) = frame {
                set(&mut args, "frameId", f);
            }
            shared.request("evaluate", args, Pending::PanicStop(stop));
        }
        Pending::PanicStop(mut stop) => {
            let text = c_string(result).unwrap_or_else(|| "panicked".to_owned());
            let thread = uint(stop.get("body").get("threadId"));
            if let Some(t) = thread {
                shared.state().panicked.insert(t, text.clone());
            }
            if let Some(body) = member(&mut stop, "body") {
                set(body, "reason", Json::str("exception"));
                set(body, "description", Json::str("panic"));
                set(body, "text", Json::str(text));
                take(body, "hitBreakpointIds");
            }
            shared.to_client(&stop);
        }
        Pending::Ignore => {}
    }
}

/// A `stopped` event at the panic breakpoint.
fn is_panic(s: &State, msg: &Json) -> bool {
    let Some(bp) = s.panic_bp else { return false };
    let body = msg.get("body");
    if body.get("reason").as_str() != Some("breakpoint") {
        return false;
    }
    if let Json::Arr(ids) = body.get("hitBreakpointIds") {
        return ids.iter().any(|i| uint(i) == Some(bp));
    }
    body.get("description")
        .as_str()
        .is_some_and(|d| d.starts_with(&format!("breakpoint {bp}.")))
}

/// A `breakpoint` event about the panic breakpoint, which the editor
/// did not set.
fn is_own_breakpoint(s: &State, msg: &Json) -> bool {
    s.panic_bp.is_some() && uint(msg.get("body").get("breakpoint").get("id")) == s.panic_bp
}

/// The `initialize` response: the one exception filter, `panic`.
fn capabilities(msg: &mut Json) {
    let Some(body) = member(msg, "body") else {
        return;
    };
    let filter = Json::obj([
        ("filter", Json::str(PANIC)),
        ("label", Json::str("Panics")),
        ("description", Json::str("Stop where the program panics")),
        ("default", Json::Bool(true)),
    ]);
    set(body, "exceptionBreakpointFilters", Json::Arr(vec![filter]));
    set(body, "supportsExceptionInfoRequest", Json::Bool(true));
}

/// A `stackTrace` response: Nabi names, the runtime's frames subtle.
fn frames(msg: &mut Json) {
    let Some(Json::Arr(frames)) = member(msg, "body").and_then(|b| member(b, "stackFrames")) else {
        return;
    };
    for f in frames {
        let name = f.get("name").as_str().unwrap_or_default();
        let name = strip_hash(&demangle_text(name));
        let src = f.get("source");
        let ext = src
            .get("path")
            .as_str()
            .or_else(|| src.get("name").as_str())
            .and_then(|p| std::path::Path::new(p).extension())
            .map(std::ffi::OsStr::to_ascii_lowercase);
        // The runtime is Rust (its frames in core:: too, once inlined);
        // a frame without source is a system library's.
        let runtime = name.starts_with("nabi_")
            || name.starts_with("nabir")
            || ext.as_ref().is_some_and(|x| x == "rs")
            || matches!(src, Json::Null);
        let nabi = ext.is_some_and(|x| x == "nabi");
        set(f, "name", Json::str(name));
        if !nabi && runtime {
            set(f, "presentationHint", Json::str("subtle"));
            if let Some(src) = member(f, "source") {
                set(src, "presentationHint", Json::str("deemphasize"));
            }
        }
    }
}

/// `nabir::panic_parts::h0123456789abcdef` without its Rust hash.
fn strip_hash(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    let mut rest = name;
    while let Some(at) = rest.find("::h") {
        let hex = &rest[at + 3..];
        let n = hex.bytes().take_while(u8::is_ascii_hexdigit).count();
        out.push_str(&rest[..at]);
        if n == 16 {
            rest = &hex[16..];
        } else {
            out.push_str("::h");
            rest = hex;
        }
    }
    out.push_str(rest);
    out
}

/// The text of the C string a debugger printed: `0x.. "text"` (lldb),
/// `0x.. <sym> "text"` (gdb).
fn c_string(printed: &str) -> Option<String> {
    let start = printed.find('"')?;
    let mut out = Vec::new();
    let mut bytes = printed.as_bytes()[start + 1..].iter().copied().peekable();
    loop {
        let b = bytes.next()?;
        match b {
            b'"' => break,
            b'\\' => match bytes.next()? {
                b'n' => out.push(b'\n'),
                b't' => out.push(b'\t'),
                // Octal, \000 the end (gdb).
                d @ b'0'..=b'7' => {
                    let mut v = u32::from(d - b'0');
                    for _ in 0..2 {
                        match bytes.peek() {
                            Some(&d @ b'0'..=b'7') => {
                                v = v * 8 + u32::from(d - b'0');
                                bytes.next();
                            }
                            _ => break,
                        }
                    }
                    if v == 0 {
                        break;
                    }
                    out.push(v as u8);
                }
                c => out.push(c),
            },
            b => out.push(b),
        }
    }
    Some(String::from_utf8_lossy(&out).into_owned())
}

/// An event message.
fn event(name: &str, body: Json) -> Json {
    Json::obj([
        ("seq", Json::num(0)),
        ("type", Json::str("event")),
        ("event", Json::str(name)),
        ("body", body),
    ])
}

/// The response to `req`: its body, or the error shown to the user.
fn response(req: &Json, r: Result<Json, String>) -> Json {
    let mut m = Json::obj([
        ("seq", Json::num(0)),
        ("type", Json::str("response")),
        ("request_seq", req.get("seq").clone()),
        ("command", req.get("command").clone()),
        ("success", Json::Bool(r.is_ok())),
    ]);
    match r {
        Ok(body) => set(&mut m, "body", body),
        Err(e) => set(&mut m, "message", Json::str(e)),
    }
    m
}

#[cfg(test)]
mod tests {
    use super::{c_string, strip_hash};

    #[test]
    fn panic_text_and_names() {
        assert_eq!(
            c_string(r#"0x0000000100034ea0 "panicked at a.nabi:2:3: \"x\"\n""#).as_deref(),
            Some("panicked at a.nabi:2:3: \"x\"\n")
        );
        assert_eq!(
            c_string(r#"0x4c2a0 <nabi_debug_panic_message> "boom""#).as_deref(),
            Some("boom")
        );
        assert_eq!(c_string("<error>"), None);
        assert_eq!(c_string(r#"$1 = 0x10 "ab\000" "#).as_deref(), Some("ab"));
        assert_eq!(
            c_string(r#""ab", 'c' <repeats 3 times>"#).as_deref(),
            Some("ab")
        );
        assert_eq!(c_string(r#""\303\251""#).as_deref(), Some("é"));
        assert_eq!(
            strip_hash("nabir::panic_parts::h84496eaf5f3a2c75 [opt]"),
            "nabir::panic_parts [opt]"
        );
        assert_eq!(strip_hash("a::hello"), "a::hello");
    }
}
