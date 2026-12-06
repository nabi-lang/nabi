//! Folding ranges.

#[allow(clippy::wildcard_imports)]
use crate::tests::*;

#[test]
fn folding_ranges_of_blocks_comments_and_imports() {
    let src = "\
use a::b;
use c::d;

// one
// two
fn f() {
    let x = [
        1,
        2,
    ];
}
/* a
   b */
let y = 1; // not
let z = 2; // a run
";
    let msgs = bare_session("lsp-fold", "s.nabi", src, Json::obj([]), |uri, _| {
        vec![on_doc(1, "textDocument/foldingRange", uri)]
    });
    let Json::Arr(got) = reply(&msgs, 1) else {
        panic!("not an array")
    };
    let got: Vec<(u32, u32, Option<&str>)> = got
        .iter()
        .map(|r| {
            (
                r.get("startLine").as_u32().unwrap(),
                r.get("endLine").as_u32().unwrap(),
                r.get("kind").as_str(),
            )
        })
        .collect();
    assert_eq!(
        got,
        [
            (0, 1, Some("imports")),
            (3, 4, Some("comment")),
            (5, 9, None),
            (6, 8, None),
            (11, 12, Some("comment")),
        ]
    );
    let caps = reply(&msgs, 1000);
    assert_eq!(
        caps.get("capabilities").get("foldingRangeProvider"),
        &Json::Bool(true)
    );
}
