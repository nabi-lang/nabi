//! Document highlights: the uses in the buffer of what the name at the
//! cursor names; its declarations and assignments are writes.

use crate::tokens::{DECLARATION, MODIFICATION, classify};
#[allow(clippy::wildcard_imports)]
use crate::*;

/// LSP `DocumentHighlight`s for byte `off` of `doc` (buffer `key`).
pub(crate) fn highlights(doc: &Doc, key: &str, off: usize, ops: &[String]) -> Vec<Json> {
    let Some(refs) = references(doc, key, off) else {
        return Vec::new();
    };
    let text = doc.text.as_str();
    let sems = classify(text, ops);
    let write = |s: usize| {
        let i = sems.partition_point(|x| x.0 < s);
        sems.get(i)
            .is_some_and(|x| x.0 == s && x.3 & (DECLARATION | MODIFICATION) != 0)
    };
    refs.into_iter()
        .map(|(s, e)| {
            Json::obj([
                ("range", range(text, s, e)),
                ("kind", Json::num(if write(s) { 3 } else { 2 })),
            ])
        })
        .collect()
}
