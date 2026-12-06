//! Document links.

#[allow(clippy::wildcard_imports)]
use crate::tests::*;

#[test]
fn links_to_addresses_and_module_files() {
    let src = "// see https://nabi-lang.org/docs.\nmod util;\nmod gone;\n\
               let u = \"http://x.test/a?b=1\";\n";
    let mut util = None;
    let msgs = bare_session("lsp-links", "main.nabi", src, Json::obj([]), |uri, dir| {
        let file = dir.join("util.nabi");
        std::fs::write(&file, "pub fn f() {}\n").unwrap();
        util = Some(file);
        vec![on_doc(1, "textDocument/documentLink", uri)]
    });
    let Json::Arr(got) = reply(&msgs, 1) else {
        panic!("not an array")
    };
    let got: Vec<(u32, u32, u32, String)> = got
        .iter()
        .map(|l| {
            let r = l.get("range");
            (
                r.get("start").get("line").as_u32().unwrap(),
                r.get("start").get("character").as_u32().unwrap(),
                r.get("end").get("character").as_u32().unwrap(),
                l.get("target").as_str().unwrap().to_owned(),
            )
        })
        .collect();
    assert_eq!(got.len(), 3, "{got:?}");
    assert_eq!(got[0], (0, 7, 33, "https://nabi-lang.org/docs".to_owned()));
    assert_eq!((got[1].0, got[1].1, got[1].2), (1, 4, 8));
    // By path, not by spelling.
    assert_eq!(nabils_protocol::uri_path(&got[1].3), util.unwrap());
    assert_eq!(got[2], (3, 9, 28, "http://x.test/a?b=1".to_owned()));
    let caps = reply(&msgs, 1000);
    assert_eq!(
        caps.get("capabilities")
            .get("documentLinkProvider")
            .get("resolveProvider"),
        &Json::Bool(false)
    );
}
