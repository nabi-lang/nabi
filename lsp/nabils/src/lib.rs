//! Language server over stdio (JSON-RPC 2.0 with `Content-Length`
//! framing, `nabils_protocol`), incremental text sync.
//!
//! Checks (`analysis::check`: front end and lints, no codegen) run in the
//! background, one at a time, on the latest text; queries answer at once
//! from the last check that type-checked, through the edit since when it
//! does not touch the position.
//!
//! Diagnostics go out for every file of an open buffer's package
//! (`sweep`), pushed or, for a client that pulls them, pulled (`pull`);
//! `settings` lists what the client may set.

mod actions;
mod calls;
mod completion;
mod definition;
mod derive;
mod diagnostics;
mod embed;
mod extract;
mod folding;
mod fragment;
mod highlight;
mod hints;
mod imports;
mod inline;
mod lens;
mod lines;
mod links;
mod manifest;
mod members;
mod pull;
mod references;
mod registry;
mod scope;
mod selection;
mod settings;
mod signature;
mod sweep;
mod symbols;
#[cfg(test)]
mod tests;
mod tokens;

#[allow(clippy::wildcard_imports)]
pub(crate) use crate::definition::*;
#[allow(clippy::wildcard_imports)]
pub(crate) use crate::diagnostics::*;
pub use crate::embed::Embedded;
pub use crate::registry::{Host, Index, Package, Release};
#[allow(clippy::wildcard_imports)]
pub(crate) use crate::tokens::*;
pub use nabils_protocol::path_to_uri;

use crate::references::Uses;
use nabic_ast::{Expr, ExprKind, ImplItem, Item, TraitItem};
use nabic_core::HashMap;
use nabic_diagnostic::{Code, Json, NabiDiagnostic, Span};
use nabic_hir::HirExprKind;
use nabic_hir::walk::{AstVisitor, walk_item, walk_stmt};
use nabic_interface::Session;
use nabic_lexer::{Lexer, TokenKind, TokenKind as K};
use nabic_tools::analysis::{Analysis, analyze, short_name};
use nabic_tools::cursor::{
    Delta, balanced_close, ident_at, is_ident_char, locals, name_range, parse_doc, resolve_local,
};
use nabic_tools::hover::{Member, hover, indexed_member, macro_hover, member_at};
use nabic_tools::lint::Levels;
use nabils_protocol::{offset, path_uri, range, read_message, uri_path, write_message};
use std::io::{BufRead, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, Instant};

/// The package manifest, beside its lock `nabi.lock`.
const MANIFEST: &str = "nabi.nabion";
/// The lock file beside it, also NABION.
const LOCK: &str = "nabi.lock";

pub(crate) struct Doc {
    text: String,
    /// Needs a compile (changed since the last one).
    dirty: bool,
    /// Inputs of the last check, including one that reported errors.
    inputs: Vec<PathBuf>,
    /// The last compile that type-checked: hover / definition /
    /// completion keep working while the buffer has errors.
    good: Option<Analysis>,
    /// The last check, when it had type errors: what it lowered, for
    /// hover where nothing type-checked yet (or an error is newer).
    partial: Option<Analysis>,
    /// The last published diagnostics and what they came from, for
    /// code actions.
    diags: Vec<(Json, NabiDiagnostic)>,
    /// The snapshot of the last check applied: an older one that ends
    /// later is dropped.
    shown: u64,
    /// The snapshot of the last check started: past `shown` while it runs.
    asked: u64,
    /// Another input or the dependencies changed after snapshot `n`
    /// (`Some(n)`), and no later check is in: positions do not tell what
    /// `good` still knows.
    moved: Option<u64>,
    /// Opened, saved or rechecked since its last check: with `checkOn:
    /// save`, only such a buffer is checked in the background.
    ready: bool,
}

/// What the server waits on: a client message, the end of input or a
/// finished check (its result waits in `Server::running`).
enum Event {
    Msg(Json),
    End,
    Checked,
    Swept,
}

/// A background check's result: the buffer, its snapshot and the check.
type Done = (String, u64, Analysis);

/// A check ready to run off the server thread.
type Job = Box<dyn FnOnce() -> Analysis + Send>;

/// Quiet time after an edit before a check starts: a burst of keystrokes
/// costs one check.
const SETTLE: Duration = Duration::from_millis(30);

/// `(dependent, dependency)` of `--extern-dep`.
type Pair = (String, String);

/// A package's dependencies as `nabic` takes them.
#[derive(Clone, Default)]
pub struct Externs {
    /// `--extern` pairs ready to check with.
    pub externs: Vec<(String, PathBuf)>,
    /// `--extern-dep` pairs: each package sees only its own.
    pub deps: Vec<(String, String)>,
}

/// The dependencies of the package in a directory (or, outside every
/// package, the environment's).
pub type Deps = Box<dyn FnMut(&Path) -> Result<Externs, String> + Send>;

/// What the client said it can do at `initialize`.
#[derive(Default)]
struct Client {
    /// It registers file watchers on request.
    watch: bool,
    /// It takes snippets in completion items.
    snippets: bool,
    /// It pulls diagnostics: none are pushed.
    pull: bool,
    refresh: Refresh,
    config: Config,
}

/// The `workspace/*/refresh` requests the client takes.
#[derive(Default)]
struct Refresh {
    diagnostics: bool,
    hints: bool,
}

/// How the client gives its settings.
#[derive(Default)]
struct Config {
    /// It answers `workspace/configuration`.
    pull: bool,
    /// It registers `workspace/didChangeConfiguration` on request.
    watch: bool,
}

/// How the server runs.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    /// `serve`: checks and sweeps on threads of their own; `nabi.add`
    /// runs `nabi`.
    Serve,
    /// `Embedded`, driven by its host: checks and sweeps run on the
    /// calling thread, and no process is run.
    Embedded,
}

struct Server<W> {
    out: W,
    bootstrap: Vec<PathBuf>,
    /// For a buffer no resolved directory covers.
    externs: Vec<(String, PathBuf)>,
    deps: Option<Deps>,
    /// The cached package index, for manifests.
    index: Option<Box<dyn Index>>,
    /// `deps` by directory, until a manifest or lock changes.
    resolved: HashMap<PathBuf, Externs>,
    /// The editor's workspace folders.
    folders: Vec<PathBuf>,
    client: Client,
    levels: Levels,
    docs: HashMap<String, Doc>,
    /// Operator tokens by package directory (`operator_tokens`), until
    /// the next edit.
    ops: HashMap<PathBuf, Vec<String>>,
    /// `initialize` came.
    initialized: bool,
    shutdown: bool,
    /// Where finished background checks report.
    events: mpsc::Sender<Event>,
    /// The running background check's result, once it is done.
    running: Option<mpsc::Receiver<Done>>,
    /// Snapshots taken so far.
    seq: u64,
    /// The last buffer edit.
    edited: Option<Instant>,
    /// The last semantic tokens sent for each buffer, and their result id.
    tokens: HashMap<String, (String, Vec<u32>)>,
    /// Semantic token results sent so far.
    token_ids: u64,
    /// The code lens commands the client runs (`lens`).
    commands: Vec<String>,
    settings: settings::Settings,
    /// Every file's last diagnostics, by path.
    reports: HashMap<PathBuf, pull::Report>,
    /// Diagnostic result ids handed out so far.
    report_ids: u64,
    /// Some report changed since the client was last told.
    stale: bool,
    /// A `workspace/diagnostic` waiting for news.
    held: Option<pull::Held>,
    /// Package directories waiting for a sweep.
    sweeps: Vec<PathBuf>,
    /// The running sweep's result, once it is done.
    sweeping: Option<mpsc::Receiver<sweep::Swept>>,
    /// The closed files each package's last sweep reported.
    swept: HashMap<PathBuf, Vec<PathBuf>>,
    mode: Mode,
}

/// Serve `input` until `exit` or EOF, linting at `levels`; exit code 0
/// after `shutdown`, else 1 (LSP spec).
pub fn serve(
    input: impl BufRead + Send + 'static,
    out: impl Write,
    bootstrap: Vec<PathBuf>,
    externs: Vec<(String, PathBuf)>,
    levels: impl Into<Levels>,
) -> i32 {
    serve_with(input, out, bootstrap, externs, levels, Host::default())
}

/// `serve` with what `nabi` gives: `host.deps`, `host.index`.
///
/// Each buffer is checked with the dependencies `host.deps` gives for
/// its package, resolved again when a manifest or lock changes;
/// `externs` serve the buffers outside every package. `host.index`
/// completes manifests.
pub fn serve_with(
    input: impl BufRead + Send + 'static,
    out: impl Write,
    bootstrap: Vec<PathBuf>,
    externs: Vec<(String, PathBuf)>,
    levels: impl Into<Levels>,
    host: Host,
) -> i32 {
    if std::io::stdin().is_terminal() {
        eprintln!(
            "nabils speaks the language server protocol on stdin; start it from an editor \
             (see `nabi help lsp`)"
        );
    }
    // A panic of the server loop ends it; only a compile's is isolated.
    nabic_tools::analysis::fatal_here();
    let (tx, rx) = mpsc::channel();
    let reader = tx.clone();
    std::thread::spawn(move || {
        let mut input = input;
        while let Some(msg) = read_message(&mut input) {
            if reader.send(Event::Msg(msg)).is_err() {
                break;
            }
        }
        let _ = reader.send(Event::End);
    });
    let mut server = Server::new(out, bootstrap, externs, levels.into(), host, tx);
    let mut ended = false;
    loop {
        // Wait for the next event; with a check due, only until it is.
        let due = match (server.due(), server.sweep_due()) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
        let due = due.map(|w| if ended { Duration::ZERO } else { w });
        let first = match due {
            Some(wait) if wait.is_zero() => rx.try_recv().ok(),
            Some(wait) => match rx.recv_timeout(wait) {
                Ok(e) => Some(e),
                Err(mpsc::RecvTimeoutError::Timeout) => None,
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            },
            None if ended && server.running.is_none() && server.sweeping.is_none() => break,
            None => match rx.recv() {
                Ok(e) => Some(e),
                Err(_) => break,
            },
        };
        // Everything already queued first: a burst of edits costs one
        // check, and a request cancelled meanwhile is not answered.
        let batch: Vec<Event> = first.into_iter().chain(rx.try_iter()).collect();
        let cancelled: Vec<String> = batch
            .iter()
            .filter_map(|e| match e {
                Event::Msg(m) if m.get("method").as_str() == Some("$/cancelRequest") => {
                    Some(m.get("params").get("id").to_string())
                }
                _ => None,
            })
            .collect();
        for event in batch {
            match event {
                Event::Msg(msg) => {
                    let id = msg.get("id");
                    if !matches!(id, Json::Null)
                        && msg.get("method").as_str().is_some()
                        && cancelled.contains(&id.to_string())
                    {
                        server.error(id, -32800, "request cancelled".to_owned());
                        continue;
                    }
                    if let Some(code) = server.handle(&msg) {
                        return code;
                    }
                }
                Event::End => ended = true,
                Event::Checked => server.checked(),
                Event::Swept => server.swept(),
            }
        }
        if server.due().is_some_and(|w| ended || w.is_zero()) {
            server.start_check();
        }
        if server.sweep_due().is_some_and(|w| ended || w.is_zero()) {
            server.start_sweep();
        }
        server.diagnostics_changed();
    }
    if !server.initialized {
        eprintln!("nabils: input ended before the editor sent `initialize`");
        return 1;
    }
    i32::from(!server.shutdown)
}

/// The name of the incremental stores for checks of root `root`, which
/// stay in memory: an edit checks what it changed, not the program.
fn kept_for(root: &Path) -> PathBuf {
    nabic_interface::incremental_in_memory();
    let id = nabic_core::hash::fnv(root.as_os_str().as_encoded_bytes());
    PathBuf::from(format!("nabils-{id:016x}"))
}

impl<W: Write> Server<W> {
    fn new(
        out: W,
        bootstrap: Vec<PathBuf>,
        externs: Vec<(String, PathBuf)>,
        levels: Levels,
        host: Host,
        events: mpsc::Sender<Event>,
    ) -> Self {
        Self {
            out,
            bootstrap,
            externs,
            deps: host.deps,
            index: host.index,
            resolved: HashMap::default(),
            folders: Vec::new(),
            client: Client::default(),
            levels,
            docs: HashMap::default(),
            ops: HashMap::default(),
            initialized: false,
            shutdown: false,
            events,
            running: None,
            seq: 0,
            edited: None,
            tokens: HashMap::default(),
            token_ids: 0,
            commands: Vec::new(),
            settings: settings::Settings::default(),
            reports: HashMap::default(),
            report_ids: 0,
            stale: false,
            held: None,
            sweeps: Vec::new(),
            sweeping: None,
            swept: HashMap::default(),
            mode: Mode::Serve,
        }
    }

    fn send(&mut self, msg: &Json) {
        write_message(&mut self.out, msg);
    }

    fn error(&mut self, id: &Json, code: i32, message: String) {
        self.send(&Json::obj([
            ("jsonrpc", Json::str("2.0")),
            ("id", id.clone()),
            (
                "error",
                Json::obj([("code", Json::num(code)), ("message", Json::str(message))]),
            ),
        ]));
    }

    fn reply(&mut self, id: &Json, result: Json) {
        self.send(&Json::obj([
            ("jsonrpc", Json::str("2.0")),
            ("id", id.clone()),
            ("result", result),
        ]));
    }

    /// Returns the exit code on `exit`.
    fn handle(&mut self, msg: &Json) -> Option<i32> {
        let method = msg.get("method").as_str().unwrap_or("");
        let id = msg.get("id");
        let params = msg.get("params");
        let uri = params
            .get("textDocument")
            .get("uri")
            .as_str()
            .unwrap_or("")
            .to_owned();
        self.initialized |= method == "initialize";
        let result = match method {
            // A reply to one of our requests.
            "" if !matches!(id, Json::Null) => {
                self.answered(id, msg.get("result"));
                return None;
            }
            "initialize" => {
                self.workspace(params);
                self.initialize_result()
            }
            "initialized" => {
                self.initialized_now();
                return None;
            }
            "workspace/didChangeConfiguration" => {
                if self.client.config.pull {
                    self.pull_settings();
                } else {
                    self.configure(params.get("settings"));
                }
                return None;
            }
            "$/cancelRequest" => {
                self.cancel_held(params.get("id"));
                return None;
            }
            "textDocument/diagnostic" => self.pull(&uri, params.get("previousResultId").as_str()),
            "workspace/diagnostic" => self.pull_workspace(id, params)?,
            "textDocument/rangeFormatting" => self.format_range(&uri, params.get("range")),
            "workspace/didChangeWorkspaceFolders" => {
                let event = params.get("event");
                let paths = |k: &str| match event.get(k) {
                    Json::Arr(fs) => fs
                        .iter()
                        .filter_map(|f| f.get("uri").as_str().map(uri_path))
                        .collect(),
                    _ => Vec::new(),
                };
                let (added, removed): (Vec<PathBuf>, Vec<PathBuf>) =
                    (paths("added"), paths("removed"));
                self.folders.retain(|f| !removed.contains(f));
                self.folders.extend(added);
                self.deps_changed();
                return None;
            }
            "workspace/didChangeWatchedFiles" => {
                self.watched(params.get("changes"));
                return None;
            }
            "textDocument/didSave" => {
                self.saved(&uri_path(&uri));
                return None;
            }
            "shutdown" => {
                // What was typed last is checked and published first.
                self.flush();
                self.shutdown = true;
                if let Some((held, _)) = self.held.take() {
                    self.reply(&held, Json::obj([("items", Json::Arr(Vec::new()))]));
                }
                Json::Null
            }
            "exit" => return Some(i32::from(!self.shutdown)),
            "textDocument/didOpen" | "textDocument/didChange" => {
                let text = if method == "textDocument/didOpen" {
                    params
                        .get("textDocument")
                        .get("text")
                        .as_str()
                        .map(str::to_owned)
                } else {
                    let old = self.docs.get(&uri).map_or("", |d| d.text.as_str());
                    apply_changes(old, params.get("contentChanges"))
                };
                if let Some(text) = text {
                    let path = uri_path(&uri);
                    let opened = method == "textDocument/didOpen";
                    if opened {
                        self.reopened(&uri, &path);
                    }
                    let doc = self.docs.entry(uri).or_insert(Doc {
                        text: String::new(),
                        dirty: true,
                        inputs: vec![path.clone()],
                        good: None,
                        partial: None,
                        diags: Vec::new(),
                        shown: 0,
                        asked: 0,
                        moved: None,
                        ready: true,
                    });
                    doc.text = text;
                    doc.dirty = true;
                    doc.ready |= opened;
                    self.edited = Some(Instant::now());
                    self.invalidate(&path);
                    if opened || !self.settings.on_save {
                        self.sweep_later(&path);
                    }
                }
                return None;
            }
            "textDocument/didClose" => {
                self.docs.remove(&uri);
                self.tokens.remove(&uri);
                let path = uri_path(&uri);
                self.invalidate(&path);
                self.publish(&uri, Vec::new());
                self.sweep_later(&path);
                return None;
            }
            "textDocument/semanticTokens/full"
            | "textDocument/semanticTokens/full/delta"
            | "textDocument/semanticTokens/range" => self.semantic(method, &uri, params),
            "textDocument/foldingRange" => {
                let found = self
                    .docs
                    .get(&uri)
                    .map(|d| folding::folding_ranges(&d.text));
                Json::Arr(found.unwrap_or_default())
            }
            "textDocument/selectionRange" => {
                let found = self.docs.get(&uri).map(|d| {
                    let at: Vec<usize> = match params.get("positions") {
                        Json::Arr(ps) => ps.iter().map(|p| pos_offset(&d.text, p)).collect(),
                        _ => Vec::new(),
                    };
                    selection::selection_ranges(&d.text, &at)
                });
                Json::Arr(found.unwrap_or_default())
            }
            "textDocument/documentHighlight" => {
                let ops = self.operator_tokens(&uri_path(&uri));
                let key = uri_path(&uri).display().to_string();
                let found = self.docs.get(&uri).map(|d| {
                    let off = pos_offset(&d.text, params.get("position"));
                    highlight::highlights(d, &key, off, &ops)
                });
                Json::Arr(found.unwrap_or_default())
            }
            "textDocument/documentLink" => {
                let found = self
                    .docs
                    .get(&uri)
                    .map(|d| links::document_links(&d.text, &uri_path(&uri)));
                Json::Arr(found.unwrap_or_default())
            }
            "textDocument/codeLens" => {
                let found = self
                    .docs
                    .get(&uri)
                    .map(|d| lens::code_lenses(&uri, &d.text, &self.commands));
                Json::Arr(found.unwrap_or_default())
            }
            "workspace/executeCommand" => {
                let args: Vec<String> = match params.get("arguments") {
                    Json::Arr(a) => a
                        .iter()
                        .filter_map(|x| x.as_str().map(str::to_owned))
                        .collect(),
                    _ => Vec::new(),
                };
                if params.get("command").as_str() != Some(actions::NABI_ADD) || args.is_empty() {
                    self.error(id, -32602, "unknown command".to_owned());
                    return None;
                }
                if self.mode == Mode::Embedded {
                    let why = "this server cannot run `nabi`; run `nabi add` in a terminal";
                    self.error(id, -32603, why.to_owned());
                    return None;
                }
                if let Err(why) = actions::nabi_add(&args[0], &args[1..]) {
                    self.error(id, -32603, why);
                    return None;
                }
                // The manifest changed: every check may.
                self.deps_changed();
                Json::Null
            }
            "textDocument/codeAction" => {
                self.wait_check(&uri);
                if self.docs.get(&uri).is_some_and(|d| d.dirty) {
                    self.refresh(&uri);
                }
                let found = self.docs.get(&uri).map(|d| {
                    let (ctx, at) = (params.get("context"), params.get("range"));
                    actions::code_actions(&uri, d, ctx, at)
                });
                let mut found = found.unwrap_or_default();
                if self.mode == Mode::Embedded {
                    // `nabi.add` runs `nabi`.
                    found.retain(|a| {
                        a.get("command").get("command").as_str() != Some(actions::NABI_ADD)
                    });
                }
                Json::Arr(found)
            }
            "textDocument/inlayHint" => {
                self.wait_check(&uri);
                if self
                    .docs
                    .get(&uri)
                    .is_some_and(|d| d.dirty || d.moved.is_some())
                {
                    self.refresh(&uri);
                }
                if self.settings.inlay_hints {
                    self.inlay_hints(&uri, params.get("range"))
                } else {
                    Json::Arr(Vec::new())
                }
            }
            "completionItem/resolve" => {
                let uri = params.get("data").get("u").as_str().unwrap_or("");
                let doc = self.docs.get(uri);
                completion::resolve(params, doc)
            }
            "workspace/symbol" => {
                self.flush();
                self.workspace_symbols(params.get("query").as_str().unwrap_or(""))
            }
            "callHierarchy/incomingCalls" | "callHierarchy/outgoingCalls" => {
                self.flush();
                self.calls(method, params.get("item"))
            }
            "textDocument/completion" | "textDocument/hover" if is_manifest(&uri_path(&uri)) => {
                self.manifest_query(method, &uri, params.get("position"))
            }
            "textDocument/completion"
                if params.get("context").get("triggerCharacter").as_str() == Some("\"") =>
            {
                // `"` completes only in a manifest.
                Json::Null
            }
            "textDocument/hover"
            | "textDocument/definition"
            | "textDocument/typeDefinition"
            | "textDocument/implementation"
            | "textDocument/prepareCallHierarchy"
            | "textDocument/documentSymbol"
            | "textDocument/completion"
            | "textDocument/signatureHelp"
            | "textDocument/references"
            | "textDocument/rename"
            | "textDocument/prepareRename"
            | "textDocument/formatting" => {
                let pos = params.get("position");
                let line = pos.get("line").as_u32().unwrap_or(0);
                let col = pos.get("character").as_u32().unwrap_or(0);
                if self.needs_check(method, &uri, line, col) {
                    // The running check of this text, else one now.
                    self.wait_check(&uri);
                    if self
                        .docs
                        .get(&uri)
                        .is_some_and(|d| d.dirty || d.moved.is_some())
                    {
                        self.refresh(&uri);
                    }
                }
                let new_name = params.get("newName").as_str();
                let renamed = match method {
                    "textDocument/rename" => {
                        Some(self.rename(&uri, line, col, new_name.unwrap_or("")))
                    }
                    "textDocument/prepareRename" => Some(self.prepare_rename(&uri, line, col)),
                    _ => None,
                };
                if let Some(r) = renamed {
                    match r {
                        Ok(v) => v,
                        Err(why) => {
                            self.error(id, -32602, why);
                            return None;
                        }
                    }
                } else {
                    let ops = if method == "textDocument/formatting" {
                        self.operator_tokens(&uri_path(&uri))
                    } else {
                        Vec::new()
                    };
                    self.query(method, &uri, line, col, &ops)
                        .unwrap_or(Json::Null)
                }
            }
            _ if matches!(id, Json::Null) => return None,
            _ => {
                self.error(id, -32601, format!("unsupported method `{method}`"));
                return None;
            }
        };
        self.reply(id, result);
        None
    }

    fn initialize_result(&self) -> Json {
        let mut caps = Json::obj([
            (
                "textDocumentSync",
                Json::obj([
                    ("openClose", Json::Bool(true)),
                    ("change", Json::num(2)),
                    ("save", Json::obj([("includeText", Json::Bool(false))])),
                ]),
            ),
            (
                "workspace",
                Json::obj([(
                    "workspaceFolders",
                    Json::obj([
                        ("supported", Json::Bool(true)),
                        ("changeNotifications", Json::Bool(true)),
                    ]),
                )]),
            ),
            ("hoverProvider", Json::Bool(true)),
            ("definitionProvider", Json::Bool(true)),
            ("referencesProvider", Json::Bool(true)),
            ("implementationProvider", Json::Bool(true)),
            ("typeDefinitionProvider", Json::Bool(true)),
            ("callHierarchyProvider", Json::Bool(true)),
            ("workspaceSymbolProvider", Json::Bool(true)),
            ("inlayHintProvider", Json::Bool(true)),
            ("foldingRangeProvider", Json::Bool(true)),
            ("selectionRangeProvider", Json::Bool(true)),
            ("documentHighlightProvider", Json::Bool(true)),
            (
                "documentLinkProvider",
                Json::obj([("resolveProvider", Json::Bool(false))]),
            ),
            (
                "renameProvider",
                Json::obj([("prepareProvider", Json::Bool(true))]),
            ),
            (
                "codeActionProvider",
                Json::obj([(
                    "codeActionKinds",
                    Json::Arr(actions::KINDS.iter().map(|k| Json::str(*k)).collect()),
                )]),
            ),
            (
                "signatureHelpProvider",
                Json::obj([(
                    "triggerCharacters",
                    Json::Arr(vec![Json::str("("), Json::str(",")]),
                )]),
            ),
            ("documentSymbolProvider", Json::Bool(true)),
            ("documentFormattingProvider", Json::Bool(true)),
            ("documentRangeFormattingProvider", Json::Bool(true)),
            (
                "completionProvider",
                Json::obj([
                    (
                        "triggerCharacters",
                        Json::Arr(vec![Json::str("."), Json::str(":"), Json::str("\"")]),
                    ),
                    ("resolveProvider", Json::Bool(true)),
                ]),
            ),
            (
                "semanticTokensProvider",
                Json::obj([
                    (
                        "legend",
                        Json::obj([
                            ("tokenTypes", strings(&tokens::TOKEN_TYPES)),
                            ("tokenModifiers", strings(&tokens::TOKEN_MODIFIERS)),
                        ]),
                    ),
                    ("full", Json::obj([("delta", Json::Bool(true))])),
                    ("range", Json::Bool(true)),
                ]),
            ),
        ]);
        if let Json::Obj(fields) = &mut caps {
            if self.mode == Mode::Serve {
                fields.push((
                    "executeCommandProvider".to_owned(),
                    Json::obj([("commands", Json::Arr(vec![Json::str(actions::NABI_ADD)]))]),
                ));
            }
            // Lenses only for a client that runs their commands.
            if !self.commands.is_empty() {
                fields.push((
                    "codeLensProvider".to_owned(),
                    Json::obj([("resolveProvider", Json::Bool(false))]),
                ));
            }
            // Pulled diagnostics only for a client that pulls.
            if self.client.pull {
                fields.push((
                    "diagnosticProvider".to_owned(),
                    Json::obj([
                        ("identifier", Json::str("nabi")),
                        ("interFileDependencies", Json::Bool(true)),
                        ("workspaceDiagnostics", Json::Bool(true)),
                    ]),
                ));
            }
        }
        Json::obj([
            ("capabilities", caps),
            (
                "serverInfo",
                Json::obj([
                    ("name", Json::str("nabils")),
                    ("version", Json::str(env!("CARGO_PKG_VERSION"))),
                ]),
            ),
        ])
    }

    /// `initialized`: register what the client registers on request,
    /// ask for its settings, check the folders' packages.
    fn initialized_now(&mut self) {
        if self.client.watch {
            self.watch_manifests();
        }
        if self.client.config.watch {
            self.watch_settings();
        }
        if self.client.config.pull {
            self.pull_settings();
        }
        let folders = self.folders.clone();
        for f in folders {
            if let Some(root) = nabic_interface::root_file(&f) {
                self.sweep_later(&root);
            }
        }
    }

    /// The client's reply `result` to our request `id`.
    fn answered(&mut self, id: &Json, result: &Json) {
        if id.as_str() != Some(settings::CONFIG_ID) {
            return;
        }
        if let Json::Arr(vs) = result {
            let v = vs.first().cloned().unwrap_or(Json::Null);
            self.configure(&v);
        }
    }

    /// `workspace/didChangeWatchedFiles`: a manifest or lock changes
    /// the dependencies; a source file its package's closed files.
    fn watched(&mut self, changes: &Json) {
        let paths: Vec<PathBuf> = match changes {
            Json::Arr(cs) => cs
                .iter()
                .filter_map(|c| c.get("uri").as_str().map(uri_path))
                .collect(),
            _ => Vec::new(),
        };
        if paths.iter().any(|p| is_manifest(p)) {
            self.deps_changed();
        }
        for p in paths
            .iter()
            .filter(|p| p.extension().is_some_and(|x| x == "nabi"))
        {
            self.sweep_later(p);
        }
    }

    /// `textDocument/didSave` of `path`: the buffers reading it are due
    /// a check (`checkOn: save`), and its package a sweep.
    fn saved(&mut self, path: &Path) {
        if is_manifest(path) {
            self.deps_changed();
        }
        for (u, doc) in &mut self.docs {
            if uri_path(u) == path || doc.inputs.iter().any(|p| p == path) {
                doc.ready = true;
            }
        }
        self.sweep_later(path);
    }

    /// `textDocument/rangeFormatting` of `at` in `uri`.
    fn format_range(&mut self, uri: &str, at: &Json) -> Json {
        let path = uri_path(uri);
        let ops = self.operator_tokens(&path);
        let found = self.docs.get(uri).and_then(|d| {
            let s = pos_offset(&d.text, at.get("start"));
            let e = pos_offset(&d.text, at.get("end"));
            fragment::format_range(&path, &d.text, s, e, &ops)
        });
        found.map_or(Json::Null, Json::Arr)
    }

    /// `initialize`'s workspace folders (else `rootUri` / `rootPath`) and
    /// whether the client watches files for us.
    fn workspace(&mut self, params: &Json) {
        self.folders = match params.get("workspaceFolders") {
            Json::Arr(fs) => fs
                .iter()
                .filter_map(|f| f.get("uri").as_str().map(uri_path))
                .collect(),
            _ => Vec::new(),
        };
        if self.folders.is_empty() {
            let root = params.get("rootUri").as_str().map(uri_path);
            let root = root.or_else(|| params.get("rootPath").as_str().map(PathBuf::from));
            self.folders.extend(root);
        }
        self.client.watch = params
            .get("capabilities")
            .get("workspace")
            .get("didChangeWatchedFiles")
            .get("dynamicRegistration")
            == &Json::Bool(true);
        self.client.snippets = params
            .get("capabilities")
            .get("textDocument")
            .get("completion")
            .get("completionItem")
            .get("snippetSupport")
            == &Json::Bool(true);
        self.commands = lens::client_commands(params);
        let caps = params.get("capabilities");
        let ws = caps.get("workspace");
        self.client.pull = matches!(caps.get("textDocument").get("diagnostic"), Json::Obj(_));
        let yes = |v: &Json| v == &Json::Bool(true);
        self.client.refresh = Refresh {
            diagnostics: yes(ws.get("diagnostics").get("refreshSupport")),
            hints: yes(ws.get("inlayHint").get("refreshSupport")),
        };
        self.client.config = Config {
            pull: yes(ws.get("configuration")),
            watch: yes(ws.get("didChangeConfiguration").get("dynamicRegistration")),
        };
        self.configure(params.get("initializationOptions"));
    }

    /// `textDocument/semanticTokens/full`, `/full/delta` and `/range`.
    fn semantic(&mut self, method: &str, uri: &str, params: &Json) -> Json {
        let ops = self.operator_tokens(&uri_path(uri));
        let Some(doc) = self.docs.get(uri) else {
            return Json::Null;
        };
        let text = doc.text.as_str();
        let sems = classify(text, &ops);
        if method == "textDocument/semanticTokens/range" {
            let r = params.get("range");
            let (s, e) = (
                pos_offset(text, r.get("start")),
                pos_offset(text, r.get("end")),
            );
            let data = encode(text, &in_range(&sems, s, e));
            return Json::obj([("data", numbers(&data))]);
        }
        let data = encode(text, &sems);
        self.token_ids += 1;
        let id = self.token_ids.to_string();
        let old = self.tokens.insert(uri.to_owned(), (id.clone(), data));
        let data = &self.tokens[uri].1;
        let prev = params.get("previousResultId").as_str();
        match old.filter(|(o, _)| method.ends_with("/delta") && Some(o.as_str()) == prev) {
            Some((_, old)) => {
                let (start, delete, new) = token_edit(&old, data);
                let edits = if delete == 0 && new.is_empty() {
                    Vec::new()
                } else {
                    vec![Json::obj([
                        ("start", Json::num(start as u32)),
                        ("deleteCount", Json::num(delete as u32)),
                        ("data", numbers(&new)),
                    ])]
                };
                Json::obj([("resultId", Json::Str(id)), ("edits", Json::Arr(edits))])
            }
            None => Json::obj([("resultId", Json::Str(id)), ("data", numbers(data))]),
        }
    }

    /// Ask the client to report changes of every manifest and lock.
    fn watch_manifests(&mut self) {
        let watcher = |glob: &str| Json::obj([("globPattern", Json::str(glob))]);
        self.send(&Json::obj([
            ("jsonrpc", Json::str("2.0")),
            ("id", Json::str("nabils-watch")),
            ("method", Json::str("client/registerCapability")),
            (
                "params",
                Json::obj([(
                    "registrations",
                    Json::Arr(vec![Json::obj([
                        ("id", Json::str("nabils-manifests")),
                        ("method", Json::str("workspace/didChangeWatchedFiles")),
                        (
                            "registerOptions",
                            Json::obj([(
                                "watchers",
                                Json::Arr(vec![
                                    watcher("**/nabi.nabion"),
                                    watcher("**/nabi.lock"),
                                    watcher("**/*.nabi"),
                                ]),
                            )]),
                        ),
                    ])]),
                )]),
            ),
        ]));
    }

    /// A manifest, lock or workspace folder changed: resolve again, check
    /// every buffer again.
    fn deps_changed(&mut self) {
        self.resolved.clear();
        self.recheck();
    }

    /// What every check compiles with changed: check every buffer and
    /// package again.
    fn recheck(&mut self) {
        self.ops.clear();
        let seq = self.seq;
        for doc in self.docs.values_mut() {
            doc.dirty = true;
            doc.ready = true;
            doc.moved = Some(seq);
        }
        let paths: Vec<PathBuf> = self.docs.keys().map(|u| uri_path(u)).collect();
        for p in paths {
            self.sweep_later(&p);
        }
    }

    /// `uri` opens: a sweep's report of its file (maybe under another
    /// spelling of its URI) gives way to the buffer's.
    fn reopened(&mut self, uri: &str, path: &Path) {
        let old = self
            .reports
            .get(path)
            .filter(|r| r.uri != uri && !r.items.is_empty())
            .map(|r| r.uri.clone());
        if let Some(old) = old {
            self.publish(&old, Vec::new());
        }
    }

    /// Where the dependencies of a check of `path` come from: its package
    /// (the nearest directory above with a manifest or a root file), else
    /// the workspace folder holding it.
    fn deps_dir(&self, path: &Path) -> Option<PathBuf> {
        self.deps.as_ref()?;
        let package = path.ancestors().skip(1).find(|d| {
            d.join(MANIFEST).is_file()
                || d.join("src/main.nabi").is_file()
                || d.join("src/lib.nabi").is_file()
        });
        package
            .or_else(|| {
                self.folders
                    .iter()
                    .map(PathBuf::as_path)
                    .find(|f| path.starts_with(f))
            })
            .map(Path::to_path_buf)
    }

    /// Resolve the dependencies of `path`'s directory, once until they
    /// change; a failure is said once and checks without them.
    fn ensure_deps(&mut self, path: &Path) {
        let Some(dir) = self.deps_dir(path) else {
            return;
        };
        if self.resolved.contains_key(&dir) {
            return;
        }
        let Some(deps) = self.deps.as_mut() else {
            return;
        };
        let found = deps(&dir).unwrap_or_else(|e| {
            let msg = format!("nabils: dependencies of {}: {e}", dir.display());
            self.send(&Json::obj([
                ("jsonrpc", Json::str("2.0")),
                ("method", Json::str("window/showMessage")),
                (
                    "params",
                    Json::obj([("type", Json::num(2)), ("message", Json::str(msg))]),
                ),
            ]));
            Externs::default()
        });
        self.resolved.insert(dir, found);
    }

    /// The `--extern`s a check of `path` uses, and their `--extern-dep`s.
    fn externs_of(&self, path: &Path) -> (&[(String, PathBuf)], &[Pair]) {
        match self.deps_dir(path).and_then(|d| self.resolved.get(&d)) {
            Some(e) => (&e.externs, &e.deps),
            None => (&self.externs, &[]),
        }
    }

    /// The packages a file of `path`'s package names by its own `use`:
    /// its direct dependencies and its own library (by code name).
    fn direct_deps(&self, path: &Path) -> Vec<String> {
        let (externs, deps) = self.externs_of(path);
        let pkg = nabic_interface::discover(path)
            .ok()
            .filter(|p| !p.anonymous);
        let own = pkg.as_ref().map(|p| nabic_interface::code_name(&p.name));
        let mut out: Vec<String> = externs
            .iter()
            .map(|(n, _)| n)
            .filter(|n| {
                // Another package's dependency only: not ours to name.
                let theirs = deps.iter().any(|(_, d)| d == *n);
                let ours = deps.iter().any(|(p, d)| d == *n && Some(p) == own.as_ref());
                ours || !theirs
            })
            .cloned()
            .collect();
        if pkg.as_ref().is_some_and(|p| p.library.is_some()) {
            out.extend(own);
        }
        out
    }

    /// The operator tokens the files of `path`'s package lex: its own
    /// and its dependencies' exported ones (none outside a package).
    fn operator_tokens(&mut self, path: &Path) -> Vec<String> {
        let Some(pkg) = nabic_interface::discover(path)
            .ok()
            .filter(|p| !p.anonymous)
        else {
            return Vec::new();
        };
        if let Some(ops) = self.ops.get(&pkg.dir) {
            return ops.clone();
        }
        let roots: Vec<PathBuf> = std::iter::once(pkg.root.clone())
            .chain(pkg.library.clone())
            .collect();
        self.ensure_deps(path);
        let ops = self.session(false, path).operator_tokens(&roots);
        self.ops.insert(pkg.dir, ops.clone());
        ops
    }

    /// An edited or closed buffer changes every check that read it.
    fn invalidate(&mut self, path: &Path) {
        self.ops.clear();
        let seq = self.seq;
        for (uri, doc) in &mut self.docs {
            if doc.inputs.iter().any(|p| p == path) {
                doc.dirty = true;
                if uri_path(uri) != path {
                    doc.moved = Some(seq);
                }
            }
        }
    }

    /// A session for checking `path`, with its dependencies.
    fn session(&self, anonymous: bool, path: &Path) -> Session {
        let mut s = Session::new();
        for b in &self.bootstrap {
            s.add_bootstrap_file(b.clone());
        }
        let (externs, deps) = self.externs_of(path);
        for (n, p) in externs {
            s.add_extern(n.clone(), p.clone());
        }
        for (d, n) in deps {
            s.add_extern_dep(d.clone(), n.clone());
        }
        s.set_anonymous(anonymous);
        for c in self.settings.cfg_flags() {
            s.add_cfg(c);
        }
        // Submodule files as edited.
        for (uri, d) in &self.docs {
            s.add_buffer(uri_path(uri), d.text.clone());
        }
        s
    }

    /// Check `text` as buffer `path` now.
    fn compile(&self, path: &Path, text: &str) -> Analysis {
        (self.prepare(path, text))()
    }

    /// The check of `text` as buffer `path`: the package root with this
    /// buffer as root or the root as open / on disk; files outside any
    /// package are anonymous. Open buffers stand for their files. With both
    /// root files, a file the library reaches is the library's, any
    /// other the executable's, which mounts the library (as edited) as
    /// dependency `<name>`.
    fn prepare(&self, path: &Path, text: &str) -> Job {
        let levels = self.check_levels();
        let Some(pkg) = nabic_interface::discover(path)
            .ok()
            .filter(|p| !p.anonymous)
        else {
            let mut session = self.session(true, path);
            session.set_incremental(Some(kept_for(path)));
            let root = Root {
                session,
                text: text.to_owned(),
                path: path.to_path_buf(),
            };
            return Box::new(move || root.check(&levels));
        };
        let abs = |p: &Path| std::path::absolute(p).unwrap_or_else(|_| p.to_path_buf());
        let lib = pkg
            .library_target()
            .filter(|_| abs(&pkg.root) != path)
            .map(|lib| self.root(&abs(&lib.root), path, text, None));
        let library = pkg.library.as_deref().map(|l| (pkg.name.as_str(), abs(l)));
        let main = self.root(&abs(&pkg.root), path, text, library);
        let key = path.display().to_string();
        Box::new(move || {
            if let Some(lib) = lib {
                let a = lib.check(&levels);
                if a.source_map.files().iter().any(|(p, _)| *p == key) {
                    return a;
                }
            }
            main.check(&levels)
        })
    }

    /// Root `root` for buffer `path`, with `library` (name and
    /// `src/lib.nabi`) as a dependency.
    fn root(&self, root: &Path, path: &Path, text: &str, library: Option<(&str, PathBuf)>) -> Root {
        let mut session = self.session(false, path);
        session.set_incremental(Some(kept_for(root)));
        if let Some((name, lib)) = library {
            let name = nabic_interface::code_name(name);
            session.add_extern(name.clone(), lib);
            session.set_own_library(Some(name));
        }
        if root == path {
            return Root {
                session,
                text: text.to_owned(),
                path: path.to_path_buf(),
            };
        }
        // By path: the editor's URI spelling may differ from ours.
        let open = self
            .docs
            .iter()
            .find(|(uri, _)| uri_path(uri) == root)
            .map(|(_, d)| d.text.clone());
        let text = open
            .or_else(|| std::fs::read_to_string(root).ok())
            .unwrap_or_default();
        Root {
            session,
            text,
            path: root.to_path_buf(),
        }
    }

    /// Whether `method` at `line:col` waits for a check of the buffer:
    /// references and rename edit by its current text, and a query with
    /// no type-checked compile yet or on text edited since has nothing
    /// to answer from.
    fn needs_check(&self, method: &str, uri: &str, line: u32, col: u32) -> bool {
        let Some(doc) = self.docs.get(uri) else {
            return false;
        };
        let text_only = matches!(
            method,
            "textDocument/documentSymbol" | "textDocument/formatting"
        );
        if doc.moved.is_some() && !text_only {
            return true;
        }
        // A check of the current text still running counts as not done.
        if !doc.dirty && doc.asked <= doc.shown {
            return false;
        }
        match method {
            "textDocument/references"
            | "textDocument/rename"
            | "textDocument/prepareRename"
            | "textDocument/prepareCallHierarchy" => true,
            "textDocument/hover"
            | "textDocument/definition"
            | "textDocument/typeDefinition"
            | "textDocument/implementation" => {
                let key = uri_path(uri).display().to_string();
                let off = offset(&doc.text, line, col);
                doc.good
                    .as_ref()
                    .is_none_or(|a| view(a, &key, &doc.text, off).is_none())
            }
            "textDocument/documentSymbol" | "textDocument/formatting" => false,
            _ => doc.good.is_none(),
        }
    }

    /// How long until a background check is due; `None` while one runs
    /// or no buffer needs one.
    fn due(&self) -> Option<Duration> {
        if self.running.is_some() || !self.docs.values().any(|d| self.ready(d)) {
            return None;
        }
        Some(
            self.edited
                .map_or(Duration::ZERO, |t| SETTLE.saturating_sub(t.elapsed())),
        )
    }

    /// Check a dirty buffer in the background; `checked` takes the
    /// result.
    fn start_check(&mut self) {
        let Some(uri) = self
            .docs
            .iter()
            .filter(|(_, d)| self.ready(d))
            .map(|(u, _)| u.clone())
            .min()
        else {
            return;
        };
        let Some((seq, job)) = self.snapshot(&uri) else {
            return;
        };
        if self.mode == Mode::Embedded {
            let a = job();
            self.apply(&uri, seq, a);
            return;
        }
        let (done, result) = mpsc::channel();
        self.running = Some(result);
        let events = self.events.clone();
        std::thread::spawn(move || {
            let _ = done.send((uri, seq, job()));
            let _ = events.send(Event::Checked);
        });
    }

    /// `doc` waits for a background check: edited, and with `checkOn:
    /// save` opened or saved since.
    const fn ready(&self, doc: &Doc) -> bool {
        doc.dirty && (doc.ready || !self.settings.on_save)
    }

    /// Wait for the background check of `uri` when one runs: until it is
    /// in, the buffer is clean but its diagnostics and analysis are older.
    fn wait_check(&mut self, uri: &str) {
        if self.docs.get(uri).is_none_or(|d| d.asked <= d.shown) {
            return;
        }
        if let Some(Ok((uri, seq, a))) = self.running.take().map(|r| r.recv()) {
            self.apply(&uri, seq, a);
        }
    }

    /// Take the background check's result if it is done.
    fn checked(&mut self) {
        let Some(Ok((uri, seq, a))) = self.running.as_ref().map(mpsc::Receiver::try_recv) else {
            return;
        };
        self.running = None;
        self.apply(&uri, seq, a);
    }

    /// Wait for the running check, then check every buffer edited since.
    fn flush(&mut self) {
        if let Some(Ok((uri, seq, a))) = self.running.take().map(|r| r.recv()) {
            self.apply(&uri, seq, a);
        }
        let dirty: Vec<String> = self
            .docs
            .iter()
            .filter(|(_, d)| d.dirty)
            .map(|(u, _)| u.clone())
            .collect();
        for uri in dirty {
            self.refresh(&uri);
        }
    }

    /// Recompile a buffer now and publish its diagnostics.
    fn refresh(&mut self, uri: &str) {
        if let Some((seq, job)) = self.snapshot(uri) {
            let a = job();
            self.apply(uri, seq, a);
        }
    }

    /// The check of `uri`'s text as it is now, marking the buffer clean;
    /// `None` when there is nothing to compile (a `.nabion` file is
    /// checked here, at once).
    fn snapshot(&mut self, uri: &str) -> Option<(u64, Job)> {
        let doc = self.docs.get(uri)?;
        let path = uri_path(uri);
        // A `.nabion` data file (`nabi.nabion`, the package manifest) or the
        // lock file is one NABION value, not a module: only its syntax is
        // checked here.
        if path.extension().is_some_and(|x| x == "nabion")
            || path.file_name().is_some_and(|n| n == LOCK)
        {
            let diags = match nabic_nabion::parse(&doc.text) {
                Ok(_) => Vec::new(),
                Err(e) => {
                    let d = NabiDiagnostic::error(Code::SYNTAX, e.span, &e.message);
                    vec![(diag_json(&d, uri, &doc.text), d)]
                }
            };
            let doc = self.docs.get_mut(uri).expect("checked above");
            doc.dirty = false;
            doc.ready = false;
            let json = diags.iter().map(|(j, _)| j.clone()).collect();
            doc.diags = diags;
            self.publish(uri, json);
            return None;
        }
        self.ensure_deps(&path);
        let doc = self.docs.get(uri).expect("checked above");
        let job = self.prepare(&path, &doc.text);
        self.seq += 1;
        let doc = self.docs.get_mut(uri).expect("checked above");
        doc.dirty = false;
        doc.ready = false;
        doc.asked = self.seq;
        Some((self.seq, job))
    }

    /// Take the check of snapshot `seq` of `uri`: its type-checked
    /// result serves queries; its diagnostics are published unless the
    /// buffer changed since (they would point into older text).
    fn apply(&mut self, uri: &str, seq: u64, a: Analysis) {
        let Some(doc) = self.docs.get_mut(uri).filter(|d| d.shown < seq) else {
            return;
        };
        doc.shown = seq;
        if doc.moved.is_some_and(|m| seq > m) {
            doc.moved = None;
        }
        let key = uri_path(uri).display().to_string();
        if !a.source_map.files().is_empty() {
            doc.inputs = a
                .source_map
                .files()
                .iter()
                .map(|(p, _)| PathBuf::from(p))
                .collect();
        }
        let diags = (!doc.dirty).then(|| {
            a.diags
                .iter()
                .filter(|d| a.diag_path(d).is_none_or(|p| p == key))
                .map(|d| {
                    let span = d.primary.as_ref().map_or_default(|l| l.span);
                    let j = diag_json(d, uri, a.file(span).map_or("", |(_, t)| t.as_str()));
                    (j, d.clone())
                })
                .collect::<Vec<_>>()
        });
        match (&a.hir, a.partial) {
            (Some(_), true) => doc.partial = Some(a),
            (Some(_), false) => {
                doc.good = Some(a);
                doc.partial = None;
            }
            (None, _) => doc.partial = None,
        }
        if let Some(diags) = diags {
            let json = diags.iter().map(|(j, _)| j.clone()).collect();
            doc.diags = diags;
            self.publish(uri, json);
        }
    }

    /// `textDocument/rename`: an item of the package in every file of it
    /// (`uses`), else every reference in the buffer (`references`) when
    /// the name is declared in it.
    fn rename(&self, uri: &str, line: u32, col: u32, new_name: &str) -> Result<Json, String> {
        if nabic_lexer::token::keyword_kind(new_name).is_some() {
            return Err(format!("`{new_name}` is a keyword, not a valid name"));
        }
        let ident = new_name.starts_with(|c: char| c == '_' || c.is_alphabetic())
            && new_name.chars().all(is_ident_char);
        if !ident {
            return Err(format!("`{new_name}` is not a valid name"));
        }
        let doc = self.docs.get(uri).ok_or("unknown document")?;
        let text = doc.text.as_str();
        let key = uri_path(uri).display().to_string();
        let off = offset(text, line, col);
        if let Some(uses) = self.uses(uri, off)? {
            if let Some(why) = uses.foreign {
                return Err(format!("cannot rename `{}`: {why}", uses.name));
            }
            let changes = uses
                .files
                .into_iter()
                .map(|(u, t, refs)| {
                    let edits = refs
                        .into_iter()
                        .map(|(s, e)| {
                            Json::obj([
                                ("range", range(&t, s, e)),
                                ("newText", Json::str(new_name)),
                            ])
                        })
                        .collect();
                    (u, Json::Arr(edits))
                })
                .collect();
            return Ok(Json::obj([("changes", Json::Obj(changes))]));
        }
        let refs = renamable(doc, &key, off)?.ok_or("nothing to rename here")?;
        let edits = refs
            .into_iter()
            .map(|(s, e)| {
                Json::obj([
                    ("range", range(text, s, e)),
                    ("newText", Json::str(new_name)),
                ])
            })
            .collect();
        Ok(Json::obj([(
            "changes",
            Json::obj([(uri, Json::Arr(edits))]),
        )]))
    }

    /// `textDocument/prepareRename`: the name under the cursor when
    /// `rename` would take it, else why not.
    fn prepare_rename(&self, uri: &str, line: u32, col: u32) -> Result<Json, String> {
        let doc = self.docs.get(uri).ok_or("unknown document")?;
        let text = doc.text.as_str();
        let key = uri_path(uri).display().to_string();
        let off = offset(text, line, col);
        if let Some((name, _)) = ident_at(text, off)
            && nabic_lexer::token::keyword_kind(name).is_some()
        {
            return Err(format!("`{name}` is a keyword"));
        }
        match self.uses(uri, off)? {
            Some(Uses {
                name,
                foreign: Some(why),
                ..
            }) => return Err(format!("cannot rename `{name}`: {why}")),
            Some(_) => {}
            None => {
                if renamable(doc, &key, off)?.is_none() {
                    return Ok(Json::Null);
                }
            }
        }
        let (name, start) = ident_at(text, off).expect("uses or renamable found it");
        Ok(Json::obj([
            ("range", range(text, start, start + name.len())),
            ("placeholder", Json::str(name)),
        ]))
    }

    /// `ops`: the operator tokens of `formatting`.
    /// Completion or hover in a manifest or lock buffer, from its text and
    /// the cached index.
    fn manifest_query(&mut self, method: &str, uri: &str, pos: &Json) -> Json {
        // Its syntax check is quick: published first, as for any query.
        if self.docs.get(uri).is_some_and(|d| d.dirty) {
            self.refresh(uri);
        }
        let Some(doc) = self.docs.get(uri) else {
            return Json::Null;
        };
        let path = uri_path(uri);
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
        let line = pos.get("line").as_u32().unwrap_or(0);
        let col = pos.get("character").as_u32().unwrap_or(0);
        let off = offset(&doc.text, line, col);
        let index = self.index.as_deref_mut();
        let found = if method == "textDocument/hover" {
            manifest::hover(name, &doc.text, off, index)
        } else {
            manifest::complete(name, &doc.text, off, index)
        };
        found.unwrap_or(Json::Null)
    }

    fn query(&self, method: &str, uri: &str, line: u32, col: u32, ops: &[String]) -> Option<Json> {
        let doc = self.docs.get(uri)?;
        let text = doc.text.as_str();
        let path = uri_path(uri);
        let key = path.display().to_string();
        let off = offset(text, line, col);
        match method {
            "textDocument/formatting" => {
                let new = nabic_tools::fmt::format_file_with(&path, text, ops).ok()?;
                Some(Json::Arr(if new == text {
                    Vec::new()
                } else {
                    vec![Json::obj([
                        ("range", range(text, 0, text.len())),
                        ("newText", Json::Str(new)),
                    ])]
                }))
            }
            "textDocument/documentSymbol" => {
                let program = parse_doc(text, &key);
                let (toks, _) = nabic_lexer::Lexer::new(text, key).lex_all();
                let shape = Shape { text, toks };
                Some(Json::Arr(
                    program
                        .items
                        .iter()
                        .filter_map(|i| shape.symbol(i))
                        .collect(),
                ))
            }
            "textDocument/hover" => {
                // On a `name!(..)` call, show its expansion in place.
                // A check with type errors: what it typed; else the last
                // check that type-checked.
                let from = |a: &Analysis| {
                    let (old, at) = view(a, &key, text, off)?;
                    hover(a, &key, old, at)
                };
                let value = macro_hover(text, off)
                    .or_else(|| {
                        doc.partial
                            .as_ref()
                            .and_then(from)
                            .filter(|h| !h.contains("{unknown}"))
                    })
                    .or_else(|| from(doc.good.as_ref()?))?;
                Some(Json::obj([(
                    "contents",
                    Json::obj([("kind", Json::str("markdown")), ("value", Json::str(value))]),
                )]))
            }
            "textDocument/definition" => {
                let good = doc.good.as_ref();
                let (vtext, voff) = match good {
                    Some(a) => view(a, &key, text, off)?,
                    None => (text, off),
                };
                let (file, def_text, from, to) = definition_in(good, &key, vtext, voff)?;
                if file != key {
                    return Some(location_at(&path_uri(Path::new(&file)), def_text, from, to));
                }
                // This buffer: from the checked text to the text now.
                let (from, to) = if vtext == text {
                    (from, to)
                } else {
                    let d = Delta::new(vtext, text);
                    (d.to_new(from)?, d.to_new(to)?)
                };
                Some(location_at(uri, text, from, to))
            }
            "textDocument/typeDefinition" => self.type_definition(doc, &key, off),
            "textDocument/implementation" => self.implementation(doc, &key, off),
            "textDocument/prepareCallHierarchy" => {
                let a = doc.good.as_ref()?;
                let (vtext, voff) = view(a, &key, text, off)?;
                let f = calls::fn_at(a, &key, vtext, voff)?;
                let item = calls::prepare(a, &key, f)?;
                Some(Json::Arr(vec![item]))
            }
            "textDocument/references" => {
                if let Some(uses) = self.uses(uri, off).ok().flatten() {
                    return Some(Json::Arr(
                        uses.files
                            .iter()
                            .flat_map(|(u, t, refs)| {
                                refs.iter().map(|&(s, e)| location_at(u, t, s, e))
                            })
                            .collect(),
                    ));
                }
                let refs = references(doc, &key, off)?;
                Some(Json::Arr(
                    refs.into_iter()
                        .map(|(s, e)| location_at(uri, text, s, e))
                        .collect(),
                ))
            }
            "textDocument/signatureHelp" => {
                let compile = |t: &str| self.compile(&path, t);
                signature::signature_help(text, &key, off, compile, doc.good.as_ref())
            }
            "textDocument/completion" => {
                let compile = |t: &str| self.compile(&path, t);
                let good = doc.good.as_ref();
                let direct = self.direct_deps(&path);
                let open = |p: &str| nabic_core::in_toolchain(p) || direct.iter().any(|d| d == p);
                let (_, found) = nabic_tools::complete::complete_with(
                    text,
                    &key,
                    off,
                    compile,
                    good,
                    &[],
                    Some(&open),
                );
                Some(completion::items(
                    uri,
                    text,
                    off,
                    found,
                    self.client.snippets,
                ))
            }
            _ => None,
        }
    }
}

/// A root file to check and the session to check it in.
struct Root {
    session: Session,
    text: String,
    path: PathBuf,
}

impl Root {
    fn check(self, levels: &Levels) -> Analysis {
        analyze(self.session, &self.text, &self.path, levels)
    }
}

/// `a`'s text of buffer `key` and the position there of `off` in
/// `text`, the buffer now; `None` when the name at `off` was edited
/// since `a`.
fn view<'a>(a: &'a Analysis, key: &str, text: &'a str, off: usize) -> Option<(&'a str, usize)> {
    let Some(old) = a.text_of(key).filter(|t| *t != text) else {
        return Some((text, off));
    };
    let d = Delta::new(old, text);
    let (from, to) = ident_at(text, off).map_or((off, off), |(n, s)| (s, s + n.len()));
    let at = d
        .to_old(from)
        .and_then(|_| d.to_old(to))
        .and_then(|_| d.to_old(off))?;
    Some((old, at))
}

/// Where the name at `off` in `text` (buffer `key` as `good` checked
/// it) is defined: file, its text and the name's byte range.
fn definition_in<'a>(
    good: Option<&'a Analysis>,
    key: &str,
    text: &'a str,
    off: usize,
) -> Option<(String, &'a str, usize, usize)> {
    definition_with(good, key, text, &parse_doc(text, key), off)
}

/// `definition_in` with the buffer's AST `program` at hand.
pub(crate) fn definition_with<'a>(
    good: Option<&'a Analysis>,
    key: &str,
    text: &'a str,
    program: &nabic_ast::Program,
    off: usize,
) -> Option<(String, &'a str, usize, usize)> {
    let (ident, start) = ident_at(text, off)?;
    if let Some(m) = good.and_then(|a| member_at(a, key, text, ident, start)) {
        let (file, def_text) = good?.file(m.def_span())?;
        let (from, to) = m.name_range(def_text)?;
        return Some((file.clone(), def_text, from, to));
    }
    if let Some(m) = good.and_then(|a| indexed_member(a, key, text, ident, start)) {
        let (file, def_text) = good?.file(m.span)?;
        let (from, to) = name_range(def_text, m.span.start as usize, ident)
            .unwrap_or((m.span.start as usize, m.span.end as usize));
        return Some((file.clone(), def_text, from, to));
    }
    // A local: resolve through the scopes of the buffer's AST.
    if let Some(span) = resolve_local(program, off) {
        let (from, to) = name_range(text, span.start as usize, ident)
            .unwrap_or((span.start as usize, span.end as usize));
        return Some((key.to_owned(), text, from, to));
    }
    let good = good?;
    let span = definition(good, key, ident, off)?;
    let (file, def_text) = good.file(span)?;
    let (from, to) = name_range(def_text, span.start as usize, ident)
        .unwrap_or((span.start as usize, span.end as usize));
    Some((file.clone(), def_text, from, to))
}

/// The buffer's tokens, for item extents.
struct Shape<'t> {
    text: &'t str,
    toks: Vec<nabic_lexer::Token>,
}

impl Shape<'_> {
    /// The item whose keyword is at `start`: from its modifiers to its
    /// closing `}` or `;`.
    fn extent(&self, start: usize) -> (usize, usize) {
        let mut from = start;
        loop {
            let head = self.text[..from].trim_end();
            let Some(m) = ["pub(pkg)", "pub", "const", "unsafe", "async", "extern"]
                .into_iter()
                .find(|m| {
                    head.ends_with(m)
                        && !head[..head.len() - m.len()]
                            .chars()
                            .next_back()
                            .is_some_and(is_ident_char)
                })
            else {
                break;
            };
            from = head.len() - m.len();
        }
        let first = self
            .toks
            .partition_point(|t| (t.span.start as usize) < start);
        let mut depth = 0u32;
        for (i, t) in self.toks.iter().enumerate().skip(first) {
            match &t.kind {
                K::LParen | K::LBracket => depth += 1,
                K::RParen | K::RBracket => depth = depth.saturating_sub(1),
                K::LBrace if depth == 0 => {
                    let end =
                        balanced_close(&self.toks, i).map_or(t.span.end, |c| self.toks[c].span.end);
                    return (from, end as usize);
                }
                K::Semi if depth == 0 => return (from, t.span.end as usize),
                _ => {}
            }
        }
        (from, self.text.len())
    }

    /// LSP `DocumentSymbol` of an item.
    fn symbol(&self, item: &Item) -> Option<Json> {
        let fn_sym = |f: &nabic_ast::FnDef, kind: u32| self.sym(&f.name, kind, f.span, Vec::new());
        let (name, kind, children): (String, u32, Vec<Json>) = match item {
            Item::Fn(f) => return Some(fn_sym(f, 12)),
            Item::Struct(s) => (s.name.clone(), 23, Vec::new()),
            Item::Union(u) => (u.name.clone(), 23, Vec::new()),
            Item::Enum(e) => (e.name.clone(), 10, Vec::new()),
            Item::Trait(t) => (
                t.name.clone(),
                11,
                t.items
                    .iter()
                    .filter_map(|i| match i {
                        TraitItem::Method(f) => Some(fn_sym(f, 6)),
                        _ => None,
                    })
                    .collect(),
            ),
            Item::Impl(i) => {
                // `impl Tr for T` as written, up to the body. A derive's
                // generated impl (its span is the attribute's) is no symbol.
                let head = self.text.get(i.span.start as usize..)?;
                if !(head.starts_with("impl") || head.starts_with("unsafe")) {
                    return None;
                }
                let head = head.split('{').next().unwrap_or(head);
                (
                    head.split_whitespace().collect::<Vec<_>>().join(" "),
                    5,
                    i.items
                        .iter()
                        .filter_map(|i| match i {
                            ImplItem::Method(f) => Some(fn_sym(f, 6)),
                            _ => None,
                        })
                        .collect(),
                )
            }
            Item::Const(c) => (c.name.clone(), 14, Vec::new()),
            Item::Static(s) => (s.name.clone(), 13, Vec::new()),
            Item::TypeAlias(t) => (t.name.clone(), 26, Vec::new()),
            Item::Mod(m) => (
                m.name.clone(),
                2,
                m.items
                    .iter()
                    .flatten()
                    .filter_map(|i| self.symbol(i))
                    .collect(),
            ),
            Item::Use(_) | Item::Extern(_) => return None,
        };
        Some(self.sym(&name, kind, item.span(), children))
    }

    /// A symbol whose keyword is at `span`: `range` covers the item,
    /// `selectionRange` its name (an impl's head).
    fn sym(&self, name: &str, kind: u32, span: Span, children: Vec<Json>) -> Json {
        let start = span.start as usize;
        let (from, to) = self.extent(start);
        let (s, e) = if kind == 5 {
            let head = self.text[start..to].split('{').next().unwrap_or_default();
            (start, start + head.trim_end().len())
        } else {
            name_range(self.text, start, name)
                .filter(|r| r.1 <= to)
                .unwrap_or((start, span.end as usize))
        };
        Json::obj([
            ("name", Json::str(name)),
            ("kind", Json::num(kind)),
            ("range", range(self.text, from, to.max(e))),
            ("selectionRange", range(self.text, s, e)),
            ("children", Json::Arr(children)),
        ])
    }
}

/// The byte offset of LSP position `p` in `text`.
fn pos_offset(text: &str, p: &Json) -> usize {
    let line = p.get("line").as_u32().unwrap_or(0);
    let col = p.get("character").as_u32().unwrap_or(0);
    offset(text, line, col)
}

/// `old` with the `contentChanges` of a `didChange` applied in order: a
/// change with a range replaces it, one without is the whole text.
fn apply_changes(old: &str, changes: &Json) -> Option<String> {
    let Json::Arr(cs) = changes else {
        return None;
    };
    let mut text = old.to_owned();
    for c in cs {
        let new = c.get("text").as_str()?;
        match c.get("range") {
            Json::Null => new.clone_into(&mut text),
            r => {
                let s = pos_offset(&text, r.get("start"));
                let e = pos_offset(&text, r.get("end")).max(s);
                text.replace_range(s..e, new);
            }
        }
    }
    Some(text)
}

fn numbers(data: &[u32]) -> Json {
    Json::Arr(data.iter().map(|&n| Json::num(n)).collect())
}

fn strings(names: &[&str]) -> Json {
    Json::Arr(names.iter().map(|&n| Json::str(n)).collect())
}

fn location_at(uri: &str, text: &str, start: usize, end: usize) -> Json {
    Json::obj([("uri", Json::str(uri)), ("range", range(text, start, end))])
}

/// A manifest or lock: its change changes the dependencies.
fn is_manifest(path: &Path) -> bool {
    path.file_name()
        .is_some_and(|n| n == MANIFEST || n == "nabi.lock")
}
