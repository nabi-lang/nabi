//! Range formatting.

#[allow(clippy::wildcard_imports)]
use crate::tests::*;

const SRC: &str = "\
fn a() {
let x = 1;
}

// About b.
fn b() {
let y = 2;
}
";

fn range_request(id: u32, uri: &str, from: (u32, u32), to: (u32, u32)) -> Json {
    let p = |(l, c): (u32, u32)| Json::obj([("line", Json::num(l)), ("character", Json::num(c))]);
    request(
        id,
        "textDocument/rangeFormatting",
        Json::obj([
            ("textDocument", doc(uri)),
            ("range", Json::obj([("start", p(from)), ("end", p(to))])),
            (
                "options",
                Json::obj([
                    ("tabSize", Json::num(4)),
                    ("insertSpaces", Json::Bool(true)),
                ]),
            ),
        ]),
    )
}

/// Only the items the range touches change, each as the file formatter
/// lays it out; the comment above an item goes with it.
#[test]
fn range_formats_enclosing_items() {
    let msgs = bare_session("lsp-range-fmt", "r.nabi", SRC, Json::obj([]), |uri, _| {
        vec![
            range_request(1, uri, (6, 2), (6, 4)),
            range_request(2, uri, (0, 0), (1, 3)),
            // Between the items: nothing to format.
            range_request(3, uri, (3, 0), (3, 0)),
        ]
    });
    let caps = reply(&msgs, 1000);
    assert_eq!(
        caps.get("capabilities")
            .get("documentRangeFormattingProvider"),
        &Json::Bool(true)
    );
    let edit = |id| {
        let Json::Arr(edits) = reply(&msgs, id) else {
            panic!("{}", reply(&msgs, id))
        };
        edits
    };
    let b = edit(1);
    assert_eq!(b.len(), 1, "{b:?}");
    let start = b[0].get("range").get("start");
    let end = b[0].get("range").get("end");
    assert_eq!(
        (start.get("line"), start.get("character")),
        (&Json::num(4), &Json::num(0))
    );
    assert_eq!(
        (end.get("line"), end.get("character")),
        (&Json::num(7), &Json::num(1))
    );
    assert_eq!(
        b[0].get("newText").as_str(),
        Some("// About b.\nfn b() {\n    let y = 2;\n}")
    );
    let a = edit(2);
    assert_eq!(a.len(), 1, "{a:?}");
    assert_eq!(a[0].get("range").get("end").get("line"), &Json::num(2));
    assert_eq!(
        a[0].get("newText").as_str(),
        Some("fn a() {\n    let x = 1;\n}")
    );
    assert_eq!(edit(3), Vec::new());
}
