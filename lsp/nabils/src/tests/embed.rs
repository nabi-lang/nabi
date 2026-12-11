//! `Embedded`: the server fed one message at a time, checks on the
//! calling thread, no processes.

use crate::Embedded;
#[allow(clippy::wildcard_imports)]
use crate::tests::*;

fn open(uri: &str, text: &str) -> Json {
    notify(
        "textDocument/didOpen",
        Json::obj([(
            "textDocument",
            Json::obj([
                ("uri", Json::str(uri)),
                ("languageId", Json::str("nabi")),
                ("version", Json::num(1)),
                ("text", Json::str(text)),
            ]),
        )]),
    )
}

/// What `msgs` published for `uri` last.
fn published(msgs: &[String], uri: &str) -> Option<Json> {
    msgs.iter()
        .map(|m| Json::parse(m).unwrap())
        .filter(|m| {
            m.get("method").as_str() == Some("textDocument/publishDiagnostics")
                && m.get("params").get("uri").as_str() == Some(uri)
        })
        .last()
        .map(|m| m.get("params").get("diagnostics").clone())
}

fn reply(msgs: &[String], id: u32) -> Json {
    msgs.iter()
        .map(|m| Json::parse(m).unwrap())
        .find(|m| m.get("id") == &Json::num(id))
        .unwrap_or_else(|| panic!("no reply {id} in {msgs:?}"))
}

#[test]
fn embedded_session() {
    let workspace = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let core = workspace.join("library/core/src/lib.nabi");
    let dir = nabic_core::tmp::test_dir("lsp-embed");
    std::fs::create_dir_all(dir.join("greet/src")).unwrap();
    let greet = dir.join("greet/src/lib.nabi");
    std::fs::write(&greet, "pub fn hello() -> str {\n    \"hello\"\n}\n").unwrap();
    let uri = path_to_uri(&dir.join("main.nabi").display().to_string(), cfg!(windows));
    let uri = uri.as_str();
    let mut ls = Embedded::new(vec![core], Vec::new());

    let out = ls.message(
        &request(
            1,
            "initialize",
            Json::obj([("capabilities", Json::obj([]))]),
        )
        .to_string(),
    );
    let caps = reply(&out, 1).get("result").get("capabilities").clone();
    assert_eq!(
        caps.get("executeCommandProvider"),
        &Json::Null,
        "no `nabi.add`"
    );
    ls.message(&notify("initialized", Json::obj([])).to_string());

    // The check waits for edits to settle: `idle` runs it.
    let out = ls.message(&open(uri, "fn main() {\n    let x: i32 = true;\n}\n").to_string());
    assert!(published(&out, uri).is_none());
    assert!(ls.due().is_some());
    let out = ls.idle();
    let Some(Json::Arr(diags)) = published(&out, uri) else {
        panic!("no diagnostics: {out:?}");
    };
    assert_eq!(diags.len(), 1, "{diags:?}");
    assert_eq!(ls.due(), None);

    // A query checks what it needs at once.
    let text = "use greet::hello;\n\nfn main() {\n    let h = hello();\n    println(h);\n}\n";
    ls.message(&change(uri, text).to_string());
    ls.add_extern("greet", greet);
    let out = ls.message(&request(2, "textDocument/hover", at(uri, 3, 13)).to_string());
    let hover = reply(&out, 2);
    let value = hover
        .get("result")
        .get("contents")
        .get("value")
        .as_str()
        .unwrap_or("");
    assert!(value.contains("fn hello() -> str"), "{hover}");
    assert_eq!(published(&out, uri), Some(Json::Arr(Vec::new())));

    // `nabi.add` runs no process here.
    let run = Json::obj([
        ("command", Json::str("nabi.add")),
        (
            "arguments",
            Json::Arr(vec![Json::str(uri), Json::str("json")]),
        ),
    ]);
    let out = ls.message(&request(3, "workspace/executeCommand", run).to_string());
    assert!(
        reply(&out, 3)
            .get("error")
            .get("message")
            .as_str()
            .is_some_and(|m| m.contains("nabi add"))
    );

    let out = ls.message("{");
    let bad = Json::parse(&out[0]).unwrap();
    assert_eq!(bad.get("error").get("code"), &Json::num(-32700));
    ls.message(&request(4, "shutdown", Json::Null).to_string());
    ls.message(&notify("exit", Json::Null).to_string());
    assert_eq!(ls.exit_code(), Some(0));
    let _ = std::fs::remove_dir_all(&dir);
}
