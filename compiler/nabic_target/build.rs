// `NABI_TARGET_HOST`: the target this crate is built for, the default
// `--target`. Built for wasm32-wasip1 (the language server in the
// browser), which is no built-in target: the browser's,
// wasm32-unknown-unknown.

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    let target = std::env::var("TARGET").unwrap_or_default();
    let host = match target.as_str() {
        "wasm32-wasip1" => "wasm32-unknown-unknown",
        t => t,
    };
    println!("cargo:rustc-env=NABI_TARGET_HOST={host}");
}
