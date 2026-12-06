//! Document highlights.

#[allow(clippy::wildcard_imports)]
use crate::tests::*;

#[test]
fn highlights_mark_writes() {
    let src = "fn f() {\n    let x = 1;\n    x = x + 2;\n    g(x);\n}\nfn h() { let x = 0; }\n";
    let msgs = bare_session("lsp-hl", "s.nabi", src, Json::obj([]), |uri, _| {
        vec![
            request(1, "textDocument/documentHighlight", at(uri, 3, 6)),
            // On no name: nothing.
            request(2, "textDocument/documentHighlight", at(uri, 2, 6)),
        ]
    });
    let Json::Arr(got) = reply(&msgs, 1) else {
        panic!("not an array")
    };
    let got: Vec<((u32, u32), u32)> = got
        .iter()
        .map(|h| {
            let s = h.get("range").get("start");
            (
                (
                    s.get("line").as_u32().unwrap(),
                    s.get("character").as_u32().unwrap(),
                ),
                h.get("kind").as_u32().unwrap(),
            )
        })
        .collect();
    // The other fn's `x` is another local.
    assert_eq!(got, [((1, 8), 3), ((2, 4), 3), ((2, 8), 2), ((3, 6), 2)]);
    assert_eq!(reply(&msgs, 2), Json::Arr(Vec::new()));
    let caps = reply(&msgs, 1000);
    assert_eq!(
        caps.get("capabilities").get("documentHighlightProvider"),
        &Json::Bool(true)
    );
}
