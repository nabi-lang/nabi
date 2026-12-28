//! `nabi run`: build the executable, then run it (a non-host target's
//! through its runner, `nabic::runner`). `--watch` runs it again on each
//! change (`rerun`), `--hot` applies each change to the running program
//! (`hot`).

use crate::Global;
use nabic::{
    Args, build_fresh, create_dir, discover_arg, exe_file, fail, fingerprint, link_exe,
    mount_library, out_dir, prebuild, run_command, runner, script_exe, shown,
};
use nabic_core::{cli, term};
use std::path::Path;

/// `nabi run [path] [--watch | --hot] [--bin <name>] [options] [-- args]`.
pub(crate) fn cmd(g: &Global, pre: &[String], post: &[String]) -> Result<i32, String> {
    let f = front(post)?;
    if f.hot && f.watch {
        return Err("`--hot` already watches files; drop `--watch`".to_owned());
    }
    let own = f.rest.iter().take_while(|a| *a != "--");
    if (f.hot || f.watch) && own.into_iter().any(|a| a == "--heap-profile") {
        return Err(format!(
            "`--heap-profile` reports when the program ends; drop `{}`",
            if f.hot { "--hot" } else { "--watch" }
        ));
    }
    let path = path_of(&f.rest);
    if let Some(bin) = &f.bin {
        own_bin(bin, path.unwrap_or("."))?;
    }
    if f.hot || f.watch {
        runnable(path.unwrap_or("."))?;
    }
    if f.hot {
        return crate::tools::hot::cmd_hot(g, pre, &f.rest);
    }
    if f.watch {
        return crate::tools::rerun::cmd_rerun(g, path);
    }
    crate::tool(g, "run", pre, &f.rest)
}

/// `nabi run`'s own options taken out of `post`.
#[derive(Debug, Default, PartialEq, Eq)]
struct Front {
    hot: bool,
    watch: bool,
    bin: Option<String>,
    /// The rest, the program's arguments included.
    rest: Vec<String>,
}

fn front(post: &[String]) -> Result<Front, String> {
    let mut f = Front::default();
    let mut it = post.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--" => {
                f.rest.push(a.clone());
                f.rest.extend(it.cloned());
                break;
            }
            "--hot" => f.hot = true,
            "--watch" => f.watch = true,
            "--bin" => {
                let v = it.next().ok_or("`--bin` needs a value: `--bin <name>`")?;
                f.bin = Some(v.clone());
            }
            _ => match a.strip_prefix("--bin=") {
                Some(v) => f.bin = Some(v.to_owned()),
                None => f.rest.push(a.clone()),
            },
        }
    }
    Ok(f)
}

/// The path `nabi run` is given, if any: its first word that is no
/// option nor an option's value.
fn path_of(rest: &[String]) -> Option<&str> {
    let mut prev: Option<&str> = None;
    for a in rest {
        if a == "--" {
            return None;
        }
        let value = prev.is_some_and(|p| p == "--features" || crate::VALUE_OPTIONS.contains(&p));
        if !a.starts_with('-') && !value {
            return Some(a);
        }
        prev = Some(a);
    }
    None
}

/// `--bin <name>` names the package's own executable.
fn own_bin(bin: &str, path: &str) -> Result<(), String> {
    let dir = crate::package_dir(Path::new(path)).unwrap_or_else(|| Path::new(path).to_path_buf());
    let name = crate::manifest::find(&dir)
        .and_then(|m| crate::manifest::load(&m).ok()?.name)
        .unwrap_or_else(|| nabic_interface::discover(&dir).map_or_default(|p| p.name));
    if crate::manifest::same(bin, &name) {
        return Ok(());
    }
    Err(format!(
        "`{name}` has one executable, `{name}`, not `{bin}`: write `nabi run` (or `--bin \
         {name}`), or `-p {bin}` for a workspace member"
    ))
}

/// What `nabi run` refuses before it builds: a library package.
fn runnable(path: &str) -> Result<(), String> {
    let pkg = nabic_interface::discover(Path::new(path))?;
    if pkg.lib {
        return Err(not_runnable(&pkg.dir));
    }
    Ok(())
}

fn not_runnable(dir: &Path) -> String {
    format!(
        "`{}` is a library package (`src/lib.nabi`); there is nothing to run",
        dir.display()
    )
}

pub(crate) fn cmd_run(mut a: Args) {
    let pkg = discover_arg(&a);
    if pkg.lib {
        fail(&not_runnable(&pkg.dir));
    }
    if a.heap_profile && matches!(a.spec().os.as_str(), "unknown" | "none") {
        fail(&format!(
            "a {} program has no files to write a heap profile to: call \
             `bare::gc::heap_profile()` in it, build it with `--heap-profile`, and give the \
             bytes to `nabi inspect` in a file",
            a.spec().name
        ));
    }
    prebuild(&mut a, Some(&pkg)).unwrap_or_else(|e| fail(&e));
    mount_library(&mut a, &pkg);
    // Before building: a missing runner says what to install.
    let runner = runner(a.spec()).unwrap_or_else(|e| fail(&e));
    let exe = match &a.output {
        None if pkg.anonymous => script_exe(&a, &pkg),
        o => {
            let exe = o.clone().unwrap_or_else(|| {
                let target = out_dir(&a, Some(&pkg));
                create_dir(&target);
                target.join(exe_file(&a, &pkg.name))
            });
            let fp = fingerprint(&a, &pkg, &exe);
            build_fresh(&a, &pkg, fp, |a, result| {
                link_exe(a, &pkg, result, &exe, &pkg.name);
            });
            exe
        }
    };
    if !a.quiet {
        // A lone file runs from the cache: name the file, `-v` the copy.
        let what = match (pkg.anonymous && a.output.is_none(), a.verbose) {
            (true, 0) => shown(&pkg.root),
            (true, _) => format!("`{}`", exe.display()),
            _ => format!("`{}`", shown(&exe)),
        };
        term::status("Running", &what);
    }
    let mut c = run_command(&runner, &exe);
    c.args(&a.run_args);
    nabic_core::strip_handoffs(&mut c);
    let heap = a.heap_profile.then(|| {
        let heap = std::path::absolute(&exe).unwrap_or_else(|_| exe.clone());
        let heap = heap.with_extension("heap");
        let _ = std::fs::remove_file(&heap);
        c.env("NABIR_HEAP_PROFILE", &heap);
        heap
    });
    let status = crate::child::status(&mut c)
        .unwrap_or_else(|e| fail(&format!("cannot run {}: {e}", exe.display())));
    if let Some(heap) = heap {
        report_heap(&heap);
    }
    crate::child::exit(status);
}

/// `--heap-profile`: what the program wrote to `heap`, on stderr beside
/// the program's own output.
fn report_heap(heap: &Path) {
    match std::fs::read(heap) {
        Ok(bytes) => {
            let text = crate::tools::heap::report(&bytes).unwrap_or_else(|e| fail(&e));
            eprint!(
                "\n{text}\nprofile: {} (`nabi inspect` prints it again)\n",
                shown(heap)
            );
        }
        Err(_) => eprintln!(
            "{}: the program wrote no heap profile: it allocated nothing, or was killed",
            cli::invoked_as()
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|a| (*a).to_owned()).collect()
    }

    #[test]
    fn takes_its_options() {
        let f = front(&s(&["--hot", "app", "--bin=app", "-O0", "--", "--hot"])).unwrap();
        assert!(f.hot && !f.watch);
        assert_eq!(f.bin.as_deref(), Some("app"));
        assert_eq!(f.rest, ["app", "-O0", "--", "--hot"]);
        let f = front(&s(&["--watch", "--release", "--bin", "x"])).unwrap();
        assert!(f.watch && !f.hot);
        assert_eq!(f.bin.as_deref(), Some("x"));
        assert_eq!(f.rest, ["--release"]);
        assert!(
            front(&s(&["--bin"]))
                .unwrap_err()
                .contains("`--bin <name>`")
        );
    }

    #[test]
    fn finds_the_path() {
        assert_eq!(path_of(&s(&["--release", "app", "x"])), Some("app"));
        assert_eq!(path_of(&s(&["--features", "a", "app"])), Some("app"));
        assert_eq!(path_of(&s(&["--target", "t"])), None);
        assert_eq!(path_of(&s(&["--", "app"])), None);
    }
}
