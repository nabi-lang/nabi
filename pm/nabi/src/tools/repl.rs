//! `nabi repl` and the Jupyter kernel: sessions whose cells are compiled
//! and run.

use nabic::{Args, VERSION, discover_at, fail, lib_name, prebuild, usage_error, with_defaults};
use nabic_interface::Package;
use std::io::IsTerminal;
use std::path::{Path, PathBuf};

pub(crate) fn cmd_repl(mut a: Args, packages: nabirepl::Packages) {
    // Standard input is the cell input.
    if a.positional.first().is_some_and(|p| p == "-") {
        usage_error("`nabi repl -`: standard input is the cell input; give a path or none");
    }
    let pkg = a.positional.first().map(|p| discover_at(&a, p));
    let (mut prelude, program) = repl_load(&mut a, pkg.as_ref());
    let here = nabic_interface::discover(Path::new(".")).ok();
    // Without a path, the library of the package it starts in is loaded
    // as `nabi repl .` loads one (a program is not run); not with
    // `--empty`, nor in an environment's session (`--env`).
    let in_env = nabic_core::handoff_var("NABI_ENV").is_some_and(|e| !e.is_empty());
    let own = here
        .as_ref()
        .filter(|h| pkg.is_none() && !a.empty && !in_env && !h.anonymous)
        .filter(|h| h.lib || h.library.is_some())
        .map(|_| discover_at(&a, "."));
    if let Some(p) = &own {
        prelude = Some(own_library(&mut a, p));
    }
    let deps = prebuild(&mut a, pkg.as_ref().or(here.as_ref())).unwrap_or_else(|e| {
        if own.is_some() {
            fail(&format!(
                "{e}\nhelp: fix it, or start without this package: `nabi repl --empty`"
            ))
        }
        fail(&e)
    });
    if let Some(p) = own.as_ref().filter(|_| !a.quiet) {
        nabic_core::term::status(
            "Loaded",
            &format!(
                "{} (src/lib.nabi); `nabi repl --empty` starts without it",
                p.name
            ),
        );
    }
    // In a package whose program it does not load, the session hints at
    // its names.
    let package = here
        .filter(|h| pkg.is_none() && !(own.is_some() && h.lib))
        .and_then(|h| h.root.parent().map(Path::to_path_buf));
    let interactive = std::io::stdin().is_terminal();
    let start = nabirepl::Start {
        packages: beside(packages, &a.externs),
        prelude: prelude.as_deref(),
        program: program.as_ref().map(|(p, anon)| (p.as_path(), *anon)),
        package,
        banner: (interactive && std::io::stdout().is_terminal() && !a.quiet).then(banner),
    };
    nabic_core::timing::exit(nabirepl::main(
        a.bootstrap,
        a.externs,
        deps,
        a.opts,
        interactive,
        start,
    ));
}

/// `p` without the packages named as `externs` are (the package's own
/// library), nor those that need one of them.
fn beside(mut p: nabirepl::Packages, externs: &[(String, PathBuf)]) -> nabirepl::Packages {
    let taken = |n: &String| externs.iter().any(|(e, _)| e == n);
    let mut out: Vec<String> = p
        .roots
        .iter()
        .map(|(n, _)| n)
        .filter(|n| taken(n))
        .cloned()
        .collect();
    if out.is_empty() {
        return p;
    }
    // What needs a package left out goes too.
    let mut i = 0;
    while let Some(n) = out.get(i).cloned() {
        i += 1;
        for (d, _) in p.deps.iter().filter(|(_, d)| *d == n) {
            if !out.contains(d) {
                out.push(d.clone());
            }
        }
    }
    let gone: Vec<PathBuf> = p
        .roots
        .iter()
        .filter(|(n, _)| out.contains(n))
        .map(|(_, r)| r.clone())
        .collect();
    p.roots.retain(|(_, r)| !gone.contains(r));
    p.names.retain(|n| p.roots.iter().any(|(m, _)| m == n));
    p.shown.retain(|(n, _)| p.names.contains(n));
    p.features.retain(|(n, _)| !out.contains(n));
    p.deps.retain(|(n, _)| !out.contains(n));
    p
}

/// The REPL's and kernel's first line: the `--version` text and the host.
pub(crate) fn banner() -> String {
    format!("Nabi {VERSION} on {}", env!("NABI_HOST"))
}

/// What a session on `pkg` loads: a library becomes a session dependency
/// with `use <name>::*;` as the first cell; a program is loaded,
/// with its package's library as a dependency.
pub(crate) fn repl_load(
    a: &mut Args,
    pkg: Option<&Package>,
) -> (Option<String>, Option<(PathBuf, bool)>) {
    let Some(p) = pkg else {
        return (None, None);
    };
    if let Some(lib) = p.library.clone() {
        a.externs.push((lib_name(p), lib));
    }
    if p.lib {
        let name = lib_name(p);
        a.externs.push((name.clone(), p.root.clone()));
        return (Some(format!("use {name}::*;")), None);
    }
    (None, Some((p.root.clone(), p.anonymous)))
}

/// Add `p`'s library to the session's dependencies; the first cell,
/// `use <name>::*;`.
fn own_library(a: &mut Args, p: &Package) -> String {
    let name = lib_name(p);
    // A library package's root is its library.
    let file = p.library.clone().unwrap_or_else(|| p.root.clone());
    a.externs.push((name.clone(), file));
    format!("use {name}::*;")
}

/// `nabi jupyter --connection-file <file>`: the kernel Jupyter starts.
pub(crate) fn cmd_jupyter(mut a: Args, packages: nabirepl::Packages) {
    let Some(file) = a.connection_file.take() else {
        usage_error(crate::JUPYTER_BARE);
    };
    let mut a = with_defaults(a);
    // The kernel loads the package it starts in (`nabi repl .`).
    let pkg = nabic_interface::discover(Path::new("."))
        .ok()
        .filter(|p| !p.anonymous);
    let (prelude, program) = repl_load(&mut a, pkg.as_ref());
    let deps = prebuild(&mut a, pkg.as_ref()).unwrap_or_else(|e| fail(&e));
    let start = nabirepl::Start {
        packages: beside(packages, &a.externs),
        prelude: prelude.as_deref(),
        program: program.as_ref().map(|(p, anon)| (p.as_path(), *anon)),
        package: None,
        banner: Some(banner()),
    };
    nabic_core::timing::exit(nabirepl_jupyter::serve(
        &file,
        a.bootstrap,
        a.externs,
        deps,
        a.opts,
        start,
    ));
}
