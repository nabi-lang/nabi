//! `nabi compat`: what the public API here breaks for users of a published
//! version; and the same check before `nabi publish`.
//!
//! Both APIs are made by this nabi's `doc --format compat`, one process
//! each: a compile that fails ends its process. The published version is
//! built from a copy in a temporary directory.

use crate::semver::Version;
#[allow(clippy::wildcard_imports)]
use crate::*;
use nabic_nabion::edit::{self, Step};
use nabic_tools::compat::{Change, Report};
use registry::Entry;
use std::fmt::Write as _;

/// Manifest fields that do not matter to users of a published version, and
/// may name what only its author has.
const AUTHORS: [&str; 5] = ["dev_deps", "vendor", "toolchain", "lints", "lints_from"];

/// Why there is no report.
enum Failed {
    /// The published version has no API to compare with.
    Old(String),
    /// The package here has none.
    New(String),
}

/// `nabi compat [--against <version>]
/// [--registry <url> | --index-dir <dir>] [--format json]`.
pub(crate) fn cmd_compat(g: &Global, args: &[String]) -> Result<i32, String> {
    let valued = ["--against", "--registry", "--index-dir", "--format"];
    let (vals, _, pos) = flags(args, &valued, &[])?;
    if let Some(p) = pos.first() {
        return Err(format!("unexpected argument `{p}`"));
    }
    let json = json_format(args, "compat")?;
    let index = val(&vals, "--index-dir").map(Path::new);
    let reg = val(&vals, "--registry");
    if index.is_some() && reg.is_some() {
        return Err(
            "`--index-dir` and `--registry` go apart: `--index-dir <dir>` reads a checkout of the \
             index, `--registry <url>` that index"
                .into(),
        );
    }
    let (dir, m) = this_package()?;
    let name = m.name.clone().ok_or("nabi.nabion has no `name`")?;
    let version = m.version.as_deref().ok_or(
        "nabi.nabion has no `version`, which says what may change: add the version you will \
         publish, e.g. `version: \"0.1.0\"`",
    )?;
    let version = Version::parse(version)?;
    let against = val(&vals, "--against")
        .map(|v| Version::parse(v).map_err(|e| format!("`--against`: {e}")))
        .transpose()?;
    let entries = published(g, &name, reg, index)?;
    let old = match &against {
        Some(v) => Some(entries.iter().find(|e| e.version == *v).ok_or_else(|| {
            let have: Vec<String> = entries.iter().map(|e| e.version.to_string()).collect();
            if have.is_empty() {
                format!("`{name}` is not published in {}", at(reg, index))
            } else {
                format!(
                    "`{name}` {v} is not published in {}: give `--against` one of {}",
                    at(reg, index),
                    have.join(", ")
                )
            }
        })?),
        None => before(&entries, &version, true),
    };
    let Some(old) = old else {
        if json {
            print_json(&name, &version, None, &Report::default());
        } else if !g.quiet {
            term::note(&format!(
                "no version of `{name}` up to {version} is published: nothing to compare with"
            ));
        }
        return Ok(0);
    };
    let r = report(g, &dir, old, reg).map_err(|e| match e {
        Failed::Old(e) => format!("cannot compare with `{name}` {}: {e}", old.version),
        Failed::New(e) => e,
    })?;
    let compatible = version.compatible(&old.version);
    if json {
        print_json(&name, &version, Some(&old.version), &r);
    } else {
        print!("{}", lines(&r.breaking));
        if !r.breaking.is_empty() {
            println!();
        }
        println!("{}", summary(&name, &old.version, &r));
        if !r.breaking.is_empty() {
            let next = old.version.next_breaking();
            if compatible {
                println!("breaking: next version must be at least {next}");
            } else {
                println!("version {version} may break {}", old.version);
            }
        }
    }
    Ok(i32::from(compatible && !r.breaking.is_empty()))
}

/// Before `nabi publish` sends `e`, the package `m` at `dir`: an error when
/// it breaks users who take it as an update. A published version whose API
/// cannot be made only warns.
pub(crate) fn before_publish(
    g: &Global,
    dir: &Path,
    m: &Manifest,
    e: &Entry,
    reg: Option<&str>,
    index: Option<&Path>,
    allow: bool,
) -> Result<(), String> {
    let quiet = Global {
        quiet: true,
        ..g.clone()
    };
    let name = m.name.as_deref().unwrap_or(&e.name);
    let unchecked = |what: &str, why: &str| {
        warn_once(&format!(
            "cannot check that {name} {} is compatible with {what}: {why}; going on without the \
             check",
            e.version
        ));
    };
    let entries = match published(&quiet, name, reg, index) {
        Ok(v) => v,
        Err(why) => {
            unchecked("what is published", &why);
            return Ok(());
        }
    };
    let Some(old) = before(&entries, &e.version, false) else {
        return Ok(());
    };
    let r = match report(g, dir, old, reg) {
        Ok(r) => r,
        Err(Failed::Old(why)) => {
            unchecked(&old.version.to_string(), &why);
            return Ok(());
        }
        Err(Failed::New(why)) if allow => {
            unchecked(&old.version.to_string(), &why);
            return Ok(());
        }
        Err(Failed::New(why)) => return Err(why),
    };
    if r.breaking.is_empty() {
        return Ok(());
    }
    let list = format!(
        "{name} {} breaks users of {}, who get it as an update:\n{}",
        e.version,
        old.version,
        lines(&r.breaking).trim_end()
    );
    if allow {
        warn_once(&list);
        return Ok(());
    }
    Err(format!(
        "{list}\nhelp: raise `version` in nabi.nabion to {}, or publish it as it is with \
         `--allow-breaking`",
        old.version.next_breaking()
    ))
}

/// The version to compare `new` with: with `same`, `new` itself when it is
/// published, else the newest below it; without, only one whose users take
/// `new` as an update.
fn before<'a>(entries: &'a [Entry], new: &Version, same: bool) -> Option<&'a Entry> {
    (entries.iter())
        .filter(|e| !e.yanked && e.version.pre.is_empty())
        .filter(|e| {
            if same {
                e.version <= *new
            } else {
                e.version < *new && e.version.compatible(new)
            }
        })
        .max_by(|a, b| a.version.cmp(&b.version))
}

/// The index, for a message.
fn at(reg: Option<&str>, index: Option<&Path>) -> String {
    index.map_or_else(|| index_url(reg), |i| i.display().to_string())
}

/// The versions of `name` in the checkout `index`, else in the index `reg`
/// names.
fn published(
    g: &Global,
    name: &str,
    reg: Option<&str>,
    index: Option<&Path>,
) -> Result<Vec<Entry>, String> {
    if let Some(i) = index {
        let (file, text) = registry::local(i, &registry::path(name))?;
        return registry::parse_file(&text, &file.display().to_string());
    }
    let url = index_url(reg);
    let cache = registry::open(&home(), &url, g.offline, g.quiet)?;
    registry::entries(&cache, &url, name)
}

/// What the package at `dir` breaks for users of `old`.
fn report(g: &Global, dir: &Path, old: &Entry, reg: Option<&str>) -> Result<Report, Failed> {
    let lib = |d: &Path| d.join("src/lib.nabi").is_file();
    if !g.quiet {
        term::status(
            "Comparing",
            &format!("the public API with {} {}", old.name, old.version),
        );
    }
    let tmp = TempEntry::dir("nabi-compat-")
        .map_err(|e| Failed::Old(format!("cannot make a temporary directory: {e}")))?;
    let src = resolve::source(&home(), &index_url(reg), old, &options(g)).map_err(Failed::Old)?;
    if !lib(&src) {
        // An executable: nobody's code uses it.
        return Ok(Report::default());
    }
    if !lib(dir) {
        let gone = Change {
            path: nabic_interface::code_name(&old.name),
            what: "library removed (src/lib.nabi)".to_owned(),
            old: String::new(),
            new: String::new(),
        };
        return Ok(Report {
            breaking: vec![gone],
            added: 0,
        });
    }
    let was = old_api(g, old, &src, tmp.path()).map_err(Failed::Old)?;
    let now = new_api(g, dir, &tmp.path().join("new")).map_err(Failed::New)?;
    nabic_tools::compat::compare(&was, &now).map_err(Failed::New)
}

/// The API of `e`, whose files are `src`, built below `tmp`.
fn old_api(g: &Global, e: &Entry, src: &Path, tmp: &Path) -> Result<String, String> {
    if !registry::builds_here(e) {
        let want = e.nabi_version.as_deref().unwrap_or_default();
        return Err(format!(
            "it needs {} (this is nabi {VERSION})",
            toolchain::admits(want)
        ));
    }
    let dir = tmp.join("old");
    nabi_resolve::vendor::copy(src, &dir)?;
    let file = dir.join(MANIFEST);
    let shown = file.display().to_string();
    let mut text = std::fs::read_to_string(&file).map_err(|e| format!("{shown}: {e}"))?;
    for f in AUTHORS {
        if let Some(t) =
            edit::remove(&text, &[Step::Field(f)]).map_err(|e| e.render(&text, &shown))?
        {
            text = t;
        }
    }
    // A path or git dependency was published as its requirement.
    let m = manifest::parse(&text, &shown)?;
    for d in m
        .deps
        .iter()
        .filter(|d| !matches!(d.source, Source::Registry { .. }))
    {
        let Some(i) = e
            .deps
            .iter()
            .find(|i| !i.dev && !i.native && i.name == d.name)
        else {
            continue;
        };
        let mut dep = i.to_dep(registry::DEFAULT);
        if let Source::Registry { registry, .. } = &mut dep.source {
            registry.clone_from(&i.registry);
        }
        text = manifest::set_dep(&text, &shown, "deps", &d.name, &dep.to_nabi())?;
    }
    std::fs::write(&file, text).map_err(|e| format!("cannot write {shown}: {e}"))?;
    // `--sandbox` fetches nothing: here first.
    let opts = Options {
        locked: false,
        ..options(g)
    };
    resolve::resolve(&home(), &load_dir(&dir)?, &opts)?;
    api(g, &dir, &tmp.join("old-api"), &["--sandbox"]).map_err(|err| {
        let first = err.lines().find(|l| l.contains("error"));
        format!(
            "it does not build with this toolchain{}",
            first.map_or_else(String::new, |l| format!(" ({})", l.trim()))
        )
    })
}

/// The API of the package at `dir`, whose nabi.nabion and lock stay as
/// they are.
fn new_api(g: &Global, dir: &Path, out: &Path) -> Result<String, String> {
    let lock = load_dir(dir)?.lock_path;
    let kept: Vec<(PathBuf, Option<Vec<u8>>)> = lock
        .into_iter()
        .chain([dir.join(MANIFEST)])
        .map(|p| (p.clone(), std::fs::read(p).ok()))
        .collect();
    let r = api(g, dir, out, &[]);
    for (p, was) in kept {
        if std::fs::read(&p).ok() != was {
            let _ = match was {
                Some(b) => std::fs::write(&p, b),
                None => std::fs::remove_file(&p),
            };
        }
    }
    r.map_err(|e| {
        format!(
            "this package does not build, so its API cannot be compared (`nabi check` shows it \
             too):\n{}",
            e.trim_end()
        )
    })
}

/// Run `nabi doc --format compat` in `dir`; the file it wrote below `out`,
/// or what it printed.
fn api(g: &Global, dir: &Path, out: &Path, more: &[&str]) -> Result<String, String> {
    let me = std::env::current_exe().map_err(|e| format!("cannot find this nabi: {e}"))?;
    let mut c = Command::new(me);
    c.current_dir(dir).stdin(std::process::Stdio::null());
    if let Some(t) = &g.toolchain {
        c.arg(format!("+{t}"));
    }
    c.args(["doc", "-q", "--format", "compat"]);
    c.arg(format!("--target-dir={}", out.display()));
    c.args(more);
    for (on, flag) in [
        (g.offline, "--offline"),
        (g.locked && more.is_empty(), "--locked"),
    ] {
        if on {
            c.arg(flag);
        }
    }
    let r = c
        .output()
        .map_err(|e| format!("cannot run nabi doc: {e}"))?;
    if !r.status.success() {
        return Err(String::from_utf8_lossy(&r.stderr).into_owned());
    }
    let file = String::from_utf8_lossy(&r.stdout).trim().to_owned();
    std::fs::read_to_string(&file).map_err(|e| format!("{file}: {e}"))
}

/// The changes, each with its signatures below it.
fn lines(changes: &[Change]) -> String {
    let mut out = String::new();
    for c in changes {
        let _ = writeln!(out, "{}: {}", c.path, c.what);
        for (name, sig) in [("old", &c.old), ("new", &c.new)] {
            if !sig.is_empty() {
                let _ = writeln!(out, "    {name}: {sig}");
            }
        }
    }
    out
}

/// `2 breaking changes since num 0.1.0, 1 addition`.
fn summary(name: &str, old: &Version, r: &Report) -> String {
    let count = |n: usize, what: &str| match n {
        0 => format!("no {what}s"),
        1 => format!("1 {what}"),
        n => format!("{n} {what}s"),
    };
    format!(
        "{} since {name} {old}, {}",
        count(r.breaking.len(), "breaking change"),
        count(r.added, "addition")
    )
}

/// `--format json`: a `change` record each, then a `summary`.
fn print_json(name: &str, version: &Version, old: Option<&Version>, r: &Report) {
    let head = |ty: &str| {
        let schema = Json::num(nabic_diagnostic::RECORD_SCHEMA);
        vec![
            ("schema".to_owned(), schema),
            ("type".to_owned(), Json::str(ty)),
        ]
    };
    let sig = |s: &str| {
        if s.is_empty() {
            Json::Null
        } else {
            Json::str(s)
        }
    };
    let count = |n: usize| Json::num(u32::try_from(n).unwrap_or(u32::MAX));
    for c in &r.breaking {
        let mut f = head("change");
        f.extend([
            ("path".to_owned(), Json::str(&c.path)),
            ("message".to_owned(), Json::str(&c.what)),
            ("old".to_owned(), sig(&c.old)),
            ("new".to_owned(), sig(&c.new)),
        ]);
        println!("{}", Json::Obj(f));
    }
    let mut f = head("summary");
    let text = |v: Option<String>| v.map_or(Json::Null, Json::Str);
    let next = old
        .filter(|_| !r.breaking.is_empty())
        .map(|v| v.next_breaking().to_string());
    f.extend([
        ("name".to_owned(), Json::str(name)),
        ("version".to_owned(), Json::str(version.to_string())),
        ("against".to_owned(), text(old.map(Version::to_string))),
        ("breaking".to_owned(), count(r.breaking.len())),
        ("added".to_owned(), count(r.added)),
        (
            "compatible".to_owned(),
            Json::Bool(old.is_some_and(|v| version.compatible(v))),
        ),
        ("next".to_owned(), text(next)),
    ]);
    println!("{}", Json::Obj(f));
}
