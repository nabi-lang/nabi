//! `nabi bindgen`: Nabi declarations of a C header.

use nabic::{Args, fail, usage_error};
use nabic_core::term;
use nabic_interface::TargetSpec;
use nabicc_bindgen::merge;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// `nabi bindgen <header>`: one block per symbol; with `--target a,b`,
/// the targets' bindings merged into one file under `#[cfg(..)]`.
pub(crate) fn cmd_bindgen(a: &Args) {
    let header = match a.positional.as_slice() {
        [h] if !a.bind_merge => h.as_str(),
        [_, ..] if a.bind_merge => "",
        _ => usage_error(
            "usage: nabi bindgen <header> [-x objective-c] [--target <t>[,<t>...]] [-o <file>] \
             [-- <C compiler args>], or nabi bindgen --merge <file>... [-o <file>] \
             [--c-shim <file>]",
        ),
    };
    let names: Vec<&str> = a
        .target
        .as_deref()
        .filter(|t| t.contains(','))
        .map_or_else(Vec::new, |t| t.split(',').map(str::trim).collect());
    let (out, shim) = if a.bind_merge {
        merge_files(a)
    } else if names.is_empty() {
        bind(a, header, a.spec())
    } else {
        merged(a, header, &names)
    };
    if let Some(p) = &a.c_shim {
        std::fs::write(p, shim).unwrap_or_else(|e| fail(&format!("{}: {e}", p.display())));
    }
    match &a.output {
        Some(p) => {
            std::fs::write(p, &out).unwrap_or_else(|e| fail(&format!("{}: {e}", p.display())));
        }
        None => print!("{out}"),
    }
    if !a.quiet
        && let Some(s) = skipped(&out)
    {
        term::note(&format!("skipped {s}: the `// skipped` comments say why"));
    }
}

/// `--merge`: the files of single-target runs, bindings to `-o` and C
/// wrappers (`.c`) to `--c-shim`.
fn merge_files(a: &Args) -> (String, String) {
    if a.target.is_some() {
        usage_error(
            "`--merge` takes the targets from the files' first lines: leave out `--target`",
        );
    }
    let mut sets: [(Vec<TargetSpec>, Vec<String>); 2] = Default::default();
    for p in &a.positional {
        let text = std::fs::read_to_string(p).unwrap_or_else(|e| fail(&format!("{p}: {e}")));
        let Some(name) = merge::target_of(&text) else {
            fail(&format!(
                "{p}: not the output of `nabi bindgen` for one target (its first line names \
                 the target)"
            ));
        };
        let spec = TargetSpec::resolve(Some(name)).unwrap_or_else(|e| fail(&format!("{p}: {e}")));
        let set = &mut sets[usize::from(Path::new(p).extension().is_some_and(|x| x == "c"))];
        if set.0.iter().any(|s| s.name == spec.name) {
            usage_error(&format!("`--merge`: two files for {}", spec.name));
        }
        set.0.push(spec);
        set.1.push(text);
    }
    let [(specs, outs), (shim_specs, shims)] = sets;
    if !shims.is_empty() && a.c_shim.is_none() {
        usage_error("`--merge` of C wrappers (`.c`) writes them to `--c-shim <file>`: give one");
    }
    if outs.is_empty() && a.output.is_some() {
        usage_error("`--merge` has no bindings (`.nabi`) to write to `-o`");
    }
    let out = if outs.is_empty() {
        String::new()
    } else {
        merge::bindings(&cfgs(&specs), &outs).unwrap_or_else(|e| fail(&e))
    };
    let shim = if shims.is_empty() {
        String::new()
    } else {
        merge::shims(&cfgs(&shim_specs), &shims).unwrap_or_else(|e| fail(&e))
    };
    (out, shim)
}

fn cfgs(specs: &[TargetSpec]) -> Vec<merge::Target<'_>> {
    specs
        .iter()
        .map(|s| merge::Target {
            name: &s.name,
            os: &s.os,
            arch: &s.arch,
            env: &s.env,
            abi: &s.abi,
        })
        .collect()
}

/// Each of `names` bound, then merged.
fn merged(a: &Args, header: &str, names: &[&str]) -> (String, String) {
    let mut specs: Vec<TargetSpec> = Vec::new();
    for n in names {
        if n.is_empty() {
            usage_error("`--target` lists an empty target: write `--target a,b`");
        }
        let spec = TargetSpec::resolve(Some(n)).unwrap_or_else(|e| fail(&e));
        if specs.iter().any(|s| s.name == spec.name) {
            usage_error(&format!("`--target` lists {} twice", spec.name));
        }
        specs.push(spec);
    }
    let (outs, shims): (Vec<String>, Vec<String>) =
        specs.iter().map(|s| bind(a, header, s)).unzip();
    let targets = cfgs(&specs);
    let out = merge::bindings(&targets, &outs).unwrap_or_else(|e| fail(&e));
    let shim = if a.c_shim.is_some() {
        merge::shims(&targets, &shims).unwrap_or_else(|e| fail(&e))
    } else {
        String::new()
    };
    (out, shim)
}

/// `header`'s bindings and C wrappers for `spec`.
fn bind(a: &Args, header: &str, spec: &TargetSpec) -> (String, String) {
    if a.objc && spec.vendor != "apple" {
        usage_error(&format!(
            "`-x objective-c` reads Apple SDK headers, and {} is not an Apple target: \
             give `--target aarch64-apple-darwin`",
            spec.name
        ));
    }
    let sdk = (spec.vendor == "apple")
        .then(|| nabic_target::apple::sdk_for(spec))
        .transpose()
        .unwrap_or_else(|e| fail(&e));
    let mut clang_args: Vec<String> = a
        .run_args
        .iter()
        .enumerate()
        .map(|(i, x)| match x.to_str() {
            Some(x) => x.to_owned(),
            None => usage_error(&format!(
                "C compiler argument {} (`{}`) is not valid UTF-8",
                i + 1,
                x.to_string_lossy()
            )),
        })
        .collect();
    if let Some(root) = shipped_sysroot(&nabic_interface::sysroot().targets, spec, &clang_args) {
        clang_args.extend(["--sysroot".to_owned(), root.to_string_lossy().into_owned()]);
    }
    let triple = spec.c_triple();
    let opts = nabicc_bindgen::Options {
        header: Path::new(header),
        target: &spec.name,
        info: nabicc_bindgen::TargetInfo {
            triple: &triple,
            arch: &spec.arch,
            os: spec.c_os(),
            env: &spec.env,
            vendor: &spec.vendor,
            pointer_width: spec.pointer_width,
            big_endian: spec.endian == "big",
        },
        stdcall: spec.stdcall_system(),
        sdk,
        clang_args: &clang_args,
        shim: a.c_shim.is_some(),
        objc: a.objc,
        roots: &[],
        // Host headers serve the host, every Apple target (the SDK has
        // them all) and every MSVC target on an MSVC host; others come
        // from the arguments or the toolchain's sysroot.
        system_headers: spec.is_host()
            || spec.vendor == "apple"
            || spec.env == "msvc" && TargetSpec::host().env == "msvc"
            || clang_args.iter().any(|x| x.starts_with("--sysroot")),
        select: nabicc_bindgen::Select {
            allow: &a.bind_allow,
            block: &a.bind_block,
            allow_headers: &a.bind_allow_headers,
            block_headers: &a.bind_block_headers,
            uses: &a.bind_uses,
            const_types: &a.const_types,
            int_enums: &a.bind_int_enums,
        },
    };
    nabicc_bindgen::generate_with_shim(&opts).unwrap_or_else(|e| fail(&e))
}

/// The toolchain's C headers for a cross target
/// (`lib/nabi/targets/<target>/sysroot`), unless the arguments name
/// headers of their own or the target's are the host's, the Apple SDK's
/// or MSVC's.
fn shipped_sysroot(targets: &Path, spec: &TargetSpec, args: &[String]) -> Option<PathBuf> {
    const OWN: [&str; 4] = ["--sysroot", "-isysroot", "-isystem", "-nostdinc"];
    if spec.is_host()
        || spec.vendor == "apple"
        || spec.env == "msvc"
        || args.iter().any(|x| OWN.iter().any(|o| x.starts_with(o)))
    {
        return None;
    }
    Some(targets.join(&spec.name).join("sysroot")).filter(|d| d.is_dir())
}

/// "15 fns, 98 macros" of the `// skipped <what>` lines in `out`.
fn skipped(out: &str) -> Option<String> {
    let mut n: BTreeMap<&str, usize> = BTreeMap::new();
    for l in out.lines() {
        if let Some(what) = l
            .strip_prefix("// skipped ")
            .and_then(|r| r.split(' ').next())
        {
            *n.entry(what).or_default() += 1;
        }
    }
    let parts: Vec<String> = n
        .iter()
        .map(|(what, k)| match (*what, *k) {
            (w, 1) => format!("1 {w}"),
            (w, k) => format!("{k} {w}s"),
        })
        .collect();
    (!parts.is_empty()).then(|| parts.join(", "))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sysroot_for_cross_targets() {
        let dir = std::env::temp_dir().join(format!("nabi-bindgen-sysroot-{}", std::process::id()));
        let t = TargetSpec::resolve_any(Some("x86_64-unknown-freebsd")).unwrap();
        let root = dir.join("x86_64-unknown-freebsd/sysroot");
        assert_eq!(shipped_sysroot(&dir, &t, &[]), None);
        std::fs::create_dir_all(&root).unwrap();
        assert_eq!(shipped_sysroot(&dir, &t, &[]), Some(root));
        let own = ["-isystem".to_owned(), "/x".to_owned()];
        assert_eq!(shipped_sysroot(&dir, &t, &own), None);
        let own = ["--sysroot=/x".to_owned()];
        assert_eq!(shipped_sysroot(&dir, &t, &own), None);
        let host = TargetSpec::host();
        std::fs::create_dir_all(dir.join(&host.name).join("sysroot")).unwrap();
        assert_eq!(shipped_sysroot(&dir, host, &[]), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn counts_skips() {
        let out = "// skipped fn `a`: x\n// skipped fn `b`: x\n// skipped macro `M(x)`: y\n\
                   // skipped static `s`: z\npub const A: i32 = 1;\n";
        assert_eq!(skipped(out).as_deref(), Some("2 fns, 1 macro, 1 static"));
        assert_eq!(skipped("pub const A: i32 = 1;\n"), None);
    }
}
