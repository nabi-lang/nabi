//! Call hierarchy.

#[allow(clippy::wildcard_imports)]
use crate::tests::*;

use crate::tests::symbols::{SHAPES, starts};

fn calls(id: u32, method: &str, item: &Json) -> Json {
    request(id, method, Json::obj([("item", item.clone())]))
}

fn first(r: &Json) -> Json {
    match r {
        Json::Arr(items) if items.len() == 1 => items[0].clone(),
        r => panic!("one item: {r}"),
    }
}

/// A call's item: its name, the line of its name, the call starts.
type Edge = (String, u32, Vec<(u32, u32)>);

/// The edge of each call of `r`, `end` its item's field.
fn edges(r: &Json, end: &str) -> Vec<Edge> {
    let Json::Arr(calls) = r else {
        panic!("calls: {r}")
    };
    let mut out: Vec<_> = calls
        .iter()
        .map(|c| {
            let item = c.get(end);
            let line = item
                .get("selectionRange")
                .get("start")
                .get("line")
                .as_u32()
                .unwrap();
            let ranges: Vec<Json> = match c.get("fromRanges") {
                Json::Arr(rs) => rs
                    .iter()
                    .map(|r| Json::obj([("range", r.clone())]))
                    .collect(),
                _ => Vec::new(),
            };
            (
                item.get("name").as_str().unwrap().to_owned(),
                line,
                starts(&Json::Arr(ranges)),
            )
        })
        .collect();
    out.sort();
    out
}

/// Prepare at a call and at a declaration, then who calls each and
/// what each calls.
#[test]
fn call_hierarchy() {
    // The items prepare gives, by file and keyword.
    let item = |uri: &str, kw: &str| {
        let path = uri_to_path(uri, cfg!(windows));
        let start = u32::try_from(SHAPES.find(kw).unwrap()).unwrap();
        Json::obj([
            ("uri", Json::str(uri)),
            (
                "data",
                Json::obj([("path", Json::str(path)), ("start", Json::num(start))]),
            ),
        ])
    };
    let msgs = std_session("lsp-calls", SHAPES, |uri| {
        let total = item(uri, "fn total");
        let area = item(uri, "fn area(self) -> i32 { self.s");
        vec![
            request(1, "textDocument/prepareCallHierarchy", at(uri, 16, 9)),
            request(2, "textDocument/prepareCallHierarchy", at(uri, 6, 8)),
            request(3, "textDocument/prepareCallHierarchy", at(uri, 15, 5)),
            calls(4, "callHierarchy/incomingCalls", &total),
            calls(5, "callHierarchy/outgoingCalls", &total),
            calls(6, "callHierarchy/incomingCalls", &area),
        ]
    });
    assert_eq!(
        reply(&msgs, 1000)
            .get("capabilities")
            .get("callHierarchyProvider"),
        &Json::Bool(true)
    );
    let total = first(&reply(&msgs, 1));
    assert_eq!(total.get("name").as_str(), Some("total"));
    assert_eq!(total.get("kind"), &Json::num(12));
    assert_eq!(starts(&Json::Arr(vec![total.clone()])), [(12, 0)]);
    let sel = total.get("selectionRange").get("start");
    assert_eq!(sel.get("line"), &Json::num(12));
    assert_eq!(sel.get("character"), &Json::num(3));
    let start = u32::try_from(SHAPES.find("fn total").unwrap()).unwrap();
    assert_eq!(total.get("data").get("start"), &Json::num(start));
    let area = first(&reply(&msgs, 2));
    assert_eq!(area.get("name").as_str(), Some("area"));
    assert_eq!(area.get("kind"), &Json::num(6));
    assert_eq!(area.get("detail").as_str(), Some("Sq"));
    // `q` is no function.
    assert_eq!(reply(&msgs, 3), Json::Null);
    assert_eq!(
        edges(&reply(&msgs, 4), "from"),
        [("main".to_owned(), 16, vec![(16, 8)])]
    );
    assert_eq!(
        edges(&reply(&msgs, 5), "to"),
        [
            ("area".to_owned(), 6, vec![(13, 6)]),
            ("area".to_owned(), 9, vec![(13, 17)]),
        ]
    );
    assert_eq!(
        edges(&reply(&msgs, 6), "from"),
        [("total".to_owned(), 12, vec![(13, 6)])]
    );
}

const MAIN: &str = "\
mod m;

let x: i32 = m::twice(2);
println(f\"{x}\");
";

const M: &str = "\
pub fn twice(v: i32) -> i32 {
    helper(v) * 1
}

fn helper(v: i32) -> i32 {
    v + v
}
";

/// A package of `src/main.nabi` and `src/m.nabi`, main open: the
/// replies to `steps(main's URI, m's path)`.
fn package(name: &str, steps: impl FnOnce(&str, &str) -> Vec<Json>) -> Vec<Json> {
    let lib = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../library");
    let bootstrap = nabic_interface::bootstrap_tiers(&[
        lib.join("core/src/lib.nabi"),
        lib.join("std/src/lib.nabi"),
    ]);
    let dir = nabic_core::tmp::test_dir(name);
    std::fs::create_dir_all(dir.join("src")).unwrap();
    std::fs::write(dir.join("src/main.nabi"), MAIN).unwrap();
    std::fs::write(dir.join("src/m.nabi"), M).unwrap();
    let main = path_to_uri(
        &dir.join("src/main.nabi").display().to_string(),
        cfg!(windows),
    );
    let m = dir.join("src/m.nabi").display().to_string();
    let mut script = vec![
        request(
            1000,
            "initialize",
            Json::obj([("capabilities", Json::obj([]))]),
        ),
        notify(
            "textDocument/didOpen",
            Json::obj([(
                "textDocument",
                Json::obj([("uri", Json::str(&main)), ("text", Json::str(MAIN))]),
            )]),
        ),
    ];
    script.extend(steps(&main, &m));
    script.push(request(1001, "shutdown", Json::Null));
    script.push(notify("exit", Json::Null));
    let input: String = script.iter().map(frame).collect();
    let mut out = Vec::new();
    let code = serve(
        Cursor::new(input.into_bytes()),
        &mut out,
        bootstrap,
        Vec::new(),
        Vec::new(),
    );
    assert_eq!(code, 0);
    let _ = std::fs::remove_dir_all(&dir);
    messages(&out)
}

/// Symbols and calls of a module file no buffer has open.
#[test]
fn across_files() {
    let msgs = package("lsp-calls-files", |main, m| {
        let twice = Json::obj([
            ("uri", Json::str(path_to_uri(m, cfg!(windows)))),
            (
                "data",
                Json::obj([("path", Json::str(m)), ("start", Json::num(4))]),
            ),
        ]);
        vec![
            request(
                1,
                "workspace/symbol",
                Json::obj([("query", Json::str("he"))]),
            ),
            request(2, "textDocument/prepareCallHierarchy", at(main, 2, 17)),
            calls(3, "callHierarchy/incomingCalls", &twice),
            calls(4, "callHierarchy/outgoingCalls", &twice),
        ]
    });
    let file = |j: &Json| {
        let uri = j.get("uri").as_str().unwrap_or("");
        uri.rsplit('/').next().unwrap().to_owned()
    };
    let Json::Arr(syms) = reply(&msgs, 1) else {
        panic!("{}", reply(&msgs, 1))
    };
    let names: Vec<(&str, String)> = syms
        .iter()
        .map(|s| (s.get("name").as_str().unwrap(), file(s.get("location"))))
        .collect();
    assert_eq!(names, [("helper", "m.nabi".to_owned())]);
    let twice = first(&reply(&msgs, 2));
    assert_eq!(twice.get("name").as_str(), Some("twice"));
    assert_eq!(file(&twice), "m.nabi");
    assert_eq!(twice.get("data").get("start"), &Json::num(4));
    let Json::Arr(inc) = reply(&msgs, 3) else {
        panic!("{}", reply(&msgs, 3))
    };
    assert_eq!(inc.len(), 1, "{inc:?}");
    assert_eq!(file(inc[0].get("from")), "main.nabi");
    assert_eq!(
        edges(&reply(&msgs, 3), "from"),
        [("main".to_owned(), 2, vec![(2, 16)])]
    );
    assert_eq!(
        edges(&reply(&msgs, 4), "to"),
        [("helper".to_owned(), 4, vec![(1, 4)])]
    );
}
