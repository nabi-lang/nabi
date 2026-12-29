//! Lints in builds: levels, notes and fixes.

#[allow(clippy::wildcard_imports)]
use crate::cli::*;

/// `build` / `test` lint as `check` does: warnings do not fail the
/// build, `-D` and `#[deny]` do, `-A` and `#[allow]` silence them, and a
/// fresh build prints them again.
#[test]
fn builds_print_lints() {
    let env = setup();
    let dir = scratch("build-lints");
    let app = new_package(&dir, "app", false);
    let src = "fn main() {\n    let x = 1;\n    println(\"hi\");\n}\n";
    put(app.join("src/main.nabi"), src).unwrap();
    let warn = "warning[E0131]: unused variable `x`";
    let out = build_run(Some(&env), &app, &[]);
    assert_exit(&out, 0);
    assert_eq!(text(&out.stdout), "hi\n");
    assert!(text(&out.stderr).contains(warn), "{}", text(&out.stderr));
    let out = build_run(Some(&env), &app, &[]);
    let err = text(&out.stderr);
    assert!(err.contains("Fresh app") && err.contains(warn), "{err}");
    let out = nabic(Some(&env), &app, &["-D", "unused", "build"]);
    assert_exit(&out, 1);
    let err = text(&out.stderr);
    assert!(
        err.contains("error[E0131]: unused variable `x`")
            && err.contains("`-D unused` on the command line"),
        "{err}"
    );
    let out = nabic(Some(&env), &app, &["-A", "unused_variables", "build"]);
    assert_exit(&out, 0);
    let err = text(&out.stderr);
    assert!(
        err.contains("Compiling app") && !err.contains("E0131"),
        "{err}"
    );
    put(
        app.join("src/main.nabi"),
        format!("#![allow(unused_variables)]\n{src}"),
    )
    .unwrap();
    let out = nabic(Some(&env), &app, &["build"]);
    assert!(
        !text(&out.stderr).contains("E0131"),
        "{}",
        text(&out.stderr)
    );
    put(
        app.join("src/main.nabi"),
        format!("#![deny(unused_variables)]\n{src}"),
    )
    .unwrap();
    assert_exit(&nabic(Some(&env), &app, &["build"]), 1);
    // A test build.
    put(
        app.join("src/main.nabi"),
        "fn main() {}\n\n#[test]\nfn t() {\n    let y = 2;\n}\n",
    )
    .unwrap();
    let (code, _, err) = harness(&env, &app, "test", &[]);
    assert_eq!(code, 0, "{err}");
    assert!(err.contains("warning[E0131]: unused variable `y`"), "{err}");
    // A lone file.
    put(dir.join("s.nabi"), src).unwrap();
    let run = || nabic(Some(&env), &dir, &["--target-dir", "t", "build", "s.nabi"]);
    let first = text(&run().stderr);
    let second = text(&run().stderr);
    assert!(
        first.contains("Compiling s") && first.contains(warn),
        "{first}"
    );
    assert!(
        second.contains("Fresh s") && second.contains(warn),
        "{second}"
    );
}

/// `warnings` holds every warning-level lint, later ones too, as
/// a flag and as an attribute; the lint list shows each lint's release.
#[test]
fn deny_warnings_takes_new_lints() {
    let dir = scratch("lint-warnings");
    let app = new_package(&dir, "app", false);
    let src = "fn main() {\n    let x = 1;\n}\n";
    put(app.join("src/main.nabi"), src).unwrap();
    let out = nabic(None, &app, &["check", "-D", "warnings"]);
    assert_exit(&out, 1);
    let err = text(&out.stderr);
    assert!(
        err.contains("error[E0131]: unused variable `x`")
            && err.contains("`-D warnings` on the command line"),
        "{err}"
    );
    let out = nabic(None, &app, &["check", "-D", "warnings", "-A", "unused"]);
    assert_exit(&out, 0);
    put(
        app.join("src/main.nabi"),
        format!("#![deny(warnings)]\n{src}"),
    )
    .unwrap();
    assert_exit(&nabic(None, &app, &["check"]), 1);
    let list = nabic_tools::lint::list();
    assert!(
        list.contains("warnings (every warning-level lint)")
            && list.contains("unused_variables         warn  0.1.0"),
        "{list}"
    );
    let out = nabic(None, &app, &["check", "-W", "unused_varibles"]);
    let err = text(&out.stderr);
    assert!(
        err.contains(
            "unknown lint `unused_varibles` on the command line; did you mean \
             `unused_variables`? (`nabi lint --list` shows every lint and group)"
        ),
        "{err}"
    );
    // A deprecation of any release is denied under `warnings`.
    put(
        app.join("src/main.nabi"),
        "#[deprecated(since = \"1.2.0\")]\nfn new_old() {}\n\
         #[deprecated(since = \"1.1.0\")]\nfn old() {}\n\
         fn main() {\n    new_old();\n    old();\n}\n",
    )
    .unwrap();
    for deny in ["warnings", "all"] {
        let out = nabic(None, &app, &["check", "-D", deny]);
        assert_exit(&out, 1);
        let err = text(&out.stderr);
        assert!(
            err.contains("error[E0131]: use of deprecated function `new_old`")
                && err.contains("error[E0131]: use of deprecated function `old`"),
            "{err}"
        );
    }
    let list = nabic_tools::lint::list();
    assert!(
        list.contains("deprecated_safe          warn  0.1.0"),
        "{list}"
    );
}

/// `nabi` names the manifest's `lints` as where a level came from;
/// the command line's own flags after them still say so.
#[test]
fn manifest_lint_note_names_nabi_nabion() {
    let dir = scratch("lint-manifest");
    let app = new_package(&dir, "app", false);
    put(
        app.join("src/main.nabi"),
        "fn BadName() {}\nfn main() {\n    let x = 1;\n    BadName();\n}\n",
    )
    .unwrap();
    let manifest = app.join("nabi.nabion");
    put(&manifest, "Package { name: \"app\" }\n").unwrap();
    let from = format!("--lints-from-manifest={}", manifest.display());
    let args = [
        "check",
        "-D",
        "unused_variables",
        "-W",
        "nope",
        &from,
        "-D",
        "non_snake_case",
    ];
    let out = nabic(None, &app, &args);
    assert_exit(&out, 1);
    let err = text(&out.stderr);
    for want in [
        "`\"unused_variables\": \"deny\"` in `lints` of nabi.nabion",
        "unknown lint `nope` in `lints` of nabi.nabion",
        "`-D non_snake_case` on the command line",
    ] {
        assert!(err.contains(want), "missing {want:?}:\n{err}");
    }
}

/// An unknown lint name in `#[allow]`, `-A` and `nabi.nabion` `lints`
/// is reported in each place.
#[test]
fn unknown_lint_names_are_reported() {
    let dir = scratch("lint-unknown");
    let app = new_package(&dir, "app", false);
    let manifest = app.join("nabi.nabion");
    put(&manifest, "Package { name: \"app\" }\n").unwrap();
    let from = format!("--lints-from-manifest={}", manifest.display());
    put(app.join("src/main.nabi"), "#[allow(nope)]\nfn main() {}\n").unwrap();
    let args = ["check", "-A", "nope", &from, "-A", "nope", "-D", "warnings"];
    let err = text(&nabic(None, &app, &args).stderr);
    for want in [
        "unknown lint `nope` in `lints` of nabi.nabion",
        "unknown lint `nope` on the command line",
        "unknown lint `nope` (",
    ] {
        assert!(err.contains(want), "missing {want:?}:\n{err}");
    }
}

/// A compiler warning that belongs to a lint takes the lint's
/// level: `-A`, `#[allow]` and `-D` reach it.
#[test]
fn compiler_warning_with_lint_can_be_allowed() {
    let dir = scratch("lint-compiler-warning");
    let app = new_package(&dir, "app", false);
    let src = "fn main() {\n    /// not an item\n    let x = 1;\n    println(f\"{x}\");\n}\n";
    put(app.join("src/main.nabi"), src).unwrap();
    let warn = "warning[E0131]: unused doc comment";
    let out = nabic(None, &app, &["check"]);
    assert_exit(&out, 0);
    let err = text(&out.stderr);
    assert!(
        err.contains(warn) && err.contains("`#[warn(unused_doc_comments)]` on by default"),
        "{err}"
    );
    let out = nabic(None, &app, &["check", "-A", "unused_doc_comments"]);
    assert!(
        !text(&out.stderr).contains("doc comment"),
        "{}",
        text(&out.stderr)
    );
    let out = nabic(None, &app, &["check", "-D", "unused"]);
    assert_exit(&out, 1);
    assert!(
        text(&out.stderr).contains("error[E0131]: unused doc comment"),
        "{}",
        text(&out.stderr)
    );
    put(
        app.join("src/main.nabi"),
        format!("#![allow(unused_doc_comments)]\n{src}"),
    )
    .unwrap();
    let out = nabic(None, &app, &["check"]);
    assert!(
        !text(&out.stderr).contains("doc comment"),
        "{}",
        text(&out.stderr)
    );
    // A confusable pair, from the lexer.
    put(
        app.join("src/main.nabi"),
        "fn main() {\n    let σ² = 1;\n    let σ2 = 2;\n    println(f\"{σ²} {σ2}\");\n}\n",
    )
    .unwrap();
    let out = nabic(None, &app, &["check"]);
    assert!(
        text(&out.stderr).contains("(confusable spelling)"),
        "{}",
        text(&out.stderr)
    );
    let out = nabic(None, &app, &["check", "-A", "confusable_idents"]);
    assert!(
        !text(&out.stderr).contains("confusable"),
        "{}",
        text(&out.stderr)
    );
}

/// `-D warnings`, `-D all` and its own name deny a newer lint.
#[test]
fn literal_spread_mismatch_is_in_warnings() {
    let dir = scratch("lint-spread");
    let app = new_package(&dir, "app", false);
    let src = "fn add(a: i32, b: i32) -> i32 { a + b }\n\
               fn main() {\n    println(f\"{add(..[1, 2, 3])}\");\n}\n";
    put(app.join("src/main.nabi"), src).unwrap();
    let warn = "warning[E0131]: spread of 3 elements into 2 parameters; this call panics";
    let out = nabic(None, &app, &["check"]);
    assert_exit(&out, 0);
    assert!(text(&out.stderr).contains(warn), "{}", text(&out.stderr));
    for deny in ["warnings", "all", "literal_spread_mismatch"] {
        let out = nabic(None, &app, &["check", "-D", deny]);
        assert_exit(&out, 1);
    }
    let out = nabic(None, &app, &["check", "-A", "literal_spread_mismatch"]);
    assert!(
        !text(&out.stderr).contains("spread"),
        "{}",
        text(&out.stderr)
    );
    let list = nabic_tools::lint::list();
    assert!(
        list.contains("literal_spread_mismatch  warn  0.1.0"),
        "{list}"
    );
}

/// The errors for a cast to `bool` and a pattern that misspells a
/// variant carry the edit their help asks for.
#[test]
fn flipped_lint_errors_carry_fixes() {
    let env = setup();
    let dir = scratch("diag-flip-fix");
    put(
        dir.join("bad.nabi"),
        "enum Color { Red, Green }\n\
         let n = 3;\nlet a = n as bool;\nlet b = (n + 1) as bool;\nlet c = 0.5 as bool;\n\
         match Color::Green { Color::Red => println(\"r\"), Gren => println(\"g\") };\n",
    )
    .unwrap();
    let out = nabic(
        Some(&env),
        &dir,
        &["check", "--message-format=json", "bad.nabi"],
    );
    assert_exit(&out, 1);
    let stdout = text(&out.stdout);
    for fix in [
        r#""text":"n != 0","title":"write `n != 0`""#,
        r#""text":"(n + 1) != 0","title":"write `(n + 1) != 0`""#,
        r#""text":"0.5 != 0.0","title":"write `0.5 != 0.0`""#,
        r#""text":"Color::Green","title":"write `Color::Green`""#,
    ] {
        assert!(stdout.contains(fix), "{fix}\n{stdout}");
    }
}

/// A `pub` fn without `->` whose body gives a value: the fix writes the
/// inferred type before the body, after a `throws` clause.
#[test]
fn pub_fn_nonunit_body_fix() {
    let env = setup();
    let dir = scratch("pub-fn-ret-fix");
    put(
        dir.join("bad.nabi"),
        "pub fn double(x: i32) { x * 2 }\n\
         pub fn half(x: i32) throws (str) { if x < 0 { throw \"neg\"; } x / 2 }\n",
    )
    .unwrap();
    let out = nabic(
        Some(&env),
        &dir,
        &["check", "--message-format=json", "bad.nabi"],
    );
    assert_exit(&out, 1);
    let stdout = text(&out.stdout);
    for fix in [
        r#""line_start":1,"col_start":23,"byte_start":22,"byte_end":22,"text":"-> i32 ","title":"add `-> i32`""#,
        r#""line_start":2,"col_start":34,"byte_start":65,"byte_end":65,"text":"-> i32 ","title":"add `-> i32`""#,
    ] {
        assert!(stdout.contains(fix), "{fix}\n{stdout}");
    }
}

/// A lint group's name sets its lints' level in flags, attributes and
/// `lints`: `pedantic` turns on an allow-by-default lint, `complexity`
/// denies its lints, `correctness` allows deny-by-default ones.
#[test]
fn lint_groups_set_levels() {
    let dir = scratch("lint-groups");
    let app = new_package(&dir, "app", false);
    let src = "fn f(a: i32, b: i32, c: i32, d: i32, e: i32, g: i32, h: i32, i: i32) -> i32 {\n    \
               a + b + c + d + e + g + h + i\n}\n\
               fn main() {\n    let x = 1;\n    x = x;\n    println(f(x + 0, 1, 1, 1, 1, 1, 1, 1));\n}\n";
    put(app.join("src/main.nabi"), src).unwrap();
    let err = text(&nabic(None, &app, &["check"]).stderr);
    assert!(
        err.contains("error[E0131]: `x` is assigned to itself")
            && err.contains("warning[E0131]: this operation leaves the value as it is")
            && !err.contains("too_many_params"),
        "{err}"
    );
    let args = [
        "check",
        "-A",
        "correctness",
        "-W",
        "pedantic",
        "-D",
        "complexity",
    ];
    let out = nabic(None, &app, &args);
    assert_exit(&out, 1);
    let err = text(&out.stderr);
    assert!(
        !err.contains("assigned to itself")
            && err.contains("warning[E0131]: `f` takes 8 parameters without a default")
            && err.contains("`-W pedantic` on the command line")
            && err.contains("error[E0131]: this operation leaves the value as it is")
            && err.contains("`-D complexity` on the command line"),
        "{err}"
    );
    let manifest = app.join("nabi.nabion");
    put(&manifest, "Package { name: \"app\" }\n").unwrap();
    let from = format!("--lints-from-manifest={}", manifest.display());
    let out = nabic(None, &app, &["check", "-A", "correctness", &from]);
    assert_exit(&out, 0);
    put(
        app.join("src/main.nabi"),
        format!("#![allow(correctness, complexity)]\n#![deny(pedantic)]\n{src}"),
    )
    .unwrap();
    let out = nabic(None, &app, &["check"]);
    assert_exit(&out, 1);
    let err = text(&out.stderr);
    assert!(
        err.contains("error[E0131]: `f` takes 8 parameters")
            && err.contains("`#[deny(too_many_params)]` set here")
            && !err.contains("assigned to itself")
            && !err.contains("leaves the value"),
        "{err}"
    );
    let out = nabic(None, &app, &["check", "-W", "pedantc"]);
    assert!(
        text(&out.stderr)
            .contains("unknown lint `pedantc` on the command line; did you mean `pedantic`?"),
        "{}",
        text(&out.stderr)
    );
    let list = nabic_tools::lint::list();
    for want in [
        "correctness (deny): code that is wrong\n  nan_comparison",
        "perf (warn): code that does needless work at run time\n  redundant_clone",
        "  needless_return          allow 0.1.14 ",
    ] {
        assert!(list.contains(want), "missing {want:?}:\n{list}");
    }
}

/// The edits of `needless_bool`, `needless_return`, `identity_op` and
/// `needless_format`.
#[test]
fn needless_lints_carry_fixes() {
    let env = setup();
    let dir = scratch("lint-needless-fix");
    put(
        dir.join("bad.nabi"),
        "fn pos(x: i32) -> bool {\n    if x > 0 { true } else { false }\n}\n\
         fn neg(x: i32) -> bool {\n    if x > 0 { false } else { true }\n}\n\
         fn twice(x: i32) -> i32 {\n    return x * 2;\n}\n\
         fn name(s: str) -> str {\n    f\"{s}\"\n}\n\
         fn main() {\n    let n = 3;\n    let m = (n + 1) * 1;\n    \
         println(f\"{pos(n)} {neg(n)} {twice(n + 0)} {name(\"a\")} {m}\");\n}\n",
    )
    .unwrap();
    let out = nabic(
        Some(&env),
        &dir,
        &[
            "check",
            "-W",
            "needless_return",
            "--message-format=json",
            "bad.nabi",
        ],
    );
    assert_exit(&out, 0);
    let stdout = text(&out.stdout);
    for fix in [
        r#""line_start":2,"col_start":5,"byte_start":29,"byte_end":61,"text":"x > 0","title":"write `x > 0`""#,
        r#""line_start":5,"col_start":5,"byte_start":93,"byte_end":125,"text":"!(x > 0)","title":"write `!(x > 0)`""#,
        r#""line_start":8,"col_start":5,"byte_start":158,"byte_end":171,"text":"x * 2","title":"write `x * 2`""#,
        r#""line_start":11,"col_start":5,"byte_start":203,"byte_end":209,"text":"s","title":"write `s`""#,
        r#""text":"(n + 1)","title":"write `(n + 1)`""#,
        r#""text":"n","title":"write `n`""#,
    ] {
        assert!(stdout.contains(fix), "{fix}\n{stdout}");
    }
}

/// `unknown_cfg` takes a level like any lint, `--cfg` makes a name known,
/// and a dependency's own tests are its author's.
#[test]
fn unknown_cfg_levels_and_dependencies() {
    let env = setup();
    let dir = scratch("lint-unknown-cfg");
    fs::create_dir_all(dir.join("dep/src")).unwrap();
    put(
        dir.join("dep/src/lib.nabi"),
        "#[cfg(target_vendor = \"dep\")]\npub fn g() {}\n\
         #[impl_macro(two)]\npub @macro { () => { if cfg!(target_vendor = \"dep\") { 1 } else { 2 } } }\n",
    )
    .unwrap();
    put(
        dir.join("app.nabi"),
        "use dep::two!;\n#[cfg(target_os = \"darwin\")]\nfn a() {}\n\
         #[cfg(tests)]\nfn b() {}\n#[cfg(windows)]\nfn c() {}\nfn main() { println(two!()); }\n",
    )
    .unwrap();
    let check = |args: &[&str]| {
        let base = ["check", "app.nabi", "--extern", "dep=dep/src/lib.nabi"];
        let out = nabic(Some(&env), &dir, &[&base, args].concat());
        (out.status.success(), text(&out.stderr))
    };
    // Twice: the second reads what the first kept.
    for _ in 0..2 {
        let (ok, err) = check(&[]);
        assert!(ok, "{err}");
        for (want, n) in [
            ("no target has the cfg `target_os = \"darwin\"`", 1),
            (
                "does not set the cfg `tests`, a name close to the flag `test`",
                1,
            ),
            (
                "write `target_family = \"windows\"`, or set the flag with `--cfg windows`",
                1,
            ),
            ("`#[warn(unknown_cfg)]` on by default", 3),
            ("target_vendor", 0),
        ] {
            assert_eq!(err.matches(want).count(), n, "{want}\n{err}");
        }
    }
    let (ok, err) = check(&["-D", "unknown_cfg"]);
    assert!(
        !ok && err.contains("error[E0131]: no target has the cfg"),
        "{err}"
    );
    for off in [
        &["-A", "unknown_cfg"][..],
        &["-A", "suspicious"],
        &[
            "--cfg",
            "tests",
            "--cfg",
            "windows",
            "--cfg",
            "target_os=darwin",
            "-A",
            "dead_code",
        ],
    ] {
        let (ok, err) = check(off);
        assert!(ok && !err.contains("cfg `"), "{off:?}\n{err}");
    }
}
