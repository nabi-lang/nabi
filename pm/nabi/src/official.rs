//! Official packages (the index marks them `official: true`) come in on
//! use: a build, run, check, test, bench, REPL or script whose code uses
//! `<name>::..` for a name it neither has as a dependency nor declares
//! gets `"<name>": "^x.y"` added to its manifest (a script: to its
//! `//! nabion` block) before the command goes on. Other names keep the
//! compiler's "not a dependency" error. `--locked` and CI (`CI` set)
//! never edit a manifest.

#[allow(clippy::wildcard_imports)]
use crate::*;

/// `CI` set and not empty: a manifest is never edited.
fn in_ci() -> bool {
    std::env::var_os("CI").is_some_and(|v| !v.is_empty())
}

/// The package an official code name `root` is (the index folds `_` and
/// `-`: `nabi_syntax` is `nabi-syntax`) and the requirement it is added with
/// (`^x.y` of the version the toolchain carries, else of the newest it
/// builds), from the toolchain's packages or the default index: the cached
/// one, fetched once when there is none. `None`: not official, or no index.
pub(crate) fn requirement(root: &str, offline: bool) -> Option<(String, String)> {
    let star = semver::Req::parse("*").ok()?;
    let carried = crate::bundle::Bundle::here().map(|b| b.entries(root));
    if let Some(all) = carried.filter(|a| registry::is_official(a)) {
        if let (Some(best), _) = registry::best_here(&all, &star) {
            return Some((best.name.clone(), caret(&best.version)));
        }
    }
    let home = home();
    let url = registry::DEFAULT;
    let index = git::Cache::index(&home, registry::sources(&home).ok()?);
    if !index.has(url) && (offline || index.fetch(url).is_err()) {
        return None;
    }
    let all = registry::entries(&index, url, root).ok()?;
    if !registry::is_official(&all) {
        return None;
    }
    let (best, _) = registry::best_here(&all, &star);
    let best = best?;
    Some((best.name.clone(), caret(&best.version)))
}

/// `^x.y`, or `^x.y.z` below 0.1.
fn caret(v: &semver::Version) -> String {
    if v.major > 0 || v.minor > 0 {
        format!("^{}.{}", v.major, v.minor)
    } else {
        format!("^{v}")
    }
}

/// The `.nabi` files under `dir`, recursively.
fn sources_in(dir: &Path, out: &mut Vec<String>) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for e in rd.flatten() {
        let p = e.path();
        if p.is_dir() {
            sources_in(&p, out);
        } else if p.extension().is_some_and(|x| x == "nabi") {
            if let Ok(t) = std::fs::read_to_string(&p) {
                out.push(t);
            }
        }
    }
}

/// The names the code of `package` (or `script`) uses as path roots that
/// its manifest does not have.
fn wanted(package: Option<&Path>, script: Option<&Path>) -> Vec<String> {
    let (texts, have): (Vec<String>, Vec<String>) = if let Some(dir) = package {
        let mut texts = Vec::new();
        for sub in ["src", "tests", "benches"] {
            sources_in(&dir.join(sub), &mut texts);
        }
        let m = manifest::find(dir).and_then(|p| manifest::load(&p).ok());
        let mut have: Vec<String> = m
            .iter()
            .flat_map(|m| m.deps.iter().chain(&m.dev_deps).map(|d| d.name.clone()))
            .collect();
        have.extend(m.and_then(|m| m.name));
        (texts, have)
    } else if let Some(file) = script {
        let files = script_files(file);
        let mut have = Vec::new();
        for (_, src) in &files {
            if let Some(m) = manifest::script_block(src)
                .and_then(|b| manifest::parse(&b.text, "nabi.nabion").ok())
            {
                have.extend(m.deps.into_iter().map(|d| d.name));
            }
        }
        (files.into_iter().map(|(_, t)| t).collect(), have)
    } else {
        return Vec::new();
    };
    let have: Vec<String> = have.iter().map(|n| manifest::code_name(n)).collect();
    nabic_tools::roots::missing_roots(texts.iter().map(String::as_str))
        .into_iter()
        .filter(|n| !have.contains(n))
        .collect()
}

/// Add each official package the code of `package` / `script` uses and
/// lacks, before command `cmd` runs; nothing when `skip`.
pub(crate) fn add_used(
    g: &Global,
    cmd: &str,
    skip: bool,
    package: Option<&Path>,
    script: Option<&Path>,
) -> Result<(), String> {
    if skip
        || !matches!(
            cmd,
            "build" | "run" | "check" | "test" | "bench" | "repl" | "jupyter"
        )
    {
        return Ok(());
    }
    for root in wanted(package, script) {
        let Some((name, req)) = requirement(&root, g.offline) else {
            continue;
        };
        let target = script.map_or_else(
            || "nabi.nabion".to_owned(),
            |s| format!("the `//! nabion` block of {}", shown(s)),
        );
        let add = match script {
            Some(s) => format!("nabi add {name} {}", shown(s)),
            None => format!("nabi add {name}"),
        };
        if g.locked || in_ci() {
            let why = if g.frozen {
                "--frozen"
            } else if g.locked {
                "--locked"
            } else {
                "CI (`CI` is set)"
            };
            return Err(format!(
                "`{name}` is an official package the code uses, but it is not in {target}, and \
                 {why} never changes it; add it: `{add}`"
            ));
        }
        let value = format!("\"{req}\"");
        let r = match (script, package) {
            (Some(file), _) => edit_script(g, file, |old, label| {
                manifest::set_dep(old, label, "deps", &name, &value).map(Some)
            })
            .map(drop),
            (None, Some(dir)) => {
                let path = manifest::find(dir).unwrap_or_else(|| dir.join(MANIFEST));
                let old = std::fs::read_to_string(&path).ok();
                manifest::set_dep(
                    old.as_deref().unwrap_or(manifest::EMPTY),
                    &path.display().to_string(),
                    "deps",
                    &name,
                    &value,
                )
                .and_then(|text| write_and_resolve(g, &path, old.as_deref(), &text).map(drop))
            }
            (None, None) => Ok(()),
        };
        r.map_err(|e| {
            if g.offline {
                format!(
                    "`{name}` is an official package the code uses, but it is not in the cache \
                     and --offline is set: run `{add}` online, or keep the official packages \
                     for offline use with `nabi component add packages`\n({e})"
                )
            } else {
                e
            }
        })?;
        if !g.quiet {
            term::status("Added", &format!("{name} {req} (official)"));
        }
    }
    Ok(())
}

/// `--packages none`.
fn none(chosen: &[String]) -> bool {
    chosen.iter().all(|n| n == "none")
}

/// `(name, version)` of each official package the toolchain carries.
fn carried() -> Result<Vec<(String, semver::Version)>, String> {
    let star = semver::Req::parse("*")?;
    let bundle = crate::bundle::Bundle::here();
    Ok(bundle
        .iter()
        .flat_map(|b| b.names().into_iter().map(move |n| b.entries(&n)))
        .filter(|all| registry::is_official(all))
        .filter_map(|all| {
            let best = registry::best_here(&all, &star).0?;
            Some((best.name.clone(), best.version.clone()))
        })
        .collect())
}

/// The packages of `carried` that `names` (`--packages`) gives, once
/// each; a name it lacks fails.
fn pick<'a>(
    carried: &'a [(String, semver::Version)],
    names: &[String],
) -> Result<Vec<&'a (String, semver::Version)>, String> {
    let mut out = Vec::new();
    for n in names {
        let Some(c) = carried.iter().find(|(c, _)| manifest::same(c, n)) else {
            let has: Vec<&str> = carried.iter().map(|(c, _)| c.as_str()).collect();
            let has = if has.is_empty() {
                "it carries none (`nabi component add packages` adds them)".to_owned()
            } else {
                format!("it carries {}", has.join(", "))
            };
            return Err(format!(
                "`--packages {n}`: not an official package this toolchain carries; \
                 {has}; add any other in the session: `:add {n}`"
            ));
        };
        if !out.contains(&c) {
            out.push(c);
        }
    }
    Ok(out)
}

/// Whether the toolchain carries each package `--packages` names, as a
/// session would check them.
pub(crate) fn check(chosen: &[String]) -> Result<(), String> {
    if none(chosen) {
        return Ok(());
    }
    pick(&carried()?, chosen).map(drop)
}

/// What a REPL or kernel session has besides its dependencies `have`:
/// the official packages the toolchain carries, or those `--packages`
/// names (`none`: no package). Resolved offline from the toolchain's
/// copies and never written to a manifest; one `have` names, or one that
/// needs a package `have` has at another version, stays out.
pub(crate) fn session(
    g: &Global,
    chosen: Option<&[String]>,
    have: &resolve::Graph,
) -> Result<nabirepl::Packages, String> {
    if chosen.is_some_and(none) {
        return Ok(nabirepl::Packages::default());
    }
    let carried = carried()?;
    let picked = match chosen {
        None => carried.iter().collect(),
        Some(names) => pick(&carried, names)?,
    };
    if picked.is_empty() {
        return Ok(nabirepl::Packages::default());
    }
    let deps: Vec<String> = picked
        .iter()
        .map(|(n, v)| format!("\"{n}\": \"{}\"", caret(v)))
        .collect();
    let text = format!(
        "Package {{ name: \"repl\", deps: {{ {} }} }}\n",
        deps.join(", ")
    );
    let ctx = resolve::Context {
        manifest: manifest::parse(&text, "nabi.nabion")?,
        base: home(),
        lock_path: None,
        script: false,
        workspace: None,
    };
    let opts = resolve::Options {
        offline: true,
        quiet: true,
        ..resolve::Options::default()
    };
    let graph = match resolve::resolve(&home(), &ctx, &opts) {
        Ok(graph) => graph,
        Err(e) if chosen.is_some() => return Err(format!("`--packages`: {e}")),
        Err(e) => {
            if !g.quiet {
                eprintln!(
                    "nabi: {} the official packages are not in this session: {e}",
                    term::label(Stream::Stderr, Role::Warning)
                );
            }
            return Ok(nabirepl::Packages::default());
        }
    };
    Ok(merge(&graph, have, &picked, chosen.is_none()))
}

/// Each name `p` is used by: its own, its code name and its aliases.
fn names_of(p: &resolve::Resolved) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for n in std::iter::once(&p.name).chain([&p.code]).chain(&p.aliases) {
        let n = manifest::code_name(n);
        if !out.contains(&n) {
            out.push(n);
        }
    }
    out
}

/// The session packages of `graph` (the `picked` ones and what they
/// need) that `have` lacks: one `have` has is its; one it has at another
/// path stays out, with what needs it.
fn merge(
    graph: &resolve::Graph,
    have: &resolve::Graph,
    picked: &[&(String, semver::Version)],
    all: bool,
) -> nabirepl::Packages {
    let theirs: Vec<(String, &Path)> = have
        .packages
        .iter()
        .flat_map(|p| names_of(p).into_iter().map(|n| (n, p.root.as_path())))
        .collect();
    let mut out = nabirepl::Packages::default();
    // Names that are another version than the session's.
    let mut clash: Vec<String> = Vec::new();
    for p in &graph.packages {
        let names = names_of(p);
        let other = |n: &String| theirs.iter().any(|(m, r)| m == n && *r != p.root);
        let same = |n: &String| theirs.iter().any(|(m, r)| m == n && *r == p.root);
        let code = manifest::code_name(&p.code);
        if names.iter().any(other) || p.deps.iter().any(|d| clash.contains(d)) {
            clash.extend(names);
            continue;
        }
        if names.iter().any(same) {
            continue;
        }
        for n in &names {
            out.roots.push((n.clone(), p.root.clone()));
        }
        out.features
            .extend(p.features.iter().map(|f| (code.clone(), f.clone())));
        out.deps
            .extend(p.deps.iter().map(|d| (code.clone(), d.clone())));
    }
    for (name, v) in picked {
        let code = manifest::code_name(name);
        if out.roots.iter().any(|(n, _)| *n == code) {
            out.shown.push((code.clone(), format!("{name} {v}")));
            out.names.push(code);
        }
    }
    out.all = all;
    out
}
