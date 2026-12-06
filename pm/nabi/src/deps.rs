//! `nabi update`, `nabi deps` and `nabi search`.

#[allow(clippy::wildcard_imports)]
use crate::*;
use std::collections::BTreeMap;

pub(crate) fn cmd_update(g: &Global, names: &[String]) -> Result<i32, String> {
    let in_package = g.env.is_none() && package_dir(Path::new(".")).is_some();
    let t = target_for(g, None)?;
    let manifest = &t.ctx.manifest;
    let has_deps =
        !(manifest.deps.is_empty() && manifest.dev_deps.is_empty() && manifest.native.is_empty());
    // Outside a package, the ambient environment only when it has
    // libraries; else this is a mistake, not an empty update.
    if !in_package && g.env.is_none() && !has_deps {
        return Err(
            "not inside a package (no src/main.nabi, src/lib.nabi or nabi.nabion here or above): \
             make one with `nabi init`; for an environment's libraries: `nabi update --env <name>`"
                .to_owned(),
        );
    }
    for n in names {
        if !manifest
            .deps
            .iter()
            .chain(&manifest.dev_deps)
            .any(|d| manifest::same(&d.name, n))
            && !manifest.native.iter().any(|d| manifest::same(&d.name, n))
        {
            let lock = t
                .ctx
                .lock_path
                .as_deref()
                .and_then(|p| lock::Lock::read(p).ok().flatten());
            if lock
                .as_ref()
                .is_none_or(|l| l.find(n).is_none() && l.find_native(n).is_none())
            {
                return Err(format!("`{n}` is not a dependency"));
            }
        }
    }
    let read = || {
        t.ctx
            .lock_path
            .as_deref()
            .and_then(|p| lock::Lock::read(p).ok().flatten())
            .unwrap_or_default()
    };
    let before = read();
    let mut opts = options(g);
    opts.update = Some(names.to_vec());
    opts.dev = true;
    resolve::resolve(&home(), &t.ctx, &opts)?;
    if g.quiet {
        return Ok(0);
    }
    let changes = lock_changes(&before, &read());
    for (verb, what) in &changes {
        term::status(verb, what);
    }
    let what = match &t.env {
        Some(e) => format!(" in environment `{e}`"),
        None => String::new(),
    };
    if !has_deps {
        let add = if t.env.is_some() {
            "nabi install <name>"
        } else {
            "nabi add <name>"
        };
        term::note(&format!(
            "no dependencies{what} to update; add one: `{add}`"
        ));
    } else if changes.is_empty() {
        term::note(&format!("all dependencies{what} are up to date"));
    } else if let Some(e) = &t.env {
        term::status("Updated", &format!("environment `{e}`"));
    }
    Ok(0)
}

/// What `nabi update` changed in the lock: (status verb, line) per
/// package, as `json v0.1.0 -> v0.1.1`.
pub(crate) fn lock_changes(old: &lock::Lock, new: &lock::Lock) -> Vec<(&'static str, String)> {
    let short = |c: &str| c.chars().take(7).collect::<String>();
    let label = |p: &lock::Locked| {
        p.version
            .as_ref()
            .map_or_else(|| short(&p.commit), |v| format!("v{v}"))
    };
    let mut out = Vec::new();
    for p in &new.packages {
        match old.find(&p.name) {
            None => out.push(("Locked", format!("{} {}", p.name, label(p)))),
            Some(o) if o.commit == p.commit && o.version == p.version => {}
            Some(o) if label(o) == label(p) => out.push((
                "Updated",
                format!("{} {} -> {}", p.name, short(&o.commit), short(&p.commit)),
            )),
            Some(o) => out.push((
                "Updated",
                format!("{} {} -> {}", p.name, label(o), label(p)),
            )),
        }
    }
    for p in &new.natives {
        match old.find_native(&p.name) {
            None => out.push(("Locked", format!("{} v{}", p.name, p.version))),
            Some(o) if o.version == p.version => {}
            Some(o) => out.push((
                "Updated",
                format!("{} v{} -> v{}", p.name, o.version, p.version),
            )),
        }
    }
    for p in &old.packages {
        if new.find(&p.name).is_none() {
            out.push(("Removed", format!("{} {}", p.name, label(p))));
        }
    }
    for p in &old.natives {
        if new.find_native(&p.name).is_none() {
            out.push(("Removed", format!("{} v{}", p.name, p.version)));
        }
    }
    out
}

/// `nabi deps [path] [--dev] [--format json]`: `name=<lib.nabi>` per
/// dependency in build order, then per native package a `# native <name>
/// <vers>` line and its nabic arguments (read by the REPL's `:add`).
pub(crate) fn cmd_deps(g: &Global, args: &[String]) -> Result<i32, String> {
    let mut opts = options(g);
    let args = feature_flags(args, &mut opts)?;
    let json = json_format(&args, "deps")?;
    let mut path = None;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        if a == "--format" {
            it.next();
        } else if !a.starts_with('-') {
            path = Some(a.as_str());
            break;
        }
    }
    let t = target_for(g, path)?;
    opts.dev = args.iter().any(|a| a == "--dev");
    let graph = resolve::resolve(&home(), &t.ctx, &opts)?;
    if json {
        return deps_json(g, &graph);
    }
    for p in &graph.packages {
        // `name=<lib.nabi>` per name, then the features.
        for l in extern_args(p) {
            println!("{}", l.strip_prefix("--extern=").unwrap_or(&l));
        }
    }
    for n in &graph.natives {
        println!("# native {} {}", n.entry.name, n.entry.version);
        for a in native::nabic_args(
            &home(),
            &[n],
            nabic_target::TargetSpec::host(),
            g.offline,
            g.quiet,
        )? {
            println!("{a}");
        }
    }
    Ok(0)
}

/// `nabi deps --format json`: a `package` record per dependency in build
/// order, a `native` record per native package, then a `summary`.
pub(crate) fn deps_json(g: &Global, graph: &resolve::Graph) -> Result<i32, String> {
    let record = |ty: &str, fields: Vec<(&str, Json)>| {
        let mut all = vec![
            (
                "schema".to_owned(),
                Json::num(nabic_diagnostic::RECORD_SCHEMA),
            ),
            ("type".to_owned(), Json::str(ty)),
        ];
        all.extend(fields.into_iter().map(|(k, v)| (k.to_owned(), v)));
        println!("{}", Json::Obj(all));
    };
    let strs = |v: &[String]| Json::Arr(v.iter().map(Json::str).collect());
    for p in &graph.packages {
        record(
            "package",
            vec![
                ("name", Json::str(&p.name)),
                (
                    "version",
                    p.version.as_deref().map_or(Json::Null, Json::str),
                ),
                ("source", Json::str(&p.source)),
                ("path", Json::str(p.root.display().to_string())),
                ("features", strs(&p.features)),
                // The root names it (not only another dependency).
                (
                    "direct",
                    Json::Bool(
                        std::iter::once(&p.code)
                            .chain(&p.aliases)
                            .any(|n| graph.deps.contains(n)),
                    ),
                ),
            ],
        );
    }
    for n in &graph.natives {
        let args = native::nabic_args(
            &home(),
            &[n],
            nabic_target::TargetSpec::host(),
            g.offline,
            g.quiet,
        )?;
        record(
            "native",
            vec![
                ("name", Json::str(&n.entry.name)),
                ("version", Json::str(n.entry.version.to_string())),
                ("args", strs(&args)),
            ],
        );
    }
    let count = |n: usize| Json::num(u32::try_from(n).unwrap_or(u32::MAX));
    record(
        "summary",
        vec![
            ("packages", count(graph.packages.len())),
            ("natives", count(graph.natives.len())),
        ],
    );
    Ok(0)
}

/// The registry's package list for search: per name (`-` for `_`,
/// lowercase), its description and keywords. The site's
/// `/search-index.json` (`[{"t": name, "p": description, "k":
/// [keyword, ..]}, ..]`, native packages apart); `None` when the API does
/// not serve it.
fn listing(api: &str) -> Option<BTreeMap<String, (String, Vec<String>)>> {
    let text = registry::get(api, "/search-index.json").ok()?;
    let Json::Arr(rows) = Json::parse(&text).ok()? else {
        return None;
    };
    let mut out = BTreeMap::new();
    for r in &rows {
        let Some(name) = r.get("t").as_str() else {
            continue;
        };
        let keywords = match r.get("k") {
            Json::Arr(k) => k
                .iter()
                .filter_map(|k| k.as_str())
                .map(str::to_owned)
                .collect(),
            _ => Vec::new(),
        };
        let desc = r.get("p").as_str().unwrap_or("").to_owned();
        out.insert(
            name.to_ascii_lowercase().replace('_', "-"),
            (desc, keywords),
        );
    }
    Some(out)
}

/// `nabi search [--native] [--registry <url>] <query>..`: `name newest -
/// description` for each package whose name, description or a keyword
/// contains every word of the query (any case); name matches first.
pub(crate) fn cmd_search(g: &Global, args: &[String]) -> Result<i32, String> {
    let (vals, sw, words) = flags(args, &["--registry"], &["--native"])?;
    if words.is_empty() {
        return Err("usage: nabi search [--native] [--registry <url>] <query>..".into());
    }
    let native = sw.iter().any(|s| s == "--native");
    let url = index_url(val(&vals, "--registry"));
    let index = registry::open(&home(), &url, g.offline, g.quiet)?;
    // `-` and `_` are one; file names are lowercase.
    let terms: Vec<String> = words
        .iter()
        .flat_map(|w| w.split_whitespace())
        .map(|w| w.to_lowercase().replace('_', "-"))
        .collect();
    // Descriptions and keywords live in the registry API, not the index.
    let api = if g.offline {
        None
    } else {
        registry::api(&home(), &url, true).ok()
    };
    let list = match &api {
        Some(a) if !native => listing(a),
        _ => None,
    };
    let (mut by_name, mut by_meta) = (Vec::new(), Vec::new());
    for n in registry::names(&index, &url, native)? {
        let key = n.replace('_', "-");
        let meta = list.as_ref().and_then(|l| l.get(&key));
        let in_name = |t: &String| key.contains(t.as_str());
        if terms.iter().all(in_name) {
            by_name.push((n, meta));
        } else if let Some((d, k)) = meta {
            let d = d.to_lowercase();
            let k: Vec<String> = k
                .iter()
                .map(|k| k.to_lowercase().replace('_', "-"))
                .collect();
            let fits = |t: &String| {
                in_name(t) || d.contains(t.as_str()) || k.iter().any(|k| k.contains(t.as_str()))
            };
            if terms.iter().all(fits) {
                by_meta.push((n, meta));
            }
        }
    }
    by_name.sort();
    by_meta.sort();
    let star = semver::Req::parse("*")?;
    for (n, meta) in by_name.into_iter().chain(by_meta) {
        let newest = if native {
            native::best(&native::entries(&index, &url, &n)?, &star)
                .map(|e| (e.name.clone(), e.version.clone()))
        } else {
            registry::best(&registry::entries(&index, &url, &n)?, &star)
                .map(|e| (e.name.clone(), e.version.clone()))
        };
        if let Some((name, version)) = newest {
            let v = version.to_string();
            let desc = match meta {
                Some((d, _)) => Some(d.clone()).filter(|d| !d.is_empty()),
                None => api
                    .as_deref()
                    .and_then(|a| registry::description(a, &name, &v, native)),
            };
            match desc {
                Some(d) => println!("{name} {v} - {d}"),
                None => println!("{name} {v}"),
            }
        }
    }
    Ok(0)
}
