//! `nabi update`, `nabi deps` and `nabi search`.

#[allow(clippy::wildcard_imports)]
use crate::*;
use std::fmt::Write as _;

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

/// The longest search query the registry takes, in bytes, and the most
/// words in it.
const MAX_QUERY: usize = 256;
const MAX_WORDS: usize = 16;

/// `s` percent-encoded for a URL query: unreserved bytes kept, the rest
/// `%XX`.
fn encode(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
            out.push(char::from(b));
        } else {
            let _ = write!(out, "%{b:02X}");
        }
    }
    out
}

/// A search result: name, version and description.
type Row = (String, String, String);

/// `GET <api>/api/v1/search?q=<q>[&native=1]`: the rows in the
/// registry's order (`native`: native packages only); `None` when the
/// registry has no such endpoint (404).
fn search_api(api: &str, q: &str, native: bool) -> Result<Option<Vec<Row>>, String> {
    let mut path = format!("/api/v1/search?q={}", encode(q));
    if native {
        path += "&native=1";
    }
    let (code, text) = registry::get_any(api, &path).map_err(|e| {
        format!(
            "{e}: check the connection, or run `nabi --offline search <query>` to match \
             package names only"
        )
    })?;
    if code == 404 {
        return Ok(None);
    }
    if code != 200 {
        let m = Json::parse(&text)
            .ok()
            .and_then(|j| j.get("message").as_str().map(str::to_owned))
            .unwrap_or_else(|| format!("HTTP status {code}"));
        return Err(match code {
            400 => format!("{api} refused the search: {m}"),
            429 => format!(
                "{api} is limiting requests ({m}): run `nabi search` again later, or \
                 `nabi --offline search <query>` to match package names only"
            ),
            503 => format!(
                "{api} cannot search yet ({m}): run `nabi search` again in a moment, or \
                 `nabi --offline search <query>` to match package names only"
            ),
            _ => format!("{api}{path}: HTTP status {code}: {m}"),
        });
    }
    let bad = || format!("{api}{path}: the reply is not a list of packages");
    let Json::Arr(rows) = Json::parse(&text).map_err(|_| bad())? else {
        return Err(bad());
    };
    let mut out = Vec::new();
    for r in &rows {
        let (Some(name), Some(version)) = (r.get("name").as_str(), r.get("version").as_str())
        else {
            return Err(bad());
        };
        if native && !matches!(r.get("native"), Json::Bool(true)) {
            continue;
        }
        let desc = r.get("description").as_str().unwrap_or("");
        out.push((name.to_owned(), version.to_owned(), desc.to_owned()));
    }
    Ok(Some(out))
}

/// Without the search API (`--offline`, or a registry that has none):
/// the index's packages (`native`: native packages) whose name holds
/// every word, by name; descriptions from `GET /api/v1/packages/<name>`
/// when online.
fn search_names(
    index: &git::Cache,
    url: &str,
    api: Option<&str>,
    words: &[&str],
    native: bool,
) -> Result<Vec<Row>, String> {
    // As the registry compares: any case, `-` and `_` alike.
    let fold = |s: &str| s.to_lowercase().replace('_', "-");
    let terms: Vec<String> = words.iter().map(|w| fold(w)).collect();
    let mut names = registry::names(index, url, native)?;
    names.retain(|n| {
        let n = fold(n);
        terms.iter().all(|t| n.contains(t.as_str()))
    });
    names.sort();
    let star = semver::Req::parse("*")?;
    let mut out = Vec::new();
    for n in names {
        let newest = if native {
            native::best(&native::entries(index, url, &n)?, &star)
                .map(|e| (e.name.clone(), e.version.clone()))
        } else {
            registry::best(&registry::entries(index, url, &n)?, &star)
                .map(|e| (e.name.clone(), e.version.clone()))
        };
        if let Some((name, version)) = newest {
            let v = version.to_string();
            let desc = api
                .and_then(|a| registry::description(a, &name, &v, native))
                .unwrap_or_default();
            out.push((name, v, desc));
        }
    }
    Ok(out)
}

/// `nabi search [--native] [--registry <url>] <query>..`: `name version -
/// description` for each package whose name, description or a keyword
/// holds every word of the query, as the registry's search API orders
/// them; by name alone with --offline or a registry without that API.
pub(crate) fn cmd_search(g: &Global, args: &[String]) -> Result<i32, String> {
    let (vals, sw, args) = flags(args, &["--registry"], &["--native"])?;
    let words: Vec<&str> = args.iter().flat_map(|w| w.split_whitespace()).collect();
    if words.is_empty() {
        return Err("usage: nabi search [--native] [--registry <url>] <query>..".into());
    }
    let q = words.join(" ");
    if words.len() > MAX_WORDS {
        return Err(format!(
            "the query has {} words, and a search takes at most {MAX_WORDS}: keep the words \
             that matter, as `nabi search json parser`",
            words.len()
        ));
    }
    if q.len() > MAX_QUERY {
        return Err(format!(
            "the query is {} bytes, and a search takes at most {MAX_QUERY}: use fewer or \
             shorter words, as `nabi search json parser`",
            q.len()
        ));
    }
    let native = sw.iter().any(|s| s == "--native");
    let url = index_url(val(&vals, "--registry"));
    let index = registry::open(&home(), &url, g.offline, g.quiet)?;
    let api = if g.offline {
        None
    } else {
        registry::api(&home(), &url, true).ok()
    };
    let found = match api.as_deref().map(|a| search_api(a, &q, native)) {
        Some(r) => r?,
        None => None,
    };
    let rows = match found {
        Some(rows) => rows,
        None => search_names(&index, &url, api.as_deref(), &words, native)?,
    };
    for (name, v, d) in rows {
        if d.is_empty() {
            println!("{name} {v}");
        } else {
            println!("{name} {v} - {d}");
        }
    }
    Ok(0)
}
