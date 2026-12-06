//! The language server's input, in process:
//!
//! - `jsonrpc`: arbitrary bytes through the `Content-Length` framing and
//!   the JSON parser: messages or the end of input, never a panic; each
//!   message framed again reads back as itself, and its positions and
//!   URIs convert without a panic.
//! - `nabils`: whole sessions (one JSON message a line, framed here) of
//!   mutated requests and notifications through `nabils::serve`: no
//!   panic, and no internal compiler error among the diagnostics (a
//!   compile's panic the server isolates).

use crate::common::workspace;
use crate::fuzz::bytes::note;
use nabic_diagnostic::Json;
use nabils_protocol::{line_col, offset, position, read_message, uri_to_path, write_message};
use std::io::Cursor;

/// At most this many messages of one input.
const MESSAGES: usize = 64;

fn frame(body: &[u8]) -> Vec<u8> {
    let mut out = format!("Content-Length: {}\r\n\r\n", body.len()).into_bytes();
    out.extend_from_slice(body);
    out
}

/// The position and text a message names, converted both ways.
fn positions(m: &Json) {
    let p = m.get("params");
    let text = p
        .get("textDocument")
        .get("text")
        .as_str()
        .or_else(|| match p.get("contentChanges") {
            Json::Arr(cs) => cs.first().and_then(|c| c.get("text").as_str()),
            _ => None,
        })
        .unwrap_or("ab\né😀x\n");
    for pos in [
        p.get("position"),
        p.get("range").get("start"),
        p.get("range").get("end"),
    ] {
        let (Some(line), Some(col)) = (pos.get("line").as_u32(), pos.get("character").as_u32())
        else {
            continue;
        };
        let off = offset(text, line, col);
        let _ = line_col(text, off);
        let _ = position(text, off);
    }
    if let Some(uri) = p.get("textDocument").get("uri").as_str() {
        let _ = uri_to_path(uri, false);
        let _ = uri_to_path(uri, true);
    }
}

pub fn jsonrpc(data: &[u8]) -> Result<(), String> {
    let mut input = Cursor::new(data);
    // The kinds of message that came whole: by the JSON-RPC members each
    // has.
    let mut kinds = std::collections::BTreeSet::new();
    for _ in 0..MESSAGES {
        let Some(m) = read_message(&mut input) else {
            break;
        };
        let kind: String = ["id", "method", "params", "result", "error"]
            .iter()
            .map(|k| if *m.get(k) == Json::Null { '-' } else { '+' })
            .collect();
        kinds.insert(if matches!(m, Json::Obj(_)) {
            kind
        } else {
            "not an object".to_owned()
        });
        note(&kinds.iter().cloned().collect::<Vec<_>>().join(" "));
        let mut out = Vec::new();
        write_message(&mut out, &m);
        let again = read_message(&mut Cursor::new(&out))
            .ok_or_else(|| "a message framed again does not read back".to_owned())?;
        // By text: a number past `f64` reads as infinity, written `null`.
        if again.to_string() != m.to_string() {
            return Err("a message framed again reads back as another".into());
        }
        positions(&m);
    }
    Ok(())
}

fn message(id: Option<u32>, method: &str, params: Json) -> String {
    let mut f = vec![("jsonrpc".to_owned(), Json::str("2.0"))];
    if let Some(id) = id {
        f.push(("id".to_owned(), Json::num(id)));
    }
    f.push(("method".to_owned(), Json::str(method)));
    f.push(("params".to_owned(), params));
    Json::Obj(f).to_string()
}

const SRC: &str = "struct P { x: i32; y: i32; }\nimpl P {\n    fn sum(self) -> i32 { self.x + self.y } }\n\
                   /// Doubles `n`.\nfn twice(n: i32) -> i32 { n * 2 }\nlet p = P { x: 1, y: 2 };\n\
                   let s = p.sum();\nprintln(f\"{twice(s)}\");\nlet t = p.\n";

fn at(uri: &str, line: u32, character: u32) -> Json {
    Json::obj([
        ("textDocument", Json::obj([("uri", Json::str(uri))])),
        (
            "position",
            Json::obj([
                ("line", Json::num(line)),
                ("character", Json::num(character)),
            ]),
        ),
    ])
}

/// A session's lines: initialize, open, the requests, shutdown.
fn session(requests: &[(&str, Json)]) -> Vec<u8> {
    let uri = "file:///nabi-fuzz/demo.nabi";
    let mut lines = vec![
        message(
            Some(1),
            "initialize",
            Json::obj([("capabilities", Json::obj([]))]),
        ),
        message(None, "initialized", Json::obj([])),
        message(
            None,
            "textDocument/didOpen",
            Json::obj([(
                "textDocument",
                Json::obj([
                    ("uri", Json::str(uri)),
                    ("languageId", Json::str("nabi")),
                    ("version", Json::num(1)),
                    ("text", Json::str(SRC)),
                ]),
            )]),
        ),
    ];
    for (i, (method, params)) in requests.iter().enumerate() {
        let params = if *params == Json::Null {
            at(uri, 6, 10)
        } else {
            params.clone()
        };
        lines.push(message(Some(10 + i as u32), method, params));
    }
    lines.push(message(Some(2), "shutdown", Json::Null));
    lines.push(message(None, "exit", Json::Null));
    (lines.join("\n") + "\n").into_bytes()
}

pub fn jsonrpc_seeds() -> Vec<Vec<u8>> {
    let mut out: Vec<Vec<u8>> = nabils_seeds()
        .iter()
        .map(|s| s.split(|b| *b == b'\n').flat_map(frame).collect())
        .collect();
    out.push(b"Content-Length: 2\r\ncontent-type: application/vscode-jsonrpc\r\n\r\n{}".to_vec());
    out.push(frame(
        b"{\"id\":\"x\",\"result\":[1,2.5e300,-0,1e999,true,null,\"\\ud83d\\ude00\\u0000\"],\"error\":{}}",
    ));
    out
}

pub fn nabils(data: &[u8]) -> Result<(), String> {
    let input: Vec<u8> = data
        .split(|b| *b == b'\n')
        .filter(|l| !l.is_empty())
        .flat_map(frame)
        .collect();
    let bootstrap = workspace().join("library/core/src/lib.nabi");
    let mut out = Vec::new();
    let _ = nabils::serve(
        Cursor::new(input),
        &mut out,
        vec![bootstrap],
        Vec::new(),
        Vec::<(nabic_tools::lint::Level, String)>::new(),
    );
    // `internal compiler error: panicked at <file>:<line>:<col>:\n<msg>`,
    // in a JSON string.
    let out = String::from_utf8_lossy(&out);
    let head = "internal compiler error: panicked at ";
    if let Some(at) = out.find(head) {
        let rest = &out[at + head.len()..];
        let file = rest.split(':').next().unwrap_or("");
        let msg = rest.split("\\n").nth(1).unwrap_or("");
        let msg = msg.split('"').next().unwrap_or("");
        return Err(format!("ice {file}: {}", crate::fuzz::mask(msg)));
    }
    Ok(())
}

pub fn nabils_seeds() -> Vec<Vec<u8>> {
    let uri = "file:///nabi-fuzz/demo.nabi";
    let doc = || Json::obj([("textDocument", Json::obj([("uri", Json::str(uri))]))]);
    let range = Json::obj([
        ("textDocument", Json::obj([("uri", Json::str(uri))])),
        (
            "range",
            Json::obj([
                (
                    "start",
                    Json::obj([("line", Json::num(0)), ("character", Json::num(0))]),
                ),
                (
                    "end",
                    Json::obj([("line", Json::num(8)), ("character", Json::num(4))]),
                ),
            ]),
        ),
        (
            "context",
            Json::obj([("diagnostics", Json::Arr(Vec::new()))]),
        ),
    ]);
    vec![
        session(&[
            ("textDocument/hover", at(uri, 5, 8)),
            ("textDocument/definition", at(uri, 6, 12)),
            ("textDocument/completion", at(uri, 8, 10)),
            ("textDocument/signatureHelp", at(uri, 7, 15)),
            ("textDocument/references", Json::Null),
        ]),
        session(&[
            ("textDocument/documentSymbol", doc()),
            ("textDocument/formatting", doc()),
            ("textDocument/semanticTokens/full", doc()),
            ("textDocument/inlayHint", range.clone()),
            ("textDocument/codeAction", range),
        ]),
        session(&[
            ("textDocument/rename", {
                let mut p = at(uri, 4, 4);
                if let Json::Obj(f) = &mut p {
                    f.push(("newName".to_owned(), Json::str("thrice")));
                }
                p
            }),
            ("textDocument/prepareCallHierarchy", at(uri, 4, 4)),
            ("workspace/symbol", Json::obj([("query", Json::str("tw"))])),
            ("$/cancelRequest", Json::obj([("id", Json::num(11))])),
        ]),
    ]
}
