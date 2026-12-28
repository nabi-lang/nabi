//! `test` and `bench`: harness runs and their JSON.

#[allow(clippy::wildcard_imports)]
use crate::cli::*;
use std::fmt::Write as _;

#[test]
fn lib_package_builds_archive_and_runs_tests() {
    let env = setup();
    let dir = scratch("lib");
    let lib = new_package(&dir, "mylib", true);

    assert_exit(&nabic(Some(&env), &dir, &["build", "mylib"]), 0);
    assert!(lib.join("target/debug/libmylib.a").is_file());

    let (code, stdout, _) = harness(&env, &lib, "test", &[]);
    assert_eq!(code, 0, "{stdout}");
    assert!(stdout.contains("test adds ... ok"), "{stdout}");
    assert!(stdout.contains("1 passed; 0 failed"), "{stdout}");

    let mut src = fs::read_to_string(lib.join("src/lib.nabi")).unwrap();
    src.push_str(
        "\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn boom() {\n        \
         println(\"from boom\");\n        panic(\"boom\");\n    }\n}\n",
    );
    put(lib.join("src/lib.nabi"), src).unwrap();
    let (code, stdout, _) = harness(&env, &lib, "test", &[]);
    assert_eq!(code, 1, "{stdout}");
    assert!(stdout.contains("test tests::boom ... FAILED"), "{stdout}");
    assert!(stdout.contains("from boom"), "{stdout}");
    assert!(stdout.contains("1 passed; 1 failed"), "{stdout}");

    // Filter (a lone non-path argument), regex anchors included.
    let (code, stdout, _) = harness(&env, &lib, "test", &["^add"]);
    assert_eq!(code, 0, "{stdout}");
    assert!(
        stdout.contains("1 passed; 0 failed; 0 ignored; 1 filtered out"),
        "{stdout}"
    );

    // `#[test]` functions are not part of a normal build.
    assert_exit(&nabic(Some(&env), &lib, &["build"]), 0);
}

/// An unchanged package's tests run without a build; a change to its
/// source, its `tests/` or a doc test builds what it is in.
#[test]
fn unchanged_tests_are_not_built_again() {
    let env = setup();
    let dir = scratch("freshtests");
    let lib = new_package(&dir, "kept", true);
    put(
        lib.join("README.md"),
        "# kept\n\n```nabi\nassert(add(1, 2) == 3);\n```\n",
    )
    .unwrap();
    // The passed tests, and which of the package's and the doc tests'
    // harness was built.
    let run = |args: &[&str]| {
        let (code, out, err) = harness(&env, &lib, "test", args);
        assert_eq!(code, 0, "{out}{err}");
        let passed = out.matches(" ... ok").count();
        let built = |what: &str| err.contains(&format!("Compiling {what}"));
        (passed, built("kept ("), built("kept doc tests"))
    };
    let first = run(&[]);
    assert_eq!(first, (2, true, true));
    assert_eq!(run(&[]), (2, false, false));
    // The filter is the runner's: nothing to build.
    assert_eq!(run(&["adds"]).0, 1);

    fs::create_dir_all(lib.join("tests")).unwrap();
    let extra = lib.join("tests/more.nabi");
    put(&extra, "#[test]\nfn more() {}\n").unwrap();
    assert_eq!(run(&[]), (3, true, false));
    assert_eq!(run(&[]), (3, false, false));
    fs::remove_file(&extra).unwrap();
    assert_eq!(run(&[]), (2, true, false));

    put(
        lib.join("README.md"),
        "# kept\n\n```nabi\nassert(add(2, 2) == 4);\n```\n",
    )
    .unwrap();
    assert_eq!(run(&[]), (2, false, true));

    // A failed build leaves nothing to run.
    let src = lib.join("src/lib.nabi");
    let good = fs::read_to_string(&src).unwrap();
    put(&src, format!("{good}fn bad() -> i32 {{ return \"x\"; }}\n")).unwrap();
    assert_ne!(harness(&env, &lib, "test", &[]).0, 0);
    put(&src, good).unwrap();
    assert_eq!(run(&[]).0, 2);
}

#[test]
fn tests_in_private_modules_run() {
    let env = setup();
    let dir = scratch("privtests");
    let lib = new_package(&dir, "privlib", true);
    let mut src = fs::read_to_string(lib.join("src/lib.nabi")).unwrap();
    src.push_str(
        "mod util;\nmod inner {\n    mod deeper {\n        #[test]\n        fn f() {}\n    }\n\
         \x20   #[test]\n    fn g() {\n        panic(\"g\");\n    }\n}\n",
    );
    put(lib.join("src/lib.nabi"), src).unwrap();
    put(
        lib.join("src/util.nabi"),
        "mod checks {\n    #[test]\n    fn h() {}\n}\n",
    )
    .unwrap();
    let (code, stdout, _) = harness(&env, &lib, "test", &[]);
    assert_eq!(code, 1, "{stdout}");
    for line in [
        "test inner::deeper::f ... ok",
        "test inner::g ... FAILED",
        "test util::checks::h ... ok",
        "3 passed; 1 failed",
    ] {
        assert!(stdout.contains(line), "{line}\n{stdout}");
    }

    // User code in a test build keeps the visibility rules.
    put(
        lib.join("src/util.nabi"),
        "mod checks {\n    #[test]\n    fn h() {}\n}\npub fn leak() { checks::h(); }\n",
    )
    .unwrap();
    let (code, _, err) = harness(&env, &lib, "test", &[]);
    assert_eq!(code, 1, "{err}");
    assert!(err.contains("`util::checks::h` is private"), "{err}");
}

/// `tests/gen.nabi`, `benches/gen.nabi` and `fn r#match`: the harness
/// writes a keyword name `r#gen`.
#[test]
fn keyword_named_tests_and_benches() {
    let env = setup();
    let dir = scratch("kwharness");
    let app = new_package(&dir, "kwapp", false);
    put(
        app.join("tests/gen.nabi"),
        "#[test]\nfn r#match() {}\n#[test]\nfn plain() {}\n",
    )
    .unwrap();
    put(
        app.join("benches/gen.nabi"),
        "use core::bench::Bench;\n#[bench]\nfn r#do(b: Bench) { b.iter(|| 1i64); }\n",
    )
    .unwrap();
    let (code, stdout, err) = harness(&env, &app, "test", &[]);
    assert_eq!(code, 0, "{stdout}{err}");
    for line in [
        "test tests::gen::match ... ok",
        "test tests::gen::plain ... ok",
    ] {
        assert!(stdout.contains(line), "{line}\n{stdout}");
    }
    let args = ["--iters=3", "--samples=2", "--format=json"];
    let (code, out, _, err) = harness_json(&env, &app, "bench", &args);
    assert_eq!(code, 0, "{out}{err}");
    assert_eq!(
        records(&out)[0].get("name").as_str(),
        Some("benches::gen::do"),
        "{out}"
    );
}

/// Each line of `out` as JSON.
#[track_caller]
pub(crate) fn records(out: &str) -> Vec<nabic_diagnostic::Json> {
    out.lines()
        .map(|l| nabic_diagnostic::Json::parse(l).unwrap_or_else(|e| panic!("{e}: {l}")))
        .collect()
}

/// `test --format json`: a versioned record per test and a summary on
/// stdout; the human text and the tests' output elsewhere.
#[test]
fn test_format_json() {
    let env = setup();
    let dir = scratch("test-json");
    let lib = new_package(&dir, "jlib", true);
    let mut src = fs::read_to_string(lib.join("src/lib.nabi")).unwrap();
    src.push_str("\n#[test]\nfn boom() {\n    println(\"noise\");\n    panic(\"boom\");\n}\n");
    put(lib.join("src/lib.nabi"), src).unwrap();
    let (code, out, human, _) = harness_json(&env, &lib, "test", &["--format", "json"]);
    assert_eq!(code, 1, "{out}\n{human}");
    let recs = records(&out);
    assert_eq!(recs.len(), 3, "{out}");
    for r in &recs {
        assert_eq!(r.get("schema").as_u32(), Some(1), "{out}");
        assert_eq!(r.get("kind").as_str(), Some("test"), "{out}");
    }
    assert_eq!(recs[0].get("type").as_str(), Some("case"), "{out}");
    assert_eq!(recs[0].get("name").as_str(), Some("adds"), "{out}");
    assert_eq!(recs[0].get("result").as_str(), Some("ok"), "{out}");
    assert_eq!(recs[1].get("name").as_str(), Some("boom"), "{out}");
    assert_eq!(recs[1].get("result").as_str(), Some("failed"), "{out}");
    assert!(
        matches!(recs[1].get("ms"), nabic_diagnostic::Json::Num(_)),
        "{out}"
    );
    assert_eq!(recs[2].get("type").as_str(), Some("summary"), "{out}");
    assert_eq!(recs[2].get("result").as_str(), Some("failed"), "{out}");
    assert_eq!(recs[2].get("passed").as_u32(), Some(1), "{out}");
    assert_eq!(recs[2].get("failed").as_u32(), Some(1), "{out}");
    assert!(!out.contains("noise"), "{out}");
    assert!(human.contains("test boom ... FAILED"), "{human}");
    assert!(human.contains("noise"), "{human}");

    // Another format is named, with the ones there are; `nabibench` is
    // bench's alone.
    let take = |a: &[&str]| {
        let a: Vec<String> = a.iter().map(|&s| s.to_owned()).collect();
        nabic_harness::take_options("test", &a).unwrap_err()
    };
    assert_eq!(
        take(&["--format", "xml"]),
        "`--format` takes human, json or junit, not `xml`"
    );
    assert_eq!(
        take(&["--format=nabibench"]),
        "`--format` takes human, json or junit for test; `nabibench` is for bench"
    );
    // The runner's options are not nabic's.
    let out = nabic(Some(&env), &lib, &["test", "--format", "json"]);
    assert_exit(&out, 2);
    assert!(
        text(&out.stderr).contains("unknown option `--format`"),
        "{}",
        text(&out.stderr)
    );
}

/// Whether `xml` is a well-formed XML document: the declaration, one
/// root, tags that nest and close, quoted attributes, and `&` only in a
/// known reference. Enough for what the runner writes: no DTD, comments
/// or CDATA.
pub(crate) fn well_formed(xml: &str) -> Result<(), String> {
    fn text_ok(t: &str) -> Result<(), String> {
        if t.contains('<') {
            return Err(format!("`<` in text: {t:?}"));
        }
        let mut rest = t;
        while let Some(at) = rest.find('&') {
            let after = &rest[at + 1..];
            let end = after.find(';').ok_or_else(|| format!("bare `&`: {t:?}"))?;
            let name = &after[..end];
            let known = matches!(name, "amp" | "lt" | "gt" | "quot" | "apos")
                || name
                    .strip_prefix('#')
                    .is_some_and(|n| n.parse::<u32>().is_ok());
            if !known {
                return Err(format!("unknown reference `&{name};`"));
            }
            rest = &after[end + 1..];
        }
        if t.chars()
            .any(|c| (c as u32) < 0x20 && !matches!(c, '\t' | '\n' | '\r'))
        {
            return Err(format!("control character in {t:?}"));
        }
        Ok(())
    }
    let body = xml
        .strip_prefix("<?xml version=\"1.0\" encoding=\"UTF-8\"?>")
        .ok_or("no XML declaration")?;
    let mut stack: Vec<&str> = Vec::new();
    let mut roots = 0;
    let mut rest = body;
    while let Some(open) = rest.find('<') {
        let text = &rest[..open];
        if stack.is_empty() && !text.trim().is_empty() {
            return Err(format!("text outside the root: {text:?}"));
        }
        text_ok(text)?;
        let close = rest[open..].find('>').ok_or("unclosed tag")? + open;
        let tag = &rest[open + 1..close];
        rest = &rest[close + 1..];
        if let Some(name) = tag.strip_prefix('/') {
            match stack.pop() {
                Some(top) if top == name => continue,
                top => return Err(format!("`</{name}>` closes {top:?}")),
            }
        }
        let empty = tag.ends_with('/');
        let tag = tag.trim_end_matches('/');
        let (name, mut attrs) = tag.split_once(' ').unwrap_or((tag, ""));
        if name.is_empty() || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
            return Err(format!("bad tag name `{name}`"));
        }
        // `key="value"` pairs.
        loop {
            attrs = attrs.trim_start();
            if attrs.is_empty() {
                break;
            }
            let (key, after) = attrs
                .split_once("=\"")
                .ok_or_else(|| format!("bad attribute in <{tag}>"))?;
            if !key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
                return Err(format!("bad attribute name `{key}`"));
            }
            let end = after.find('"').ok_or("unclosed attribute")?;
            text_ok(&after[..end])?;
            attrs = &after[end + 1..];
        }
        if stack.is_empty() {
            roots += 1;
        }
        if !empty {
            stack.push(name);
        }
    }
    if !rest.trim().is_empty() {
        return Err(format!("text after the root: {rest:?}"));
    }
    match (roots, stack.last()) {
        (1, None) => Ok(()),
        (_, Some(open)) => Err(format!("`<{open}>` never closed")),
        (n, None) => Err(format!("{n} root elements")),
    }
}

/// A tag of `xml` (`<..>`): its name, attributes, whether it closes
/// (`</x>`) and whether it is empty (`<x/>`).
type Tag<'a> = (&'a str, Vec<(&'a str, &'a str)>, bool, bool);

fn tags(xml: &str) -> Vec<Tag<'_>> {
    let mut out = Vec::new();
    let mut rest = xml;
    while let Some(open) = rest.find('<') {
        let Some(close) = rest[open..].find('>') else {
            break;
        };
        let tag = &rest[open + 1..open + close];
        rest = &rest[open + close + 1..];
        if tag.starts_with('?') {
            continue;
        }
        let end = tag.starts_with('/');
        let empty = tag.ends_with('/');
        let tag = tag.trim_start_matches('/').trim_end_matches('/');
        let (name, mut attrs) = tag.split_once(' ').unwrap_or((tag, ""));
        let mut kv = Vec::new();
        while let Some((k, after)) = attrs.trim_start().split_once("=\"") {
            let Some(e) = after.find('"') else { break };
            kv.push((k, &after[..e]));
            attrs = &after[e + 1..];
        }
        out.push((name, kv, end, empty));
    }
    out
}

/// Whether `xml` is the `JUnit` document CI servers read: `testsuites`
/// holding `testsuite`s holding `testcase`s, each with at most one
/// `failure` or `skipped` and a `system-out`; the attributes they
/// need, times as seconds, and counts that match the cases.
pub(crate) fn junit_shape(xml: &str) -> Result<(), String> {
    let allowed = |parent: Option<&str>, child: &str| {
        matches!(
            (parent, child),
            (None, "testsuites")
                | (Some("testsuites"), "testsuite")
                | (Some("testsuite"), "testcase")
                | (Some("testcase"), "failure" | "skipped" | "system-out")
        )
    };
    let need: &[(&str, &[&str])] = &[
        (
            "testsuites",
            &["tests", "failures", "errors", "skipped", "time"],
        ),
        (
            "testsuite",
            &["name", "tests", "failures", "errors", "skipped", "time"],
        ),
        ("testcase", &["name", "classname", "time"]),
        ("failure", &["type", "message"]),
    ];
    let mut stack: Vec<&str> = Vec::new();
    // Per open `testsuites` / `testsuite`: its counts and what it says.
    let mut counts: Vec<([usize; 3], [usize; 3])> = Vec::new();
    // Per open `testcase`: its `failure` / `skipped` elements.
    let mut ends = 0;
    for (name, attrs, end, empty) in tags(xml) {
        if end {
            stack.pop();
            if matches!(name, "testsuites" | "testsuite") {
                let (seen, said) = counts.pop().ok_or("unbalanced")?;
                if seen != said {
                    return Err(format!("<{name}> says {said:?}, holds {seen:?}"));
                }
            }
            continue;
        }
        if !allowed(stack.last().copied(), name) {
            return Err(format!("<{name}> inside {:?}", stack.last()));
        }
        let get = |k: &str| attrs.iter().find(|(a, _)| *a == k).map(|(_, v)| *v);
        for (el, keys) in need {
            for k in keys.iter().filter(|_| *el == name) {
                let v = get(k).ok_or_else(|| format!("<{name}> without `{k}`"))?;
                if *k == "time" && v.parse::<f64>().is_err() {
                    return Err(format!("<{name}> time `{v}`"));
                }
            }
        }
        let num = |k: &str| get(k).and_then(|v| v.parse::<usize>().ok()).unwrap_or(0);
        match name {
            "testsuites" | "testsuite" => {
                counts.push(([0; 3], [num("tests"), num("failures"), num("skipped")]));
            }
            "testcase" => {
                ends = 0;
                for c in &mut counts {
                    c.0[0] += 1;
                }
            }
            "failure" | "skipped" => {
                ends += 1;
                if ends > 1 {
                    return Err("a <testcase> with two results".to_owned());
                }
                for c in &mut counts {
                    c.0[if name == "failure" { 1 } else { 2 }] += 1;
                }
            }
            _ => {}
        }
        if !empty {
            stack.push(name);
        } else if matches!(name, "testsuites" | "testsuite") {
            let (seen, said) = counts.pop().ok_or("unbalanced")?;
            if seen != said {
                return Err(format!("<{name}/> says {said:?}, holds {seen:?}"));
            }
        }
    }
    if stack.is_empty() && counts.is_empty() {
        Ok(())
    } else {
        Err(format!("unclosed {stack:?}"))
    }
}

/// The shape check turns away what CI servers would not read.
#[test]
fn junit_shape_rejects() {
    let ok = "<testsuites tests=\"1\" failures=\"1\" errors=\"0\" skipped=\"0\" time=\"0.1\">\
              <testsuite name=\"s\" tests=\"1\" failures=\"1\" errors=\"0\" skipped=\"0\" time=\"0.1\">\
              <testcase name=\"a\" classname=\"s\" time=\"0.001\">\
              <failure type=\"failed\" message=\"m\">out</failure><system-out>out</system-out>\
              </testcase></testsuite></testsuites>";
    assert_eq!(junit_shape(ok), Ok(()));
    for (from, to) in [
        (
            "tests=\"1\" failures=\"1\" errors=\"0\" skipped=\"0\" time=\"0.1\">",
            "tests=\"2\" failures=\"1\" errors=\"0\" skipped=\"0\" time=\"0.1\">",
        ),
        (" classname=\"s\"", ""),
        ("time=\"0.001\"", "time=\"1ms\""),
        ("<system-out>", "<skipped/><system-out>"),
        (
            "<testsuite name",
            "<testcase name=\"x\" classname=\"s\" time=\"0\"/><testsuite name",
        ),
    ] {
        let bad = ok.replacen(from, to, 1);
        assert!(junit_shape(&bad).is_err(), "{bad}");
    }
}

/// The checker turns away what is not well-formed.
#[test]
fn well_formed_rejects() {
    let decl = "<?xml version=\"1.0\" encoding=\"UTF-8\"?>";
    assert!(well_formed(&[decl, "\n<a b=\"c\">x &amp; y<d/></a>\n"].concat()).is_ok());
    for bad in [
        "<a><b></a></b>",
        "<a>x & y</a>",
        "<a b=c/>",
        "<a/><a/>",
        "<a>",
        "<a>&nbsp;</a>",
        "<a>\x1b</a>",
    ] {
        assert!(well_formed(&[decl, bad].concat()).is_err(), "{bad}");
    }
}

/// `test --format junit`: a `JUnit` report on stdout, a testcase per test
/// with its failure or skip and its output; the human text elsewhere.
#[test]
fn test_format_junit() {
    let env = setup();
    let dir = scratch("test-junit");
    let lib = new_package(&dir, "xlib", true);
    let mut src = fs::read_to_string(lib.join("src/lib.nabi")).unwrap();
    src.push_str(
        "\n#[test]\nfn boom() {\n    println(\"<noise> & more\\x1b[0m\\x01\");\n    panic(\"boom\");\n}\n\
         \n#[test]\n#[ignore = \"needs 'net'\"]\nfn slow() { return; }\n",
    );
    put(lib.join("src/lib.nabi"), src).unwrap();
    let (code, out, human, _) = harness_json(&env, &lib, "test", &["--format=junit"]);
    assert_eq!(code, 1, "{out}\n{human}");
    well_formed(&out).unwrap_or_else(|e| panic!("{e}\n{out}"));
    junit_shape(&out).unwrap_or_else(|e| panic!("{e}\n{out}"));
    assert!(
        out.contains(
            "<testsuites name=\"nabi test\" tests=\"3\" failures=\"1\" errors=\"0\" skipped=\"1\""
        ),
        "{out}"
    );
    assert!(
        out.contains("<testcase name=\"adds\" classname=\"libxlib-test\""),
        "{out}"
    );
    // The output is the failure's body too (stdout and stderr in the
    // order they came, so either may lead).
    let failure = out
        .split_once("<failure type=\"failed\" message=\"panicked (exit 101)\">")
        .and_then(|(_, body)| body.split_once("</failure>"))
        .map_or_else(|| panic!("{out}"), |(body, _)| body);
    assert!(
        failure.contains("&lt;noise&gt;") && failure.contains("boom"),
        "{out}"
    );
    // Control characters XML 1.0 cannot hold are replaced.
    assert!(
        out.contains("&lt;noise&gt; &amp; more\u{FFFD}[0m\u{FFFD}\n"),
        "{out}"
    );
    assert!(
        out.contains("<skipped message=\"needs &apos;net&apos;\"/>"),
        "{out}"
    );
    assert!(human.contains("test boom ... FAILED"), "{human}");
    assert!(!human.contains("<testsuites"), "{human}");
    // A clean run; bench has no JUnit.
    let (code, out, _, _) = harness_json(&env, &lib, "test", &["--format=junit", "adds"]);
    assert_eq!(code, 0, "{out}");
    well_formed(&out).unwrap_or_else(|e| panic!("{e}\n{out}"));
    junit_shape(&out).unwrap_or_else(|e| panic!("{e}\n{out}"));
    assert!(out.contains("tests=\"1\" failures=\"0\""), "{out}");
    let e = nabic_harness::take_options("bench", &["--format=junit".to_owned()]).unwrap_err();
    assert!(e.contains("`junit` is for test"), "{e}");
}

/// `test --coverage`: the lines of the package each test ran, summed
/// over the library's and the executable's harnesses (a panicking test's
/// too), as lcov; functions no test calls count as missed. The same
/// lines at `-O2`.
#[test]
fn test_coverage() {
    let env = setup();
    let dir = scratch("test-coverage");
    let pkg = dir.join("cov");
    put(
        pkg.join("src/lib.nabi"),
        "pub fn sign(x: i32) -> i32 {\n    if x < 0 {\n        return -1;\n    }\n    \
         if x == 0 {\n        return 0;\n    }\n    return 1;\n}\n\n\
         pub fn unused(x: i32) -> i32 {\n    let y = x * 2;\n    return y + 1;\n}\n\n\
         pub fn check(x: i32) {\n    if x > 10 {\n        panic(\"too big\");\n    }\n}\n\n\
         #[test]\nfn signs() {\n    if sign(5) != 1 {\n        panic(\"sign(5)\");\n    }\n}\n\n\
         #[test]\n#[should_panic]\nfn big() {\n    check(11);\n}\n",
    )
    .unwrap();
    put(
        pkg.join("src/main.nabi"),
        "use cov::sign;\n\nfn main() {\n    println(\"{sign(1)}\");\n}\n\n\
         #[test]\nfn negative() {\n    if sign(-2) != -1 {\n        panic(\"sign(-2)\");\n    }\n}\n",
    )
    .unwrap();
    let expect = "TN:\nSF:LIB\nDA:2,2\nDA:3,1\nDA:5,1\nDA:6,0\nDA:8,1\nDA:12,0\nDA:13,0\n\
                  DA:17,1\nDA:18,1\nDA:24,1\nDA:25,0\nDA:32,1\nLF:12\nLH:8\nend_of_record\n\
                  TN:\nSF:MAIN\nDA:9,1\nDA:10,0\nLF:2\nLH:1\nend_of_record\n";
    for (opt, profile) in [(None, "debug"), (Some("-O2"), "release")] {
        let args: Vec<&str> = std::iter::once("--coverage").chain(opt).collect();
        let (code, out, err) = harness(&env, &pkg, "test", &args);
        assert_eq!(code, 0, "{out}\n{err}");
        assert!(out.contains("coverage: 9 of 14 lines (64.29%)"), "{out}");
        assert!(out.contains("missed: 6, 12-13, 25"), "{out}");
        let cov = pkg.join("target").join(profile).join("coverage");
        let lcov = fs::read_to_string(cov.join("lcov.info")).unwrap();
        // The paths are absolute, as the build saw them.
        let mut shown = String::new();
        for l in lcov.lines() {
            match l.strip_prefix("SF:").map(|p| p.replace('\\', "/")) {
                Some(p) if p.ends_with("/src/lib.nabi") => shown.push_str("SF:LIB\n"),
                Some(p) if p.ends_with("/src/main.nabi") => shown.push_str("SF:MAIN\n"),
                _ => {
                    let _ = writeln!(shown, "{l}");
                }
            }
        }
        assert_eq!(shown, expect, "{opt:?}\n{lcov}");
        let html = fs::read_to_string(cov.join("index.html")).unwrap();
        assert!(
            html.contains("<tr class=\"miss\"><td class=\"n\">12</td>"),
            "{html}"
        );
        // The tests' counters are summed and gone.
        let left: Vec<_> = fs::read_dir(&cov)
            .unwrap()
            .flatten()
            .map(|e| e.file_name())
            .collect();
        assert_eq!(left.len(), 2, "{left:?}");
    }
    // Without the flag nothing is counted, and the build is the plain one.
    let (code, out, _) = harness(&env, &pkg, "test", &[]);
    assert_eq!(code, 0, "{out}");
    assert!(!out.contains("coverage:"), "{out}");
    let manifest = fs::read_to_string(pkg.join("harness.manifest")).unwrap();
    assert!(!manifest.contains("covmap"), "{manifest}");
    // Bench does not count.
    let out = nabic(Some(&env), &pkg, &["bench", "--coverage"]);
    assert_exit(&out, 2);
}

/// `bench --save-baseline` keeps the results under the target directory;
/// `--baseline` compares a run with them.
#[test]
fn bench_baselines() {
    let env = setup();
    let dir = scratch("bench-baseline");
    let app = new_package(&dir, "bapp", false);
    put(
        app.join("src/main.nabi"),
        "use core::bench::Bench;\nuse core::hint::black_box;\nfn main() {}\n\
         #[bench]\nfn sum(b: Bench) { b.iter(|| black_box(1i64 + 2i64)); }\n",
    )
    .unwrap();
    let opts = ["--iters=3", "--samples=2"];
    let run = |more: &[&str]| harness_json(&env, &app, "bench", &[&opts[..], more].concat());
    let (code, out, human, _) = run(&["--baseline=main"]);
    assert_eq!(code, 1, "{out}");
    assert!(human.contains("no baseline `main` in"), "{human}");
    assert!(
        human.contains("`nabi bench --save-baseline=main`"),
        "{human}"
    );

    let (code, out, _, err) = run(&["--save-baseline=main"]);
    assert_eq!(code, 0, "{out}\n{err}");
    assert!(out.contains("  sum  ") && out.contains(" +/- "), "{out}");
    assert!(!out.contains("#nabibench"), "{out}");
    assert!(out.contains("saved baseline `main`: 1 results in"), "{out}");
    let saved = app.join("target/release/baselines/main");
    let text = fs::read_to_string(&saved).unwrap();
    assert!(
        text.starts_with("# nabi bench baseline 1\nbapp-bench\tsum\t"),
        "{text}"
    );

    let (code, out, _, _) = run(&["--baseline", "main"]);
    assert_eq!(code, 0, "{out}");
    let line = out
        .lines()
        .find(|l| l.starts_with("  sum  "))
        .unwrap_or_default();
    assert!(
        ["within noise", "regressed", "improved"]
            .iter()
            .any(|w| line.ends_with(w))
            && line.contains('%'),
        "{out}"
    );
    let (code, out, _, _) = run(&["--baseline=main", "--format=json"]);
    assert_eq!(code, 0, "{out}");
    let recs = records(&out);
    let change = recs[0].get("change").as_str().unwrap_or_default();
    assert!(["none", "regressed", "improved"].contains(&change), "{out}");
    assert!(
        matches!(recs[0].get("change_pct"), nabic_diagnostic::Json::Num(_)),
        "{out}"
    );
    // A bad name or threshold is a usage error.
    let take = |a: &str| nabic_harness::take_options("bench", &[a.to_owned()]).unwrap_err();
    assert!(take("--save-baseline=../x").contains("`--save-baseline` takes a name of"));
    assert!(take("--noise-threshold=-1").contains("takes a percentage"));
}

/// `bench --format json`: the `#nabibench` line becomes a record; what the
/// bench prints itself stays off stdout.
#[test]
fn bench_format_json_separates_noise() {
    let env = setup();
    let dir = scratch("bench-json");
    let app = new_package(&dir, "japp", false);
    put(
        app.join("src/main.nabi"),
        "use core::bench::Bench;\nuse core::hint::black_box;\nfn main() {}\n\
         #[bench]\nfn sum(b: Bench) {\n    println(\"noise from bench\");\n    \
         b.iter(|| black_box(1i64 + 2i64));\n}\n#[bench]\nfn idle(b: Bench) { let _ = b; }\n",
    )
    .unwrap();
    let opts = ["--iters=3", "--samples=2"];
    let (code, out, human, _) = harness_json(
        &env,
        &app,
        "bench",
        &[&opts[..], &["--format=json"]].concat(),
    );
    assert_eq!(code, 0, "{out}\n{human}");
    let recs = records(&out);
    assert_eq!(recs.len(), 3, "{out}");
    let sum = recs.iter().find(|r| r.get("name").as_str() == Some("sum"));
    let sum = sum.unwrap_or_else(|| panic!("{out}"));
    assert_eq!(sum.get("kind").as_str(), Some("bench"), "{out}");
    assert_eq!(sum.get("result").as_str(), Some("ok"), "{out}");
    assert_eq!(sum.get("samples").as_u32(), Some(2), "{out}");
    assert!(
        matches!(sum.get("median_ns"), nabic_diagnostic::Json::Num(_)),
        "{out}"
    );
    let idle = recs.iter().find(|r| r.get("name").as_str() == Some("idle"));
    assert_eq!(
        idle.unwrap().get("result").as_str(),
        Some("ignored"),
        "{out}"
    );
    let last = recs.last().unwrap();
    assert_eq!(last.get("type").as_str(), Some("summary"), "{out}");
    assert_eq!(last.get("run").as_u32(), Some(1), "{out}");
    assert_eq!(last.get("ignored").as_u32(), Some(1), "{out}");
    assert!(
        !out.contains("noise") && !out.contains("#nabibench"),
        "{out}"
    );
    assert!(human.contains("noise from bench\n"), "{human}");
    assert!(human.contains("bench result: ok. 1 run;"), "{human}");
}

/// The `#nabibench` line is frozen; new fields go only in the JSON records.
#[test]
fn nabibench_line_unchanged() {
    let env = setup();
    let dir = scratch("nabibench-frozen");
    let app = new_package(&dir, "vapp", false);
    put(
        app.join("src/main.nabi"),
        "use core::bench::Bench;\nfn main() {}\n\
         #[bench]\nfn one(b: Bench) { b.iter(|| 1i64); }\n",
    )
    .unwrap();
    let man = app.join("harness.manifest");
    let args = ["bench", "--iters=3", "--samples=2", "--format", "nabibench"];
    let (code, _, err) = harness(&env, &app, args[0], &args[1..]);
    assert_eq!(code, 0, "{err}");
    let manifest = fs::read_to_string(&man).unwrap();
    let exe = manifest
        .lines()
        .find_map(|l| l.strip_prefix("exe "))
        .unwrap();
    let o = Command::new(exe)
        .args(["one", "3", "2", "0", "3"])
        .output()
        .unwrap();
    let s = text(&o.stdout);
    let line = s.lines().next().unwrap_or_default();
    let keys: Vec<&str> = line
        .split(' ')
        .skip(1)
        .filter_map(|kv| kv.split_once('=').map(|(k, _)| k))
        .collect();
    assert!(line.starts_with("#nabibench name=one "), "{s}");
    assert_eq!(
        keys,
        [
            "name",
            "median_ns",
            "mad_ns",
            "samples",
            "outliers",
            "gc",
            "bytes",
            "items"
        ],
        "{s}"
    );
}

/// `--list` names the cases the filter keeps and runs none.
#[test]
fn list_names_cases_without_running() {
    let env = setup();
    let dir = scratch("list");
    let lib = new_package(&dir, "listlib", true);
    let mut src = fs::read_to_string(lib.join("src/lib.nabi")).unwrap();
    src.push_str("\n#[test]\nfn boom() {\n    panic(\"ran\");\n}\n");
    put(lib.join("src/lib.nabi"), src).unwrap();
    let (code, out, _) = harness(&env, &lib, "test", &["--list"]);
    assert_eq!(code, 0, "{out}");
    assert_eq!(out, "adds\nboom\n");
    let (code, out, _) = harness(&env, &lib, "test", &["--list", "^bo"]);
    assert_eq!(code, 0, "{out}");
    assert_eq!(out, "boom\n");
    let (code, out, _, _) = harness_json(&env, &lib, "test", &["--list", "--format=json"]);
    assert_eq!(code, 0, "{out}");
    let recs = records(&out);
    assert_eq!(recs.len(), 2, "{out}");
    assert_eq!(recs[0].get("type").as_str(), Some("listed"), "{out}");
    assert_eq!(recs[1].get("name").as_str(), Some("boom"), "{out}");
}

/// `bench` is `-O2` (no debug info) unless a level is given; `-O1` is the
/// `debug` profile and has debug info, as for `test -O1`.
#[test]
fn bench_level_keeps_debug_info() {
    let env = setup();
    if TargetSpec::host().object_format == ObjectFormat::Coff {
        return; // debug info goes to a PDB
    }
    let dir = scratch("bench-debug");
    let app = new_package(&dir, "dapp", false);
    put(
        app.join("src/main.nabi"),
        "use core::bench::Bench;\nfn main() {}\n#[bench]\nfn one(b: Bench) {\n    \
         b.iter(|| 1i64);\n}\n",
    )
    .unwrap();
    let debug_info = |args: &[&str]| {
        let man = app.join("bench.manifest");
        let mut all = vec!["bench", "--emit-harness", man.to_str().unwrap()];
        all.extend(args);
        assert_exit(&nabic(Some(&env), &app, &all), 0);
        let manifest = fs::read_to_string(&man).unwrap();
        let exe = manifest
            .lines()
            .find_map(|l| l.strip_prefix("exe "))
            .unwrap()
            .to_owned();
        if cfg!(target_vendor = "apple") {
            Path::new(&format!("{exe}.dSYM")).is_dir()
        } else {
            fs::read(&exe)
                .unwrap()
                .windows(11)
                .any(|w| w == b".debug_info")
        }
    };
    assert!(!debug_info(&[]), "a default bench has debug info");
    assert!(debug_info(&["-O1"]), "`bench -O1` has no debug info");
    assert!(debug_info(&["-O0"]), "`bench -O0` has no debug info");
}

/// A `#[test]` fn with parameters runs on many inputs; a failure shows the
/// smallest input found, and its seed makes the same again.
#[test]
fn test_parameters_shrink_and_repeat() {
    let env = setup();
    let dir = scratch("test-inputs");
    let lib = new_package(&dir, "plib", true);
    let mut src = fs::read_to_string(lib.join("src/lib.nabi")).unwrap();
    src.push_str(
        "\nuse std::test::{Gen, Generate};\n\
         \n#[derive(Debug, Generate)]\nstruct P { x: i64; name: str; }\n\
         \n#[derive(Debug, Generate)]\nenum Shape { Dot, Box { w: u8; h: u8; }, Tag(str) }\n\
         \n#[derive(Debug)]\nstruct Even { n: i64; }\n\
         \nimpl Generate for Even { fn generate(ref g: Gen) -> Even { Even { n: g.range(0..500) * 2 } } }\n\
         \n#[test]\nfn holds(a: i32, b: bool, c: char, xs: List<str>, o: u8 | none, t: (f64, i8), e: Even) {\n    \
             assert(e.n % 2 == 0 && e.n < 1000);\n    \
             assert_eq(f\"{a} {b} {c} {xs:?} {o:?} {t:?}\", f\"{a} {b} {c} {xs:?} {o:?} {t:?}\");\n}\n\
         \n#[test]\nfn number(n: i64) { assert(n < 1000); }\n\
         \n#[test]\nfn list(xs: List<i64>) { assert(xs.len() < 3); }\n\
         \n#[test]\nfn point(ps: List<P>) { for p in ps { assert(p.x > -7 || p.name == \"\"); } }\n\
         \n#[test]\nfn shape(s: Shape) { match s { Shape::Box { w, h } => assert(w < 200 || h == 0), _ => {} } }\n\
         \n#[test]\nfn deep(n: u16) { _ = down(n as i64); }\n\
         \nfn down(n: i64) -> i64 { if n > 300 { down(n + 1) + 1 } else { n } }\n\
         \n#[test]\nfn thrown(s: str) throws (ParseError) { if s != \"\" { _ = try i64::from_str(\"no\"); } }\n",
    );
    put(lib.join("src/lib.nabi"), src).unwrap();
    let args = ["--runs=400", "--seed=11"];
    let (code, out, err) = harness(&env, &lib, "test", &args);
    assert_eq!(code, 1, "{out}\n{err}");
    for want in [
        "test holds ... ok",
        "    n = 1000\nrun it again: nabi test number --seed=11\n",
        "    xs = [0, 0, 0]\n",
        "    ps = [P { x: -7, name: \"a\" }]\n",
        "    s = Box { w: 200, h: 1 }\n",
        "    n = 301\n",
        "    s = \"a\"\n",
        " of 400 failed; the smallest found that fails the same way:\n",
        "2 passed; 6 failed",
    ] {
        assert!(out.contains(want), "{want:?}\n{out}\n{err}");
    }
    // The runner's own lines are not the test's.
    assert!(!out.contains("#nabitest"), "{out}");
    let (_, again, _) = harness(&env, &lib, "test", &args);
    let failures = |s: &str| {
        let from = s.find("failures:").unwrap();
        s[from..s.find("test result").unwrap()].to_owned()
    };
    assert_eq!(failures(&out), failures(&again));
    let bad = nabic_harness::take_options("test", &["--runs=0".to_owned()]);
    assert!(
        bad.unwrap_err()
            .contains("`--runs` takes a positive number")
    );
}

/// What a `#[test]` fn's parameters must be, said at the parameter.
#[test]
fn test_parameter_errors() {
    let env = setup();
    let dir = scratch("test-inputs-err");
    let app = new_package(&dir, "papp", false);
    let build = |src: &str| {
        put(
            app.join("src/main.nabi"),
            format!("{src}\nfn main() {{}}\n"),
        )
        .unwrap();
        let (code, _, err) = harness(&env, &app, "test", &[]);
        assert_ne!(code, 0, "{err}");
        err
    };
    let err = build(
        "struct P { x: i64; }\n#[test]\nfn a(n: i64, ps: List<P>) { assert(ps.len() as i64 < n); }\n\
         #[test]\nfn b(f: fn(i64) -> i64) { assert(f(1) == 1); }",
    );
    for want in [
        "main.nabi:3:14",
        "add `#[derive(Generate)]` to `P`, or write `impl Generate for P`",
        "add `#[derive(Debug)]` to `P`",
        "cannot make a `fn(i64) -> i64`",
    ] {
        assert!(err.contains(want), "{want}\n{err}");
    }
    let err = build(
        "#[test]\nfn e(ref n: i64) { n = 1; }\n\
         #[test]\n#[should_panic]\nfn f(n: i64) { assert(n == 1); }",
    );
    assert!(err.contains("its parameters by value"), "{err}");
    assert!(
        err.contains("write a test without them for an input that panics"),
        "{err}"
    );
}

/// `#[should_panic]`, `#[ignore]`, `--exact`, `--skip`, `--ignored` and the
/// per-test timeout.
#[test]
fn test_attributes_and_selection() {
    let env = setup();
    let dir = scratch("test-attrs");
    let lib = new_package(&dir, "alib", true);
    let mut src = fs::read_to_string(lib.join("src/lib.nabi")).unwrap();
    src.push_str(
        "\n#[test]\n#[should_panic]\nfn any_panic() { panic(\"x\"); }\n\
         \n#[test]\n#[should_panic(expected = \"bad index\")]\nfn right_panic() { panic(\"a bad index here\"); }\n\
         \n#[test]\n#[should_panic(expected = \"bad index\")]\nfn wrong_panic() { panic(\"other\"); }\n\
         \n#[test]\n#[should_panic]\nfn no_panic() {}\n\
         \n#[test]\n#[ignore = \"needs the network\"]\nfn slow() { loop { } }\n",
    );
    put(lib.join("src/lib.nabi"), src).unwrap();
    let (code, out, err) = harness(&env, &lib, "test", &[]);
    assert_eq!(code, 1, "{out}\n{err}");
    for line in [
        "test any_panic ... ok",
        "test right_panic ... ok",
        "test wrong_panic ... FAILED",
        "test no_panic ... FAILED",
        "test slow ... ignored, needs the network",
        "does not contain `bad index`",
        "returned without panicking",
        "3 passed; 2 failed; 1 ignored; 0 filtered out",
    ] {
        assert!(out.contains(line), "{line}\n{out}");
    }
    // `--exact` takes the whole name; `--skip` leaves names out.
    let (code, out, _) = harness(&env, &lib, "test", &["--exact", "adds"]);
    assert_eq!(code, 0, "{out}");
    assert!(
        out.contains("1 passed; 0 failed; 0 ignored; 5 filtered out"),
        "{out}"
    );
    let (code, out, _) = harness(&env, &lib, "test", &["--skip", "wrong", "--skip=no_"]);
    assert_eq!(code, 0, "{out}");
    assert!(
        out.contains("3 passed; 0 failed; 1 ignored; 2 filtered out"),
        "{out}"
    );
    // An ignored test runs on request, under the timeout.
    let (code, out, _) = harness(
        &env,
        &lib,
        "test",
        &["--ignored", "--timeout=1", "--format=json"],
    );
    assert_eq!(code, 1, "{out}");
    let recs = records(&out);
    assert_eq!(recs[0].get("name").as_str(), Some("slow"), "{out}");
    assert_eq!(recs[0].get("result").as_str(), Some("timeout"), "{out}");
    let (_, out, _) = harness(&env, &lib, "test", &["--list"]);
    assert!(out.contains("slow (ignored)\n"), "{out}");

    // The attributes go with `#[test]`, in their one form.
    put(
        lib.join("src/lib.nabi"),
        "#[ignore]\nfn a() {}\n\n#[test]\n#[should_panic(\"x\")]\nfn b() {}\n",
    )
    .unwrap();
    let (code, _, err) = harness(&env, &lib, "test", &[]);
    assert_eq!(code, 1, "{err}");
    assert!(err.contains("write `#[test]` above `fn a` too"), "{err}");
    assert!(
        err.contains("`#[should_panic(expected = \"text\")]`"),
        "{err}"
    );
}

/// Doc tests: the `nabi` code blocks of the library's docs and README.md,
/// built on the library, with their fence words.
#[test]
fn doc_tests() {
    let env = setup();
    let dir = scratch("doc-tests");
    let lib = new_package(&dir, "dlib", true);
    let src = "//! ```nabi\n//! assert(dlib::add(1, 2) == 3);\n//! ```\n\n\
               /// Adds.\n///\n/// ```nabi\n/// use dlib::add;\n/// # let base = 10;\n/// assert(add(base, 2) == 12); let _f = boom;\n/// ```\n\
               ///\n/// ```text\n/// not code\n/// ```\n\
               ///\n/// ```nabi,should_panic\n/// dlib::boom();\n/// ```\n\
               ///\n/// ```nabi norun\n/// loop { }\n/// ```\n\
               ///\n/// ```nabi,compile_fail,E0040\n/// let x: i32 = \"no\";\n/// ```\n\
               ///\n/// ```nabi,ignore\n/// not code either\n/// ```\n\
               pub fn add(a: i32, b: i32) -> i32 { a + b }\n\n\
               pub fn boom() { panic(\"boom\"); }\n";
    put(lib.join("src/lib.nabi"), src).unwrap();
    put(
        lib.join("README.md"),
        "# dlib\n\n```nabi\nprintln(dlib::add(40, 2));\n```\n",
    )
    .unwrap();
    let (code, out, err) = harness(&env, &lib, "test", &["--doc"]);
    assert_eq!(code, 0, "{out}\n{err}");
    for line in [
        "test doc src/lib.nabi:1 ... ok",
        "test doc src/lib.nabi:7 (add) ... ok",
        "test doc src/lib.nabi:17 (add) ... ok",
        "test doc src/lib.nabi:21 (add) ... ok",
        "test doc src/lib.nabi:25 (add) ... ok",
        "test doc src/lib.nabi:29 (add) ... ignored",
        "test doc README.md:3 ... ok",
        "6 passed; 0 failed; 1 ignored",
    ] {
        assert!(out.contains(line), "{line}\n{out}");
    }
    // Filters and `--list` see doc cases; `--no-doc` drops them.
    let (_, out, _) = harness(&env, &lib, "test", &["--doc", "--list", "README"]);
    assert_eq!(out, "doc README.md:3\n");
    let (code, out, _) = harness(&env, &lib, "test", &["--no-doc"]);
    assert_eq!(code, 0, "{out}");
    assert!(!out.contains("doc "), "{out}");

    // A failing block, and one that builds against its `compile_fail`.
    let bad = src
        .replace("dlib::boom();\n/// ```", "dlib::add(1, 1);\n/// ```")
        .replace("let x: i32 = \"no\";", "let x: i32 = 1;");
    put(lib.join("src/lib.nabi"), bad).unwrap();
    let (code, out, _) = harness(&env, &lib, "test", &["--doc"]);
    assert_eq!(code, 1, "{out}");
    assert!(
        out.contains("test doc src/lib.nabi:17 (add) ... FAILED"),
        "{out}"
    );
    assert!(
        out.contains("a `compile_fail` doc block built without errors"),
        "{out}"
    );

    // A block that does not build fails at its own line; the others run.
    put(
        lib.join("src/lib.nabi"),
        "/// ```nabi\n/// let y: i32 = \"bad\";\n/// ```\n///\n/// ```nabi\n/// assert(dlib::f() == 1);\n/// ```\n\
         pub fn f() -> i32 { 1 }\n",
    )
    .unwrap();
    let (code, out, _) = harness(&env, &lib, "test", &["--doc"]);
    assert_eq!(code, 1, "{out}");
    assert!(
        out.contains("test doc src/lib.nabi:1 (f) ... FAILED"),
        "{out}"
    );
    assert!(out.contains("test doc src/lib.nabi:5 (f) ... ok"), "{out}");
    assert!(out.contains("the doc block does not build"), "{out}");
    assert!(out.contains("lib-1.nabi:2:"), "{out}");
}
