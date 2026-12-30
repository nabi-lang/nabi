//! `nabi compat`, and the same check in `nabi publish`.

#[allow(clippy::wildcard_imports)]
use crate::*;

const V1: &str = "\
/// Sizes.
pub struct Size { pub w: i32; pub h: i32; }

pub fn area(s: Size) -> i32 { s.w * s.h }
";

/// `V1` with a field more and another return type.
const BROKEN: &str = "\
pub struct Size { pub w: i32; pub h: i32; pub d: i32; }

pub fn area(s: Size) -> i64 { (s.w * s.h * s.d) as i64 }
";

const LIST: &str = "\
geo::Size::d: field added without a default, which every literal must give; give it one
    new: pub d: i32
geo::area: the return type changed
    old: pub fn area(s: Size) -> i32
    new: pub fn area(s: Size) -> i64
";

/// An index and the package `geo` with 0.1.0 published in it: the home, the
/// index and the package's directory.
fn geo(name: &str) -> (PathBuf, PathBuf, PathBuf) {
    let root = scratch(name);
    let home = root.join("home");
    let index = root.join("index");
    commit(
        &index,
        &[("config.nabion", "Config { api: \"http://127.0.0.1:1\" }\n")],
    );
    for kv in [
        ["user.name", "t"],
        ["user.email", "t@t"],
        ["commit.gpgsign", "false"],
    ] {
        git(&index, &["config", kv[0], kv[1]]);
    }
    mirror(&home, &index.display().to_string());
    let dir = root.join("geo");
    at(&dir, "0.1.0", V1);
    let out = nabi(&home, &dir, &["publish", "--index-dir", &reg(&index)]);
    ok(&out);
    assert!(!text(&out.stderr).contains("Comparing"), "nothing earlier");
    (home, index, dir)
}

fn reg(index: &Path) -> String {
    index.display().to_string()
}

/// Commit `geo` as `vers` with library `lib`.
fn at(dir: &Path, vers: &str, lib: &str) {
    package(
        dir,
        "geo",
        vers,
        "",
        &[
            ("src/lib.nabi", lib),
            (".gitignore", "target/\nnabi.lock\n"),
        ],
    );
}

#[test]
fn publish_stops_breaking_changes() {
    let (home, index, dir) = geo("compat-publish");
    let reg = reg(&index);
    let log = || git(&index, &["log", "--format=%s"]);
    let line = || read(&index.join("3/g/geo"));
    let (log1, line1) = (log(), line());

    at(&dir, "0.1.1", BROKEN);
    let want = format!(
        "geo 0.1.1 breaks users of 0.1.0, who get it as an update:\n{LIST}help: raise `version` \
         in nabi.nabion to 0.2.0, or publish it as it is with `--allow-breaking`"
    );
    for args in [
        &["publish", "--index-dir", &reg][..],
        &["publish", "--index-dir", &reg, "--dry-run"],
        &["publish", "--dry-run"],
    ] {
        let out = nabi(&home, &dir, args);
        fails(&out, &want);
        assert_eq!(text(&out.stdout), "", "{args:?}");
    }
    assert_eq!((log(), line()), (log1, line1), "the index is as it was");
    // Nothing is left beside the sources.
    assert!(!dir.join("target").exists() && !dir.join("nabi.lock").exists());

    let args = ["publish", "--index-dir", &reg, "--allow-breaking"];
    let out = nabi(&home, &dir, &[&args[..], &["--dry-run"]].concat());
    ok(&out);
    assert!(
        text(&out.stderr).contains("warning: geo 0.1.1 breaks users of 0.1.0"),
        "{}",
        text(&out.stderr)
    );
    // The next breaking version may.
    at(&dir, "0.2.0", BROKEN);
    let out = nabi(&home, &dir, &["publish", "--index-dir", &reg]);
    ok(&out);
    assert!(
        !text(&out.stderr).contains("breaks"),
        "{}",
        text(&out.stderr)
    );
    // An addition is an update; it is compared with 0.1.0, not 0.2.0.
    at(
        &dir,
        "0.1.1",
        &format!("{V1}pub fn unit() -> i32 {{ 1 }}\n"),
    );
    ok(&nabi(&home, &dir, &["publish", "--index-dir", &reg]));
    at(&dir, "0.1.2", BROKEN);
    fails(
        &nabi(&home, &dir, &["publish", "--index-dir", &reg]),
        "breaks users of 0.1.1",
    );
    ok(&nabi(&home, &dir, &args));
    assert!(log().starts_with("Publish geo 0.1.2\nPublish geo 0.1.1\nPublish geo 0.2.0\n"));
}

#[test]
fn compat_lists_changes() {
    let (home, index, dir) = geo("compat-command");
    let compat = |more: &[&str]| nabi(&home, &dir, &[&["compat"], more].concat());
    assert_eq!(
        ok(&compat(&[])),
        "no breaking changes since geo 0.1.0, no additions\n"
    );
    // Not committed and still 0.1.0: compared as the version to come.
    write(&dir.join("src/lib.nabi"), BROKEN);
    let out = compat(&[]);
    assert_eq!(out.status.code(), Some(1), "{}", text(&out.stderr));
    let all = format!(
        "{LIST}\n2 breaking changes since geo 0.1.0, no additions\nbreaking: next version must be \
         at least 0.2.0\n"
    );
    assert_eq!(text(&out.stdout), all);
    assert_eq!(text(&compat(&["--index-dir", &reg(&index)]).stdout), all);
    // The cached index and source serve offline.
    assert_eq!(
        text(&nabi(&home, &dir, &["--offline", "compat"]).stdout),
        all
    );
    let out = compat(&["--format", "json"]);
    assert_eq!(out.status.code(), Some(1));
    let json = text(&out.stdout);
    assert!(
        json.contains(
            "\"type\":\"change\",\"path\":\"geo::area\",\"message\":\"the return type changed\",\
             \"old\":\"pub fn area(s: Size) -> i32\",\"new\":\"pub fn area(s: Size) -> i64\"}"
        ) && json.contains(
            "\"type\":\"summary\",\"name\":\"geo\",\"version\":\"0.1.0\",\"against\":\"0.1.0\",\
             \"breaking\":2,\"added\":0,\"compatible\":true,\"next\":\"0.2.0\"}"
        ),
        "{json}"
    );
    // A version that may break: listed, no failure.
    at(&dir, "0.2.0", BROKEN);
    let out = ok(&compat(&[]));
    assert!(out.ends_with("version 0.2.0 may break 0.1.0\n"), "{out}");
    fails(
        &compat(&["--against", "0.9.0"]),
        "`geo` 0.9.0 is not published in",
    );
    fails(
        &compat(&["--against", "0.9.0"]),
        "give `--against` one of 0.1.0",
    );
    fails(
        &compat(&["--against", "1"]),
        "`--against`: `1` is not a version",
    );
    fails(&compat(&["x"]), "unexpected argument `x`");
    // Below everything published.
    at(&dir, "0.0.9", BROKEN);
    let out = compat(&[]);
    assert_eq!(ok(&out), "");
    assert!(text(&out.stderr).contains("no version of `geo` up to 0.0.9 is published"));
    // A package that does not build here says so.
    at(&dir, "0.1.1", "pub fn area() -> i32 { nope }\n");
    let out = compat(&[]);
    fails(
        &out,
        "this package does not build, so its API cannot be compared",
    );
    fails(&out, "nope");
    fails(
        &nabi(&home, &dir, &["publish", "--dry-run"]),
        "this package does not build",
    );
    // No library any more.
    fs::remove_file(dir.join("src/lib.nabi")).unwrap();
    at_main(&dir, "0.1.1");
    let out = compat(&[]);
    assert_eq!(out.status.code(), Some(1));
    assert!(text(&out.stdout).starts_with("geo: library removed (src/lib.nabi)\n"));
}

/// Commit `geo` as `vers` with an executable only.
fn at_main(dir: &Path, vers: &str) {
    package(
        dir,
        "geo",
        vers,
        "",
        &[("src/main.nabi", "println(\"x\");\n")],
    );
}

/// A published version whose API cannot be made stops no publish.
#[test]
fn publish_goes_on_without_the_old_api() {
    let (home, index, dir) = geo("compat-old");
    let reg = reg(&index);
    let warns = |want: &str| {
        let out = nabi(&home, &dir, &["publish", "--dry-run"]);
        ok(&out);
        let err = text(&out.stderr);
        assert!(
            err.contains("warning: cannot check that geo") && err.contains(want),
            "{err}"
        );
    };
    // It does not build (any more).
    at(&dir, "0.1.1", "pub fn area() -> i32 { nope }\n");
    ok(&nabi(
        &home,
        &dir,
        &["publish", "--index-dir", &reg, "--allow-breaking"],
    ));
    at(&dir, "0.1.2", V1);
    warns("is compatible with 0.1.1: it does not build with this toolchain (error");
    // Its source is gone.
    let line = read(&index.join("3/g/geo"));
    let line = line.replace("compat-old/geo", "compat-old/gone");
    commit(&index, &[("3/g/geo", &line)]);
    let _ = fs::remove_dir_all(home.join("cache/git"));
    warns("is compatible with 0.1.1: ");
    // No index.
    mirror(&home, &index.with_file_name("none").display().to_string());
    warns("is compatible with what is published: ");
}

/// A published path dependency is the requirement it was published as; an
/// executable has no API.
#[test]
fn compat_of_dependents_and_executables() {
    let (home, index, geo) = geo("compat-deps");
    let reg = reg(&index);
    let dir = geo.with_file_name("map");
    let dep = "\"geo\": Dep::path(\"../geo\", version: \"^0.1\")";
    let lib = "use geo::Size;\npub fn grow(s: Size) -> Size { s }\n";
    package(&dir, "map", "1.0.0", dep, &[("src/lib.nabi", lib)]);
    ok(&nabi(&home, &dir, &["publish", "--index-dir", &reg]));
    let lib = "pub fn grow(s: geo::Size, by: i32 = 1) -> geo::Size { s }\n";
    package(&dir, "map", "1.0.1", dep, &[("src/lib.nabi", lib)]);
    ok(&nabi(&home, &dir, &["publish", "--index-dir", &reg]));
    let lib = "pub fn grow(s: geo::Size) -> geo::Size { s }\n";
    package(&dir, "map", "1.1.0", dep, &[("src/lib.nabi", lib)]);
    fails(
        &nabi(&home, &dir, &["publish", "--index-dir", &reg]),
        "map::grow: parameter `by` was removed",
    );

    let app = geo.with_file_name("app");
    for v in ["0.1.0", "0.1.1"] {
        let main = format!("println(\"{v}\");\n");
        package(&app, "app", v, "", &[("src/main.nabi", &main)]);
        let out = nabi(&home, &app, &["publish", "--index-dir", &reg]);
        ok(&out);
        assert!(!text(&out.stderr).contains("cannot check"));
    }
}
