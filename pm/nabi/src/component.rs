//! `nabi component`: optional parts.
//!
//! `packages` is the registry archive of the newest version (this
//! toolchain builds) of every official package, so they resolve and come
//! in on use without a network. A release toolchain carries them
//! (`bundle`); `add` / `update` download them into `$NABI_HOME`.
//! Manifests and locks still choose the versions.
//!
//! `codegen-llvm` is the LLVM code generator, `nabic-codegen-llvm`, for
//! `-C codegen-backend=llvm`: a release asset of its own (the toolchain
//! archive carries no LLVM), put beside the toolchain's `nabic`, which
//! looks for it there only.
//!
//! ```text
//! $NABI_HOME/components.nabion   Components { packages: ["json@0.2.0", ..] }
//! <toolchain>/lib/nabi/components.nabion
//!                                Components { codegen_llvm: ["bin/nabic-codegen-llvm"] }
//! ```

use crate::bundle::Bundle;
use crate::registry::Entry;
#[allow(clippy::wildcard_imports)]
use crate::*;

/// The components there are, and what each is.
const ALL: [(&str, &str); 2] = [
    (
        "packages",
        "the official packages' archives, for offline builds",
    ),
    (
        "codegen-llvm",
        "the LLVM code generator, for `-C codegen-backend=llvm`",
    ),
];

fn record_file(home: &Path) -> PathBuf {
    home.join("components.nabion")
}

/// The archives `packages` holds (`name@version`), `None`: not added.
fn kept(home: &Path) -> Result<Option<Vec<String>>, String> {
    let path = record_file(home);
    let Ok(text) = std::fs::read_to_string(&path) else {
        return Ok(None);
    };
    let file = path.display().to_string();
    let doc = nabic_nabion::Doc::parse(&text, &file)?;
    let r = doc.root().record("Components")?;
    let Some(list) = r.opt("packages") else {
        return Ok(None);
    };
    list.list()?
        .iter()
        .map(nabic_nabion::Decoder::string)
        .collect::<Result<Vec<_>, _>>()
        .map(Some)
}

fn write_record(home: &Path, packages: Option<&[String]>) -> Result<(), String> {
    let path = record_file(home);
    let Some(p) = packages else {
        return match std::fs::remove_file(&path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                Err(format!("cannot remove {}: {e}", path.display()))
            }
            _ => Ok(()),
        };
    };
    let v = Value::record(Some("Components"), vec![("packages", manifest::strings(p))]);
    let text = format!(
        "// components.nabion: written by `nabi component`.\n{}\n",
        nabic_nabion::to_string(&v)
    );
    std::fs::write(&path, text).map_err(|e| format!("cannot write {}: {e}", path.display()))
}

/// Download the archive of every official package's newest version; each
/// version kept and its files.
fn fetch_packages(g: &Global, home: &Path) -> Result<Vec<(Entry, PathBuf)>, String> {
    if g.offline {
        return Err(
            "`nabi component add packages` downloads the official packages; run it without \
             --offline"
                .to_owned(),
        );
    }
    let url = registry::DEFAULT;
    let index = registry::open(home, url, false, g.quiet)?;
    let api = registry::api_cached(&index, url);
    let star = semver::Req::parse("*")?;
    let mut out = Vec::new();
    let mut names = registry::names(&index, url, false)?;
    names.sort();
    for name in names {
        let all = registry::entries(&index, url, &name)?;
        if !registry::is_official(&all) {
            continue;
        }
        let (Some(e), _) = registry::best_here(&all, &star) else {
            continue;
        };
        let Some(sum) = &e.archive else {
            if !g.quiet {
                term::note(&format!(
                    "{name} {}: the registry keeps no archive of it; it is fetched from git when \
                     used",
                    e.version
                ));
            }
            continue;
        };
        match archive::fetch(home, api.as_deref(), e, sum, false, g.quiet) {
            Ok(dir) => out.push((e.clone(), dir)),
            Err(archive::Miss::Bad(m) | archive::Miss::Absent(m)) => {
                return Err(format!("{name} {}: {m}", e.version));
            }
        }
    }
    Ok(out)
}

/// Fetch the archives and record them; `verb` for the status line.
fn fill(g: &Global, home: &Path, verb: &str) -> Result<i32, String> {
    let got: Vec<String> = fetch_packages(g, home)?
        .iter()
        .map(|(e, _)| format!("{}@{}", e.name, e.version))
        .collect();
    write_record(home, Some(&got))?;
    if !g.quiet {
        term::status(
            verb,
            &format!("component packages ({} official packages)", got.len()),
        );
    }
    Ok(0)
}

/// Delete the archives of `kept` (`name@version`) from the cache; a build
/// that needs one downloads it again.
fn drop_archives(home: &Path, kept: &[String]) {
    let url = registry::DEFAULT;
    let Ok(sources) = registry::sources(home) else {
        return;
    };
    let index = git::Cache::index(home, sources);
    for k in kept {
        let Some((name, version)) = k.split_once('@') else {
            continue;
        };
        let all = registry::entries(&index, url, name).unwrap_or_default();
        for sum in all
            .iter()
            .filter(|e| e.version.to_string() == version)
            .filter_map(|e| e.archive.as_ref())
        {
            let _ = std::fs::remove_dir_all(archive::dir(home, sum));
        }
    }
}

/// The LLVM code generator component's name.
const LLVM: &str = "codegen-llvm";

/// This toolchain's top directory: `nabic`'s `bin/`'s parent.
fn toolchain_root() -> Result<PathBuf, String> {
    let nabic = toolchain::nabic_for()?;
    let bin = nabic.parent().unwrap_or_else(|| Path::new("."));
    Ok(bin.parent().unwrap_or(bin).to_path_buf())
}

fn llvm_record(root: &Path) -> PathBuf {
    root.join("lib/nabi/components.nabion")
}

/// The files `codegen-llvm` put in toolchain `root` (relative to it);
/// `None`: not added.
fn llvm_files(root: &Path) -> Result<Option<Vec<String>>, String> {
    let path = llvm_record(root);
    let Ok(text) = std::fs::read_to_string(&path) else {
        return Ok(None);
    };
    let file = path.display().to_string();
    let doc = nabic_nabion::Doc::parse(&text, &file)?;
    let r = doc.root().record("Components")?;
    let Some(list) = r.opt("codegen_llvm") else {
        return Ok(None);
    };
    list.list()?
        .iter()
        .map(nabic_nabion::Decoder::string)
        .collect::<Result<Vec<_>, _>>()
        .map(Some)
}

fn write_llvm_record(root: &Path, files: Option<&[String]>) -> Result<(), String> {
    let path = llvm_record(root);
    let Some(f) = files else {
        return match std::fs::remove_file(&path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                Err(format!("cannot remove {}: {e}", path.display()))
            }
            _ => Ok(()),
        };
    };
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)
            .map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    }
    let v = Value::record(
        Some("Components"),
        vec![("codegen_llvm", manifest::strings(f))],
    );
    let text = format!(
        "// components.nabion: written by `nabi component`.\n{}\n",
        nabic_nabion::to_string(&v)
    );
    std::fs::write(&path, text).map_err(|e| format!("cannot write {}: {e}", path.display()))
}

/// `add` / `update codegen-llvm`'s flags: `--from <file>`, `--key <file>`.
fn llvm_flags<'a>(args: &[&'a str]) -> Result<[Option<&'a str>; 2], String> {
    let mut got = [None, None];
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let slot = match *a {
            "--from" => 0,
            "--key" => 1,
            _ => return Err(USAGE.to_owned()),
        };
        got[slot] = Some(*it.next().ok_or_else(|| format!("{a} needs a file"))?);
    }
    Ok(got)
}

/// Download (or take `--from`) the LLVM code generator into this
/// toolchain and record it; `verb` for the status line.
fn add_llvm(g: &Global, flags: [Option<&str>; 2], verb: &str) -> Result<i32, String> {
    let from = flags[0];
    if g.offline && from.is_none() {
        return Err(format!(
            "`nabi component add {LLVM}` downloads the component from the toolchain's release; \
             run it without --offline, or give a downloaded archive: `--from <file>`"
        ));
    }
    let root = toolchain_root()?;
    let placed = toolchain::add_component(&home(), LLVM, &root.join("bin"), flags, g.quiet)?;
    let files: Vec<String> = placed
        .iter()
        .map(|p| {
            p.strip_prefix(&root)
                .unwrap_or(p)
                .to_string_lossy()
                .replace('\\', "/")
        })
        .collect();
    write_llvm_record(&root, Some(&files))?;
    if !g.quiet {
        term::status(
            verb,
            &format!("component {LLVM} ({})", root.join("bin").display()),
        );
    }
    Ok(0)
}

fn remove_llvm(g: &Global) -> Result<i32, String> {
    let root = toolchain_root()?;
    let Some(files) = llvm_files(&root)? else {
        return Err(format!(
            "the `{LLVM}` component is not added (add it: `nabi component add {LLVM}`)"
        ));
    };
    for f in &files {
        let p = root.join(f);
        match std::fs::remove_file(&p) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                return Err(format!("cannot remove {}: {e}", p.display()));
            }
            _ => {}
        }
    }
    write_llvm_record(&root, None)?;
    if !g.quiet {
        term::status("Removed", &format!("component {LLVM}"));
    }
    Ok(0)
}

/// `codegen-llvm`'s line in `list`.
fn llvm_state() -> String {
    let Ok(root) = toolchain_root() else {
        return "not added".to_owned();
    };
    match llvm_files(&root) {
        Ok(Some(_)) => {
            let exe = root.join("bin").join(format!(
                "nabic-codegen-llvm{}",
                std::env::consts::EXE_SUFFIX
            ));
            let llvm = std::process::Command::new(&exe)
                .arg("--version")
                .output()
                .ok()
                .and_then(|o| {
                    String::from_utf8_lossy(&o.stdout)
                        .lines()
                        .find_map(|l| l.strip_prefix("llvm: ").map(str::to_owned))
                });
            match llvm {
                Some(v) => format!("added: LLVM {v}"),
                None => format!("added, but {} does not run", exe.display()),
            }
        }
        _ => "not added".to_owned(),
    }
}

fn packages_state(home: &Path) -> Result<String, String> {
    let have = kept(home)?;
    let bundled = Bundle::here().map(|b| b.len());
    Ok(match (&have, bundled) {
        (Some(p), Some(b)) => {
            format!(
                "added: {b} package(s) with the toolchain, {} downloaded",
                p.len()
            )
        }
        (None, Some(b)) => format!("added: {b} package(s) with the toolchain"),
        (Some(p), None) => format!("added: {} package(s)", p.len()),
        (None, None) => "not added".to_owned(),
    })
}

const USAGE: &str = "usage: nabi component list | add packages [--bundle <dir>] | \
                     add codegen-llvm [--from <file>] [--key <file>] | \
                     update [packages | codegen-llvm [--key <file>]] | remove <name>";

/// `nabi component list | add <name> | remove <name> | update [<name>]`.
pub(crate) fn cmd(g: &Global, args: &[String]) -> Result<i32, String> {
    let home = home();
    let known = |n: &str| {
        if ALL.iter().any(|(c, _)| *c == n) {
            Ok(())
        } else {
            let list: Vec<&str> = ALL.iter().map(|(c, _)| *c).collect();
            Err(format!(
                "there is no component `{n}` (components: {})",
                list.join(", ")
            ))
        }
    };
    let words: Vec<&str> = args.iter().map(String::as_str).collect();
    match words.as_slice() {
        ["list"] | [] => {
            let mut rows = Vec::new();
            for (n, what) in ALL {
                let state = if n == LLVM {
                    llvm_state()
                } else {
                    packages_state(&home)?
                };
                rows.push((n.to_owned(), format!("{state}; {what}")));
            }
            print!("{}", term::list(&rows, None, ""));
            Ok(0)
        }
        ["add" | "update", n, flags @ ..] if *n == LLVM => {
            let flags = llvm_flags(flags)?;
            let added = llvm_files(&toolchain_root()?)?.is_some();
            match (words[0], added) {
                ("add", true) if flags[0].is_none() => {
                    if !g.quiet {
                        term::note(&format!(
                            "the `{LLVM}` component is already added; `nabi component update \
                             {LLVM}` downloads it again"
                        ));
                    }
                    Ok(0)
                }
                ("add", _) => add_llvm(g, flags, "Added"),
                (_, false) => Err(format!(
                    "the `{LLVM}` component is not added (add it: `nabi component add {LLVM}`)"
                )),
                _ => add_llvm(g, flags, "Updated"),
            }
        }
        ["add", "packages", "--from", ..] => Err(format!(
            "`--from` takes a {LLVM} archive; `packages` comes from the registry"
        )),
        ["add", n, "--bundle", out] => {
            known(n)?;
            let got = fetch_packages(g, &home)?;
            bundle::write(Path::new(out), &got)?;
            if !g.quiet {
                term::status(
                    "Bundled",
                    &format!("{} official packages into {out}", got.len()),
                );
            }
            Ok(0)
        }
        ["add", n] => {
            known(n)?;
            if kept(&home)?.is_some() || Bundle::here().is_some() {
                if !g.quiet {
                    term::note(
                        "the `packages` component is already added; `nabi component update \
                         packages` fetches newer versions",
                    );
                }
                return Ok(0);
            }
            fill(g, &home, "Added")
        }
        ["update"] => {
            let code = fill(g, &home, "Updated")?;
            if llvm_files(&toolchain_root()?)?.is_some() {
                add_llvm(g, [None; 2], "Updated")?;
            }
            Ok(code)
        }
        ["update", n] => {
            known(n)?;
            fill(g, &home, "Updated")
        }
        ["remove", n] if *n == LLVM => remove_llvm(g),
        ["remove", n] => {
            known(n)?;
            let have = kept(&home)?;
            let bundled = Bundle::here();
            if have.is_none() && bundled.is_none() {
                return Err(
                    "the `packages` component is not added (add it: `nabi component add \
                     packages`)"
                        .to_owned(),
                );
            }
            if let Some(b) = bundled {
                std::fs::remove_dir_all(b.root()).map_err(|e| {
                    format!(
                        "cannot remove the toolchain's packages {}: {e}",
                        b.root().display()
                    )
                })?;
            }
            if let Some(have) = have {
                drop_archives(&home, &have);
                write_record(&home, None)?;
            }
            if !g.quiet {
                term::status("Removed", "component packages");
            }
            Ok(0)
        }
        _ => Err(USAGE.to_owned()),
    }
}
