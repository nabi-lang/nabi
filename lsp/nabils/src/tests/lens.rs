//! Code lenses.

#[allow(clippy::wildcard_imports)]
use crate::tests::*;

const SRC: &str = "fn main() {}\n#[test]\nfn t() {}\nmod m {\n    #[test]\n    fn u() {}\n}\n";

/// Client capabilities that run `cmds`.
fn runs(cmds: &[&str]) -> Json {
    Json::obj([(
        "experimental",
        Json::obj([(
            "commands",
            Json::obj([(
                "commands",
                Json::Arr(cmds.iter().map(|&c| Json::str(c)).collect()),
            )]),
        )]),
    )])
}

fn lenses(name: &str, cmds: &[&str]) -> Vec<Json> {
    bare_session(name, "s.nabi", SRC, runs(cmds), |uri, _| {
        vec![on_doc(1, "textDocument/codeLens", uri)]
    })
}

#[test]
fn lenses_run_main_and_tests() {
    let msgs = lenses("lsp-lens", &["nabi.run", "nabi.test"]);
    let caps = reply(&msgs, 1000);
    assert_eq!(
        caps.get("capabilities")
            .get("codeLensProvider")
            .get("resolveProvider"),
        &Json::Bool(false)
    );
    let Json::Arr(got) = reply(&msgs, 1) else {
        panic!("not an array")
    };
    let got: Vec<(u32, String, String, Option<String>)> = got
        .iter()
        .map(|l| {
            let c = l.get("command");
            let Json::Arr(args) = c.get("arguments") else {
                panic!("{l}")
            };
            (
                l.get("range").get("start").get("line").as_u32().unwrap(),
                c.get("title").as_str().unwrap().to_owned(),
                c.get("command").as_str().unwrap().to_owned(),
                args[0].get("name").as_str().map(str::to_owned),
            )
        })
        .collect();
    let test = |line: u32, name: &str| {
        (
            line,
            "Run test".to_owned(),
            "nabi.test".to_owned(),
            Some(name.to_owned()),
        )
    };
    assert_eq!(
        got,
        [
            (0, "Run".to_owned(), "nabi.run".to_owned(), None),
            test(2, "t"),
            test(5, "m::u"),
        ]
    );
}

// A client that runs neither command gets no lenses, nor the capability.
#[test]
fn lenses_need_the_clients_commands() {
    let msgs = lenses("lsp-lens-none", &["other"]);
    let caps = reply(&msgs, 1000);
    assert_eq!(
        caps.get("capabilities").get("codeLensProvider"),
        &Json::Null
    );
    assert_eq!(reply(&msgs, 1), Json::Arr(Vec::new()));
}

// Only the tests, for a client that runs only those.
#[test]
fn lenses_for_tests_only() {
    let msgs = lenses("lsp-lens-tests", &["nabi.test"]);
    let Json::Arr(got) = reply(&msgs, 1) else {
        panic!("not an array")
    };
    assert_eq!(got.len(), 2);
}
