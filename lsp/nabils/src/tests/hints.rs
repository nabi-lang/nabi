//! Inlay hints.

#[allow(clippy::wildcard_imports)]
use crate::tests::*;

const SRC: &str = "\
fn scale(factor: i32, by: i32) -> i32 { factor * by }
let n = scale(2, -3);
let by = 4;
let m = scale(n, by);
let f = |k| k + 1;
let g: i32 = f(m);
println(f\"{g}\");
";

fn hints_of(r: &Json) -> Vec<((u32, u32), String)> {
    let Json::Arr(hints) = r else {
        panic!("hints: {r}")
    };
    hints
        .iter()
        .map(|h| {
            let p = h.get("position");
            let label = h.get("label").as_str().unwrap().to_owned();
            (
                (
                    p.get("line").as_u32().unwrap(),
                    p.get("character").as_u32().unwrap(),
                ),
                label,
            )
        })
        .collect()
}

fn hint_request(id: u32, uri: &str, range: Json) -> Json {
    request(
        id,
        "textDocument/inlayHint",
        Json::obj([("textDocument", doc(uri)), ("range", range)]),
    )
}

fn lines(from: u32, to: u32) -> Json {
    let p = |l| Json::obj([("line", Json::num(l)), ("character", Json::num(0))]);
    Json::obj([("start", p(from)), ("end", p(to))])
}

/// Types of unannotated `let`s and closure parameters, parameter names
/// at literal arguments only, within the asked range.
#[test]
fn inlay_hints_types_and_parameters() {
    let msgs = std_session("lsp-inlay", SRC, |uri| {
        vec![
            hint_request(1, uri, lines(0, 7)),
            hint_request(2, uri, lines(3, 4)),
        ]
    });
    let caps = reply(&msgs, 1000);
    assert_eq!(
        caps.get("capabilities").get("inlayHintProvider"),
        &Json::Bool(true)
    );
    let want = |l, c, s: &str| ((l, c), s.to_owned());
    assert_eq!(
        hints_of(&reply(&msgs, 1)),
        [
            want(1, 5, ": i32"),
            want(1, 14, "factor:"),
            want(1, 17, "by:"),
            want(2, 6, ": i32"),
            want(3, 5, ": i32"),
            want(4, 5, ": fn(i32) -> i32"),
            want(4, 10, ": i32"),
        ]
    );
    assert_eq!(hints_of(&reply(&msgs, 2)), [want(3, 5, ": i32")]);
    let Json::Arr(all) = reply(&msgs, 1) else {
        panic!()
    };
    assert_eq!(all[0].get("kind"), &Json::num(1));
    assert_eq!(all[1].get("kind"), &Json::num(2));
    assert_eq!(all[1].get("paddingRight"), &Json::Bool(true));
}

/// Hints answer from the last check that type-checked, moved through
/// the edit since; those in the edited line are dropped.
#[test]
fn inlay_hints_through_a_broken_edit() {
    let broken = SRC.replace("let by = 4;", "let b = 4 +;");
    let msgs = std_session("lsp-inlay-broken", SRC, |uri| {
        vec![
            hint_request(2, uri, lines(0, 7)),
            change(uri, &broken),
            hint_request(1, uri, lines(0, 7)),
        ]
    });
    let got = hints_of(&reply(&msgs, 1));
    assert!(got.contains(&((1, 14), "factor:".to_owned())), "{got:?}");
    assert!(got.contains(&((4, 10), ": i32".to_owned())), "{got:?}");
    assert!(!got.iter().any(|(at, _)| at.0 == 2), "{got:?}");
}
