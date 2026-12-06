//! Selection ranges.

#[allow(clippy::wildcard_imports)]
use crate::tests::*;

/// A `(line, character)` pair per end of each range of a
/// `SelectionRange`, innermost first.
fn chain(mut r: &Json) -> Vec<((u32, u32), (u32, u32))> {
    let pos = |p: &Json| {
        (
            p.get("line").as_u32().unwrap(),
            p.get("character").as_u32().unwrap(),
        )
    };
    let mut out = Vec::new();
    while !matches!(r, Json::Null) {
        let range = r.get("range");
        out.push((pos(range.get("start")), pos(range.get("end"))));
        r = r.get("parent");
    }
    out
}

#[test]
fn selection_grows_from_the_name_out() {
    let src = "fn f() {\n    let x = g(1, 2);\n}\n";
    let msgs = bare_session("lsp-sel", "s.nabi", src, Json::obj([]), |uri, _| {
        let p = |l: u32, c: u32| Json::obj([("line", Json::num(l)), ("character", Json::num(c))]);
        vec![request(
            1,
            "textDocument/selectionRange",
            Json::obj([
                ("textDocument", doc(uri)),
                ("positions", Json::Arr(vec![p(1, 14), p(0, 4)])),
            ]),
        )]
    });
    let Json::Arr(got) = reply(&msgs, 1) else {
        panic!("not an array")
    };
    assert_eq!(got.len(), 2);
    let first = chain(&got[0]);
    // `1`, `1, 2`, `(1, 2)`, `g(1, 2)`, ..., the whole buffer.
    assert_eq!(first[0], ((1, 14), (1, 15)), "{first:?}");
    assert_eq!(first[1], ((1, 14), (1, 18)), "{first:?}");
    assert_eq!(first[2], ((1, 13), (1, 19)), "{first:?}");
    assert_eq!(first[3], ((1, 12), (1, 19)), "{first:?}");
    assert!(first.contains(&((0, 0), (2, 1))), "{first:?}");
    assert_eq!(*first.last().unwrap(), ((0, 0), (3, 0)), "{first:?}");
    // Each range holds the one before.
    for w in first.windows(2) {
        assert!(
            w[1].0 <= w[0].0 && w[1].1 >= w[0].1 && w[1] != w[0],
            "{first:?}"
        );
    }
    let second = chain(&got[1]);
    assert_eq!(second[0], ((0, 3), (0, 4)), "{second:?}");
    let caps = reply(&msgs, 1000);
    assert_eq!(
        caps.get("capabilities").get("selectionRangeProvider"),
        &Json::Bool(true)
    );
}
