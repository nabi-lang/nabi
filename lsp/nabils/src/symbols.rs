//! The items of a package: workspace symbols, implementations and type
//! definitions.

#[allow(clippy::wildcard_imports)]
use crate::*;

use nabic_ast::{FnDef, ImplDef, TyKind};
use nabic_hir::{HirModule, HirTy};

/// A declaration: name, LSP kind, its keyword (the item's span start),
/// the item's extent and its name, in file `path`; `container` the
/// impl's type, the trait or the module.
#[derive(Clone)]
pub(crate) struct Decl {
    pub(crate) name: String,
    pub(crate) kind: u32,
    pub(crate) path: String,
    pub(crate) start: usize,
    pub(crate) extent: (usize, usize),
    pub(crate) at: (usize, usize),
    pub(crate) container: Option<String>,
}

/// The package's own files in `a` (its user files and, beside a library
/// mounted as a dependency, the rest of `src/`), `key`'s package.
pub(crate) fn own_files<'a>(a: &'a Analysis, key: &str) -> Vec<(&'a str, &'a str)> {
    let src = nabic_interface::discover(Path::new(key))
        .ok()
        .filter(|p| !p.anonymous)
        .map(|p| std::path::absolute(&p.dir).unwrap_or(p.dir).join("src"));
    let user: Vec<&str> = a
        .sources
        .iter()
        .filter(|f| f.package.is_empty())
        .filter_map(|f| a.source_map.file(f.file_id).map(|(p, _)| p.as_str()))
        .collect();
    let mut out: Vec<(&str, &str)> = Vec::new();
    for (p, t) in a.source_map.files() {
        let under = src.as_deref().is_some_and(|d| Path::new(p).starts_with(d));
        if (user.contains(&p.as_str()) || under) && !out.iter().any(|(q, _)| q == p) {
            out.push((p.as_str(), t.as_str()));
        }
    }
    out
}

/// Every item of file `path` (`text`): functions, types, traits and
/// their methods, consts, statics, aliases, impl methods, through inline
/// modules.
pub(crate) fn decls(path: &str, text: &str) -> Vec<Decl> {
    let program = parse_doc(text, path);
    let (toks, _) = Lexer::new(text, path.to_owned()).lex_all();
    let shape = Shape { text, toks };
    let mut out = Vec::new();
    items(&shape, path, &program.items, None, &mut out);
    out
}

fn items(shape: &Shape<'_>, path: &str, list: &[Item], module: Option<&str>, out: &mut Vec<Decl>) {
    let text = shape.text;
    let mut push = |name: &str, kind: u32, span: Span, container: Option<String>| {
        let start = span.start as usize;
        let extent = shape.extent(start);
        let at = name_range(text, start, name)
            .filter(|r| r.1 <= extent.1)
            .unwrap_or((start, span.end as usize));
        out.push(Decl {
            name: name.to_owned(),
            kind,
            path: path.to_owned(),
            start,
            extent: (extent.0, extent.1.max(at.1)),
            at,
            container,
        });
    };
    let here = || module.map(str::to_owned);
    let mut nested = Vec::new();
    for item in list {
        match item {
            Item::Fn(f) => push(&f.name, 12, f.span, here()),
            Item::Struct(s) => push(&s.name, 23, s.span, here()),
            Item::Union(u) => push(&u.name, 23, u.span, here()),
            Item::Enum(e) => push(&e.name, 10, e.span, here()),
            Item::Trait(t) => {
                push(&t.name, 11, t.span, here());
                for i in &t.items {
                    if let TraitItem::Method(f) = i {
                        push(&f.name, 6, f.span, Some(t.name.clone()));
                    }
                }
            }
            Item::Impl(i) => {
                // A derive's impl (spanning its attribute) is generated.
                let head = text.get(i.span.start as usize..).unwrap_or("");
                if !(head.starts_with("impl") || head.starts_with("unsafe")) {
                    continue;
                }
                let owner = impl_owner(i);
                for m in &i.items {
                    if let ImplItem::Method(f) = m {
                        push(&f.name, 6, f.span, owner.clone());
                    }
                }
            }
            Item::Const(c) => push(&c.name, 14, c.span, here()),
            Item::Static(s) => push(&s.name, 13, s.span, here()),
            Item::TypeAlias(t) => push(&t.name, 26, t.span, here()),
            Item::Mod(m) => {
                if let Some(inner) = &m.items {
                    push(&m.name, 2, m.span, here());
                    nested.push((inner, m.name.as_str()));
                }
            }
            Item::Use(_) | Item::Extern(_) => {}
        }
    }
    for (inner, name) in nested {
        items(shape, path, inner, Some(name), out);
    }
}

/// The name of an impl's type (`P` of `impl Tr for m::P<T>`).
fn impl_owner(i: &ImplDef) -> Option<String> {
    match &i.self_ty.kind {
        TyKind::Path(p) => p.segments.last().map(|s| s.name.clone()),
        _ => None,
    }
}

/// Does `name` hold the characters of `query` in order (case ignored)?
pub(crate) fn fuzzy(name: &str, query: &str) -> bool {
    let mut chars = name.chars().flat_map(char::to_lowercase);
    query
        .chars()
        .flat_map(char::to_lowercase)
        .all(|q| chars.any(|c| c == q))
}

/// An LSP `SymbolInformation` of `d` in `text`.
pub(crate) fn symbol_json(d: &Decl, uri: &str, text: &str) -> Json {
    let loc = location_at(uri, text, d.at.0, d.at.1);
    let mut fields = vec![
        ("name".to_owned(), Json::str(d.name.as_str())),
        ("kind".to_owned(), Json::num(d.kind)),
        ("location".to_owned(), loc),
    ];
    if let Some(c) = &d.container {
        fields.push(("containerName".to_owned(), Json::str(c.as_str())));
    }
    Json::Obj(fields)
}

/// The traits, impls and methods of the package's files `files` (path
/// and text) that `textDocument/implementation` at `name` (the
/// identifier at byte `start` of file `key`) finds: a trait's impls, a
/// trait method's implementations, a type's impls.
pub(crate) fn implementations(
    files: &[(String, String)],
    key: &str,
    name: &str,
    start: usize,
    method_of: Option<&str>,
) -> Vec<(String, usize, usize)> {
    let parsed: Vec<(&str, &str, nabic_ast::Program)> = files
        .iter()
        .map(|(p, t)| (p.as_str(), t.as_str(), parse_doc(t, p)))
        .collect();
    let mut traits = Vec::new();
    let mut methods = Vec::new();
    let mut types = Vec::new();
    for (p, t, program) in &parsed {
        each_item(&program.items, &mut |item| match item {
            Item::Trait(tr) => {
                traits.push(tr.name.clone());
                for i in &tr.items {
                    if let TraitItem::Method(f) = i {
                        if f.name == name {
                            let at = name_range(t, f.span.start as usize, name);
                            methods.push((
                                tr.name.clone(),
                                *p == key && at.is_some_and(|r| r.0 == start),
                            ));
                        }
                    }
                }
            }
            Item::Struct(s) => types.push(s.name.clone()),
            Item::Enum(e) => types.push(e.name.clone()),
            Item::Union(u) => types.push(u.name.clone()),
            _ => {}
        });
    }
    // A trait method: at its declaration, or a call the check resolved
    // into an impl of the trait (`method_of`).
    let of_trait: Option<String> = methods
        .iter()
        .find(|(_, decl)| *decl)
        .map(|(tr, _)| tr.clone())
        .or_else(|| method_of.map(str::to_owned));
    let mut out = Vec::new();
    for (p, t, program) in &parsed {
        each_item(&program.items, &mut |item| {
            let Item::Impl(i) = item else { return };
            let tr = i
                .trait_path
                .as_ref()
                .and_then(|tp| tp.segments.last())
                .map(|s| s.name.as_str());
            let impl_at = |n: &str| {
                let s = i.self_ty.span.start as usize;
                name_range(t, s, n).filter(|r| r.0 < i.self_ty.span.end as usize)
            };
            if let Some(of) = &of_trait {
                if tr != Some(of.as_str()) {
                    return;
                }
                for m in &i.items {
                    if let ImplItem::Method(f) = m {
                        if f.name == name {
                            if let Some((s, e)) = name_range(t, f.span.start as usize, name) {
                                out.push(((*p).to_owned(), s, e));
                            }
                        }
                    }
                }
                return;
            }
            let owner = impl_owner(i);
            let hit = if traits.iter().any(|x| x == name) {
                tr == Some(name)
            } else {
                types.iter().any(|x| x == name) && owner.as_deref() == Some(name)
            };
            if hit {
                let at = owner.as_deref().and_then(impl_at);
                let (s, e) = at.unwrap_or((i.span.start as usize, i.span.start as usize + 4));
                out.push(((*p).to_owned(), s, e));
            }
        });
    }
    out.sort();
    out.dedup();
    out
}

/// `f` on every item of `list`, through inline modules.
fn each_item<'a>(list: &'a [Item], f: &mut impl FnMut(&'a Item)) {
    for item in list {
        f(item);
        if let Item::Mod(m) = item {
            if let Some(inner) = &m.items {
                each_item(inner, f);
            }
        }
    }
}

/// The trait whose impl holds method `f` in file `text`, by the
/// method's span.
pub(crate) fn trait_of(text: &str, path: &str, f: Span) -> Option<String> {
    let program = parse_doc(text, path);
    let mut found = None;
    each_item(&program.items, &mut |item| {
        let Item::Impl(i) = item else { return };
        let has = i
            .items
            .iter()
            .any(|m| matches!(m, ImplItem::Method(g) if same_fn(g, f)));
        if has {
            found = i
                .trait_path
                .as_ref()
                .and_then(|tp| tp.segments.last())
                .map(|s| s.name.clone());
        }
    });
    found
}

const fn same_fn(g: &FnDef, f: Span) -> bool {
    g.span.start == f.start && g.span.end == f.end
}

/// The type of the value at `off` of `text` (buffer `key` as `a`
/// checked it): an expression's, else a binding's.
pub(crate) fn value_ty(a: &Analysis, key: &str, text: &str, off: usize) -> Option<HirTy> {
    let hir = a.hir.as_ref()?;
    let at = |s: Span| (s.start as usize..s.end as usize).contains(&off);
    if let Some(e) = a.find_expr(key, at, false) {
        return Some(e.ty.clone());
    }
    let (name, _) = ident_at(text, off)?;
    if let Some(t) = nabic_tools::hover::let_site_ty(a, key, text, name, off) {
        return Some(t);
    }
    // A parameter or another local of the buffer's functions.
    hir.functions
        .iter()
        .filter(|f| a.file(f.span).is_some_and(|(p, _)| p == key))
        .find_map(|f| f.locals.iter().find(|l| l.name.as_deref() == Some(name)))
        .map(|l| l.ty.clone())
}

/// The declarations of the structs and enums `t` names, its type
/// arguments included: file, its text and the name's range.
pub(crate) fn type_decls<'a>(a: &'a Analysis, t: &HirTy) -> Vec<(String, &'a str, usize, usize)> {
    let Some(hir) = a.hir.as_ref() else {
        return Vec::new();
    };
    let mut spans = Vec::new();
    collect(hir, t, &mut spans, 0);
    let mut out: Vec<(String, &str, usize, usize)> = Vec::new();
    for (span, name) in spans {
        let Some((file, text)) = a.file(span) else {
            continue;
        };
        if span.is_dummy() {
            continue;
        }
        let base = short_name(name.split("__").next().unwrap_or(&name));
        let (s, e) = name_range(text, span.start as usize, base)
            .unwrap_or((span.start as usize, span.end as usize));
        if !out.iter().any(|(f, _, x, _)| f == file && *x == s) {
            out.push((file.clone(), text.as_str(), s, e));
        }
    }
    out
}

fn collect(hir: &HirModule, t: &HirTy, out: &mut Vec<(Span, String)>, depth: u32) {
    if depth > 8 {
        return;
    }
    let inner: Vec<&HirTy> = match t {
        HirTy::Struct(id) => match hir.structs.iter().find(|s| s.id == *id) {
            Some(s) => {
                out.push((s.span, s.name.clone()));
                s.generic_args.iter().collect()
            }
            None => Vec::new(),
        },
        HirTy::Enum(id) => match hir.enums.iter().find(|e| e.id == *id) {
            Some(e) => {
                out.push((e.span, e.name.clone()));
                e.generic_args.iter().collect()
            }
            None => Vec::new(),
        },
        HirTy::Sum(ts) | HirTy::Tuple(ts) => ts.iter().collect(),
        HirTy::Array(x, _) | HirTy::GcBuf(x) => vec![&**x],
        HirTy::Throws { ok, err } => vec![&**ok, &**err],
        _ => Vec::new(),
    };
    for x in inner {
        collect(hir, x, out, depth + 1);
    }
}

impl<W: Write> Server<W> {
    /// `textDocument/typeDefinition`: the declarations of the types of
    /// the value at `off` of buffer `doc` (file `key`).
    pub(crate) fn type_definition(&self, doc: &Doc, key: &str, off: usize) -> Option<Json> {
        let a = doc.good.as_ref()?;
        let (vtext, voff) = view(a, key, &doc.text, off)?;
        let ty = value_ty(a, key, vtext, voff)?;
        let locs = type_decls(a, &ty)
            .into_iter()
            .filter_map(|(file, t, from, to)| self.located(&file, t, from, to))
            .collect();
        Some(Json::Arr(locs))
    }

    /// `textDocument/implementation` at `off` of buffer `doc` (file
    /// `key`): see `implementations`; a method of no trait is its own.
    pub(crate) fn implementation(&self, doc: &Doc, key: &str, off: usize) -> Option<Json> {
        let a = doc.good.as_ref()?;
        let (vtext, voff) = view(a, key, &doc.text, off)?;
        let (name, start) = ident_at(&doc.text, off)?;
        let method = ident_at(vtext, voff)
            .and_then(|(_, s)| member_at(a, key, vtext, name, s))
            .and_then(|m| match m {
                Member::Method(f) => Some(f),
                Member::Field(..) => None,
            });
        let of = method.and_then(|f| {
            let (path, text) = a.file(f.span)?;
            trait_of(text, path, f.span)
        });
        let files = self.texts_now(&own_files(a, key));
        let found = implementations(&files, key, name, start, of.as_deref());
        if let (true, Some(f)) = (found.is_empty(), method) {
            let (path, text) = a.file(f.span)?;
            let (from, to) = name_range(text, f.span.start as usize, name)?;
            return Some(Json::Arr(
                self.located(path, text, from, to).into_iter().collect(),
            ));
        }
        let locs = found
            .into_iter()
            .filter_map(|(path, from, to)| {
                let text = &files.iter().find(|(q, _)| *q == path)?.1;
                Some(location_at(&self.uri_of(&path), text, from, to))
            })
            .collect();
        Some(Json::Arr(locs))
    }

    /// The URI of file `path`: an open buffer's as the editor spells it.
    pub(crate) fn uri_of(&self, path: &str) -> String {
        self.docs
            .keys()
            .find(|u| uri_path(u) == Path::new(path))
            .cloned()
            .unwrap_or_else(|| path_uri(Path::new(path)))
    }

    /// `files` (path, text in a check) with an open buffer's text now.
    pub(crate) fn texts_now(&self, files: &[(&str, &str)]) -> Vec<(String, String)> {
        files
            .iter()
            .map(|(p, t)| {
                let open = self
                    .docs
                    .iter()
                    .find(|(u, _)| uri_path(u) == Path::new(p))
                    .map(|(_, d)| d.text.clone());
                ((*p).to_owned(), open.unwrap_or_else(|| (*t).to_owned()))
            })
            .collect()
    }

    /// The location of `from..to` of file `path`, whose text in a check
    /// is `text`, in its text now; `None` when edited since.
    pub(crate) fn located(&self, path: &str, text: &str, from: usize, to: usize) -> Option<Json> {
        let open = self
            .docs
            .iter()
            .find(|(u, _)| uri_path(u) == Path::new(path));
        let Some((uri, d)) = open else {
            return Some(location_at(&path_uri(Path::new(path)), text, from, to));
        };
        if d.text == text {
            return Some(location_at(uri, text, from, to));
        }
        let delta = Delta::new(text, &d.text);
        Some(location_at(
            uri,
            &d.text,
            delta.to_new(from)?,
            delta.to_new(to)?,
        ))
    }

    /// `workspace/symbol`: the items of the packages of the open buffers
    /// whose names hold `query`'s characters in order.
    pub(crate) fn workspace_symbols(&self, query: &str) -> Json {
        let mut seen: Vec<String> = Vec::new();
        let mut out = Vec::new();
        let mut keys: Vec<&String> = self.docs.keys().collect();
        keys.sort();
        for uri in keys {
            let Some(a) = self.docs[uri].good.as_ref() else {
                continue;
            };
            let key = uri_path(uri).display().to_string();
            for (path, text) in self.texts_now(&own_files(a, &key)) {
                if seen.contains(&path) {
                    continue;
                }
                for d in decls(&path, &text).iter().filter(|d| fuzzy(&d.name, query)) {
                    out.push(symbol_json(d, &self.uri_of(&path), &text));
                }
                seen.push(path);
            }
        }
        Json::Arr(out)
    }
}
