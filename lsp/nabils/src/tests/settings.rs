//! Client settings: `initializationOptions`, `didChangeConfiguration`
//! and `workspace/configuration`.

use crate::settings::Settings;
use crate::tests::live::{Live, diags, has_error, open, published_for, tree, uri_of};
#[allow(clippy::wildcard_imports)]
use crate::tests::*;
use nabic_tools::lint::Level;

#[test]
fn settings_parse_and_say_what_to_write() {
    let v = Json::parse(
        r#"{"nabi": {"checkOn": "save", "inlayHints": false, "features": ["x"],
            "cfg": ["fast"], "lints": {"dead_code": "allow"}, "path": "/usr/bin/nabi"}}"#,
    )
    .unwrap();
    let (s, bad) = Settings::parse(&v);
    assert!(bad.is_empty(), "{bad:?}");
    assert!(s.on_save && !s.inlay_hints && s.package);
    assert_eq!(
        s.cfg_flags().collect::<Vec<_>>(),
        ["fast".to_owned(), "feature=x".to_owned()]
    );
    assert_eq!(s.lints, [(Level::Allow, "dead_code".to_owned())]);
    let v =
        Json::parse(r#"{"checkOn": "typing", "inlayHints": 1, "lints": {"x": "off"}}"#).unwrap();
    let (s, bad) = Settings::parse(&v);
    assert_eq!(s, Settings::default());
    assert_eq!(bad.len(), 3, "{bad:?}");
    assert!(bad[0].contains("write \"change\""), "{bad:?}");
    assert!(bad[1].contains("write true or false"), "{bad:?}");
    assert!(
        bad[2].contains("\"allow\", \"warn\" or \"deny\""),
        "{bad:?}"
    );
    let (s, _) = Settings::parse(&Json::Null);
    assert_eq!(s, Settings::default());
}

/// A malformed setting is logged, saying what to write.
#[test]
fn malformed_setting_logged() {
    let live = Live::start(Json::obj([
        ("capabilities", Json::obj([])),
        (
            "initializationOptions",
            Json::obj([("checkOn", Json::str("typing"))]),
        ),
    ]));
    let (msgs, _) = live.finish();
    let logged = msgs
        .iter()
        .find(|m| m.get("method").as_str() == Some("window/logMessage"))
        .unwrap_or_else(|| panic!("{msgs:?}"));
    let text = logged.get("params").get("message").as_str().unwrap();
    assert!(
        text.contains("`checkOn`") && text.contains("\"save\""),
        "{text}"
    );
}

/// `checkOn: save`: an edit is checked in the background only once
/// saved.
#[test]
fn check_on_save() {
    let dir = tree("lsp-on-save", &[("src/main.nabi", "let x: i32 = 1;\n")]);
    let main = dir.join("src/main.nabi");
    let uri = uri_of(&main);
    let mut live = Live::start(Json::obj([
        ("capabilities", Json::obj([])),
        (
            "initializationOptions",
            Json::obj([("checkOn", Json::str("save"))]),
        ),
    ]));
    live.send(&open(&uri, "let x: i32 = 1;\n"));
    let first = live.wait(|m| published_for(m, &main));
    assert!(!has_error(&diags(&first)), "{first}");
    live.send(&change(&uri, "let x: i32 = true;\n"));
    std::thread::sleep(crate::sweep::SWEEP_SETTLE * 2);
    let early = live
        .messages()
        .iter()
        .filter(|m| published_for(m, &main))
        .count();
    assert_eq!(early, 1, "checked before the save");
    live.send(&notify(
        "textDocument/didSave",
        Json::obj([("textDocument", doc(&uri))]),
    ));
    let saved = live.wait(|m| published_for(m, &main));
    assert!(has_error(&diags(&saved)), "{saved}");
    live.finish();
    let _ = std::fs::remove_dir_all(&dir);
}

/// Features and lint levels from `didChangeConfiguration` check every
/// buffer again.
#[test]
fn features_and_lints_recheck() {
    let src = "\
#[cfg(feature = \"fast\")]
fn speed() -> i32 { 2 }

fn f() {
    let unused = speed();
}
";
    let dir = tree("lsp-features", &[("src/lib.nabi", src)]);
    let lib = dir.join("src/lib.nabi");
    let uri = uri_of(&lib);
    let mut live = Live::start(Json::obj([("capabilities", Json::obj([]))]));
    live.send(&open(&uri, src));
    let first = live.wait(|m| published_for(m, &lib));
    assert!(has_error(&diags(&first)), "{first}");
    let configure = |v: Json| {
        notify(
            "workspace/didChangeConfiguration",
            Json::obj([("settings", Json::obj([("nabi", v)]))]),
        )
    };
    live.send(&configure(Json::obj([(
        "features",
        Json::Arr(vec![Json::str("fast")]),
    )])));
    let featured = live.wait(|m| published_for(m, &lib));
    let ds = diags(&featured);
    assert!(!has_error(&ds), "{ds:?}");
    let unused = |ds: &[Json]| {
        ds.iter().any(|d| {
            d.get("message")
                .as_str()
                .is_some_and(|m| m.starts_with("unused variable"))
        })
    };
    assert!(unused(&ds), "{ds:?}");
    live.send(&configure(Json::obj([
        ("features", Json::Arr(vec![Json::str("fast")])),
        (
            "lints",
            Json::obj([("unused_variables", Json::str("allow"))]),
        ),
    ])));
    let quiet = live.wait(|m| published_for(m, &lib));
    let ds = diags(&quiet);
    assert!(!has_error(&ds) && !unused(&ds), "{ds:?}");
    // A group's name, as anywhere a lint's is.
    live.send(&configure(Json::obj([
        ("features", Json::Arr(vec![Json::str("fast")])),
        ("lints", Json::obj([("complexity", Json::str("deny"))])),
    ])));
    let denied = live.wait(|m| published_for(m, &lib));
    let ds = diags(&denied);
    assert!(has_error(&ds) && unused(&ds), "{ds:?}");
    live.finish();
    let _ = std::fs::remove_dir_all(&dir);
}

/// A client that answers `workspace/configuration` is asked, at
/// `initialized` and on each `didChangeConfiguration`; `inlayHints`
/// turns hints off and on, refreshing the client's.
#[test]
fn configuration_pull_and_inlay_hints() {
    let src = "fn scale(factor: i32, by: i32) -> i32 { factor * by }\nlet n = scale(2, 3);\n";
    let dir = tree("lsp-config-pull", &[("demo.nabi", src)]);
    let uri = uri_of(&dir.join("demo.nabi"));
    let mut live = Live::start(Json::obj([(
        "capabilities",
        Json::obj([(
            "workspace",
            Json::obj([
                ("configuration", Json::Bool(true)),
                (
                    "inlayHint",
                    Json::obj([("refreshSupport", Json::Bool(true))]),
                ),
            ]),
        )]),
    )]));
    let asked = |m: &Json| m.get("method").as_str() == Some("workspace/configuration");
    let ask = live.wait(asked);
    assert_eq!(
        ask.get("params").get("items"),
        &Json::Arr(vec![Json::obj([("section", Json::str("nabi"))])])
    );
    let answer = |v: Json| {
        Json::obj([
            ("jsonrpc", Json::str("2.0")),
            ("id", ask.get("id").clone()),
            ("result", Json::Arr(vec![v])),
        ])
    };
    live.send(&answer(Json::obj([("inlayHints", Json::Bool(false))])));
    live.wait(|m| m.get("method").as_str() == Some("workspace/inlayHint/refresh"));
    live.send(&open(&uri, src));
    let hints = |id| {
        request(
            id,
            "textDocument/inlayHint",
            Json::obj([("textDocument", doc(&uri))]),
        )
    };
    live.send(&hints(1));
    let off = live.wait(|m| m.get("id") == &Json::num(1));
    assert_eq!(off.get("result"), &Json::Arr(Vec::new()));
    live.send(&notify(
        "workspace/didChangeConfiguration",
        Json::obj([("settings", Json::Null)]),
    ));
    live.wait(asked);
    live.send(&answer(Json::obj([("inlayHints", Json::Bool(true))])));
    live.send(&hints(2));
    let on = live.wait(|m| m.get("id") == &Json::num(2));
    let Json::Arr(found) = on.get("result") else {
        panic!("{on}")
    };
    assert!(!found.is_empty(), "{on}");
    live.finish();
    let _ = std::fs::remove_dir_all(&dir);
}
