//! Incremental text sync.

use crate::apply_changes;
#[allow(clippy::wildcard_imports)]
use crate::tests::*;

/// A change replacing `sl:sc..el:ec` with `text`.
fn edit(sl: u32, sc: u32, el: u32, ec: u32, text: &str) -> Json {
    let p = |l: u32, c: u32| Json::obj([("line", Json::num(l)), ("character", Json::num(c))]);
    Json::obj([
        (
            "range",
            Json::obj([("start", p(sl, sc)), ("end", p(el, ec))]),
        ),
        ("text", Json::str(text)),
    ])
}

#[test]
fn changes_apply_in_order_by_utf16() {
    let old = "let \u{1f600} = 1;\nlet b = 2;\n";
    // The emoji is two UTF-16 units: `= 1` starts at character 7.
    let changes = Json::Arr(vec![
        edit(0, 7, 0, 10, "= 10"),
        edit(1, 4, 1, 5, "bee"),
        edit(2, 0, 2, 0, "let c = 3;\n"),
    ]);
    assert_eq!(
        apply_changes(old, &changes).unwrap(),
        "let \u{1f600} = 10;\nlet bee = 2;\nlet c = 3;\n"
    );
    // A change without a range is the whole text.
    let whole = Json::Arr(vec![
        edit(0, 0, 0, 1, "x"),
        Json::obj([("text", Json::str("new"))]),
    ]);
    assert_eq!(apply_changes(old, &whole).unwrap(), "new");
}

// Incremental changes reach the buffer the server answers from.
#[test]
fn incremental_changes_in_a_session() {
    let src = "fn a() {}\n";
    let msgs = bare_session("lsp-sync", "s.nabi", src, Json::obj([]), |uri, _| {
        vec![
            notify(
                "textDocument/didChange",
                Json::obj([
                    ("textDocument", doc(uri)),
                    (
                        "contentChanges",
                        Json::Arr(vec![edit(1, 0, 1, 0, "fn b() {}\n")]),
                    ),
                ]),
            ),
            on_doc(1, "textDocument/documentSymbol", uri),
        ]
    });
    let caps = reply(&msgs, 1000);
    assert_eq!(
        caps.get("capabilities")
            .get("textDocumentSync")
            .get("change"),
        &Json::num(2)
    );
    let Json::Arr(syms) = reply(&msgs, 1) else {
        panic!("not an array")
    };
    let names: Vec<&str> = syms.iter().filter_map(|s| s.get("name").as_str()).collect();
    assert_eq!(names, ["a", "b"]);
}
