// On wasm: `library.rs` in OUT_DIR lists the library sources the module
// carries (`(path under library/, text)`), and the stack is sized for
// the parser and the checks (no threads to give them their own).

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

/// The library tiers a check loads.
const TIERS: [&str; 3] = ["bare", "core", "std"];

/// The module's stack: deep nesting recurses far.
const STACK: u32 = 32 << 20;

fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<PathBuf> = rd.flatten().map(|e| e.path()).collect();
    entries.sort();
    for p in entries {
        if p.is_dir() {
            walk(&p, out);
        } else if p.extension().is_some_and(|x| x == "nabi") {
            out.push(p);
        }
    }
}

fn main() {
    let wasm =
        std::env::var("CARGO_CFG_TARGET_FAMILY").is_ok_and(|f| f.split(',').any(|f| f == "wasm"));
    let manifest = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let library = manifest.join("../../library").canonicalize().unwrap();
    let mut files = Vec::new();
    if wasm {
        println!("cargo:rustc-link-arg=-zstack-size={STACK}");
        for t in TIERS {
            let src = library.join(t).join("src");
            println!("cargo:rerun-if-changed={}", src.display());
            walk(&src, &mut files);
        }
    }
    let mut code = String::from("pub(crate) static FILES: &[(&str, &str)] = &[\n");
    for f in &files {
        let rel = f.strip_prefix(&library).unwrap();
        let rel = rel.to_str().unwrap().replace('\\', "/");
        let _ = writeln!(
            code,
            "    ({rel:?}, include_str!({:?})),",
            f.display().to_string()
        );
    }
    code.push_str("];\n");
    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap()).join("library.rs");
    std::fs::write(out, code).unwrap();
    println!("cargo:rerun-if-changed=build.rs");
}
