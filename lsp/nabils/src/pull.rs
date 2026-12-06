//! Pull diagnostics (`textDocument/diagnostic`, `workspace/diagnostic`)
//! for a client that advertises them; it gets no
//! `textDocument/publishDiagnostics`. Every file's last diagnostics keep
//! a result id, which changes when they do: a pull naming the current
//! one is answered `unchanged`.
//!
//! A `workspace/diagnostic` with nothing new waits (long poll) until a
//! check changes some file's diagnostics, then answers with those.

#[allow(clippy::wildcard_imports)]
use crate::*;

/// A file's diagnostics as last reported.
pub(crate) struct Report {
    /// The URI they went out under.
    pub(crate) uri: String,
    pub(crate) items: Vec<Json>,
    pub(crate) id: u64,
}

/// A held `workspace/diagnostic`: its id and the result ids the client
/// has, by file.
pub(crate) type Held = (Json, Vec<(PathBuf, String)>);

impl<W: Write> Server<W> {
    /// Report `items` for `uri`: pushed, or kept for the next pull.
    pub(crate) fn publish(&mut self, uri: &str, items: Vec<Json>) {
        let path = uri_path(uri);
        let changed = match self.reports.get_mut(&path) {
            Some(r) if r.items == items => {
                uri.clone_into(&mut r.uri);
                false
            }
            _ => {
                self.report_ids += 1;
                let r = Report {
                    uri: uri.to_owned(),
                    items: items.clone(),
                    id: self.report_ids,
                };
                self.reports.insert(path, r);
                true
            }
        };
        if self.client.pull {
            self.stale |= changed;
            return;
        }
        self.send(&Json::obj([
            ("jsonrpc", Json::str("2.0")),
            ("method", Json::str("textDocument/publishDiagnostics")),
            (
                "params",
                Json::obj([("uri", Json::str(uri)), ("diagnostics", Json::Arr(items))]),
            ),
        ]));
    }

    /// `textDocument/diagnostic`: the buffer checked as it is now (with
    /// `checkOn: save`, as last checked), `unchanged` when the client
    /// has these already.
    pub(crate) fn pull(&mut self, uri: &str, previous: Option<&str>) -> Json {
        let path = uri_path(uri);
        // What this answer carries needs no refresh.
        let stale = self.stale;
        if !self.settings.on_save || !self.reports.contains_key(&path) {
            self.wait_check(uri);
            if self.docs.get(uri).is_some_and(|d| d.dirty) {
                self.refresh(uri);
            }
        }
        self.stale = stale;
        match self.reports.get(&path) {
            Some(r) if previous == Some(r.id.to_string().as_str()) => Json::obj([
                ("kind", Json::str("unchanged")),
                ("resultId", Json::str(r.id.to_string())),
            ]),
            Some(r) => Json::obj([
                ("kind", Json::str("full")),
                ("resultId", Json::str(r.id.to_string())),
                ("items", Json::Arr(r.items.clone())),
            ]),
            None => Json::obj([
                ("kind", Json::str("full")),
                ("items", Json::Arr(Vec::new())),
            ]),
        }
    }

    /// `workspace/diagnostic`: answered now when some file's diagnostics
    /// differ from what the client has, else held until they do.
    pub(crate) fn pull_workspace(&mut self, id: &Json, params: &Json) -> Option<Json> {
        let previous = match params.get("previousResultIds") {
            Json::Arr(ps) => ps
                .iter()
                .filter_map(|p| {
                    let uri = p.get("uri").as_str()?;
                    Some((uri_path(uri), p.get("value").as_str()?.to_owned()))
                })
                .collect(),
            _ => Vec::new(),
        };
        // A client waits on one at a time; an older one ends empty.
        if let Some((old, _)) = self.held.take() {
            self.reply(&old, Json::obj([("items", Json::Arr(Vec::new()))]));
        }
        let found = self.workspace_report(&previous);
        if found.is_none() {
            self.held = Some((id.clone(), previous));
        }
        found
    }

    /// Every file's report against the result ids the client has;
    /// `None` when none changed.
    fn workspace_report(&self, previous: &[(PathBuf, String)]) -> Option<Json> {
        let mut changed = false;
        let mut paths: Vec<&PathBuf> = self.reports.keys().collect();
        paths.sort();
        let items = paths
            .into_iter()
            .filter_map(|p| {
                let r = &self.reports[p];
                let id = r.id.to_string();
                let had = previous.iter().find(|(q, _)| q == p).map(|(_, v)| v);
                if had == Some(&id) {
                    return Some(Json::obj([
                        ("kind", Json::str("unchanged")),
                        ("uri", Json::str(&r.uri)),
                        ("version", Json::Null),
                        ("resultId", Json::Str(id)),
                    ]));
                }
                // Clean and never reported: nothing to say.
                if had.is_none() && r.items.is_empty() {
                    return None;
                }
                changed = true;
                Some(Json::obj([
                    ("kind", Json::str("full")),
                    ("uri", Json::str(&r.uri)),
                    ("version", Json::Null),
                    ("resultId", Json::Str(id)),
                    ("items", Json::Arr(r.items.clone())),
                ]))
            })
            .collect();
        changed.then(|| Json::obj([("items", Json::Arr(items))]))
    }

    /// After a batch of messages: tell a pulling client that diagnostics
    /// changed, and answer a held `workspace/diagnostic`.
    pub(crate) fn diagnostics_changed(&mut self) {
        if !std::mem::take(&mut self.stale) {
            return;
        }
        if self.client.refresh.diagnostics {
            self.request("nabils-refresh", "workspace/diagnostic/refresh", Json::Null);
        }
        let Some((id, previous)) = self.held.take() else {
            return;
        };
        match self.workspace_report(&previous) {
            Some(r) => self.reply(&id, r),
            None => self.held = Some((id, previous)),
        }
    }

    /// `$/cancelRequest` of the held `workspace/diagnostic`.
    pub(crate) fn cancel_held(&mut self, id: &Json) {
        if self.held.as_ref().is_some_and(|(h, _)| h == id) {
            self.held = None;
            self.error(id, -32800, "request cancelled".to_owned());
        }
    }
}
