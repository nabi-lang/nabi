//! Refactoring code actions: each edit applied, then checked again.

use crate::tests::actions::{actions, published, titled};
#[allow(clippy::wildcard_imports)]
use crate::tests::*;

/// `textDocument/codeAction` over `from..to` (`(line, character)`), no
/// diagnostics in its context, `only` these kinds if any.
fn ask(id: u32, uri: &str, from: (u32, u32), to: (u32, u32), only: &[&str]) -> Json {
    let pos = |(l, c): (u32, u32)| Json::obj([("line", Json::num(l)), ("character", Json::num(c))]);
    let mut context = vec![("diagnostics", Json::Arr(Vec::new()))];
    if !only.is_empty() {
        context.push((
            "only",
            Json::Arr(only.iter().map(|k| Json::str(*k)).collect()),
        ));
    }
    let context = Json::Obj(
        context
            .into_iter()
            .map(|(k, v)| (k.to_owned(), v))
            .collect(),
    );
    request(
        id,
        "textDocument/codeAction",
        Json::obj([
            ("textDocument", doc(uri)),
            ("range", Json::obj([("start", pos(from)), ("end", pos(to))])),
            ("context", context),
        ]),
    )
}

/// `text` with every edit of `action` made.
fn apply(text: &str, action: &Json) -> String {
    let Json::Obj(changes) = action.get("edit").get("changes") else {
        panic!("{action}")
    };
    let Json::Arr(edits) = &changes[0].1 else {
        panic!("{action}")
    };
    let at = |p: &Json| {
        offset(
            text,
            p.get("line").as_u32().unwrap(),
            p.get("character").as_u32().unwrap(),
        )
    };
    let mut edits: Vec<(usize, usize, &str)> = edits
        .iter()
        .map(|e| {
            let r = e.get("range");
            (
                at(r.get("start")),
                at(r.get("end")),
                e.get("newText").as_str().unwrap(),
            )
        })
        .collect();
    edits.sort_by_key(|e| std::cmp::Reverse(e.0));
    let mut out = text.to_owned();
    for (s, e, t) in edits {
        out.replace_range(s..e, t);
    }
    out
}

/// The errors of a check of `text`.
fn errors(name: &str, text: &str) -> Vec<Json> {
    published(&std_session(name, text, |_| Vec::new()))
        .into_iter()
        .filter(|d| d.get("severity") == &Json::num(1))
        .collect()
}

/// The action titled `title` at `from..to` of `src`, applied; the result
/// checks clean.
fn refactor(name: &str, src: &str, from: (u32, u32), to: (u32, u32), title: &str) -> String {
    let msgs = std_session(name, src, |uri| vec![ask(1, uri, from, to, &[])]);
    let got = actions(&msgs, 1);
    let new = apply(src, titled(&got, title));
    let errs = errors(&format!("{name}-after"), &new);
    assert!(errs.is_empty(), "{new}\n{errs:?}");
    new
}

/// The titles of the actions at `from..to` of `src`.
fn titles(name: &str, src: &str, from: (u32, u32), to: (u32, u32)) -> Vec<String> {
    let msgs = std_session(name, src, |uri| vec![ask(1, uri, from, to, &[])]);
    actions(&msgs, 1)
        .iter()
        .filter_map(|a| a.get("title").as_str().map(str::to_owned))
        .collect()
}

#[test]
fn organize_imports_drops_merges_and_sorts() {
    let src = "\
use std::fs::exists;
use std::env::args_os;
use std::fs::metadata;
use std::env::args;

let a = exists(\"a\");
println(f\"{a} {args().len()} {args_os().len()}\");
";
    let msgs = std_session("lsp-organize", src, |uri| {
        vec![ask(1, uri, (5, 0), (5, 0), &["source.organizeImports"])]
    });
    let got = actions(&msgs, 1);
    assert_eq!(got.len(), 1, "{got:?}");
    let organize = titled(&got, "organize imports");
    assert_eq!(
        organize.get("kind").as_str(),
        Some("source.organizeImports")
    );
    let new = apply(src, organize);
    assert_eq!(
        new,
        "\
use std::env::{args, args_os};
use std::fs::exists;

let a = exists(\"a\");
println(f\"{a} {args().len()} {args_os().len()}\");
"
    );
    assert_eq!(
        errors("lsp-organize-after", &new),
        [] as [nabic_diagnostic::Json; 0]
    );
    // Nothing left to do: no action.
    let again = std_session("lsp-organize-again", &new, |uri| {
        vec![ask(1, uri, (0, 0), (0, 0), &["source"])]
    });
    assert_eq!(actions(&again, 1), [] as [nabic_diagnostic::Json; 0]);
}

#[test]
fn fill_match_arms_spells_every_case() {
    let src = "\
enum C { R, G, B, W(i32), X { a: i32 } }
fn f(c: C) -> i32 {
    match c {
        C::R => 1,
    }
}
println(f\"{f(C::R)}\");
";
    let new = refactor("lsp-fill-arms", src, (2, 6), (2, 6), "fill match arms");
    for arm in ["C::G =>", "C::B =>", "C::W(_) =>", "C::X { .. } =>"] {
        assert!(
            new.contains(&format!("        {arm} panic(\"todo\"),\n")),
            "{new}"
        );
    }
    // The wildcard stays on offer.
    let offered = titles("lsp-fill-arms-wild", src, (2, 6), (2, 6));
    assert!(offered.iter().any(|t| t == "add a `_` arm"), "{offered:?}");
}

#[test]
fn implement_missing_members() {
    let src = "\
struct P { x: i32; }
trait Shape {
    fn area(self) -> f64;
    fn name(self, k: i32) -> str;
    fn d(self) -> i32 { 1 }
}
impl Shape for P {
    fn d(self) -> i32 { 2 }
}
println(f\"{P { x: 1 }.d()}\");
";
    let new = refactor(
        "lsp-members",
        src,
        (6, 0),
        (6, 0),
        "implement the missing methods of `Shape`",
    );
    assert!(
        new.contains(
            "    fn d(self) -> i32 { 2 }\n\n    fn area(self) -> f64 {\n        panic(\"todo\")\n    }\n\n    fn name(self, k: i32) -> str {\n"
        ),
        "{new}"
    );
}

#[test]
fn add_derive_debug_and_extend() {
    let src = "\
struct P { x: i32; }
let p = P { x: 1 };
println(f\"{p:?}\");
";
    let new = refactor("lsp-derive", src, (2, 0), (2, 20), "derive `Debug` for `P`");
    assert!(new.starts_with("#[derive(Debug)]\nstruct P"), "{new}");
    let src = "\
#[derive(Clone)]
struct Q { x: i32; }
let a = Q { x: 1 };
let b = a.clone();
println(f\"{a == b}\");
";
    let new = refactor(
        "lsp-derive-eq",
        src,
        (4, 0),
        (4, 20),
        "derive `PartialEq` for `Q`",
    );
    assert!(new.starts_with("#[derive(Clone, PartialEq)]\n"), "{new}");
}

#[test]
fn extract_variable() {
    let src = "\
fn f(a: i32, b: i32) -> i32 {
    let c = a * b + 1;
    c * 2
}
println(f\"{f(1, 2)}\");
";
    let new = refactor(
        "lsp-extract-var",
        src,
        (1, 12),
        (1, 17),
        "extract into a variable",
    );
    assert!(
        new.contains("    let value = a * b;\n    let c = value + 1;\n"),
        "{new}"
    );
    // Not out of a closure's body.
    let src = "let k = 2;\nlet g = |x: i32| x * k;\nprintln(f\"{g(1)}\");\n";
    let offered = titles("lsp-extract-var-closure", src, (1, 17), (1, 22));
    assert!(
        !offered.iter().any(|t| t == "extract into a variable"),
        "{offered:?}"
    );
}

#[test]
fn extract_function() {
    let src = "\
fn f(a: i32, b: i32) -> i32 {
    let s = a + b;
    let t = s * 2;
    println(f\"{t}\");
    t + a
}
println(f\"{f(1, 2)}\");
";
    let new = refactor(
        "lsp-extract-fn",
        src,
        (1, 4),
        (2, 18),
        "extract into a function",
    );
    assert!(new.contains("    let t = extracted(a, b);\n"), "{new}");
    assert!(
        new.contains(
            "}\n\nfn extracted(a: i32, b: i32) -> i32 {\n    let s = a + b;\n    let t = s * 2;\n    t\n}\n"
        ),
        "{new}"
    );
    // A local written inside is no parameter: no action.
    let src = "\
fn f(a: i32) -> i32 {
    let n = a;
    n = n + 1;
    n
}
println(f\"{f(1)}\");
";
    let offered = titles("lsp-extract-fn-write", src, (2, 4), (2, 14));
    assert!(
        !offered.iter().any(|t| t == "extract into a function"),
        "{offered:?}"
    );
}

#[test]
fn inline_variable() {
    let src = "\
fn f(a: i32) -> i32 {
    let k = a + 1;
    k * 2
}
println(f\"{f(1)}\");
";
    let new = refactor("lsp-inline", src, (1, 8), (1, 8), "inline `k`");
    assert!(new.contains("{\n    (a + 1) * 2\n}"), "{new}");
    // Pure: every use.
    let src = "fn g() -> i32 {\n    let n = 3;\n    n + n\n}\nprintln(f\"{g()}\");\n";
    let new = refactor("lsp-inline-pure", src, (1, 8), (1, 8), "inline `n`");
    assert!(new.contains("{\n    3 + 3\n}"), "{new}");
    // Used twice and not pure: no action.
    let src = "fn h(a: i32) -> i32 {\n    let n = a * 3;\n    n + n\n}\nprintln(f\"{h(1)}\");\n";
    let offered = titles("lsp-inline-twice", src, (1, 8), (1, 8));
    assert!(!offered.iter().any(|t| t == "inline `n`"), "{offered:?}");
}
