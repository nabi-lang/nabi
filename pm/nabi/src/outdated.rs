//! `nabi outdated`: the registry packages of `nabi.lock` that have newer
//! versions in their index. It reads; it never changes the lock.

use crate::semver::{Req, Version};
#[allow(clippy::wildcard_imports)]
use crate::*;

/// One locked registry package and the versions it could have.
struct Row {
    name: String,
    locked: String,
    /// The newest version every requirement on it accepts.
    compatible: Option<Version>,
    /// The newest version in the index.
    latest: Option<Version>,
    yanked: bool,
    direct: bool,
}

/// `nabi outdated [--all] [--format json]`.
pub(crate) fn cmd_outdated(g: &Global, args: &[String]) -> Result<i32, String> {
    let (_, sw, pos) = flags(args, &["--format"], &["--all"])?;
    if let Some(p) = pos.first() {
        return Err(format!("unexpected argument `{p}`"));
    }
    let json = json_format(args, "outdated")?;
    let all = sw.iter().any(|s| s == "--all");
    let target = target_for(g, None)?;
    let lock = (target.ctx.lock_path.as_deref())
        .map(lock::Lock::read)
        .transpose()?
        .flatten()
        .ok_or("there is no nabi.lock here: run `nabi update` (or a build) to make one first")?;
    let manifest = &target.ctx.manifest;
    let direct_deps: Vec<&Dep> = manifest.deps.iter().chain(&manifest.dev_deps).collect();
    let bundle = bundle::Bundle::here();
    let home = home();
    // Each index once.
    let mut caches: Vec<(String, Option<git::Cache>)> = Vec::new();
    let mut rows = Vec::new();
    for p in &lock.packages {
        let Some(locked) = &p.version else {
            continue;
        };
        if !caches.iter().any(|(u, _)| registry::same_index(u, &p.url)) {
            let c = match registry::open(&home, &p.url, g.offline, g.quiet) {
                Ok(c) => Some(c),
                // The toolchain's own packages still say something.
                Err(_) if bundle.is_some() && registry::same_index(&p.url, registry::DEFAULT) => {
                    None
                }
                Err(e) => return Err(e),
            };
            caches.push((p.url.clone(), c));
        }
        let cache = caches
            .iter()
            .find(|(u, _)| registry::same_index(u, &p.url))
            .and_then(|(_, c)| c.as_ref());
        let mut entries = match cache {
            Some(c) => registry::entries(c, &p.url, &p.name)?,
            None => Vec::new(),
        };
        if registry::same_index(&p.url, registry::DEFAULT) {
            for b in bundle
                .as_ref()
                .map(|b| b.entries(&p.name))
                .unwrap_or_default()
            {
                if !entries.iter().any(|e| e.version == b.version) {
                    entries.push(b);
                }
            }
        }
        // The requirements on it: the root's, and those of the other
        // locked packages' index lines.
        let mut reqs: Vec<String> = Vec::new();
        let mut direct = false;
        for d in &direct_deps {
            if let Source::Registry { req, registry: r } = &d.source {
                let index = r.as_deref().unwrap_or(registry::DEFAULT);
                if manifest::same(d.package_name(), &p.name) && registry::same_index(index, &p.url)
                {
                    reqs.push(req.clone());
                    direct = true;
                }
            }
        }
        for o in lock.packages.iter().filter(|o| o.version.is_some()) {
            let Some(c) = caches
                .iter()
                .find(|(u, _)| registry::same_index(u, &o.url))
                .and_then(|(_, c)| c.as_ref())
            else {
                continue;
            };
            let Ok(es) = registry::entries(c, &o.url, &o.name) else {
                continue;
            };
            let Some(e) = es.iter().find(|e| Some(e.version.to_string()) == o.version) else {
                continue;
            };
            for d in e.deps.iter().filter(|d| !d.dev && !d.native) {
                let at = d.registry.as_deref().unwrap_or(&o.url);
                let name = d.package.as_deref().unwrap_or(&d.name);
                if manifest::same(name, &p.name) && registry::same_index(at, &p.url) {
                    reqs.push(d.req.clone());
                }
            }
        }
        let reqs: Vec<Req> = reqs.iter().filter_map(|r| Req::parse(r).ok()).collect();
        let newest = |ok: &dyn Fn(&registry::Entry) -> bool| {
            entries
                .iter()
                .filter(|e| !e.yanked && ok(e))
                .map(|e| e.version.clone())
                .max()
        };
        let compatible =
            newest(&|e| registry::builds_here(e) && reqs.iter().all(|r| r.matches(&e.version)));
        let latest = newest(&|_| true);
        let yanked = entries
            .iter()
            .any(|e| e.version.to_string() == *locked && e.yanked);
        rows.push(Row {
            name: p.name.clone(),
            locked: locked.clone(),
            compatible,
            latest,
            yanked,
            direct,
        });
    }
    let behind = |r: &Row| {
        let cur = Version::parse(&r.locked).ok();
        let newer = |v: &Option<Version>| v.as_ref().is_some_and(|v| Some(v) > cur.as_ref());
        r.yanked || newer(&r.compatible) || newer(&r.latest)
    };
    let shown: Vec<&Row> = rows.iter().filter(|r| all || behind(r)).collect();
    if json {
        print_json(&shown, rows.iter().filter(|r| behind(r)).count());
        return Ok(0);
    }
    if shown.is_empty() {
        if !g.quiet {
            if rows.is_empty() {
                term::note("no registry dependencies in nabi.lock");
            } else {
                term::note("all registry dependencies are up to date");
            }
        }
        return Ok(0);
    }
    let v = |v: &Option<Version>| {
        v.as_ref()
            .map_or_else(|| "-".to_owned(), Version::to_string)
    };
    let mut table = vec![[
        "name".to_owned(),
        "locked".to_owned(),
        "compatible".to_owned(),
        "latest".to_owned(),
        "kind".to_owned(),
    ]];
    for r in &shown {
        let locked = if r.yanked {
            format!("{} (yanked)", r.locked)
        } else {
            r.locked.clone()
        };
        let kind = if r.direct { "direct" } else { "transitive" };
        table.push([
            r.name.clone(),
            locked,
            v(&r.compatible),
            v(&r.latest),
            kind.to_owned(),
        ]);
    }
    let width = |c: usize| table.iter().map(|r| r[c].len()).max().unwrap_or(0);
    let widths: Vec<usize> = (0..5).map(width).collect();
    for row in &table {
        let mut line = String::new();
        for (c, cell) in row.iter().enumerate() {
            if c + 1 == row.len() {
                line.push_str(cell);
            } else {
                line.push_str(&format!("{cell:<w$}  ", w = widths[c]));
            }
        }
        println!("{line}");
    }
    if !g.quiet && shown.iter().any(|r| behind(r)) {
        term::note(
            "`nabi update` takes the compatible versions; a newer latest needs its requirement changed in nabi.nabion",
        );
    }
    Ok(0)
}

/// `--format json`: a `package` record per row, then a `summary`.
fn print_json(rows: &[&Row], outdated: usize) {
    let v = |v: &Option<Version>| v.as_ref().map_or(Json::Null, |v| Json::str(v.to_string()));
    let head = |ty: &str| {
        vec![
            (
                "schema".to_owned(),
                Json::num(nabic_diagnostic::RECORD_SCHEMA),
            ),
            ("type".to_owned(), Json::str(ty)),
        ]
    };
    for r in rows {
        let mut f = head("package");
        f.extend([
            ("name".to_owned(), Json::str(&r.name)),
            ("locked".to_owned(), Json::str(&r.locked)),
            ("compatible".to_owned(), v(&r.compatible)),
            ("latest".to_owned(), v(&r.latest)),
            ("yanked".to_owned(), Json::Bool(r.yanked)),
            ("direct".to_owned(), Json::Bool(r.direct)),
        ]);
        println!("{}", Json::Obj(f));
    }
    let mut f = head("summary");
    f.push((
        "outdated".to_owned(),
        Json::num(u32::try_from(outdated).unwrap_or(u32::MAX)),
    ));
    println!("{}", Json::Obj(f));
}
