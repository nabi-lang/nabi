//! Document links: web addresses, and `mod name;` to its file.

#[allow(clippy::wildcard_imports)]
use crate::*;

/// LSP `DocumentLink`s of buffer `path`, text `text`.
pub(crate) fn document_links(text: &str, path: &Path) -> Vec<Json> {
    let mut out: Vec<(usize, usize, String)> = urls(text);
    if path.extension().is_some_and(|x| x == "nabi") {
        let (toks, _) = Lexer::new(text, "").lex_all();
        let program = nabic_parser::parse_program(&toks, "").0;
        let dir = sub_dir(path);
        mods(&toks, &program.items, &dir, &mut out);
    }
    out.sort_by_key(|l| l.0);
    out.into_iter()
        .map(|(s, e, target)| {
            Json::obj([("range", range(text, s, e)), ("target", Json::Str(target))])
        })
        .collect()
}

/// Every `http://` / `https://` address of `text`, its bytes and itself.
fn urls(text: &str) -> Vec<(usize, usize, String)> {
    let mut out = Vec::new();
    let mut from = 0;
    while let Some(i) = text[from..].find("http") {
        let s = from + i;
        let rest = &text[s..];
        let body = ["https://", "http://"]
            .into_iter()
            .find(|p| rest.starts_with(p))
            .map(str::len);
        let word = text[..s].chars().next_back().is_some_and(is_ident_char);
        let Some(head) = body.filter(|_| !word) else {
            from = s + 4;
            continue;
        };
        let len = rest
            .find(|c: char| c.is_whitespace() || "\"'`<>()[]{}\\".contains(c))
            .unwrap_or(rest.len());
        let url = rest[..len].trim_end_matches(['.', ',', ';', ':', '!', '?']);
        if url.len() > head {
            out.push((s, s + url.len(), url.to_owned()));
        }
        from = s + len.max(4);
    }
    out
}

/// Where the `mod name;` of the module in file `path` look: beside a
/// package's root file (or a file outside any package), else in the
/// folder named after the file.
fn sub_dir(path: &Path) -> PathBuf {
    let beside = path.parent().map(Path::to_path_buf).unwrap_or_default();
    let Ok(pkg) = nabic_interface::discover(path) else {
        return beside;
    };
    let same = |a: &Path| {
        let abs = |p: &Path| std::path::absolute(p).unwrap_or_else(|_| p.to_path_buf());
        abs(a) == abs(path)
            || std::fs::canonicalize(a)
                .ok()
                .is_some_and(|c| std::fs::canonicalize(path).is_ok_and(|p| p == c))
    };
    if pkg.anonymous || same(&pkg.root) || pkg.library.as_deref().is_some_and(same) {
        beside
    } else {
        path.with_extension("")
    }
}

/// The `mod name;` of `items`, whose submodules live in `dir`, linked
/// to the files that exist.
fn mods(
    toks: &[nabic_lexer::Token],
    items: &[Item],
    dir: &Path,
    out: &mut Vec<(usize, usize, String)>,
) {
    for item in items {
        let Item::Mod(m) = item else {
            continue;
        };
        if let Some(inner) = &m.items {
            mods(toks, inner, &dir.join(&m.name), out);
            continue;
        }
        let custom = m
            .attrs
            .iter()
            .find(|a| a.path == ["path"])
            .and_then(|a| match &a.body {
                nabic_ast::AttrBody::Args(args) => match args.as_slice() {
                    [nabic_ast::AttrArg::Lit(nabic_ast::Literal::Str(p))] => Some(p.clone()),
                    _ => None,
                },
                _ => None,
            });
        let file = custom.map_or_else(|| dir.join(format!("{}.nabi", m.name)), |p| dir.join(p));
        if !file.is_file() || m.span.is_dummy() {
            continue;
        }
        let first = toks.partition_point(|t| t.span.start < m.span.start);
        let name = toks[first..]
            .iter()
            .find(|t| matches!(&t.kind, TokenKind::Ident(n) if *n == m.name));
        if let Some(t) = name {
            out.push((t.span.start as usize, t.span.end as usize, path_uri(&file)));
        }
    }
}
