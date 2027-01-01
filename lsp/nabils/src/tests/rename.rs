//! References and renames across the files of a package.

#[allow(clippy::wildcard_imports)]
use crate::tests::*;

const MAIN: &str = "\
mod m;
mod n;

use m::twice;

let x: i32 = twice(2);
let y: i32 = n::quad(x) + m::twice(1);
println(f\"{y}\");
mod o;
";

const M: &str = "\
pub fn twice(v: i32) -> i32 {
    v * 2
}
";

/// A second `twice`, which `n` calls by its path.
const O: &str = "pub fn twice(v: i32) -> i32 {\n    v + v\n}\n";

/// On disk `n` calls `twice` twice; the open buffer, unsaved, three
/// times.
const N_DISK: &str = "\
use pkg::m::twice;

pub fn quad(v: i32) -> i32 {
    let d = twice(v);
    twice(d)
}

pub fn other() -> i32 {
    pkg::o::twice(1)
}
";

const N: &str = "\
use pkg::m::twice;

pub fn quad(v: i32) -> i32 {
    let d = twice(v);
    twice(d) + twice(0)
}

pub fn other() -> i32 {
    pkg::o::twice(1)
}
";

/// A package of `src/main.nabi`, `src/m.nabi`, `src/n.nabi` and `src/o.nabi`, main and
/// `n` open: the replies to `steps(main, m, n)`.
fn package_session(name: &str, steps: impl FnOnce(&str, &str, &str) -> Vec<Json>) -> Vec<Json> {
    let files = [
        ("src/main.nabi", MAIN),
        ("src/m.nabi", M),
        ("src/n.nabi", N_DISK),
        ("src/o.nabi", O),
    ];
    session(name, &files, &[], |uri| {
        let (main, m, n) = (uri("src/main.nabi"), uri("src/m.nabi"), uri("src/n.nabi"));
        let mut script = vec![open(&n, N), open(&main, MAIN)];
        script.extend(steps(&main, &m, &n));
        script
    })
}

fn open(uri: &str, text: &str) -> Json {
    notify(
        "textDocument/didOpen",
        Json::obj([(
            "textDocument",
            Json::obj([("uri", Json::str(uri)), ("text", Json::str(text))]),
        )]),
    )
}

/// A package of `files` (by path in its directory) with dependencies
/// `externs` (name and root file there): the replies to `steps(uri)`,
/// `uri` the URI of a file there.
fn session(
    name: &str,
    files: &[(&str, &str)],
    externs: &[(&str, &str)],
    steps: impl FnOnce(&dyn Fn(&str) -> String) -> Vec<Json>,
) -> Vec<Json> {
    let lib = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../library");
    let bootstrap = nabic_interface::bootstrap_tiers(&[
        lib.join("core/src/lib.nabi"),
        lib.join("std/src/lib.nabi"),
    ]);
    let dir = nabic_core::tmp::test_dir(name);
    for (f, text) in files {
        let path = dir.join(f);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }
    let externs = externs
        .iter()
        .map(|(n, f)| ((*n).to_owned(), dir.join(f)))
        .collect();
    let uri = |f: &str| path_to_uri(&dir.join(f).display().to_string(), cfg!(windows));
    let mut script = vec![request(
        1000,
        "initialize",
        Json::obj([("capabilities", Json::obj([]))]),
    )];
    script.extend(steps(&uri));
    script.push(request(1001, "shutdown", Json::Null));
    script.push(notify("exit", Json::Null));
    let input: String = script.iter().map(frame).collect();
    let mut out = Vec::new();
    let code = serve(
        Cursor::new(input.into_bytes()),
        &mut out,
        bootstrap,
        externs,
        Vec::new(),
    );
    assert_eq!(code, 0);
    let _ = std::fs::remove_dir_all(&dir);
    messages(&out)
}

fn rename(id: u32, uri: &str, line: u32, col: u32, name: &str) -> Json {
    let mut p = at(uri, line, col);
    if let Json::Obj(fields) = &mut p {
        fields.push(("newName".to_owned(), Json::str(name)));
    }
    request(id, "textDocument/rename", p)
}

fn error(msgs: &[Json], id: u32) -> String {
    msgs.iter()
        .find(|m| m.get("id") == &Json::num(id))
        .unwrap_or_else(|| panic!("no reply {id}"))
        .get("error")
        .get("message")
        .as_str()
        .unwrap_or("")
        .to_owned()
}

/// `(line, character)` of each start, by URI.
fn starts(edits: &Json) -> Vec<(String, Vec<(u32, u32)>)> {
    let Json::Obj(files) = edits else {
        panic!("changes: {edits}")
    };
    let mut out: Vec<_> = files
        .iter()
        .map(|(uri, edits)| {
            let Json::Arr(edits) = edits else {
                panic!("edits: {edits}")
            };
            let mut at: Vec<_> = edits.iter().map(start).collect();
            at.sort_unstable();
            (uri.clone(), at)
        })
        .collect();
    out.sort();
    out
}

fn start(r: &Json) -> (u32, u32) {
    let s = r.get("range").get("start");
    (
        s.get("line").as_u32().unwrap(),
        s.get("character").as_u32().unwrap(),
    )
}

/// References to a `pub fn` from every module, the open buffer of `n`
/// (unsaved) standing for its file.
#[test]
fn references_across_files() {
    let msgs = package_session("lsp-refs-files", |main, _, _| {
        vec![request(1, "textDocument/references", at(main, 5, 14))]
    });
    let Json::Arr(locs) = reply(&msgs, 1) else {
        panic!("references: {}", reply(&msgs, 1))
    };
    let mut got: Vec<(String, (u32, u32))> = locs
        .iter()
        .map(|l| {
            let uri = l.get("uri").as_str().unwrap();
            let file = uri.rsplit('/').next().unwrap().to_owned();
            (file, start(l))
        })
        .collect();
    got.sort();
    let want = |f: &str, l, c| (f.to_owned(), (l, c));
    assert_eq!(
        got,
        [
            want("m.nabi", 0, 7),
            want("main.nabi", 3, 7),
            want("main.nabi", 5, 13),
            want("main.nabi", 6, 29),
            want("n.nabi", 0, 12),
            want("n.nabi", 3, 12),
            want("n.nabi", 4, 4),
            want("n.nabi", 4, 15),
        ]
    );
}

/// Renaming a `pub fn` at its declaration edits every module that
/// names it; a local stays in its buffer.
#[test]
fn rename_pub_fn_and_local() {
    let msgs = package_session("lsp-rename-files", |_, m, n| {
        vec![
            // `m` is not open: rename from a use, then at the declaration
            // once open.
            rename(1, n, 3, 13, "double"),
            open(m, M),
            rename(2, m, 0, 8, "double"),
            rename(3, n, 3, 8, "e"),
            request(4, "textDocument/prepareRename", at(m, 0, 8)),
        ]
    });
    for id in [1, 2] {
        let got: Vec<_> = starts(reply(&msgs, id).get("changes"))
            .into_iter()
            .map(|(uri, at)| (uri.rsplit('/').next().unwrap().to_owned(), at))
            .collect();
        assert_eq!(
            got,
            [
                ("m.nabi".to_owned(), vec![(0, 7)]),
                ("main.nabi".to_owned(), vec![(3, 7), (5, 13), (6, 29)]),
                ("n.nabi".to_owned(), vec![(0, 12), (3, 12), (4, 4), (4, 15)]),
            ],
            "rename {id}: {}",
            reply(&msgs, id)
        );
    }
    let local = starts(reply(&msgs, 3).get("changes"));
    assert_eq!(local.len(), 1, "{}", reply(&msgs, 3));
    assert!(local[0].0.ends_with("/n.nabi"), "{local:?}");
    assert_eq!(local[0].1, [(3, 8), (4, 10)]);
    let ok = reply(&msgs, 4);
    assert_eq!(ok.get("placeholder").as_str(), Some("twice"), "{ok}");
}

/// A standard library item and a bad new name are refused.
#[test]
fn rename_refusals() {
    let msgs = package_session("lsp-rename-refused", |main, _, _| {
        vec![
            rename(1, main, 7, 2, "say"),
            request(2, "textDocument/prepareRename", at(main, 7, 2)),
            rename(3, main, 5, 14, "1x"),
            rename(4, main, 5, 14, "fn"),
        ]
    });
    let std = "cannot rename `println`: it is defined in the standard library";
    assert_eq!(error(&msgs, 1), std);
    assert_eq!(error(&msgs, 2), std);
    assert_eq!(error(&msgs, 3), "`1x` is not a valid name");
    assert_eq!(error(&msgs, 4), "`fn` is a keyword, not a valid name");
}

/// With both root files, a library item renamed from the library edits
/// the executable's uses through the package's own dependency too.
#[test]
fn rename_library_item_in_executable() {
    let lib =
        "pub fn helper() -> i32 {\n    1\n}\n\npub fn two() -> i32 {\n    helper() + helper()\n}\n";
    let main = "let x = lsp_rename_lib::helper();\nprintln(f\"{x}\");\n";
    let files = [("src/lib.nabi", lib), ("src/main.nabi", main)];
    let msgs = session("lsp-rename-lib", &files, &[], |uri| {
        let (lib_uri, main_uri) = (uri("src/lib.nabi"), uri("src/main.nabi"));
        vec![
            open(&lib_uri, lib),
            open(&main_uri, main),
            rename(1, &lib_uri, 0, 8, "assist"),
            rename(2, &main_uri, 0, 26, "assist"),
        ]
    });
    for id in [1, 2] {
        let got: Vec<_> = starts(reply(&msgs, id).get("changes"))
            .into_iter()
            .map(|(uri, at)| (uri.rsplit('/').next().unwrap().to_owned(), at))
            .collect();
        assert_eq!(
            got,
            [
                ("lib.nabi".to_owned(), vec![(0, 7), (5, 4), (5, 15)]),
                ("main.nabi".to_owned(), vec![(0, 24)]),
            ],
            "rename {id}: {}",
            reply(&msgs, id)
        );
    }
}

/// A dependency's item is the dependency's to rename; its uses in the
/// package are still found.
#[test]
fn rename_dependency_item_refused() {
    let main = "let x = dep::one() + dep::one();\nprintln(f\"{x}\");\n";
    let files = [
        ("src/main.nabi", main),
        ("dep/src/lib.nabi", "pub fn one() -> i32 {\n    1\n}\n"),
    ];
    let msgs = session(
        "lsp-rename-dep",
        &files,
        &[("dep", "dep/src/lib.nabi")],
        |uri| {
            let at_main = uri("src/main.nabi");
            vec![
                open(&at_main, main),
                rename(1, &at_main, 0, 14, "two"),
                request(2, "textDocument/references", at(&at_main, 0, 14)),
            ]
        },
    );
    assert_eq!(
        error(&msgs, 1),
        "cannot rename `one`: it is defined in dependency `dep`"
    );
    let Json::Arr(locs) = reply(&msgs, 2) else {
        panic!("references: {}", reply(&msgs, 2))
    };
    let got: Vec<_> = locs.iter().map(start).collect();
    assert_eq!(got, [(0, 13), (0, 26)]);
}

/// A field of a bit pattern is written once a bit: a longer name can't
/// take its place.
#[test]
fn rename_bit_field_refused() {
    let main = "let b = 5u8;\nmatch b {\n    0b0000_nnnn => println(n),\n    _ => {}\n}\n";
    let files = [("src/main.nabi", main)];
    let msgs = session("lsp-rename-bits", &files, &[], |uri| {
        let at_main = uri("src/main.nabi");
        vec![open(&at_main, main), rename(1, &at_main, 2, 27, "low")]
    });
    assert_eq!(
        error(&msgs, 1),
        "cannot rename `n`: it names the bits of a bit pattern, a letter for each"
    );
}
