//! Call hierarchy within a package: the functions a function calls and
//! those that call it, from the calls of the check's HIR.
//!
//! An item is a function's declaration, by file and keyword offset
//! (`data`); every generic instance of it counts as it.

use crate::symbols::{Decl, decls, own_files};
#[allow(clippy::wildcard_imports)]
use crate::*;
use nabic_hir::HirFunction;

/// The function the identifier at `off` of `text` (buffer `key` as `a`
/// checked it) names: a method by its receiver, a call or a reference
/// by its callee, else the declaration there.
pub(crate) fn fn_at<'a>(
    a: &'a Analysis,
    key: &str,
    text: &str,
    off: usize,
) -> Option<&'a HirFunction> {
    let hir = a.hir.as_ref()?;
    let (ident, start) = ident_at(text, off)?;
    if let Some(Member::Method(f)) = member_at(a, key, text, ident, start) {
        return Some(f);
    }
    let at = |s: Span| (s.start as usize..s.end as usize).contains(&off);
    let called = a.find_expr(key, at, false).and_then(|e| match &e.kind {
        HirExprKind::Call { callee, .. } | HirExprKind::FnRef(callee) => hir
            .functions
            .iter()
            .find(|f| f.id == *callee && short_name(&f.name) == ident),
        _ => None,
    });
    called.or_else(|| {
        hir.functions.iter().find(|f| {
            a.file(f.span).is_some_and(|(p, _)| p == key)
                && name_range(text, f.span.start as usize, ident)
                    .is_some_and(|(s, e)| s == start && e <= text.len())
                && short_name(&f.name) == ident
        })
    })
}

/// Declarations by file, parsed once.
#[derive(Default)]
pub(crate) struct Decls {
    by_file: Vec<(String, Vec<Decl>)>,
}

impl Decls {
    fn of(&mut self, path: &str, text: &str) -> &[Decl] {
        if let Some(at) = self.by_file.iter().position(|(p, _)| p == path) {
            return &self.by_file[at].1;
        }
        self.by_file.push((path.to_owned(), decls(path, text)));
        &self.by_file[self.by_file.len() - 1].1
    }

    /// The function declared with its keyword at `start` of `path`.
    fn at(&mut self, path: &str, text: &str, start: usize) -> Option<Decl> {
        self.of(path, text)
            .iter()
            .find(|d| d.start == start && matches!(d.kind, 6 | 12))
            .cloned()
    }

    /// The innermost function of `path` whose extent holds `off`.
    fn around(&mut self, path: &str, text: &str, off: usize) -> Option<Decl> {
        self.of(path, text)
            .iter()
            .filter(|d| matches!(d.kind, 6 | 12) && d.extent.0 <= off && off < d.extent.1)
            .min_by_key(|d| d.extent.1 - d.extent.0)
            .cloned()
    }
}

/// An LSP `CallHierarchyItem` of `d` in `text`.
pub(crate) fn item_json(d: &Decl, text: &str) -> Json {
    let mut fields = vec![
        ("name".to_owned(), Json::str(d.name.as_str())),
        ("kind".to_owned(), Json::num(d.kind)),
        ("uri".to_owned(), Json::str(path_uri(Path::new(&d.path)))),
        ("range".to_owned(), range(text, d.extent.0, d.extent.1)),
        ("selectionRange".to_owned(), range(text, d.at.0, d.at.1)),
        (
            "data".to_owned(),
            Json::obj([
                ("path", Json::str(d.path.as_str())),
                (
                    "start",
                    Json::num(u32::try_from(d.start).unwrap_or(u32::MAX)),
                ),
            ]),
        ),
    ];
    if let Some(c) = &d.container {
        fields.insert(2, ("detail".to_owned(), Json::str(c.as_str())));
    }
    Json::Obj(fields)
}

/// The item of function `f` of `a`, when the package declares it.
pub(crate) fn prepare(a: &Analysis, key: &str, f: &HirFunction) -> Option<Json> {
    let (path, text) = a.file(f.span)?;
    if !own_files(a, key).iter().any(|(p, _)| p == path) {
        return None;
    }
    let d = Decls::default().at(path, text, f.span.start as usize)?;
    Some(item_json(&d, text))
}

/// A call of `a`: the file, the call's span and the callee.
struct Site<'a> {
    path: &'a str,
    text: &'a str,
    span: Span,
    callee: &'a HirFunction,
}

/// Every call in the package's files of `a` (`key`'s package), once
/// per place and callee.
fn sites<'a>(a: &'a Analysis, key: &str) -> Vec<Site<'a>> {
    let Some(hir) = a.hir.as_ref() else {
        return Vec::new();
    };
    let own = own_files(a, key);
    let mut out: Vec<Site<'a>> = Vec::new();
    for f in &hir.functions {
        let Some(body) = &f.body else { continue };
        nabic_hir::each_block(body, &mut |e| {
            let HirExprKind::Call { callee, .. } = &e.kind else {
                return;
            };
            if e.span.is_dummy() {
                return;
            }
            let Some((path, text)) = a.file(e.span) else {
                return;
            };
            if !own.iter().any(|(p, _)| p == path) {
                return;
            }
            let Some(g) = hir.functions.iter().find(|g| g.id == *callee) else {
                return;
            };
            let dup = out
                .iter()
                .any(|s| s.span == e.span && s.callee.span == g.span);
            if !dup {
                out.push(Site {
                    path,
                    text,
                    span: e.span,
                    callee: g,
                });
            }
        });
    }
    out
}

/// The callee's name at call `s`, else the whole call.
fn name_at(s: &Site<'_>) -> (usize, usize) {
    let (from, to) = (s.span.start as usize, s.span.end as usize);
    name_range(s.text, from, short_name(&s.callee.name))
        .filter(|r| r.1 <= to)
        .unwrap_or((from, to))
}

/// `callHierarchy/incomingCalls` of the function declared at `start` of
/// `path`: the callers, each with its calls' ranges.
pub(crate) fn incoming(a: &Analysis, key: &str, path: &str, start: usize) -> Json {
    let mut decls = Decls::default();
    let mut found: Vec<(Decl, &str, Vec<Json>)> = Vec::new();
    for s in sites(a, key) {
        let is_target = s.callee.span.start as usize == start
            && a.file(s.callee.span).is_some_and(|(p, _)| p == path);
        if !is_target {
            continue;
        }
        let (from, to) = name_at(&s);
        // Top-level code: the file's implicit `main`, at the call.
        let caller = decls.around(s.path, s.text, from).unwrap_or_else(|| Decl {
            name: "main".to_owned(),
            kind: 12,
            path: s.path.to_owned(),
            start: from,
            extent: (from, to),
            at: (from, to),
            container: None,
        });
        let r = range(s.text, from, to);
        match found
            .iter_mut()
            .find(|(d, _, _)| d.path == caller.path && d.start == caller.start)
        {
            Some((_, _, ranges)) => ranges.push(r),
            None => found.push((caller, s.text, vec![r])),
        }
    }
    Json::Arr(
        found
            .into_iter()
            .map(|(d, text, ranges)| {
                Json::obj([
                    ("from", item_json(&d, text)),
                    ("fromRanges", Json::Arr(ranges)),
                ])
            })
            .collect(),
    )
}

/// `callHierarchy/outgoingCalls` of the function declared at `start` of
/// `path`: the package's functions its body calls, closures in it
/// included.
pub(crate) fn outgoing(a: &Analysis, key: &str, path: &str, start: usize) -> Json {
    let Some(text) = a.text_of(path) else {
        return Json::Arr(Vec::new());
    };
    let mut decls = Decls::default();
    let Some(me) = decls.at(path, text, start) else {
        return Json::Arr(Vec::new());
    };
    let own = own_files(a, key);
    let mut found: Vec<(Decl, &str, Vec<Json>)> = Vec::new();
    for s in sites(a, key) {
        let off = s.span.start as usize;
        if s.path != path || off < me.extent.0 || off >= me.extent.1 {
            continue;
        }
        // Inside a function nested in this one: that one's call.
        if decls
            .around(path, text, off)
            .is_some_and(|d| d.start != me.start)
        {
            continue;
        }
        let Some((cpath, ctext)) = a.file(s.callee.span) else {
            continue;
        };
        if !own.iter().any(|(p, _)| p == cpath) {
            continue;
        }
        let Some(callee) = decls.at(cpath, ctext, s.callee.span.start as usize) else {
            continue;
        };
        let (from, to) = name_at(&s);
        let r = range(s.text, from, to);
        match found
            .iter_mut()
            .find(|(d, _, _)| d.path == callee.path && d.start == callee.start)
        {
            Some((_, _, ranges)) => ranges.push(r),
            None => found.push((callee, ctext, vec![r])),
        }
    }
    Json::Arr(
        found
            .into_iter()
            .map(|(d, text, ranges)| {
                Json::obj([
                    ("to", item_json(&d, text)),
                    ("fromRanges", Json::Arr(ranges)),
                ])
            })
            .collect(),
    )
}

impl<W: Write> Server<W> {
    /// `callHierarchy/incomingCalls` / `outgoingCalls` of `item`, from
    /// the check of a buffer that read its file.
    pub(crate) fn calls(&self, method: &str, item: &Json) -> Json {
        let data = item.get("data");
        let (Some(path), Some(start)) = (data.get("path").as_str(), data.get("start").as_u32())
        else {
            return Json::Arr(Vec::new());
        };
        let mine = item.get("uri").as_str().map(uri_path);
        let mut docs: Vec<(&String, &Doc)> = self.docs.iter().collect();
        // The item's own buffer first.
        docs.sort_by_key(|(u, _)| (mine.as_deref() != Some(uri_path(u).as_path()), (*u).clone()));
        let found = docs.into_iter().find_map(|(u, d)| {
            let a = d.good.as_ref()?;
            // The analysis's own spelling of the path: a client may send
            // `\\` or `/` on windows.
            let (p, _) = a
                .source_map
                .files()
                .iter()
                .find(|(p, _)| Path::new(p) == Path::new(path))?;
            Some((uri_path(u).display().to_string(), a, p.as_str()))
        });
        let Some((key, a, path)) = found else {
            return Json::Arr(Vec::new());
        };
        let start = start as usize;
        if method == "callHierarchy/incomingCalls" {
            incoming(a, &key, path, start)
        } else {
            outgoing(a, &key, path, start)
        }
    }
}
