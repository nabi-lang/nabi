//! `textDocument/completion` items: ranked, a call snippet for a
//! function, a `use` edit for an item not in scope; their docs come
//! later, from `completionItem/resolve`.

use crate::Doc;
use crate::actions::use_edit;
use nabic_diagnostic::Json;
use nabic_tools::complete::{Candidate, DocKey, Origin};
use nabic_tools::cursor::is_ident_char;
use nabils_protocol::uri_path;

/// The completion items of `found` at `off` in buffer `uri` (`text`);
/// `snippets`: the client takes snippets.
pub(crate) fn items(
    uri: &str,
    text: &str,
    off: usize,
    found: Vec<Candidate>,
    snippets: bool,
) -> Json {
    let line_start = text[..off].rfind('\n').map_or(0, |i| i + 1);
    let line = text[line_start..off].trim_start();
    // A `use` names, a written `(` already calls.
    let named = line.starts_with("use ") || line.starts_with("pub use ");
    let called = text[off..]
        .trim_start_matches(is_ident_char)
        .starts_with('(');
    let call = snippets && !named && !called;
    Json::Arr(
        found
            .into_iter()
            .map(|c| item(uri, text, c, call))
            .collect(),
    )
}

fn item(uri: &str, text: &str, c: Candidate, call: bool) -> Json {
    let rank = match c.origin {
        Origin::Local => '0',
        Origin::Item => '1',
        Origin::Scope => '2',
        Origin::Keyword => '3',
        Origin::Import => '4',
    };
    let mut fields = vec![
        ("label".to_owned(), Json::str(&c.label)),
        ("kind".to_owned(), Json::num(c.kind)),
        ("detail".to_owned(), Json::Str(c.detail)),
        (
            "sortText".to_owned(),
            Json::Str(format!("{rank}{}", c.label)),
        ),
        ("filterText".to_owned(), Json::str(&c.label)),
    ];
    if let (true, Some(params)) = (call, &c.params) {
        let args: Vec<String> = params
            .iter()
            .enumerate()
            .map(|(i, p)| format!("${{{}:{}}}", i + 1, escape(p)))
            .collect();
        let snippet = format!("{}({})$0", escape(&c.label), args.join(", "));
        fields.push(("insertText".to_owned(), Json::Str(snippet)));
        fields.push(("insertTextFormat".to_owned(), Json::num(2)));
    }
    if let Some(path) = &c.import {
        let edit = use_edit(text, &format!("use {path};"));
        fields.push(("additionalTextEdits".to_owned(), Json::Arr(vec![edit])));
        fields.push((
            "labelDetails".to_owned(),
            Json::obj([("description", Json::str(path))]),
        ));
    }
    if let Some(key) = &c.doc {
        let (k, v) = match key {
            DocKey::Member(ty, name) => ("m", Json::Arr(vec![Json::str(ty), Json::str(name)])),
            DocKey::Path(p) => ("p", Json::str(p)),
            DocKey::Own(name) => ("o", Json::str(name)),
        };
        fields.push((
            "data".to_owned(),
            Json::obj([("u", Json::str(uri)), (k, v)]),
        ));
    }
    Json::Obj(fields)
}

/// Text a snippet shows as is.
fn escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        if matches!(ch, '$' | '}' | '\\') {
            out.push('\\');
        }
        out.push(ch);
    }
    out
}

/// `completionItem/resolve`: `item` with the Markdown doc its `data`
/// names, from buffer `doc`; as it came when there is none.
pub(crate) fn resolve(item: &Json, doc: Option<&Doc>) -> Json {
    let mut item = item.clone();
    let data = item.get("data");
    let key = if let Some(p) = data.get("p").as_str() {
        DocKey::Path(p.to_owned())
    } else if let Some(n) = data.get("o").as_str() {
        DocKey::Own(n.to_owned())
    } else if let Json::Arr(m) = data.get("m") {
        match m.as_slice() {
            [ty, name] => DocKey::Member(
                ty.as_str().unwrap_or("").to_owned(),
                name.as_str().unwrap_or("").to_owned(),
            ),
            _ => return item,
        }
    } else {
        return item;
    };
    let (Some(doc), Some(uri)) = (doc, data.get("u").as_str()) else {
        return item;
    };
    let path = uri_path(uri).display().to_string();
    let good = doc.good.as_ref();
    let Some(value) = nabic_tools::complete::doc(good, &doc.text, &path, &key) else {
        return item;
    };
    if let Json::Obj(fields) = &mut item {
        fields.push((
            "documentation".to_owned(),
            Json::obj([("kind", Json::str("markdown")), ("value", Json::Str(value))]),
        ));
    }
    item
}
