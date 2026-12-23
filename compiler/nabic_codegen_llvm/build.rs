//! Find the static LLVM of `llvm-version` and link it: `NABI_LLVM_PREFIX`,
//! else `<target dir>/llvm/<version>` as `scripts/dist/llvm.sh` builds it.
//! Without one, `cfg(llvm)` stays off and the binary is a stub.

use std::path::{Path, PathBuf};
use std::process::Command;

/// What the component uses of LLVM (`llvm-config --libs`).
const COMPONENTS: &[&str] = &[
    "core",
    "passes",
    "target",
    "x86",
    "aarch64",
    "arm",
    "riscv",
    "powerpc",
    "systemz",
    "webassembly",
];

fn main() {
    println!("cargo::rustc-check-cfg=cfg(llvm)");
    println!("cargo::rerun-if-env-changed=NABI_LLVM_PREFIX");
    println!("cargo::rerun-if-env-changed=CARGO_TARGET_DIR");
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let pin = root.join("llvm-version");
    println!("cargo::rerun-if-changed={}", pin.display());
    let text = std::fs::read_to_string(&pin).expect("llvm-version");
    let version = text
        .lines()
        .find(|l| !l.starts_with('#') && !l.trim().is_empty())
        .and_then(|l| l.split_whitespace().next())
        .expect("a version in llvm-version")
        .to_owned();
    let (prefix, asked) = match std::env::var_os("NABI_LLVM_PREFIX") {
        Some(p) if !p.is_empty() => (PathBuf::from(p), true),
        _ => {
            let target = std::env::var_os("CARGO_TARGET_DIR")
                .map_or_else(|| root.join("target"), PathBuf::from);
            (target.join("llvm").join(&version), false)
        }
    };
    println!(
        "cargo::rerun-if-changed={}",
        prefix.join("nabi-llvm-key").display()
    );
    let config = prefix.join("bin").join(if cfg!(windows) {
        "llvm-config.exe"
    } else {
        "llvm-config"
    });
    let run = |args: &[&str]| -> Option<String> {
        let o = Command::new(&config).args(args).output().ok()?;
        o.status
            .success()
            .then(|| String::from_utf8_lossy(&o.stdout).trim().to_owned())
    };
    let Some(found) = run(&["--version"]) else {
        assert!(
            !asked,
            "NABI_LLVM_PREFIX={}: no llvm-config there runs (scripts/dist/llvm.sh builds one)",
            prefix.display()
        );
        println!(
            "cargo::warning=no LLVM at {}: nabic-codegen-llvm is a stub (scripts/dist/llvm.sh builds one)",
            prefix.display()
        );
        return;
    };
    assert!(
        found == version,
        "{}: LLVM {found}, llvm-version pins {version}",
        prefix.display()
    );
    let mut libs = vec!["--link-static", "--libs"];
    libs.extend(COMPONENTS);
    let libdir = run(&["--link-static", "--libdir"]).expect("llvm-config --libdir");
    println!("cargo::rustc-link-search=native={libdir}");
    for lib in run(&libs).expect("llvm-config --libs").split_whitespace() {
        println!("cargo::rustc-link-lib=static={}", name(lib));
    }
    let system = run(&["--link-static", "--system-libs"]).unwrap_or_default();
    for lib in system.split_whitespace() {
        println!("cargo::rustc-link-lib={}", name(lib));
    }
    cxx();
    println!("cargo::rustc-cfg=llvm");
}

/// A library of `llvm-config`'s output as rustc names it: `-lLLVMCore`,
/// `LLVMCore.lib`, `/path/libz.a`.
fn name(lib: &str) -> String {
    let lib = lib.strip_prefix("-l").unwrap_or(lib);
    let base = Path::new(lib)
        .file_name()
        .and_then(|f| f.to_str())
        .unwrap_or(lib);
    let base = base.strip_suffix(".lib").unwrap_or(base);
    let base = base
        .strip_suffix(".a")
        .map_or(base, |b| b.strip_prefix("lib").unwrap_or(b));
    base.to_owned()
}

/// The C++ library LLVM needs: the system's libc++ on Apple and FreeBSD;
/// on Linux libstdc++ linked in statically, so the component needs no
/// newer one than the host it runs on; MSVC's comes with the CRT.
fn cxx() {
    let os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let env = std::env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();
    match (os.as_str(), env.as_str()) {
        (_, "msvc") => {}
        ("macos" | "ios" | "freebsd", _) => println!("cargo::rustc-link-lib=c++"),
        _ => {
            let cxx = std::env::var("CXX").unwrap_or_else(|_| "c++".to_owned());
            let a = Command::new(cxx)
                .arg("-print-file-name=libstdc++.a")
                .output()
                .ok()
                .map(|o| PathBuf::from(String::from_utf8_lossy(&o.stdout).trim()));
            match a.filter(|p| p.is_absolute() && p.is_file()) {
                Some(p) => {
                    let dir = p.parent().expect("a directory");
                    println!("cargo::rustc-link-search=native={}", dir.display());
                    println!("cargo::rustc-link-lib=static=stdc++");
                }
                None => println!("cargo::rustc-link-lib=stdc++"),
            }
        }
    }
}
