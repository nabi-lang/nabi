//! Client settings: `initializationOptions`, `workspace/didChangeConfiguration`
//! and, when the client answers it, `workspace/configuration` (section
//! `nabi`). Every key is optional; a missing or malformed one keeps its
//! default, and other keys (the editor's own) are left alone.
//!
//! ```json
//! {
//!   "checkOn": "change",          // or "save": background checks wait for a save
//!   "inlayHints": true,           // false: no inlay hints
//!   "packageDiagnostics": true,   // false: diagnostics of open buffers only
//!   "cfg": ["flag", "key=value"], // extra `--cfg`s for every check
//!   "features": ["name"],         // package features (`--cfg=feature=name`)
//!   "lints": { "dead_code": "allow" } // lint levels over the command line's
//! }
//! ```
//!
//! The whole object may also come wrapped as `{"nabi": {...}}`.

#[allow(clippy::wildcard_imports)]
use crate::*;
use nabic_tools::lint::Level;

/// The configuration section the server asks for.
pub(crate) const SECTION: &str = "nabi";

/// Id of our `workspace/configuration` request.
pub(crate) const CONFIG_ID: &str = "nabils-config";

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Settings {
    /// `checkOn: "save"`: an edited buffer is checked in the background
    /// only once saved (queries still check what they need).
    pub(crate) on_save: bool,
    pub(crate) inlay_hints: bool,
    /// Diagnostics for every file of an open buffer's package.
    pub(crate) package: bool,
    pub(crate) cfg: Vec<String>,
    pub(crate) features: Vec<String>,
    pub(crate) lints: Vec<(Level, String)>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            on_save: false,
            inlay_hints: true,
            package: true,
            cfg: Vec::new(),
            features: Vec::new(),
            lints: Vec::new(),
        }
    }
}

impl Settings {
    /// The settings `v` gives, and what was wrong in it (each says what
    /// to write instead).
    pub(crate) fn parse(v: &Json) -> (Self, Vec<String>) {
        let v = match v.get(SECTION) {
            Json::Obj(_) => v.get(SECTION),
            _ => v,
        };
        let mut s = Self::default();
        let mut bad = Vec::new();
        let Json::Obj(fields) = v else {
            return (s, bad);
        };
        for (k, x) in fields {
            match (k.as_str(), x) {
                ("checkOn", Json::Str(w)) if w == "change" || w == "save" => {
                    s.on_save = w == "save";
                }
                ("checkOn", _) => bad.push(format!(
                    "`checkOn` is {x}; write \"change\" (check while typing) or \"save\""
                )),
                ("inlayHints", Json::Bool(b)) => s.inlay_hints = *b,
                ("packageDiagnostics", Json::Bool(b)) => s.package = *b,
                ("inlayHints" | "packageDiagnostics", _) => {
                    bad.push(format!("`{k}` is {x}; write true or false"));
                }
                ("cfg" | "features", _) => match strings_of(x) {
                    Some(list) if k == "cfg" => s.cfg = list,
                    Some(list) => s.features = list,
                    None => bad.push(format!(
                        "`{k}` is {x}; write a list of strings, like [\"name\"]"
                    )),
                },
                ("lints", Json::Obj(ls)) => {
                    for (name, level) in ls {
                        match level.as_str().and_then(Level::parse) {
                            Some(l) => s.lints.push((l, name.clone())),
                            None => bad.push(format!(
                                "lint `{name}` is {level}; write \"allow\", \"warn\" or \"deny\""
                            )),
                        }
                    }
                }
                ("lints", _) => bad.push(format!(
                    "`lints` is {x}; write an object like {{\"dead_code\": \"allow\"}}"
                )),
                // The client's own settings share the section.
                _ => {}
            }
        }
        (s, bad)
    }

    /// Whether checks change with `other`: what they compile with.
    pub(crate) fn same_checks(&self, other: &Self) -> bool {
        self.cfg == other.cfg && self.features == other.features && self.lints == other.lints
    }

    /// The `--cfg`s a check gets.
    pub(crate) fn cfg_flags(&self) -> impl Iterator<Item = String> + '_ {
        let features = self.features.iter().map(|f| format!("feature={f}"));
        self.cfg.iter().cloned().chain(features)
    }
}

fn strings_of(x: &Json) -> Option<Vec<String>> {
    let Json::Arr(xs) = x else {
        return None;
    };
    xs.iter().map(|x| x.as_str().map(str::to_owned)).collect()
}

impl<W: Write> Server<W> {
    /// Take settings `v` (a null keeps the current ones): what checks
    /// compile with changed, every check runs again.
    pub(crate) fn configure(&mut self, v: &Json) {
        if matches!(v, Json::Null) {
            return;
        }
        let (new, bad) = Settings::parse(v);
        for why in bad {
            self.log(2, &format!("nabils: setting {why}"));
        }
        let old = std::mem::replace(&mut self.settings, new);
        if !old.same_checks(&self.settings) {
            self.recheck();
        }
        if old.package && !self.settings.package {
            self.clear_package();
        }
        if old.inlay_hints != self.settings.inlay_hints && self.client.refresh.hints {
            self.request("nabils-hints", "workspace/inlayHint/refresh", Json::Null);
        }
    }

    /// Ask the client for section `nabi` of its settings.
    pub(crate) fn pull_settings(&mut self) {
        let item = Json::obj([("section", Json::str(SECTION))]);
        self.request(
            CONFIG_ID,
            "workspace/configuration",
            Json::obj([("items", Json::Arr(vec![item]))]),
        );
    }

    /// Ask the client to send `workspace/didChangeConfiguration`.
    pub(crate) fn watch_settings(&mut self) {
        let reg = Json::obj([
            ("id", Json::str("nabils-settings")),
            ("method", Json::str("workspace/didChangeConfiguration")),
            (
                "registerOptions",
                Json::obj([("section", Json::str(SECTION))]),
            ),
        ]);
        self.request(
            "nabils-settings",
            "client/registerCapability",
            Json::obj([("registrations", Json::Arr(vec![reg]))]),
        );
    }

    /// The lint levels a check uses: the command line's, then the
    /// settings'.
    pub(crate) fn check_levels(&self) -> Levels {
        let mut levels = self.levels.clone();
        levels.flags.extend(self.settings.lints.iter().cloned());
        levels
    }

    /// `window/logMessage` of `kind` (1 error .. 4 log).
    pub(crate) fn log(&mut self, kind: u32, message: &str) {
        self.send(&Json::obj([
            ("jsonrpc", Json::str("2.0")),
            ("method", Json::str("window/logMessage")),
            (
                "params",
                Json::obj([("type", Json::num(kind)), ("message", Json::str(message))]),
            ),
        ]));
    }

    /// A request to the client; its reply is matched by `id`.
    pub(crate) fn request(&mut self, id: &str, method: &str, params: Json) {
        let mut msg = Json::obj([
            ("jsonrpc", Json::str("2.0")),
            ("id", Json::str(id)),
            ("method", Json::str(method)),
        ]);
        if let (Json::Obj(fields), false) = (&mut msg, matches!(params, Json::Null)) {
            fields.push(("params".to_owned(), params));
        }
        self.send(&msg);
    }
}
