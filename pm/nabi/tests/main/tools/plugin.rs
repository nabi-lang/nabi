//! `plugin: true` dependencies: built as plugins beside the program and
//! beside its test harness, quietly under `-q`.

#[allow(clippy::wildcard_imports)]
use crate::tools::*;

const MAIN: &str = r#"use std::plugin;

fn open() throws -> plugin::Plugin {
    try plugin::load(plugin::beside("greet"))
}

fn main() throws {
    let p = try open();
    println(try p.get::<fn(str) -> str>("greet::hello")("run"));
}

#[test]
fn loads_beside_the_harness() throws {
    let p = try open();
    let hi = try p.get::<fn(str) -> str>("greet::hello")("test");
    if hi != "hello test" {
        panic(hi);
    }
}
"#;

#[test]
fn plugin_dependency_beside_program_and_harness() {
    if !nabild::links_plugin(nabic_target::TargetSpec::host()) {
        return;
    }
    let env = setup();
    let dir = scratch("plugin-dep");
    put(
        dir.join("greet/src/lib.nabi"),
        "pub fn hello(who: str) -> str { f\"hello {who}\" }\n",
    )
    .unwrap();
    put(
        dir.join("greet/nabi.nabion"),
        "Package { name: \"greet\", lib: { kind: \"plugin\" } }\n",
    )
    .unwrap();
    let app = dir.join("app");
    put(
        app.join("nabi.nabion"),
        "Package { name: \"app\", deps: { \"greet\": Dep::path(\"../greet\", plugin: true) } }\n",
    )
    .unwrap();
    put(app.join("src/main.nabi"), MAIN).unwrap();
    let out = nabi_in(Some(&env), &app, &["run", "-q"]);
    assert_exit(&out, 0);
    assert_eq!(text(&out.stdout), "hello run\n");
    assert_eq!(text(&out.stderr), "", "-q holds for the plugin's build");
    let out = nabi_in(Some(&env), &app, &["test"]);
    assert_exit(&out, 0);
    assert!(
        text(&out.stdout).contains("loads_beside_the_harness ... ok"),
        "{}",
        text(&out.stdout)
    );
}
