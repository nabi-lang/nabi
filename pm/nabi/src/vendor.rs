//! `nabi vendor`: copy every git and registry dependency into one
//! directory of the package and point `nabi.nabion` at it, so builds take
//! them from there (`nabi_resolve::vendor`).

#[allow(clippy::wildcard_imports)]
use crate::*;
use nabi_resolve::vendor::{self, Vendor, Vendored};

/// `nabi vendor [<dir>] [--no-config]`.
pub(crate) fn cmd_vendor(g: &Global, args: &[String]) -> Result<i32, String> {
    let (_, sw, pos) = flags(args, &[], &["--no-config"])?;
    let rel = match pos.as_slice() {
        [] => "vendor".to_owned(),
        [d] => d.clone(),
        [_, x, ..] => return Err(format!("unexpected argument `{x}`")),
    };
    let bad = Path::new(&rel).is_absolute()
        || rel.is_empty()
        || Path::new(&rel)
            .components()
            .any(|c| !matches!(c, std::path::Component::Normal(_)));
    if bad {
        return Err(format!(
            "`{rel}`: the vendor directory goes inside the package, as a relative path without \
             `..`: e.g. `nabi vendor vendor`"
        ));
    }
    let (dir, _) = this_package()?;
    if workspace::of(&dir)?.is_some() {
        return Err(
            "this package is a workspace member; vendoring a workspace's shared lock is not \
             supported yet"
                .to_owned(),
        );
    }
    let ctx = load_dir(&dir)?;
    let mut opts = options(g);
    opts.no_vendor = true;
    let graph = resolve::resolve(&home(), &ctx, &opts)?;
    let lock = (ctx.lock_path.as_deref())
        .map(lock::Lock::read)
        .transpose()?
        .flatten()
        .unwrap_or_default();
    let root = dir.join(&rel);
    let mut all: Vec<&resolve::Placed> = (graph.all.iter())
        .filter(|p| p.source.starts_with("git+") || p.source.starts_with("registry+"))
        .collect();
    all.sort_by(|a, b| a.name.cmp(&b.name));
    // Built beside it, then swapped in: a failure leaves the old one.
    let tmp = dir.join(format!(".{rel}.tmp-{}", std::process::id()).replace(['/', '\\'], "-"));
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp).map_err(|e| format!("{}: {e}", tmp.display()))?;
    let made = fill(&tmp, &all, &lock);
    let made = made.and_then(|v| {
        if root.exists() {
            let ours = root.join(vendor::FILE).is_file();
            let empty = std::fs::read_dir(&root).is_ok_and(|mut d| d.next().is_none());
            if !ours && !empty {
                return Err(format!(
                    "{} exists and is not a vendor directory (no {}): move it, or name another: \
                     `nabi vendor <dir>`",
                    shown(&root),
                    vendor::FILE
                ));
            }
            std::fs::remove_dir_all(&root).map_err(|e| format!("{}: {e}", root.display()))?;
        }
        if let Some(parent) = root.parent() {
            std::fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
        }
        std::fs::rename(&tmp, &root).map_err(|e| format!("{}: {e}", root.display()))?;
        Ok(v)
    });
    if made.is_err() {
        let _ = std::fs::remove_dir_all(&tmp);
    }
    let v = made?;
    // The manifest names it with `/` on every system.
    let field = rel.replace('\\', "/");
    let line = format!("vendor: {}", nabic_nabion::quote(&field));
    let configured = ctx.manifest.vendor.as_deref() == Some(field.as_str());
    if !sw.iter().any(|s| s == "--no-config") && !configured {
        let file = dir.join(MANIFEST);
        let text =
            std::fs::read_to_string(&file).map_err(|e| format!("{}: {e}", file.display()))?;
        let new = nabic_nabion::edit::set(
            &text,
            &[nabic_nabion::edit::Step::Field("vendor")],
            &nabic_nabion::quote(&field),
        )
        .map_err(|e| e.render(&text, &file.display().to_string()))?;
        std::fs::write(&file, canonical_edit(&text, &new))
            .map_err(|e| format!("cannot write {}: {e}", file.display()))?;
    }
    if !g.quiet {
        let n = v.packages.len();
        let s = if n == 1 { "" } else { "s" };
        term::status("Vendored", &format!("{n} package{s} into {}", shown(&root)));
        if sw.iter().any(|s| s == "--no-config") && !configured {
            term::note(&format!(
                "builds take them from there with `{line}` in nabi.nabion"
            ));
        } else if !configured {
            term::note(&format!(
                "added `{line}` to nabi.nabion: builds take them from there"
            ));
        }
        if !lock.natives.is_empty() {
            let names: Vec<&str> = lock.natives.iter().map(|n| n.name.as_str()).collect();
            term::note(&format!(
                "native packages are not vendored ({}); they still come from their index",
                names.join(", ")
            ));
        }
    }
    Ok(0)
}

/// Copy `all` into the empty directory `to` and write its list.
fn fill(to: &Path, all: &[&resolve::Placed], lock: &lock::Lock) -> Result<Vendor, String> {
    let mut v = Vendor {
        root: to.to_path_buf(),
        packages: Vec::new(),
    };
    for p in all {
        let l = lock
            .find(&p.name)
            .ok_or_else(|| format!("`{}` is not in nabi.lock", p.name))?;
        let version = if p.source.starts_with("registry+") {
            p.version.clone()
        } else {
            None
        };
        let name = vendor::dir_name(&p.name, version.as_deref(), &l.commit);
        let sha256 = vendor::copy(&p.dir, &to.join(&name))?;
        v.packages.push(Vendored {
            name: p.name.clone(),
            version,
            url: l.url.clone(),
            commit: l.commit.clone(),
            tree: l.tree.clone(),
            dir: name,
            sha256,
            entry: p.entry.clone(),
        });
    }
    let file = to.join(vendor::FILE);
    std::fs::write(&file, v.to_text())
        .map_err(|e| format!("cannot write {}: {e}", file.display()))?;
    Ok(v)
}
