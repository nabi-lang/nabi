//! Package-wide diagnostics, pushed and pulled.

use crate::tests::live::{Live, diags, has_error, open, published_for, tree, uri_of};
#[allow(clippy::wildcard_imports)]
use crate::tests::*;
use nabils_protocol::uri_path;

const MAIN: &str = "mod a;\nmod b;\n\nlet x: i32 = a::f() + b::g();\n";
const BROKEN: &str = "pub fn f() -> i32 {\n    true\n}\n";
const CLEAN: &str = "pub fn g() -> i32 {\n    1\n}\n";

/// A closed file's error goes out after a check of the package, and
/// clears once the file is no longer part of it; a clean closed file
/// gets nothing.
#[test]
fn closed_files_reported_and_cleared() {
    let dir = tree(
        "lsp-sweep-push",
        &[
            ("src/main.nabi", MAIN),
            ("src/a.nabi", BROKEN),
            ("src/b.nabi", CLEAN),
        ],
    );
    let (main, a, b) = (
        dir.join("src/main.nabi"),
        dir.join("src/a.nabi"),
        dir.join("src/b.nabi"),
    );
    let uri = uri_of(&main);
    let mut live = Live::start(Json::obj([
        ("capabilities", Json::obj([])),
        ("rootUri", Json::str(uri_of(&dir))),
    ]));
    let caps = live.messages()[0].get("result").get("capabilities").clone();
    assert_eq!(caps.get("diagnosticProvider"), &Json::Null, "push client");
    live.send(&open(&uri, MAIN));
    let first = live.wait(|m| published_for(m, &a));
    let errs = diags(&first);
    assert!(has_error(&errs), "{errs:?}");
    // `a` leaves the package: its error clears.
    live.send(&change(&uri, "mod b;\n\nlet x: i32 = b::g();\n"));
    let cleared = live.wait(|m| published_for(m, &a));
    assert_eq!(diags(&cleared), Vec::new());
    let (msgs, code) = live.finish();
    assert_eq!(code, 0);
    assert!(!msgs.iter().any(|m| published_for(m, &b)), "{msgs:?}");
    assert!(msgs.iter().any(|m| published_for(m, &main)));
    let _ = std::fs::remove_dir_all(&dir);
}

/// `packageDiagnostics: false`: open buffers only.
#[test]
fn package_diagnostics_off() {
    let dir = tree(
        "lsp-sweep-off",
        &[
            ("src/main.nabi", MAIN),
            ("src/a.nabi", BROKEN),
            ("src/b.nabi", CLEAN),
        ],
    );
    let (main, a) = (dir.join("src/main.nabi"), dir.join("src/a.nabi"));
    let uri = uri_of(&main);
    let mut live = Live::start(Json::obj([
        ("capabilities", Json::obj([])),
        (
            "initializationOptions",
            Json::obj([("packageDiagnostics", Json::Bool(false))]),
        ),
    ]));
    live.send(&open(&uri, MAIN));
    live.wait(|m| published_for(m, &main));
    // Longer than a sweep waits.
    std::thread::sleep(crate::sweep::SWEEP_SETTLE * 3);
    let (msgs, _) = live.finish();
    assert!(!msgs.iter().any(|m| published_for(m, &a)), "{msgs:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

fn pulling() -> Json {
    Json::obj([(
        "capabilities",
        Json::obj([
            ("textDocument", Json::obj([("diagnostic", Json::obj([]))])),
            (
                "workspace",
                Json::obj([(
                    "diagnostics",
                    Json::obj([("refreshSupport", Json::Bool(true))]),
                )]),
            ),
        ]),
    )])
}

fn result_id(r: &Json) -> String {
    r.get("resultId").as_str().unwrap().to_owned()
}

/// A pulling client: no pushes; document pulls with result ids and
/// `unchanged`; a workspace pull waits for the package check and
/// carries the closed file; a cancelled one ends.
#[test]
fn pull_document_and_workspace() {
    let dir = tree(
        "lsp-sweep-pull",
        &[
            ("src/main.nabi", MAIN),
            ("src/a.nabi", BROKEN),
            ("src/b.nabi", CLEAN),
        ],
    );
    let (main, a) = (dir.join("src/main.nabi"), dir.join("src/a.nabi"));
    let uri = uri_of(&main);
    let mut live = Live::start(pulling());
    let caps = live.messages()[0].get("result").get("capabilities").clone();
    assert_eq!(
        caps.get("diagnosticProvider").get("workspaceDiagnostics"),
        &Json::Bool(true)
    );
    live.send(&open(&uri, MAIN));
    live.send(&on_doc(1, "textDocument/diagnostic", &uri));
    let r = live.wait(|m| m.get("id") == &Json::num(1));
    let r = r.get("result");
    assert_eq!(r.get("kind").as_str(), Some("full"));
    assert_eq!(r.get("items"), &Json::Arr(Vec::new()));
    let id = result_id(r);
    live.send(&request(
        2,
        "textDocument/diagnostic",
        Json::obj([
            ("textDocument", doc(&uri)),
            ("previousResultId", Json::str(&id)),
        ]),
    ));
    let r = live.wait(|m| m.get("id") == &Json::num(2));
    assert_eq!(r.get("result").get("kind").as_str(), Some("unchanged"));
    assert_eq!(result_id(r.get("result")), id);

    live.send(&request(3, "workspace/diagnostic", Json::obj([])));
    let r = live.wait(|m| m.get("id") == &Json::num(3));
    let Json::Arr(items) = r.get("result").get("items") else {
        panic!("{r}")
    };
    let report = items
        .iter()
        .find(|i| i.get("uri").as_str().is_some_and(|u| uri_path(u) == a))
        .unwrap_or_else(|| panic!("no report of a: {items:?}"));
    let Json::Arr(errs) = report.get("items") else {
        panic!("{report}")
    };
    assert!(has_error(errs), "{errs:?}");
    let a_id = result_id(report);

    // Nothing new: held, then cancelled.
    let had = Json::Arr(vec![Json::obj([
        ("uri", Json::str(uri_of(&a))),
        ("value", Json::str(&a_id)),
    ])]);
    live.send(&request(
        4,
        "workspace/diagnostic",
        Json::obj([("previousResultIds", had)]),
    ));
    live.send(&notify(
        "$/cancelRequest",
        Json::obj([("id", Json::num(4))]),
    ));
    let r = live.wait(|m| m.get("id") == &Json::num(4));
    assert_eq!(r.get("error").get("code"), &Json::num(-32800), "{r}");

    let (msgs, code) = live.finish();
    assert_eq!(code, 0);
    let pushed = msgs
        .iter()
        .find(|m| m.get("method").as_str() == Some("textDocument/publishDiagnostics"));
    assert!(pushed.is_none(), "{pushed:?}");
    assert!(
        msgs.iter()
            .any(|m| m.get("method").as_str() == Some("workspace/diagnostic/refresh")),
        "{msgs:?}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}
