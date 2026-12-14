//! `Dep::system`, `Dep::framework`, `lib: { kind: "cdylib" }`, `c` and `js`.

#[allow(clippy::wildcard_imports)]
use crate::*;

/// zlib and sqlite3 found where the machine has them (pkg-config `.pc`
/// files, a Homebrew keg, the macOS SDK), linked and called; a build
/// without them says how to install them.
#[cfg(unix)]
#[test]
fn system_libraries_link() {
    let root = scratch("system");
    let home = root.join("home");
    let app = root.join("app");
    write(
        &app.join("nabi.nabion"),
        "Package {\n    name: \"app\",\n    version: \"0.1.0\",\n    native: {\n        \
         \"z\": Dep::system(pkg_config: \"zlib\", brew: \"zlib\", apt: \"zlib1g-dev\"),\n        \
         \"sqlite3\": Dep::system(brew: \"sqlite\", apt: \"libsqlite3-dev\"),\n    },\n}\n",
    );
    write(
        &app.join("src/main.nabi"),
        "extern \"C\" {\n    fn crc32(crc: u64, buf: str, len: u32) -> u64;\n    \
         fn sqlite3_libversion_number() -> i32;\n}\n\n\
         fn main() {\n    let c = unsafe { crc32(0, \"abc\", 3) };\n    \
         let v = unsafe { sqlite3_libversion_number() };\n    println(f\"{c} {v >= 3000000}\");\n}\n",
    );
    let out = nabi(&home, &app, &["run", "-q"]);
    if text(&out.stderr).contains("not found for") {
        eprintln!("skipped: {}", text(&out.stderr));
        return;
    }
    assert_eq!(ok(&out), "891568578 true\n");

    write(
        &app.join("nabi.nabion"),
        "Package {\n    name: \"app\",\n    native: { \"nope\": Dep::system(pkg_config: \
         \"nabi-no-such-lib\", apt: \"libnope-dev\", brew: \"nope\") },\n}\n",
    );
    let out = nabi(&home, &app, &["build", "-q"]);
    fails(
        &out,
        "system library `nope` (pkg-config `nabi-no-such-lib`) not found for",
    );
    fails(
        &out,
        if cfg!(target_os = "macos") {
            "`brew install nope`"
        } else {
            "`sudo apt install libnope-dev`"
        },
    );
}

/// `#[link(.., kind = "framework")]` and `Dep::framework()`: plain C
/// calls into CoreFoundation and Foundation.
#[cfg(target_os = "macos")]
#[test]
fn frameworks_link() {
    let root = scratch("frameworks");
    let home = root.join("home");
    let app = root.join("app");
    write(
        &app.join("nabi.nabion"),
        "Package {\n    name: \"app\",\n    native: { \"Foundation\": Dep::framework() },\n}\n",
    );
    write(
        &app.join("src/main.nabi"),
        "#[link(name = \"CoreFoundation\", kind = \"framework\")]\nextern \"C\" {\n    \
         fn CFStringCreateWithCString(alloc: usize, s: str, encoding: u32) -> usize;\n    \
         fn CFStringGetLength(s: usize) -> isize;\n    fn CFRelease(p: usize);\n}\n\n\
         extern \"C\" {\n    fn NSPageSize() -> usize;\n}\n\n\
         fn main() {\n    let s = unsafe { CFStringCreateWithCString(0, \"hello, nabi\", 0x0800_0100) };\n    \
         let n = unsafe { CFStringGetLength(s) };\n    unsafe { CFRelease(s) };\n    \
         let page = unsafe { NSPageSize() };\n    println(f\"{n} {page > 0}\");\n}\n",
    );
    assert_eq!(ok(&nabi(&home, &app, &["run", "-q"])), "11 true\n");
}

/// `lib: { kind: "cdylib" }`: `nabi build` makes the shared library at
/// the package's version, and its header.
#[cfg(unix)]
#[test]
fn cdylib_from_the_manifest() {
    let host = nabic_target::TargetSpec::host();
    if !nabild::links_shared(host) {
        return;
    }
    let root = scratch("cdylibkind");
    let home = root.join("home");
    let geo = root.join("geo");
    write(
        &geo.join("nabi.nabion"),
        "Package {\n    name: \"geo\",\n    version: \"1.2.0\",\n    lib: { kind: \"cdylib\" },\n}\n",
    );
    write(
        &geo.join("src/lib.nabi"),
        "#[export_name(\"geo_add\")]\npub extern \"C\" fn add(a: i64, b: i64) -> i64 { a + b }\n",
    );
    ok(&nabi(&home, &geo, &["build", "-q"]));
    let dir = geo.join("target/debug");
    let h = read(&dir.join("include/geo.h"));
    assert!(h.contains("int64_t geo_add(int64_t a, int64_t b);"), "{h}");
    if cfg!(target_os = "macos") {
        assert!(dir.join("libgeo.dylib").is_file());
    } else {
        assert!(dir.join("libgeo.so").is_file());
        assert!(dir.join("libgeo.so.1").is_file());
    }

    write(
        &geo.join("nabi.nabion"),
        "Package {\n    name: \"geo\",\n    lib: { kind: \"shared\" },\n}\n",
    );
    fails(
        &nabi(&home, &geo, &["build", "-q"]),
        "there is no library kind `shared`; write \"nabi\" (the default), \"cdylib\"",
    );
}

/// `c: { sources }`: nabicc compiles them, the package links them, and
/// a changed source builds again.
#[test]
fn c_sources() {
    let root = scratch("csources");
    let home = root.join("home");
    let app = root.join("app");
    write(
        &app.join("nabi.nabion"),
        "Package {\n    name: \"app\",\n    c: { sources: [\"c/add.c\"], define: { \"K\": \"2\" }, \
         std: \"c17\" },\n}\n",
    );
    write(&app.join("c/add.c"), "int add_k(int a) { return a + K; }\n");
    write(
        &app.join("src/main.nabi"),
        "extern \"C\" {\n    fn add_k(a: i32) -> i32;\n}\n\nfn main() {\n    \
         let r = unsafe { add_k(40) };\n    println(f\"{r}\");\n}\n",
    );
    assert_eq!(ok(&nabi(&home, &app, &["run", "-q"])), "42\n");
    // A changed source compiles again; nabic relinks.
    write(
        &app.join("c/add.c"),
        "int add_k(int a) { return a + K + 1; }\n",
    );
    assert_eq!(ok(&nabi(&home, &app, &["run", "-q"])), "43\n");
    // `-v` shows the nabicc command, or that the objects are fresh.
    let out = nabi(&home, &app, &["build", "-v"]);
    ok(&out);
    let err = text(&out.stderr);
    assert!(err.contains("Fresh 1 C source(s) of app"), "{err}");
    write(&app.join("c/add.c"), "int add_k(int a) { return a + K; }\n");
    let out = nabi(&home, &app, &["build", "-v"]);
    ok(&out);
    let err = text(&out.stderr);
    let run = err
        .lines()
        .find(|l| l.trim_start().starts_with("Running `") && l.contains("add.c"))
        .unwrap_or_else(|| panic!("{err}"));
    for want in [
        "nabicc",
        " -c ",
        "--target=",
        " -O0 ",
        " -DK=2 ",
        " -std=c17 ",
        " -o ",
    ] {
        assert!(run.contains(want), "{want}: {run}");
    }
    write(
        &app.join("nabi.nabion"),
        "Package {\n    name: \"app\",\n    c: { sources: [\"c/add.c\"], flags: [\"-Xclang\"] },\n}\n",
    );
    fails(
        &nabi(&home, &app, &["build", "-q"]),
        "`-Xclang` is not a flag `c.flags` takes",
    );
}

/// `js: { modules }`: a JS-hosted wasm32 build copies a dependency's
/// glue beside the program with its index, and `nabi.mjs` registers it
/// for the package's `wasm_import_module` externs: handles in, a string
/// from linear memory, a call back into an export.
#[test]
fn js_glue_modules() {
    let root = scratch("jsglue");
    let home = root.join("home");
    let app = root.join("app");
    let canvas = root.join("canvas");
    write(
        &canvas.join("nabi.nabion"),
        "Package {\n    name: \"canvas\",\n    version: \"0.1.0\",\n    \
         js: { modules: [\"js/canvas.mjs\"] },\n}\n",
    );
    write(
        &canvas.join("src/lib.nabi"),
        "#[link(wasm_import_module = \"canvas\")]\nextern \"C\" {\n    \
         fn make(w: u32, h: u32) -> u32;\n    fn area(c: u32) -> u32;\n    \
         fn title(c: u32, s: str, n: usize);\n    fn drop(c: u32);\n}\n\n\
         pub fn demo() {\n    let c = unsafe { make(3, 4) };\n    let s = \"hello\";\n    \
         unsafe { title(c, s, s.len()) };\n    println(f\"area {unsafe { area(c) }}\");\n    \
         unsafe { drop(c) };\n    println(f\"again {unsafe { make(1, 1) }}\");\n}\n",
    );
    write(
        &canvas.join("js/canvas.mjs"),
        "export default function (nabi) {\n  const canvases = nabi.handles();\n  return {\n    \
         make: (w, h) => canvases.add({ w, h }),\n    area(c) {\n      \
         const { w, h } = canvases.get(c);\n      nabi.exports.on_area(w * h);\n      \
         return w * h;\n    },\n    \
         title: (c, p, n) => console.log(`title ${nabi.string(p, n)} on ${c}`),\n    \
         drop: (c) => canvases.drop(c),\n  };\n}\n",
    );
    write(
        &app.join("nabi.nabion"),
        "Package {\n    name: \"app\",\n    deps: { \"canvas\": Dep::path(\"../canvas\") },\n}\n",
    );
    write(
        &app.join("src/main.nabi"),
        "#[export_name(\"on_area\")]\nextern \"C\" fn on_area(a: u32) {\n    \
         println(f\"callback {a}\");\n}\n\nfn main() {\n    canvas::demo();\n}\n",
    );
    let wasm = ["--target", "wasm32-unknown-unknown"];
    let host = Path::new(NABI)
        .parent()
        .unwrap()
        .join("../lib/nabi/targets/wasm32-unknown-unknown");
    if host.is_dir() {
        ok(&nabi(&home, &app, &[&["build", "-q"][..], &wasm].concat()));
        let out = app.join("target/wasm32-unknown-unknown/debug");
        assert_eq!(
            read(&out.join("app.glue.mjs")),
            "// The JS glue of app.wasm, for nabi.mjs: `load(wasm, { glue })`.\n\
             import * as m0 from \"./js/canvas.mjs\";\nexport default { \"canvas\": m0 };\n"
        );
        assert_eq!(
            read(&out.join("js/canvas.mjs")),
            read(&canvas.join("js/canvas.mjs"))
        );
        if Command::new("node").arg("--version").output().is_ok() {
            assert_eq!(
                ok(&nabi(&home, &app, &[&["run", "-q"][..], &wasm].concat())),
                "title hello on 1\ncallback 12\narea 12\nagain 1\n"
            );
        } else {
            eprintln!("skipped running: no node");
        }
    } else {
        eprintln!("skipped building: no {} (targets/build.sh)", host.display());
    }
    // One package per import module name; the files must be there.
    write(
        &app.join("nabi.nabion"),
        "Package {\n    name: \"app\",\n    deps: { \"canvas\": Dep::path(\"../canvas\") },\n    \
         js: { modules: [\"web/canvas.mjs\"] },\n}\n",
    );
    fails(
        &nabi(&home, &app, &[&["build", "-q"][..], &wasm].concat()),
        "package `app` names the JS module `web/canvas.mjs` in `js.modules`",
    );
    write(&app.join("web/canvas.mjs"), "export function make() {}\n");
    fails(
        &nabi(&home, &app, &[&["build", "-q"][..], &wasm].concat()),
        "packages `app` and `canvas` both ship the JS import module `canvas`",
    );
}

/// A dependency's `#[export_name]` function: the program has it once,
/// under its name, though it compiles its own copy of the dependency's
/// code (a link error on every target before). On wasm32 it is an
/// export JS can call.
#[test]
fn dependency_export_name() {
    let root = scratch("depexport");
    let home = root.join("home");
    let app = root.join("app");
    let dep = root.join("dep");
    write(
        &dep.join("nabi.nabion"),
        "Package {\n    name: \"dep\",\n    version: \"0.1.0\",\n}\n",
    );
    write(
        &dep.join("src/lib.nabi"),
        "#[export_name(\"dep_next\")]\nextern \"C\" fn next(x: u32) -> u32 { x + 1 }\n\n\
         pub fn twice(x: u32) -> u32 { next(next(x)) }\n",
    );
    write(
        &app.join("nabi.nabion"),
        "Package {\n    name: \"app\",\n    deps: { \"dep\": Dep::path(\"../dep\") },\n}\n",
    );
    write(
        &app.join("src/main.nabi"),
        "extern \"C\" { fn dep_next(x: u32) -> u32; }\n\n\
         fn main() {\n    println(f\"{dep::twice(1)} {unsafe { dep_next(5) }}\");\n}\n",
    );
    assert_eq!(ok(&nabi(&home, &app, &["run", "-q"])), "3 6\n");
    let host = Path::new(NABI)
        .parent()
        .unwrap()
        .join("../lib/nabi/targets/wasm32-unknown-unknown");
    if !host.is_dir() {
        eprintln!("skipped wasm32: no {} (targets/build.sh)", host.display());
        return;
    }
    let wasm = ["--target", "wasm32-unknown-unknown"];
    ok(&nabi(&home, &app, &[&["build", "-q"][..], &wasm].concat()));
    let module = app.join("target/wasm32-unknown-unknown/debug/app.wasm");
    if Command::new("node").arg("--version").output().is_err() {
        eprintln!("skipped running: no node");
        return;
    }
    assert_eq!(
        ok(&nabi(&home, &app, &[&["run", "-q"][..], &wasm].concat())),
        "3 6\n"
    );
    let out = Command::new("node")
        .arg("-e")
        .arg(
            "const m = new WebAssembly.Module(require('fs').readFileSync(process.argv[1]));\
             console.log(WebAssembly.Module.exports(m).filter((e) => e.name === 'dep_next').length);",
        )
        .arg(&module)
        .output()
        .unwrap();
    assert_eq!(text(&out.stdout), "1\n", "{}", text(&out.stderr));
}

/// `target:` on `c` blocks and `native` entries: a build takes the ones
/// its target matches; the others are never compiled or looked for.
#[test]
fn c_and_native_per_target() {
    let root = scratch("ctarget");
    let home = root.join("home");
    let app = root.join("app");
    let host = env!("NABI_HOST");
    let never = "cfg(target_pointer_width = \\\"16\\\")";
    let manifest = |extra: &str| {
        format!(
            "Package {{\n    name: \"app\",\n    native: {{ \"nope\": Dep::system(pkg_config: \
             \"nabi-no-such-lib\", target: \"{never}\") }},\n    c: [\n        {{ sources: \
             [\"c/add.c\"] }},\n        {{ define: {{ \"K\": \"2\" }}, target: \"{host}\" }},\n        \
             {{ sources: [\"c/missing.c\"], target: \"{never}\" }},\n{extra}    ],\n}}\n"
        )
    };
    write(&app.join("nabi.nabion"), &manifest(""));
    write(&app.join("c/add.c"), "int add_k(int a) { return a + K; }\n");
    write(
        &app.join("src/main.nabi"),
        "extern \"C\" {\n    fn add_k(a: i32) -> i32;\n}\n\nfn main() {\n    \
         let r = unsafe { add_k(40) };\n    println(f\"{r}\");\n}\n",
    );
    assert_eq!(ok(&nabi(&home, &app, &["run", "-q"])), "42\n");
    write(
        &app.join("nabi.nabion"),
        &manifest(&format!(
            "        {{ std: \"c11\", target: \"{host}\" }},\n        {{ std: \"c17\" }},\n"
        )),
    );
    fails(
        &nabi(&home, &app, &["build", "-q"]),
        "give `std` in one block",
    );
    // On the build's target, the library is looked for.
    write(
        &app.join("nabi.nabion"),
        &format!(
            "Package {{\n    name: \"app\",\n    native: {{ \"nope\": Dep::system(pkg_config: \
             \"nabi-no-such-lib\", target: \"{host}\") }},\n}}\n"
        ),
    );
    fails(
        &nabi(&home, &app, &["build", "-q"]),
        "system library `nope` (pkg-config `nabi-no-such-lib`) not found for",
    );
}

/// C calls through variadic function pointers, to nabicc's own variadic
/// function and to the C library's `snprintf`: `int`, `double` and
/// pointer extras arrive where a direct call puts them.
#[test]
fn c_variadic_fn_pointers() {
    let root = scratch("cvaptr");
    let home = root.join("home");
    let app = root.join("app");
    write(
        &app.join("nabi.nabion"),
        "Package {\n    name: \"app\",\n    c: { sources: [\"c/va.c\"] },\n}\n",
    );
    let src = r#"#include <stdarg.h>
#include <stdio.h>
#include <string.h>
typedef void (*anyfn)(void);
static int sum(int n, ...) {
    va_list ap;
    va_start(ap, n);
    int i = va_arg(ap, int);
    double d = va_arg(ap, double);
    const char *s = va_arg(ap, const char *);
    va_end(ap);
    return n + i + (int)(d * 2) + (int)strlen(s);
}
static anyfn tbl[] = { (anyfn)snprintf, (anyfn)sum };
int va_ptr(void) {
    int (*pf)(char *, size_t, const char *, ...) =
        (int (*)(char *, size_t, const char *, ...))tbl[0];
    char buf[32];
    pf(buf, sizeof buf, "%d %.1f %s", 7, 2.5, "ok");
    int (*f)(int, ...) = (int (*)(int, ...))tbl[1];
    return f(1, 7, 2.5, "abc") * 10 + (strcmp(buf, "7 2.5 ok") == 0);
}
"#;
    write(&app.join("c/va.c"), src);
    write(
        &app.join("src/main.nabi"),
        "extern \"C\" {\n    fn va_ptr() -> i32;\n}\n\nfn main() {\n    \
         println(f\"{unsafe { va_ptr() }}\");\n}\n",
    );
    for opt in [&["run", "-q"][..], &["run", "-q", "--release"]] {
        assert_eq!(ok(&nabi(&home, &app, opt)), "161\n", "{opt:?}");
    }
}

/// A cdylib whose C reads a thread-local it declares `extern` (defined
/// by clang's object beside it), `dlopen`ed and called from two
/// threads: each sees its own value. On Android the library reaches it
/// through the loader (`dlopen` refuses initial exec there); a program
/// with the same C linked in takes the relaxed form. With
/// `NABI_TEST_TARGET`, the program runs under `NABI_TEST_RUNNER`.
#[cfg(unix)]
#[test]
fn cdylib_c_thread_local() {
    let target = crate::tools::test_target();
    let t = nabic_target::TargetSpec::resolve_any(target.as_deref()).unwrap();
    if t.object_format != nabic_target::ObjectFormat::Elf || !nabild::links_shared(&t) {
        return;
    }
    let root = scratch("cdylibtls");
    let home = root.join("home");
    let def = root.join("def");
    write(&def.join("def.c"), "__thread long tl_counter;\n");
    let mut cc = Command::new("clang");
    if target.is_some() {
        cc.arg(format!("--target={}", t.c_triple()));
    }
    let Ok(out) = cc
        .args(["-fPIC", "-c", "-o"])
        .arg(def.join("def.o"))
        .arg(def.join("def.c"))
        .output()
    else {
        eprintln!("skipped: no clang");
        return;
    };
    assert!(out.status.success(), "{}", text(&out.stderr));
    let ar = nabild::archive::write(
        nabild::archive::Kind::Gnu,
        &[("def.o".to_owned(), fs::read(def.join("def.o")).unwrap())],
    );
    fs::write(def.join("libtldef.a"), ar).unwrap();
    let bump = "extern _Thread_local long tl_counter;\n\n\
                long tl_bump(long by) { tl_counter += by; return tl_counter; }\n";
    let tl = root.join("tl");
    write(
        &tl.join("nabi.nabion"),
        "Package {\n    name: \"tl\",\n    lib: { kind: \"cdylib\" },\n    \
         c: { sources: [\"c/tl.c\"] },\n}\n",
    );
    write(&tl.join("c/tl.c"), bump);
    write(
        &tl.join("src/lib.nabi"),
        "#[link(\"tldef\")]\nextern \"C\" {\n    fn tl_bump(by: i64) -> i64;\n}\n\n\
         #[export_name(\"tl_add\")]\npub extern \"C\" fn add(by: i64) -> i64 { unsafe { tl_bump(by) } }\n",
    );
    let app = root.join("app");
    write(
        &app.join("nabi.nabion"),
        "Package {\n    name: \"app\",\n    c: { sources: [\"c/tl.c\"] },\n}\n",
    );
    write(&app.join("c/tl.c"), bump);
    let main = r#"use bare::ffi::Library;
use std::thread;

#[link("tldef")]
extern "C" {
    fn tl_bump(by: i64) -> i64;
}

fn add(by: i64) -> i64 {
    let at = try! std::env::current_exe();
    let so = (at.parent() ?? panic("no directory")).join("SO");
    let lib = try! Library::open(so.as_str());
    let f = try! unsafe { lib.symbol::<extern "C" fn(i64) -> i64>("tl_add") };
    unsafe { f(by) }
}

fn main() {
    let m = add(1);
    let h = thread::spawn(|| (add(5), add(5)));
    let (a, b) = try! h.join();
    println(f"dlopen main {m} {add(1)} thread {a} {b}");
    let m = unsafe { tl_bump(1) };
    let h = thread::spawn(|| (unsafe { tl_bump(5) }, unsafe { tl_bump(5) }));
    let (a, b) = try! h.join();
    println(f"linked main {m} {unsafe { tl_bump(1) }} thread {a} {b}");
}
"#;
    write(
        &app.join("src/main.nabi"),
        &main.replace("SO", &t.dylib("tl")),
    );
    let tflag: Vec<String> = target.iter().map(|t| format!("--target={t}")).collect();
    let build = |dir: &Path| {
        let mut args = vec!["build", "-q"];
        args.extend(tflag.iter().map(String::as_str));
        ok(&nabi_cmd(&home, dir, &args)
            .env("LIBRARY_PATH", &def)
            .output()
            .unwrap());
    };
    build(&tl);
    build(&app);
    let sub = target
        .as_deref()
        .map_or_else(|| "debug".to_owned(), |t| format!("{t}/debug"));
    let bin = app.join("target").join(&sub);
    fs::copy(
        tl.join("target").join(&sub).join(t.dylib("tl")),
        bin.join(t.dylib("tl")),
    )
    .unwrap();
    let exe = bin.join("app");
    let runner = std::env::var("NABI_TEST_RUNNER").unwrap_or_default();
    let words: Vec<&str> = runner.split_whitespace().collect();
    let out = match (target.is_some(), words.split_first()) {
        (true, Some((r, rest))) => Command::new(r).args(rest).arg(&exe).output(),
        _ => Command::new(&exe).output(),
    }
    .unwrap();
    assert_eq!(
        ok(&out),
        "dlopen main 1 2 thread 5 10\nlinked main 1 2 thread 5 10\n"
    );
}

/// C `__int128` across calls to and from clang's code, thread-locals the
/// C defines (each Nabi thread its own), variable length arrays and
/// `alloca`: the C checks itself and says which check failed. Skipped
/// without clang; on the host only.
#[cfg(unix)]
#[test]
fn c_int128_thread_local_vla() {
    if crate::tools::test_target().is_some() {
        return;
    }
    let root = scratch("cwide");
    let home = root.join("home");
    let def = root.join("def");
    write(&def.join("abi.c"), C_ABI);
    let Ok(out) = Command::new("clang")
        .args(["-O2", "-c", "-o"])
        .arg(def.join("abi.o"))
        .arg(def.join("abi.c"))
        .output()
    else {
        eprintln!("skipped: no clang");
        return;
    };
    assert!(out.status.success(), "{}", text(&out.stderr));
    let ar = nabild::archive::write(
        nabild::archive::Kind::Gnu,
        &[("abi.o".to_owned(), fs::read(def.join("abi.o")).unwrap())],
    );
    fs::write(def.join("libabi.a"), ar).unwrap();
    let app = root.join("app");
    write(
        &app.join("nabi.nabion"),
        "Package {\n    name: \"app\",\n    c: { sources: [\"c/w.c\"] },\n}\n",
    );
    write(&app.join("c/w.c"), C_WIDE);
    write(
        &app.join("src/main.nabi"),
        r#"use std::thread;

#[link("abi")]
extern "C" {
    fn c_check(one: i32) -> i32;
    fn tl_bump(by: i64) -> i64;
}

fn main() {
    let r = unsafe { c_check(1) };
    let m = unsafe { tl_bump(1) };
    let h = thread::spawn(|| (unsafe { tl_bump(5) }, unsafe { tl_bump(5) }));
    let (a, b) = try! h.join();
    println(f"check {r} main {m} {unsafe { tl_bump(1) }} thread {a} {b}");
}
"#,
    );
    for opt in [&["run", "-q"][..], &["run", "-q", "--release"]] {
        let out = nabi_cmd(&home, &app, opt)
            .env("LIBRARY_PATH", &def)
            .output()
            .unwrap();
        assert_eq!(
            ok(&out),
            "check 0 main 101001 102002 thread 105001 110002\n",
            "{opt:?}"
        );
    }
}

/// clang's side: `__int128` in registers, split past them, on the
/// stack, in a struct; and calls back.
#[cfg(unix)]
const C_ABI: &str = r"typedef __int128 i128;
i128 c_skew(long a, i128 b) { return b * 3 + a; }
i128 c_late(long a, long b, long c, long d, long e, long f, long g, i128 h) {
    return h - (a + b + c + d + e + f + g);
}
i128 c_stack(long a, long b, long c, long d, long e, long f, long g, long h, int i, i128 j,
             int k) {
    return j + i + k + a + h;
}
struct big { i128 x; long y; };
i128 c_struct(struct big s, i128 t) { return s.x + s.y + t; }
i128 n_skew(long a, i128 b);
i128 n_late(long a, long b, long c, long d, long e, long f, long g, i128 h);
i128 n_stack(long a, long b, long c, long d, long e, long f, long g, long h, int i, i128 j,
             int k);
i128 n_struct(struct big s, i128 t);
i128 c_calls(void) {
    i128 big = (i128)0x1234567 << 70;
    struct big s = { big, 5 };
    return n_skew(1, big) + n_late(1, 2, 3, 4, 5, 6, 7, big) +
           n_stack(1, 2, 3, 4, 5, 6, 7, 8, 9, big, 11) + n_struct(s, big);
}
_Thread_local long c_tls = 40;
";

/// nabicc's side. Expected values are clang's.
#[cfg(unix)]
const C_WIDE: &str = r#"#include <alloca.h>
#include <string.h>

typedef __int128 i128;
typedef unsigned __int128 u128;
#define U(h, l) (((u128)(h##ULL) << 64) | (l##ULL))

static int bad;
#define CHECK(n, c) do { if (!(c) && !bad) bad = (n); } while (0)

i128 c_skew(long a, i128 b);
i128 c_late(long a, long b, long c, long d, long e, long f, long g, i128 h);
i128 c_stack(long a, long b, long c, long d, long e, long f, long g, long h, int i, i128 j,
             int k);
struct big { i128 x; long y; };
i128 c_struct(struct big s, i128 t);
i128 c_calls(void);
extern _Thread_local long c_tls;

i128 n_skew(long a, i128 b) { return b * 3 + a; }
i128 n_late(long a, long b, long c, long d, long e, long f, long g, i128 h) {
    return h - (a + b + c + d + e + f + g);
}
i128 n_stack(long a, long b, long c, long d, long e, long f, long g, long h, int i, i128 j,
             int k) {
    return j + i + k + a + h;
}
i128 n_struct(struct big s, i128 t) { return s.x + s.y + t; }

_Thread_local long counter = 100;

long tl_bump(long by) {
    static __thread int n;
    n++;
    counter += by;
    return counter * 1000 + n;
}

static void wide(int one) {
    u128 a = U(0x0123456789abcdef, 0xfedcba9876543210);
    u128 b = (u128)one * 0xffffffffffffffffULL + 3;
    CHECK(1, a + b == U(0x0123456789abcdf0, 0xfedcba9876543212));
    CHECK(2, a - b == U(0x0123456789abcdee, 0xfedcba987654320e));
    CHECK(3, a * b == U(0x0123456789abcdef, 0xfdb97530eca86420));
    CHECK(4, a / b == 0x0123456789abcdefULL);
    CHECK(5, a % b == 0xfc962fc962fc9632ULL);
    CHECK(6, a >> 7 == U(0x0002468acf13579b, 0xdffdb97530eca864));
    i128 s = -(i128)a;
    CHECK(7, (u128)(s >> 100) == U(0xffffffffffffffff, 0xffffffffffedcba9));
    CHECK(8, (u128)(s / 12345) == U(0xfffff9f5ba0adf82, 0x4af1b1b9110e9ce5));
    CHECK(9, (u128)(s % 12345) == U(0xffffffffffffffff, 0xffffffffffffeef3));
    int n = one + 70;
    CHECK(10, a << n == U(0x6e5d4c3b2a190800, 0));
    CHECK(11, a < b == 0 && s < 0 && (i128)b > s);
    CHECK(12, (double)a == 1.5123660752041709e+36 && (double)s == -1.5123660752041709e+36);
    CHECK(13, (u128)1.5e38 == U(0x70d8f2fc87ca2800, 0));
    CHECK(14, (u128)(i128)-1.5e30 == U(0xffffffed113d14c7, 0x9651000000000000));
    char buf[48];
    int k = 0;
    u128 v = ~(u128)0 * one;
    do {
        buf[k++] = (char)('0' + (int)(v % 10));
        v /= 10;
    } while (v);
    for (int i = 0; i < k / 2; i++) {
        char t = buf[i];
        buf[i] = buf[k - 1 - i];
        buf[k - 1 - i] = t;
    }
    buf[k] = 0;
    CHECK(15, strcmp(buf, "340282366920938463463374607431768211455") == 0);
}

static void abi(void) {
    i128 big = (i128)0x1234567 << 70;
    struct big s = { big, 5 };
    CHECK(20, (u128)c_skew(1, big) == U(0xda740d40, 1));
    CHECK(21, (u128)c_late(1, 2, 3, 4, 5, 6, 7, big) == U(0x48d159bf, 0xffffffffffffffe4));
    CHECK(22, (u128)c_stack(1, 2, 3, 4, 5, 6, 7, 8, 9, big, 11) == U(0x48d159c0, 0x1d));
    CHECK(23, (u128)c_struct(s, big) == U(0x91a2b380, 5));
    CHECK(24, (u128)c_calls() == U(0x1fdb97440, 7));
    CHECK(25, c_tls == 40);
}

static long rows(int n, int m) {
    int a[n][m];
    long sum = 0;
    for (int i = 0; i < n; i++)
        for (int j = 0; j < m; j++)
            a[i][j] = i * 100 + j;
    for (int i = 0; i < n; i++)
        for (int j = 0; j < m; j++)
            sum += a[i][j];
    CHECK(30, sizeof a == (unsigned long)n * m * sizeof(int) && sizeof a[0] == m * sizeof(int));
    return sum;
}

static int jumps(int n) {
    int count = 0;
again:;
    {
        int v[n + count];
        v[n + count - 1] = count;
        if (++count < 50) goto again;
    }
    return count;
}

static int stacked(void) {
    int s = 0;
    for (int i = 1; i < 100; i++) {
        int *q = alloca(i * sizeof *q);
        q[i - 1] = i;
        s += q[i - 1];
        if (((unsigned long)q & 15) != 0) return -1;
    }
    return s;
}

static void arrays(int one) {
    CHECK(31, rows(3 + one, 5) == 3040);
    CHECK(32, jumps(8) == 50);
    CHECK(33, stacked() == 4950);
    double d[one + 3][3];
    CHECK(34, sizeof d / sizeof d[0] == 4);
}

int c_check(int one) {
    wide(one);
    abi();
    arrays(one);
    return bad;
}
"#;
