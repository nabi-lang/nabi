//! Workspace symbols, implementations and type definitions.

#[allow(clippy::wildcard_imports)]
use crate::tests::*;

pub(crate) const SHAPES: &str = "\
trait Shape {
    fn area(self) -> i32;
}
struct Sq { s: i32; }
struct Rect { w: i32; h: i32; }
impl Shape for Sq {
    fn area(self) -> i32 { self.s * self.s }
}
impl Shape for Rect {
    fn area(self) -> i32 { self.w * self.h }
}
const LIMIT: i32 = 10;
fn total(x: Sq, y: Rect) -> i32 {
    x.area() + y.area()
}
let q = Sq { s: 2 };
let t = total(q, Rect { w: 1, h: 3 });
println(f\"{t} {LIMIT}\");
";

/// `(line, character)` of each location's start, sorted.
pub(crate) fn starts(r: &Json) -> Vec<(u32, u32)> {
    let Json::Arr(locs) = r else {
        panic!("locations: {r}")
    };
    let mut at: Vec<(u32, u32)> = locs
        .iter()
        .map(|l| {
            let l = match l.get("location") {
                Json::Null => l,
                inner => inner,
            };
            let s = l.get("range").get("start");
            (
                s.get("line").as_u32().unwrap(),
                s.get("character").as_u32().unwrap(),
            )
        })
        .collect();
    at.sort_unstable();
    at
}

fn symbol(id: u32, query: &str) -> Json {
    request(
        id,
        "workspace/symbol",
        Json::obj([("query", Json::str(query))]),
    )
}

/// Every item of the package, matched by the query's characters in
/// order.
#[test]
fn workspace_symbols() {
    let msgs = std_session("lsp-ws-symbols", SHAPES, |_| {
        vec![symbol(1, ""), symbol(2, "TOT"), symbol(3, "ar")]
    });
    let caps = reply(&msgs, 1000);
    assert_eq!(
        caps.get("capabilities").get("workspaceSymbolProvider"),
        &Json::Bool(true)
    );
    let Json::Arr(all) = reply(&msgs, 1) else {
        panic!("{}", reply(&msgs, 1))
    };
    let mut names: Vec<(&str, u32, &str)> = all
        .iter()
        .map(|s| {
            (
                s.get("name").as_str().unwrap(),
                s.get("kind").as_u32().unwrap(),
                s.get("containerName").as_str().unwrap_or(""),
            )
        })
        .collect();
    names.sort_unstable();
    assert_eq!(
        names,
        [
            ("LIMIT", 14, ""),
            ("Rect", 23, ""),
            ("Shape", 11, ""),
            ("Sq", 23, ""),
            ("area", 6, "Rect"),
            ("area", 6, "Shape"),
            ("area", 6, "Sq"),
            ("total", 12, ""),
        ]
    );
    assert_eq!(starts(&reply(&msgs, 2)), [(12, 3)]);
    assert_eq!(starts(&reply(&msgs, 3)), [(1, 7), (6, 7), (9, 7)]);
}

/// From a trait to its impls, from a trait method (declared or called)
/// to its implementations, from a type to its impls.
#[test]
fn implementations() {
    let msgs = std_session("lsp-impls", SHAPES, |uri| {
        vec![
            request(1, "textDocument/implementation", at(uri, 0, 7)),
            request(2, "textDocument/implementation", at(uri, 1, 8)),
            request(3, "textDocument/implementation", at(uri, 13, 7)),
            request(4, "textDocument/implementation", at(uri, 3, 8)),
        ]
    });
    assert_eq!(
        reply(&msgs, 1000)
            .get("capabilities")
            .get("implementationProvider"),
        &Json::Bool(true)
    );
    assert_eq!(starts(&reply(&msgs, 1)), [(5, 15), (8, 15)]);
    assert_eq!(starts(&reply(&msgs, 2)), [(6, 7), (9, 7)]);
    assert_eq!(starts(&reply(&msgs, 3)), [(6, 7), (9, 7)]);
    assert_eq!(starts(&reply(&msgs, 4)), [(5, 15)]);
}

/// From a value to the declaration of its type: an argument, a binding,
/// a `Sq?`; a primitive has none.
#[test]
fn type_definitions() {
    let src = format!("{SHAPES}let o: Sq? = none;\nlet k = o ?? Sq {{ s: 1 }};\n");
    let msgs = std_session("lsp-type-def", &src, |uri| {
        vec![
            request(1, "textDocument/typeDefinition", at(uri, 16, 14)),
            request(2, "textDocument/typeDefinition", at(uri, 15, 4)),
            request(3, "textDocument/typeDefinition", at(uri, 16, 4)),
            request(4, "textDocument/typeDefinition", at(uri, 19, 8)),
            request(5, "textDocument/typeDefinition", at(uri, 13, 15)),
        ]
    });
    assert_eq!(
        reply(&msgs, 1000)
            .get("capabilities")
            .get("typeDefinitionProvider"),
        &Json::Bool(true)
    );
    assert_eq!(starts(&reply(&msgs, 1)), [(3, 7)]);
    assert_eq!(starts(&reply(&msgs, 2)), [(3, 7)]);
    assert_eq!(starts(&reply(&msgs, 3)), []);
    assert_eq!(starts(&reply(&msgs, 4)), [(3, 7)]);
    assert_eq!(starts(&reply(&msgs, 5)), [(4, 7)]);
}
