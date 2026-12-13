//! `nabi.nabion` and `nabi.lock` buffers: keys, dependency names,
//! versions and features from a fake cached index, and hover.

use crate::manifest::{complete, hover};
#[allow(clippy::wildcard_imports)]
use crate::tests::*;
use crate::{Host, Index, Package, Release, serve_with};

/// An index of two packages; `geom` 0.4.0 is yanked.
struct Fake;

fn release(version: &str, yanked: bool, features: &[&str]) -> Release {
    Release {
        version: version.to_owned(),
        yanked,
        features: features.iter().map(|f| (*f).to_owned()).collect(),
    }
}

impl Index for Fake {
    fn names(&mut self) -> Vec<String> {
        ["geom", "geo_json", "json", "table"]
            .map(str::to_owned)
            .to_vec()
    }

    fn package(&mut self, name: &str) -> Option<Package> {
        match name.replace('_', "-").as_str() {
            "geom" => Some(Package {
                name: "geom".to_owned(),
                description: Some("Points and shapes.".to_owned()),
                releases: vec![
                    release("0.4.0", true, &["default", "fast", "simd"]),
                    release("0.3.1", false, &["default", "fast"]),
                    release("0.3.0", false, &[]),
                ],
            }),
            "json" => Some(Package {
                name: "json".to_owned(),
                description: None,
                releases: vec![release("1.2.0", false, &["serde"])],
            }),
            _ => None,
        }
    }
}

/// The completion at `|` in `text`, a buffer named `file`.
fn at_bar(file: &str, text: &str, index: bool) -> Json {
    let off = text.find('|').expect("a cursor");
    let text = text.replacen('|', "", 1);
    let mut fake = Fake;
    let index: Option<&mut dyn Index> = if index { Some(&mut fake) } else { None };
    complete(file, &text, off, index).unwrap_or(Json::Null)
}

fn items(list: &Json) -> Vec<Json> {
    match list.get("items") {
        Json::Arr(items) => items.clone(),
        other => panic!("not a list: {list} / {other}"),
    }
}

fn names(list: &Json) -> Vec<String> {
    items(list)
        .iter()
        .filter_map(|i| i.get("label").as_str().map(str::to_owned))
        .collect()
}

fn new_text(list: &Json, label: &str) -> String {
    items(list)
        .iter()
        .find(|i| i.get("label").as_str() == Some(label))
        .unwrap_or_else(|| panic!("no `{label}` in {list}"))
        .get("textEdit")
        .get("newText")
        .as_str()
        .unwrap()
        .to_owned()
}

#[test]
fn package_keys() {
    let c = at_bar(
        "nabi.nabion",
        "Package {\n    name: \"a\",\n    ve|\n}\n",
        true,
    );
    let keys = names(&c);
    assert!(keys.iter().any(|k| k == "version"), "{keys:?}");
    assert!(keys.iter().any(|k| k == "dev_deps"), "{keys:?}");
    // Written keys are left out.
    assert!(!keys.iter().any(|k| k == "name"), "{keys:?}");
    assert_eq!(new_text(&c, "version"), "version: ");
    // Its range is the word typed.
    let edit = items(&c)
        .into_iter()
        .find(|i| i.get("label").as_str() == Some("version"))
        .unwrap();
    let start = edit.get("textEdit").get("range").get("start").clone();
    assert_eq!(start.get("line"), &Json::num(2));
    assert_eq!(start.get("character"), &Json::num(4));
    // An anonymous record is a package too.
    assert!(names(&at_bar("nabi.nabion", "{ | }", true)).contains(&"deps".to_owned()));
    // Outside every value: the record.
    assert_eq!(
        names(&at_bar("nabi.nabion", "|", true)),
        ["Package", "Workspace"]
    );
}

#[test]
fn nested_keys_and_values() {
    let keys = |t: &str| names(&at_bar("nabi.nabion", t, false));
    assert_eq!(keys("Package { lib: { | } }"), ["kind", "xcframework"]);
    assert_eq!(
        keys("Package { lib: { kind: \"|\" } }"),
        ["nabi", "cdylib", "staticlib", "plugin"]
    );
    assert_eq!(keys("Package { profile: { \"|\" } }"), ["debug", "release"]);
    assert_eq!(
        keys("Package { profile: { \"release\": { | } } }"),
        ["overflow_checks"]
    );
    assert_eq!(
        keys("Package { profile: { \"release\": { overflow_checks: | } } }"),
        ["true", "false"]
    );
    assert_eq!(
        keys("Package { deployment_target: { macos: \"13.0\", | } }"),
        ["ios"]
    );
    assert!(keys("Package { c: { std: \"|\" } }").contains(&"c17".to_owned()));
    assert_eq!(keys("Package { js: { | } }"), ["modules"]);
    assert_eq!(
        keys("Package { lints: { \"dead_code\": \"|\" } }"),
        ["allow", "warn", "deny"]
    );
    assert!(keys("Package { lints: { \"|\" } }").contains(&"dead_code".to_owned()));
    assert_eq!(
        keys("Package { native: { \"z\": Dep::system(apt: \"z\", |) } }"),
        ["pkg_config", "brew", "vcpkg", "libs", "static", "target"]
    );
    assert_eq!(
        keys("Package { native: { \"F\": Dep::framework(|) } }"),
        ["target"]
    );
    assert_eq!(
        keys("Package { c: [{ sources: [\"a.c\"] }, { std: \"c17\", | }] }"),
        ["sources", "include", "define", "flags", "target"]
    );
    assert!(keys("Package { c: [{ std: \"|\" }] }").contains(&"c17".to_owned()));
    assert_eq!(keys("Workspace { | }"), ["members"]);
    // Comments and strings do not open anything.
    assert_eq!(
        keys("Package { // {\n /* lib: { */ lib: { description: \"{\", | } }"),
        ["kind", "xcframework"]
    );
}

#[test]
fn dependency_names() {
    let c = at_bar(
        "nabi.nabion",
        "Package {\n    deps: {\n        \"geo|\"\n    },\n}\n",
        true,
    );
    // `-` and `_` alike; filtered here, so asked again as the name grows.
    assert_eq!(names(&c), ["geo_json", "geom"]);
    assert_eq!(c.get("isIncomplete"), &Json::Bool(true));
    assert_eq!(new_text(&c, "geom"), "geom");
    // Outside quotes: quoted, the key's `: ` after it.
    let c = at_bar("nabi.nabion", "Package { dev_deps: { js| } }", true);
    assert_eq!(names(&c), ["json", "geo_json"]);
    assert_eq!(new_text(&c, "json"), "\"json\": ");
    // An open quote is closed.
    let c = at_bar("nabi.nabion", "Package { deps: { \"ta|\n} }", true);
    assert_eq!(new_text(&c, "table"), "table\": ");
    // A renamed dependency's `package`.
    let c = at_bar(
        "nabi.nabion",
        "Package { deps: { \"g\": Dep::version(\"^1\", package: \"|\") } }",
        true,
    );
    assert!(names(&c).contains(&"geom".to_owned()));
    // No index: nothing, and no failure.
    let c = at_bar("nabi.nabion", "Package { deps: { \"geo|\" } }", false);
    assert_eq!(names(&c), [] as [std::string::String; 0]);
}

#[test]
fn versions_newest_first() {
    let want = ["^0.3.1", "^0.3.0"];
    for text in [
        "Package { deps: { \"geom\": \"|\" } }",
        "Package { deps: { \"geom\": \"^0|\" } }",
        "Package { deps: { \"geom\": Dep::version(\"|\") } }",
        "Package { dev_deps: { \"g\": Dep::version(\"|\", package: \"geom\") } }",
        "Package { deps: { \"geom\": Dep::path(\"../geom\", version: \"|\") } }",
    ] {
        let c = at_bar("nabi.nabion", text, true);
        assert_eq!(names(&c), want, "{text}");
        assert_eq!(items(&c)[0].get("detail").as_str(), Some("latest"));
    }
    // Before a value: the versions, quoted, then the dependency kinds.
    let c = at_bar("nabi.nabion", "Package { deps: { \"json\": | } }", true);
    assert_eq!(
        names(&c),
        ["^1.2.0", "Dep::version", "Dep::path", "Dep::git"]
    );
    assert_eq!(new_text(&c, "^1.2.0"), "\"^1.2.0\"");
    // Unknown to the index: only the kinds.
    let c = at_bar("nabi.nabion", "Package { deps: { \"nope\": \"|\" } }", true);
    assert_eq!(names(&c), [] as [std::string::String; 0]);
}

#[test]
fn dependency_arguments_and_features() {
    let keys = |t: &str| names(&at_bar("nabi.nabion", t, true));
    assert_eq!(
        keys("Package { deps: { \"geom\": Dep::git(\"u\", tag: \"v1\", |) } }"),
        [
            "rev",
            "branch",
            "optional",
            "features",
            "default_features",
            "package",
            "target",
            "plugin",
            "bundle"
        ]
    );
    assert_eq!(
        keys("Package { deps: { \"geom\": Dep::version(\"^0.3\", optional: |) } }"),
        ["true", "false"]
    );
    // The newest version's features, not `default`.
    assert_eq!(
        keys("Package { deps: { \"geom\": Dep::version(\"^0.3\", features: [\"|\"]) } }"),
        ["fast"]
    );
    assert_eq!(
        keys("Package { deps: { \"j\": Dep::version(\"^1\", package: \"json\", features: [|]) } }"),
        ["serde"]
    );
    // A package's own features enable dependencies and their features,
    // whichever comes first in the file.
    assert_eq!(
        keys(
            "Package {\n    features: { \"all\": [\"|\"] },\n    deps: { \"geom\": \"^0.3\", \"util\": Dep::path(\"u\") },\n}\n"
        ),
        ["dep:geom", "geom/fast", "dep:util"]
    );
}

#[test]
fn lock_keys() {
    let keys = |t: &str| names(&at_bar("nabi.lock", t, true));
    assert_eq!(
        keys("Lock {\n    version: 1,\n    |\n}\n"),
        ["packages", "natives"]
    );
    assert_eq!(
        keys("Lock { version: 1, packages: [Locked { name: \"geom\", | }] }"),
        ["version", "source", "commit", "tree"]
    );
    assert_eq!(
        keys("Lock { version: 1, natives: [LockedNative { | }] }"),
        ["name", "version", "source", "sha256"]
    );
    assert_eq!(
        keys("Lock { packages: [Locked { source: | }] }"),
        ["Dep::registry", "Dep::git"]
    );
    assert_eq!(keys("|"), ["Lock"]);
    // Any other file: not here.
    assert_eq!(at_bar("config.nabion", "{ | }", true), Json::Null);
}

#[test]
fn hover_on_dependency() {
    let text = "Package {\n    deps: {\n        \"geom\": \"^0.3\",\n        \"j\": Dep::version(\"^1\", package: \"json\"),\n    },\n}\n";
    let show = |needle: &str, index: bool| {
        let off = text.find(needle).unwrap() + 1;
        let mut fake = Fake;
        let index: Option<&mut dyn Index> = if index { Some(&mut fake) } else { None };
        hover("nabi.nabion", text, off, index)
            .map(|h| h.get("contents").get("value").as_str().unwrap().to_owned())
    };
    assert_eq!(
        show("\"geom\"", true).as_deref(),
        Some("**geom** 0.3.1 (latest)\n\nPoints and shapes.")
    );
    // On its requirement too; a renamed one is its package.
    assert!(show("\"^0.3\"", true).unwrap().starts_with("**geom**"));
    assert_eq!(
        show("\"j\"", true).as_deref(),
        Some("**json** 1.2.0 (latest)")
    );
    assert_eq!(
        show("\"json\"", true).as_deref(),
        Some("**json** 1.2.0 (latest)")
    );
    assert_eq!(show("deps", true), None);
    assert_eq!(show("\"geom\"", false), None);
}

/// Through the server: completion and hover of a manifest buffer from
/// the host's index; `"` completes nothing in a source file.
#[test]
fn manifest_session() {
    let text = "Package {\n    deps: { \"geom\": \"\" },\n}\n";
    let uri = "file:///nowhere/nabi.nabion";
    let open = |uri: &str, text: &str| {
        notify(
            "textDocument/didOpen",
            Json::obj([(
                "textDocument",
                Json::obj([
                    ("uri", Json::str(uri)),
                    ("languageId", Json::str("nabion")),
                    ("version", Json::num(1)),
                    ("text", Json::str(text)),
                ]),
            )]),
        )
    };
    let quote = Json::obj([
        ("triggerKind", Json::num(2)),
        ("triggerCharacter", Json::str("\"")),
    ]);
    let mut in_source = at("file:///nowhere/main.nabi", 0, 9);
    if let Json::Obj(fields) = &mut in_source {
        fields.push(("context".to_owned(), quote));
    }
    let script = [
        request(
            1000,
            "initialize",
            Json::obj([("capabilities", Json::obj([]))]),
        ),
        notify("initialized", Json::obj([])),
        open(uri, text),
        open("file:///nowhere/main.nabi", "let s = \"\"\n"),
        request(1, "textDocument/completion", at(uri, 1, 21)),
        request(2, "textDocument/hover", at(uri, 1, 15)),
        request(3, "textDocument/completion", in_source),
        request(1001, "shutdown", Json::Null),
        notify("exit", Json::Null),
    ];
    let input: String = script.iter().map(frame).collect();
    let mut out = Vec::new();
    let host = Host {
        deps: None,
        index: Some(Box::new(Fake)),
    };
    let code = serve_with(
        Cursor::new(input.into_bytes()),
        &mut out,
        Vec::new(),
        Vec::new(),
        Vec::new(),
        host,
    );
    assert_eq!(code, 0);
    let msgs = messages(&out);
    let caps = reply(&msgs, 1000);
    let triggers = caps
        .get("capabilities")
        .get("completionProvider")
        .get("triggerCharacters")
        .clone();
    assert!(
        matches!(&triggers, Json::Arr(t) if t.contains(&Json::str("\""))),
        "{triggers}"
    );
    assert_eq!(names(&reply(&msgs, 1)), ["^0.3.1", "^0.3.0"]);
    let hover = reply(&msgs, 2);
    assert!(
        hover
            .get("contents")
            .get("value")
            .as_str()
            .unwrap()
            .starts_with("**geom** 0.3.1"),
        "{hover}"
    );
    assert_eq!(reply(&msgs, 3), Json::Null);
}
