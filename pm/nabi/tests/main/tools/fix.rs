//! `nabi fix`.

use crate::{fails, git, nabi, ok, read, scratch, text, write};

const BEFORE: &str = "\
use core::str::StrBuf;

fn main() {
    let t = true;
    if t == true { println(\"t\"); }
    if t != true { println(\"f\"); }
    while true { break; }
    let y = 2;
    let q = 3i32;
    let w = q.clone();
    let z = w as i32;
    let name = \"n\";
    println(\"{name} {z}\");
}
";

const AFTER: &str = "\
fn main() {
    let t = true;
    if t { println(\"t\"); }
    if !t { println(\"f\"); }
    loop { break; }
    let _y = 2;
    let q = 3i32;
    let w = q;
    let z = w;
    let name = \"n\";
    println(f\"{name} {z}\");
}
";

#[test]
fn fix_applies_lint_fixes_until_clean() {
    let root = scratch("fix");
    let (home, dir) = (root.join("home"), root.join("app"));
    write(&dir.join("nabi.nabion"), "Package { name: \"app\" }\n");
    let main = dir.join("src/main.nabi");
    write(&main, BEFORE);
    git(&dir, &["init", "-q"]);
    git(&dir, &["add", "."]);
    git(&dir, &["commit", "-qm", "x"]);

    // `--diff` shows the first round and writes nothing.
    // Paths print as the platform writes them, as `nabi fmt`'s do.
    let shown = format!("src{}main.nabi", std::path::MAIN_SEPARATOR);
    let out = nabi(&home, &dir, &["fix", "--diff"]);
    let diff = ok(&out);
    assert!(diff.contains(&format!("Diff in {shown}:")), "{diff}");
    assert!(diff.contains("     loop { break; }"), "{diff}");
    assert_eq!(read(&main), BEFORE);

    let out = nabi(&home, &dir, &["fix"]);
    ok(&out);
    assert_eq!(read(&main), AFTER);
    assert!(
        text(&out.stderr).contains(&format!("Fixed {shown}")),
        "{}",
        text(&out.stderr)
    );
    let lint = nabi(&home, &dir, &["lint"]);
    ok(&lint);
    assert!(
        text(&lint.stderr).contains("0 errors, 0 warnings"),
        "{}",
        text(&lint.stderr)
    );

    // Uncommitted changes are refused unless asked.
    fails(
        &nabi(&home, &dir, &["fix"]),
        "uncommitted changes (src/main.nabi)",
    );
    let out = nabi(&home, &dir, &["fix", "--allow-dirty"]);
    ok(&out);
    assert!(
        text(&out.stderr).contains("nothing to fix"),
        "{}",
        text(&out.stderr)
    );

    // An error stops it before any change.
    write(
        &main,
        "fn main() { let x: i32 = \"s\"; while true { break; } }\n",
    );
    let out = nabi(&home, &dir, &["fix", "--allow-dirty"]);
    fails(&out, "to fix by hand first; nothing was changed");
    assert!(read(&main).contains("while true"));
}

const TYPOS: &str = "\
//! app
use core::str::StrBuf;

struct Point { name: str; value: i32; }

fn read() throws (IoError) -> i32 { 1 }

fn count_items(n: i32) -> i32 { n }

fn main() throws (IoError) {
    let p: Pont = Point { name: \"a\", value: 2 };
    let s = StrBuf::new();
    let n = read();
    let total = cout_items(n + p.valeu + s.lenn() as i32);
    let here = Path::new(\"a\");
    later = 2;
    println(f\"{totl} {here} {later} {p.name}\");
}
";

const TYPOS_FIXED: &str = "\
//! app
use core::str::StrBuf;
use std::path::Path;

struct Point { name: str; value: i32; }

fn read() throws (IoError) -> i32 { 1 }

fn count_items(n: i32) -> i32 { n }

fn main() throws (IoError) {
    let p: Point = Point { name: \"a\", value: 2 };
    let s = StrBuf::new();
    let n = try read();
    let total = count_items(n + p.value + s.len() as i32);
    let here = Path::new(\"a\");
    let later = 2;
    println(f\"{total} {here} {later} {p.name}\");
}
";

/// An error's one sure fix (a close name, a missing `try` or `use`, a
/// `let`) is applied; one with a choice of fixes stops it.
#[test]
fn fix_applies_sure_error_fixes() {
    let root = scratch("fix-errors");
    let (home, dir) = (root.join("home"), root.join("app"));
    write(&dir.join("nabi.nabion"), "Package { name: \"app\" }\n");
    let main = dir.join("src/main.nabi");
    write(&main, TYPOS);

    let out = nabi(&home, &dir, &["fix", "--allow-dirty"]);
    ok(&out);
    assert_eq!(read(&main), TYPOS_FIXED);
    ok(&nabi(&home, &dir, &["check"]));

    // `cont` may be `count` or a new variable: left to the editor.
    let both = "fn main() { let count = 1; cont = 2; println(f\"{count}\"); }\n";
    write(&main, both);
    let out = nabi(&home, &dir, &["fix", "--allow-dirty"]);
    fails(&out, "to fix by hand first; nothing was changed");
    assert_eq!(read(&main), both);
}

const NEEDLESS: &str = "\
fn pos(x: i32) -> bool {
    if x > 0 { true } else { false }
}

fn out(x: i32) -> bool {
    if x > 0 || x < -5 { false } else { true }
}

fn twice(x: i32) -> i32 {
    return x * 2;
}

fn name(s: str) -> str {
    f\"{s}\"
}

fn main() {
    let n = 3 + 0;
    let m = 1 * (n - 1);
    println(f\"{pos(n)} {out(m)} {twice(m)} {name(\"a\")}\");
}
";

const NEEDLESS_FIXED: &str = "\
fn pos(x: i32) -> bool {
    x > 0
}

fn out(x: i32) -> bool {
    !(x > 0 || x < -5)
}

fn twice(x: i32) -> i32 {
    x * 2
}

fn name(s: str) -> str {
    s
}

fn main() {
    let n = 3;
    let m = (n - 1);
    println(f\"{pos(n)} {out(m)} {twice(m)} {name(\"a\")}\");
}
";

/// The fixes of `needless_bool`, `needless_return`, `needless_format`
/// and `identity_op`, applied.
#[test]
fn fix_applies_needless_lint_fixes() {
    let root = scratch("fix-needless");
    let (home, dir) = (root.join("home"), root.join("app"));
    write(&dir.join("nabi.nabion"), "Package { name: \"app\" }\n");
    let main = dir.join("src/main.nabi");
    write(&main, NEEDLESS);
    let fix = ["fix", "--allow-dirty", "-W", "needless_return"];
    ok(&nabi(&home, &dir, &fix));
    assert_eq!(read(&main), NEEDLESS_FIXED);
    ok(&nabi(&home, &dir, &["check"]));
}
