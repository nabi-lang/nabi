//! A server fed one message at a time: a test sends, waits for what
//! comes back, then sends more (background checks and sweeps run in
//! between, as with an editor).

#[allow(clippy::wildcard_imports)]
use crate::tests::*;
use nabils_protocol::uri_path;
use std::io::{BufRead, Read, Write};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, mpsc};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// How long `wait` waits for a message.
const PATIENCE: Duration = Duration::from_secs(120);

/// Input arriving over a channel; the channel closing ends it.
struct Chan {
    rx: mpsc::Receiver<Vec<u8>>,
    buf: Vec<u8>,
    pos: usize,
}

impl Read for Chan {
    fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
        let n = {
            let b = self.fill_buf()?;
            let n = b.len().min(out.len());
            out[..n].copy_from_slice(&b[..n]);
            n
        };
        self.consume(n);
        Ok(n)
    }
}

impl BufRead for Chan {
    fn fill_buf(&mut self) -> std::io::Result<&[u8]> {
        if self.pos >= self.buf.len() {
            self.buf = self.rx.recv().unwrap_or_default();
            self.pos = 0;
        }
        Ok(&self.buf[self.pos..])
    }

    fn consume(&mut self, n: usize) {
        self.pos += n;
    }
}

/// Output the test reads while the server runs.
#[derive(Clone, Default)]
struct Shared(Arc<Mutex<Vec<u8>>>);

impl Write for Shared {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(b);
        Ok(b.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

pub(crate) struct Live {
    tx: Option<mpsc::Sender<Vec<u8>>>,
    out: Shared,
    /// Messages `wait` went past.
    seen: usize,
    server: Option<JoinHandle<i32>>,
}

impl Live {
    /// A server checking with core, sent `initialize` with `params`
    /// and `initialized`.
    pub(crate) fn start(params: Json) -> Self {
        // A failed assertion here fails the test; it is not parked as a
        // compile's panic would be.
        nabic_tools::analysis::fatal_here();
        let core = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../library/core/src/lib.nabi");
        let (tx, rx) = mpsc::channel();
        let out = Shared::default();
        let server_out = out.clone();
        let input = Chan {
            rx,
            buf: Vec::new(),
            pos: 0,
        };
        let server = std::thread::spawn(move || {
            serve(input, server_out, vec![core], Vec::new(), Vec::new())
        });
        let mut live = Self {
            tx: Some(tx),
            out,
            seen: 0,
            server: Some(server),
        };
        live.send(&request(1000, "initialize", params));
        live.wait(|m| m.get("id") == &Json::num(1000));
        live.send(&notify("initialized", Json::obj([])));
        live
    }

    pub(crate) fn send(&self, msg: &Json) {
        let tx = self.tx.as_ref().expect("still running");
        tx.send(frame(msg).into_bytes()).unwrap();
    }

    /// Every message so far.
    pub(crate) fn messages(&self) -> Vec<Json> {
        messages(&self.out.0.lock().unwrap())
    }

    /// The first message after those waited for so far that `pick`
    /// takes.
    pub(crate) fn wait(&mut self, pick: impl Fn(&Json) -> bool) -> Json {
        let start = Instant::now();
        loop {
            let msgs = self.messages();
            if let Some(i) = (self.seen..msgs.len()).find(|&i| pick(&msgs[i])) {
                self.seen = i + 1;
                return msgs[i].clone();
            }
            assert!(
                start.elapsed() < PATIENCE,
                "nothing came; got {:?}",
                &msgs[self.seen..]
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// `shutdown`, `exit`: every message, and the exit code.
    pub(crate) fn finish(mut self) -> (Vec<Json>, i32) {
        self.send(&request(1001, "shutdown", Json::Null));
        self.send(&notify("exit", Json::Null));
        self.tx = None;
        let code = self.server.take().unwrap().join().unwrap();
        (self.messages(), code)
    }
}

/// A fresh directory holding `files` (relative path, text).
pub(crate) fn tree(name: &str, files: &[(&str, &str)]) -> PathBuf {
    let dir = nabic_core::tmp::test_dir(name);
    let _ = std::fs::remove_dir_all(&dir);
    for (f, text) in files {
        let path = dir.join(f);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }
    // As the server spells it.
    std::path::absolute(&dir).unwrap()
}

pub(crate) fn uri_of(path: &Path) -> String {
    path_to_uri(&path.display().to_string(), cfg!(windows))
}

pub(crate) fn open(uri: &str, text: &str) -> Json {
    notify(
        "textDocument/didOpen",
        Json::obj([(
            "textDocument",
            Json::obj([
                ("uri", Json::str(uri)),
                ("languageId", Json::str("nabi")),
                ("version", Json::num(1)),
                ("text", Json::str(text)),
            ]),
        )]),
    )
}

/// A `publishDiagnostics` for file `path`, matched as a path.
pub(crate) fn published_for(m: &Json, path: &Path) -> bool {
    m.get("method").as_str() == Some("textDocument/publishDiagnostics")
        && m.get("params")
            .get("uri")
            .as_str()
            .is_some_and(|u| uri_path(u) == path)
}

/// The diagnostics of a `publishDiagnostics`.
pub(crate) fn diags(m: &Json) -> Vec<Json> {
    match m.get("params").get("diagnostics") {
        Json::Arr(ds) => ds.clone(),
        d => panic!("diagnostics: {d}"),
    }
}

/// Whether `ds` holds an error.
pub(crate) fn has_error(ds: &[Json]) -> bool {
    ds.iter().any(|d| d.get("severity") == &Json::num(1))
}
