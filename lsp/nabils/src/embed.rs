//! The server driven by its host, one message at a time, with no
//! threads and no processes: for wasm, where `serve` cannot run.
//!
//! Checks and sweeps run on the calling thread: a message runs those
//! due at once, `idle` the ones waiting for edits to settle. Every call
//! returns the messages the server sent meanwhile, each one JSON text.

#[allow(clippy::wildcard_imports)]
use crate::*;

/// A language server fed by its host (`message`, `idle`).
pub struct Embedded {
    server: Server<Vec<u8>>,
    /// The code `exit` ended with.
    exit: Option<i32>,
}

impl Embedded {
    /// A server checking with library roots `bootstrap` and the
    /// packages `externs` (`--extern` pairs), linting at the default
    /// levels (the client's settings may change them).
    pub fn new(bootstrap: Vec<PathBuf>, externs: Vec<(String, PathBuf)>) -> Self {
        // The events of background work: none here.
        let (tx, _) = mpsc::channel();
        let mut server = Server::new(
            Vec::new(),
            bootstrap,
            externs,
            Levels::from(Vec::new()),
            Host::default(),
            tx,
        );
        server.mode = Mode::Embedded;
        Self { server, exit: None }
    }

    /// Mount package `name` from its root file `root` for every check
    /// from now on.
    pub fn add_extern(&mut self, name: &str, root: PathBuf) {
        self.server.externs.retain(|(n, _)| n != name);
        self.server.externs.push((name.to_owned(), root));
        self.server.recheck();
    }

    /// Handle JSON-RPC message `msg`, then run the checks due now.
    pub fn message(&mut self, msg: &str) -> Vec<String> {
        match Json::parse(msg) {
            Ok(m) => {
                if let Some(code) = self.server.handle(&m) {
                    self.exit = Some(code);
                }
            }
            Err(e) => self
                .server
                .error(&Json::Null, -32700, format!("parse error: {e}")),
        }
        self.run(false);
        self.take()
    }

    /// Run every check and sweep waiting for edits to settle.
    pub fn idle(&mut self) -> Vec<String> {
        self.run(true);
        self.take()
    }

    /// How long until `idle` has work; `None` when it has none.
    pub fn due(&self) -> Option<Duration> {
        match (self.server.due(), self.server.sweep_due()) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }

    /// The exit code once `exit` came: 0 after `shutdown`, else 1.
    pub const fn exit_code(&self) -> Option<i32> {
        self.exit
    }

    /// Run the checks due (with `all`, every waiting one), then the sweeps.
    fn run(&mut self, all: bool) {
        let now = |w: Option<Duration>| w.is_some_and(|w| all || w.is_zero());
        while now(self.server.due()) {
            self.server.start_check();
        }
        while now(self.server.sweep_due()) {
            self.server.start_sweep();
        }
        self.server.diagnostics_changed();
    }

    /// The messages sent since the last call.
    fn take(&mut self) -> Vec<String> {
        let out = std::mem::take(&mut self.server.out);
        let mut input = out.as_slice();
        let mut msgs = Vec::new();
        while let Some(m) = read_message(&mut input) {
            msgs.push(m.to_string());
        }
        msgs
    }
}
