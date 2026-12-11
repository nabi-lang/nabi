//! `nabi tree`: the resolved dependency graph as a tree.

#[allow(clippy::wildcard_imports)]
use crate::*;
use std::fmt::Write as _;

/// One line of the tree: a package and what it depends on (or, inverted,
/// what depends on it), by index; 0 is the root.
struct Node {
    label: String,
    next: Vec<usize>,
}

/// `nabi tree [path] [--dev] [--depth <n>] [--invert <name>] [feature
/// options]`.
pub(crate) fn cmd_tree(g: &Global, args: &[String]) -> Result<i32, String> {
    let mut opts = options(g);
    let args = feature_flags(args, &mut opts)?;
    let (vals, sw, pos) = flags(&args, &["--depth", "--invert", "-i"], &["--dev"])?;
    if pos.len() > 1 {
        return Err(format!("unexpected argument `{}`", pos[1]));
    }
    let depth = match val(&vals, "--depth") {
        Some(d) => Some(d.parse::<usize>().map_err(|_| {
            format!("`--depth` takes a number of levels, not `{d}`: e.g. `nabi tree --depth 1`")
        })?),
        None => None,
    };
    let invert = val(&vals, "--invert").or_else(|| val(&vals, "-i"));
    let target = target_for(g, pos.first().map(String::as_str))?;
    opts.dev = sw.iter().any(|s| s == "--dev");
    let graph = resolve::resolve(&home(), &target.ctx, &opts)?;
    let root = root_label(&target);
    let mut nodes = vec![Node {
        label: root,
        next: Vec::new(),
    }];
    nodes.extend(graph.packages.iter().map(|p| Node {
        label: label(p),
        next: Vec::new(),
    }));
    // What a dependent calls a package is one package in a build.
    let find = |code: &String| {
        (graph.packages.iter())
            .position(|p| p.code == *code || p.aliases.contains(code))
            .map(|i| i + 1)
    };
    let mut edges: Vec<(usize, usize)> =
        graph.deps.iter().filter_map(find).map(|d| (0, d)).collect();
    for (i, p) in graph.packages.iter().enumerate() {
        edges.extend(p.deps.iter().filter_map(find).map(|d| (i + 1, d)));
    }
    let start = if let Some(name) = invert {
        let at = (graph.packages.iter())
            .position(|p| manifest::same(&p.name, name))
            .ok_or_else(|| {
                format!("`{name}` is not in the dependency graph; `nabi tree` shows what is")
            })?;
        at + 1
    } else {
        0
    };
    for (from, to) in edges {
        if invert.is_some() {
            nodes[to].next.push(from);
        } else {
            nodes[from].next.push(to);
        }
    }
    let labels: Vec<String> = nodes.iter().map(|n| n.label.clone()).collect();
    for n in &mut nodes {
        n.next.sort_by(|a, b| labels[*a].cmp(&labels[*b]));
        n.next.dedup();
    }
    let mut out = String::new();
    let mut shown = vec![false; nodes.len()];
    draw(&nodes, start, "", depth, 0, &mut shown, &mut out);
    print!("{out}");
    Ok(0)
}

/// The top line: the package's name and version, or the environment.
fn root_label(target: &Target) -> String {
    let m = &target.ctx.manifest;
    match (&m.name, &m.version, &target.env) {
        (_, _, Some(e)) => format!("environment `{e}`"),
        (Some(n), Some(v), None) => format!("{n} v{v}"),
        (Some(n), None, None) => n.clone(),
        (None, _, None) => (target.ctx.base.file_name())
            .map_or_else(|| ".".to_owned(), |n| n.to_string_lossy().into_owned()),
    }
}

/// `name v<version>`, where it comes from unless the default index, and
/// its features.
fn label(p: &resolve::Resolved) -> String {
    let mut s = p.name.clone();
    if let Some(v) = &p.version {
        let _ = write!(s, " v{v}");
    }
    if let Some(rest) = p.source.strip_prefix("git+") {
        let (url, commit) = rest.rsplit_once('#').unwrap_or((rest, ""));
        let short: String = commit.chars().take(7).collect();
        let _ = write!(s, " (git {url}#{short})");
    } else if let Some(dir) = p.source.strip_prefix("path+") {
        let _ = write!(s, " (path {})", shown(Path::new(dir)));
    } else if let Some(index) = p.source.strip_prefix("registry+")
        && !registry::same_index(index, registry::DEFAULT)
    {
        let _ = write!(s, " ({index})");
    }
    if p.code != p.name {
        let _ = write!(s, " as {}", p.code);
    }
    if !p.features.is_empty() {
        let _ = write!(s, " [{}]", p.features.join(", "));
    }
    s
}

/// Node `i` and, below it, what it leads to; one already drawn with its
/// children is marked `(*)` and not drawn again.
fn draw(
    nodes: &[Node],
    i: usize,
    prefix: &str,
    depth: Option<usize>,
    level: usize,
    shown: &mut [bool],
    out: &mut String,
) {
    let n = &nodes[i];
    let more = !n.next.is_empty() && depth.is_none_or(|d| level < d);
    if shown[i] && more {
        let _ = writeln!(out, "{} (*)", n.label);
        return;
    }
    let _ = writeln!(out, "{}", n.label);
    if !more {
        return;
    }
    shown[i] = true;
    for (k, &c) in n.next.iter().enumerate() {
        let last = k + 1 == n.next.len();
        out.push_str(prefix);
        out.push_str(if last { "└── " } else { "├── " });
        let inner = format!("{prefix}{}", if last { "    " } else { "│   " });
        draw(nodes, c, &inner, depth, level + 1, shown, out);
    }
}
