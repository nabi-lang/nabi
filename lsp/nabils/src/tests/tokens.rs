//! Semantic tokens.

#[allow(clippy::wildcard_imports)]
use crate::tests::*;

/// A semantic token, decoded: line, character, length, type, modifiers.
type Tok = (u32, u32, u32, u32, u32);

fn ints(v: &Json) -> Vec<u32> {
    match v {
        Json::Arr(v) => v.iter().filter_map(Json::as_u32).collect(),
        other => panic!("not an array: {other}"),
    }
}

/// `data` from relative to absolute positions.
fn decode(data: &[u32]) -> Vec<Tok> {
    let (mut l, mut c) = (0, 0);
    data.chunks(5)
        .map(|t| {
            if t[0] > 0 {
                (l, c) = (l + t[0], t[1]);
            } else {
                c += t[1];
            }
            (l, c, t[2], t[3], t[4])
        })
        .collect()
}

/// The decoded tokens of `src` (`semanticTokens/full`).
fn full(name: &str, src: &str) -> Vec<Tok> {
    let msgs = bare_session(name, "s.nabi", src, Json::obj([]), |uri, _| {
        vec![on_doc(1, "textDocument/semanticTokens/full", uri)]
    });
    decode(&ints(reply(&msgs, 1).get("data")))
}

/// The type and modifiers of the token at `line:col`.
fn at_pos(toks: &[Tok], line: u32, col: u32) -> Option<(u32, u32)> {
    toks.iter()
        .find(|t| t.0 == line && t.1 == col)
        .map(|t| (t.3, t.4))
}

// The server highlights macro calls and user-defined literal suffixes via
// semantic tokens, which the static grammar cannot.
#[test]
fn semantic_tokens_macros_and_literals() {
    // `kg` is a registered user literal; `zz` is not (so it stays plain).
    let src = "#[literal(number \"kg\")] fn kg(n: Int) -> i32 { 0 }\n\
               fn f() {\n    let a = foo!(1);\n    let b = 5kg;\n    let c = 9zz;\n}\n";
    let toks = full("lsp-sem", src);
    // `foo!` (macro, through the `!`) and the `kg` of `5kg` (decorator).
    assert_eq!(at_pos(&toks, 2, 12), Some((0, 0)), "{toks:?}");
    assert_eq!(toks.iter().find(|t| t.3 == 0).unwrap().2, 4);
    assert_eq!(at_pos(&toks, 3, 13), Some((1, 0)), "{toks:?}");
    assert_eq!(toks.iter().filter(|t| t.3 <= 1).count(), 2, "{toks:?}");
}

// Every user-defined construct the static grammar cannot know is lit up:
// macro call, literal suffix, keyword, operator, derive, attribute.
#[test]
fn semantic_tokens_all_user_defined() {
    let src = concat!(
        "#[literal(number \"kg\")] fn kg(n: i32) -> i32 { return 0; }\n",
        "#[keyword(\"mykw\")] fn myh() {}\n",
        "#[infix(\"\u{2295}\")] fn circ() {}\n",
        "#[impl_derive(Foo)] pub @derive { impl Foo for @Self {} }\n",
        "#[impl_attribute(bar)] pub @attribute { @item }\n",
        "#[derive(Foo)]\n#[bar]\nstruct S { x: i32; }\n",
        "fn g() { let a = mac!(1); let b = 5kg; let c = 1 \u{2295} 2; mykw; }\n",
    );
    let toks = full("lsp-sem2", src);
    let types: nabic_core::HashSet<u32> = toks.iter().map(|t| t.3).collect();
    for ty in [0u32, 1, 2, 3] {
        assert!(types.contains(&ty), "missing token type {ty}: {toks:?}");
    }
}

// `r#mykw` is a name even where `mykw` is a keyword.
#[test]
fn semantic_tokens_raw_ident_not_keyword() {
    let src = "#[keyword(\"mykw\")] fn myh() {}\nfn g() { let r#mykw = 1; mykw; }\n";
    let toks = full("lsp-sem-raw", src);
    assert_eq!(toks.iter().filter(|t| t.3 == 2).count(), 1, "{toks:?}");
}

// Names by what they are, declarations and assignments marked.
#[test]
fn semantic_tokens_classify_names() {
    let src = "\
struct P { x: i32; }
enum Color { Red, Green }
trait Shape { fn area(self) -> i32; }
const LIMIT: i32 = 3;
fn add(a: i32, b: i32) -> i32 {
    let s = a + b;
    s = s + LIMIT;
    let p = P { x: s };
    let c = Color::Red;
    p.x + p.size()
}
";
    let toks = full("lsp-sem-names", src);
    let (decl, readonly, modification) = (1, 2, 16);
    let want = [
        ((0, 7), (6, decl)),             // struct P
        ((0, 11), (12, decl)),           // field x
        ((0, 14), (5, 0)),               // i32
        ((1, 5), (7, decl)),             // enum Color
        ((1, 13), (13, decl)),           // Red
        ((2, 6), (8, decl)),             // trait Shape
        ((2, 17), (15, decl)),           // method area
        ((3, 6), (11, decl | readonly)), // const LIMIT
        ((4, 3), (14, decl)),            // fn add
        ((4, 7), (10, decl)),            // parameter a
        ((5, 8), (11, decl)),            // let s
        ((5, 12), (10, 0)),              // a
        ((6, 4), (11, modification)),    // s =
        ((6, 12), (11, readonly)),       // LIMIT
        ((7, 12), (6, 0)),               // P
        ((7, 16), (12, 0)),              // x:
        ((8, 12), (7, 0)),               // Color
        ((8, 19), (13, 0)),              // Red
        ((9, 4), (11, 0)),               // p
        ((9, 6), (12, 0)),               // .x
        ((9, 12), (15, 0)),              // .size()
    ];
    for ((l, c), class) in want {
        assert_eq!(at_pos(&toks, l, c), Some(class), "{l}:{c} in {toks:?}");
    }
}

#[test]
fn semantic_tokens_legend_and_options() {
    let msgs = bare_session("lsp-sem-caps", "s.nabi", "", Json::obj([]), |_, _| {
        Vec::new()
    });
    let caps = reply(&msgs, 1000);
    let p = caps.get("capabilities").get("semanticTokensProvider");
    let legend = p.get("legend");
    let names = |k: &str| match legend.get(k) {
        Json::Arr(v) => v
            .iter()
            .filter_map(|x| x.as_str().map(str::to_owned))
            .collect(),
        _ => Vec::new(),
    };
    let types: Vec<String> = names("tokenTypes");
    assert_eq!(&types[..4], ["macro", "decorator", "keyword", "operator"]);
    for t in [
        "function",
        "method",
        "parameter",
        "variable",
        "struct",
        "enumMember",
    ] {
        assert!(types.iter().any(|x| x == t), "{types:?}");
    }
    let mods: Vec<String> = names("tokenModifiers");
    assert_eq!(mods[0], "declaration");
    assert_eq!(p.get("range"), &Json::Bool(true));
    assert_eq!(p.get("full").get("delta"), &Json::Bool(true));
}

// A range answers only the tokens in it, still relative to the start.
#[test]
fn semantic_tokens_range() {
    let src = "fn a() {}\nfn b() {}\nfn c() {}\n";
    let msgs = bare_session("lsp-sem-range", "s.nabi", src, Json::obj([]), |uri, _| {
        let r = Json::obj([
            (
                "start",
                Json::obj([("line", Json::num(1)), ("character", Json::num(0))]),
            ),
            (
                "end",
                Json::obj([("line", Json::num(2)), ("character", Json::num(0))]),
            ),
        ]);
        vec![request(
            1,
            "textDocument/semanticTokens/range",
            Json::obj([("textDocument", doc(uri)), ("range", r)]),
        )]
    });
    let toks = decode(&ints(reply(&msgs, 1).get("data")));
    assert_eq!(toks, [(1, 3, 1, 14, 1)]);
}

// A delta is one edit that turns the last result into the new one.
#[test]
fn semantic_tokens_delta() {
    let src = "fn a() {}\nfn b() {}\nfn c() {}\n";
    let edited = "fn a() {}\nlet x = 1;\nfn b() {}\nfn c() {}\n";
    let msgs = bare_session("lsp-sem-delta", "s.nabi", src, Json::obj([]), |uri, _| {
        let delta = |id: u32, prev: &str| {
            request(
                id,
                "textDocument/semanticTokens/full/delta",
                Json::obj([
                    ("textDocument", doc(uri)),
                    ("previousResultId", Json::str(prev)),
                ]),
            )
        };
        vec![
            on_doc(1, "textDocument/semanticTokens/full", uri),
            change(uri, edited),
            delta(2, "1"),
            // An unknown result id: the full tokens.
            delta(3, "stale"),
        ]
    });
    let first = reply(&msgs, 1);
    assert_eq!(first.get("resultId").as_str(), Some("1"));
    let old = ints(first.get("data"));
    let second = reply(&msgs, 2);
    assert_eq!(second.get("resultId").as_str(), Some("2"));
    let Json::Arr(edits) = second.get("edits") else {
        panic!("{second}")
    };
    assert_eq!(edits.len(), 1, "{second}");
    let e = &edits[0];
    let (start, del) = (
        e.get("start").as_u32().unwrap() as usize,
        e.get("deleteCount").as_u32().unwrap() as usize,
    );
    let mut patched = old;
    patched.splice(start..start + del, ints(e.get("data")));
    let third = reply(&msgs, 3);
    assert_eq!(patched, ints(third.get("data")));
    assert_eq!(
        decode(&patched),
        [
            (0, 3, 1, 14, 1),
            (1, 4, 1, 11, 1),
            (2, 3, 1, 14, 1),
            (3, 3, 1, 14, 1)
        ]
    );
}
