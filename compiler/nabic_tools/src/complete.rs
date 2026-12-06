//! Completion, shared by the language server and the REPL: members after
//! `recv.`, path items after `a::b::` (and in `use`), else the names in
//! scope, then what a `use` would bring in.

use crate::analysis::{Analysis, doc_block, each_block, item_sig, short_name, signature, ty_name};
use crate::cursor::{Delta, is_ident_char, locals, parse_doc, receiver_start};
use crate::members::{Kind, Members, type_key};
use nabic_ast::{FnDef, Item};
use nabic_core::{HashMap, HashSet};
use nabic_diagnostic::Span;
use nabic_hir::{HirFunction, HirTy};
use nabic_lexer::TokenKind as K;
use std::path::Path;

/// A completion candidate.
#[derive(Clone, Debug, Default)]
pub struct Candidate {
    pub label: String,
    /// LSP `CompletionItemKind`.
    pub kind: u32,
    pub detail: String,
    pub origin: Origin,
    /// Where its doc is (`doc`).
    pub doc: Option<DocKey>,
    /// The arguments a call writes: a function's parameters without
    /// defaulted ones (and a method's `self`).
    pub params: Option<Vec<String>>,
    /// Not in scope: the path `use` brings it in by.
    pub import: Option<String>,
}

impl Candidate {
    fn new(label: &str, kind: u32, detail: String, origin: Origin) -> Self {
        Self {
            label: label.to_owned(),
            kind,
            detail,
            origin,
            ..Self::default()
        }
    }

    fn doc(mut self, key: DocKey) -> Self {
        self.doc = Some(key);
        self
    }

    fn params(mut self, params: Option<Vec<String>>) -> Self {
        self.params = params;
        self
    }
}

/// Where a candidate comes from, nearest first: the order to rank by.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum Origin {
    /// A local, or a name the caller adds.
    Local,
    /// The buffer's item, a member or a path's item.
    #[default]
    Item,
    /// The prelude's and the `use`d names.
    Scope,
    Keyword,
    /// Not in scope: needs a `use`.
    Import,
}

/// Where the doc of a candidate is found again.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DocKey {
    /// A member of a type: type name, member name.
    Member(String, String),
    /// An item by its full path.
    Path(String),
    /// An item of the buffer, by name.
    Own(String),
}

/// Auto-imports offered at most, and the word typed before any are.
const MAX_IMPORTS: usize = 40;
const IMPORT_PREFIX: usize = 2;

// LSP `CompletionItemKind`s.
const METHOD: u32 = 2;
const FUNCTION: u32 = 3;
const FIELD: u32 = 5;
const VARIABLE: u32 = 6;
const CLASS: u32 = 7;
pub(crate) const MODULE: u32 = 9;
const KEYWORD: u32 = 14;

/// Completion at `off`: the word start and the candidates.
///
/// After `recv.` the receiver type's fields and methods, after `a::b::` the items and modules under it, else the
/// locals in scope, `extra` names, the buffer's items, the names in
/// scope and keywords. `compile` checks an edited `text`; `good` is the
/// last type-checked compile.
pub fn complete(
    text: &str,
    key: &str,
    off: usize,
    compile: impl Fn(&str) -> Analysis,
    good: Option<&Analysis>,
    extra: &[&str],
) -> (usize, Vec<Candidate>) {
    complete_with(text, key, off, compile, good, extra, None)
}

/// `complete` with auto-imports.
///
/// On a bare word of two characters or more outside a
/// `use`, the items not in scope that one `use` brings in: of the
/// packages `open` takes by name and of the user package's other
/// modules (`imports`).
pub fn complete_with(
    text: &str,
    key: &str,
    off: usize,
    compile: impl Fn(&str) -> Analysis,
    good: Option<&Analysis>,
    extra: &[&str],
    open: Option<&dyn Fn(&str) -> bool>,
) -> (usize, Vec<Candidate>) {
    let line_start = text[..off].rfind('\n').map_or(0, |i| i + 1);
    let line_end = text[off..].find('\n').map_or(text.len(), |i| off + i);
    let before = &text[line_start..off];
    let head = before.trim_end_matches(is_ident_char);
    let partial = &before[head.len()..];
    let mut out: Vec<Candidate> = Vec::new();
    let mut seen = HashSet::default();
    let mut push = |c: Candidate| {
        if c.label.starts_with(partial)
            && !c.label.starts_with("__")
            && seen.insert(c.label.clone())
        {
            out.push(c);
        }
    };
    let blank = format!("{}{}", &text[..line_start], &text[line_end..]);
    let mut fresh = None;
    if head.ends_with('.') && !head.ends_with("..") {
        let dot = line_start + head.len() - 1;
        members(text, key, dot, off, &compile, good, &mut push);
    } else if let Some(prefix) = head.strip_suffix("::") {
        let start = prefix
            .rfind(|c: char| !(is_ident_char(c) || c == ':'))
            .map_or(0, |i| i + 1);
        let segs: Vec<&str> = prefix[start..].split("::").collect();
        // Item names only: the last good compile has them (the
        // buffer with a dangling `a::` does not compile).
        if let Some(a) = checked(good, &mut fresh, &compile, &blank) {
            if a.hir.is_some() {
                path_completions(a, &visible(a), &segs, &mut push);
            }
            module_paths(a, &segs, &mut push);
        }
    } else {
        let program = parse_doc(text, key);
        // The code up to the cursor, closed: a half-typed call still
        // parses, and its locals with it.
        let head = parse_doc(&closed(text, off), key);
        for name in locals(&head, off).visible() {
            push(Candidate::new(
                &name,
                VARIABLE,
                String::new(),
                Origin::Local,
            ));
        }
        for name in extra {
            push(Candidate::new(name, VARIABLE, String::new(), Origin::Local));
        }
        for item in &program.items {
            if let (Some(name), Some(kind)) = (item.name(), item_kind(item)) {
                let params = match item {
                    Item::Fn(f) => Some(call_params(f, false)),
                    _ => None,
                };
                let c = Candidate::new(name, kind, String::new(), Origin::Item);
                push(c.doc(DocKey::Own(name.to_owned())).params(params));
            }
        }
        let a = checked(good, &mut fresh, &compile, &blank);
        let scope = a.map(Analysis::scope_items).unwrap_or_default();
        for (name, path) in scope.into_iter().filter(|(n, _)| n.starts_with(partial)) {
            let item = a.and_then(|a| a.item_by_path(&path));
            let kind = item
                .and_then(item_kind)
                .unwrap_or_else(|| guess_kind(&name));
            let c = Candidate::new(&name, kind, String::new(), Origin::Scope);
            push(c.doc(DocKey::Path(path)).params(item.and_then(fn_params)));
        }
        let keywords = nabic_lexer::token::RESERVED
            .iter()
            .chain(nabic_lexer::token::CONTEXTUAL);
        for k in keywords {
            push(Candidate::new(k, KEYWORD, String::new(), Origin::Keyword));
        }
        let in_use = {
            let t = before.trim_start();
            t.starts_with("use ") || t.starts_with("pub use ")
        };
        if let (Some(a), Some(open)) = (a, open) {
            if partial.chars().count() >= IMPORT_PREFIX && !in_use {
                for c in imports(a, key, partial, open) {
                    push(c);
                }
            }
        }
    }
    (off - partial.len(), out)
}

/// The arguments a call of `f` writes: its parameters without defaulted
/// or variadic ones and hidden ones (`#caller`), and with `method` its
/// `self`.
fn call_params(f: &FnDef, method: bool) -> Vec<String> {
    f.params
        .iter()
        .filter(|p| !(method && p.name == "self"))
        .filter(|p| p.default.is_none() && !p.variadic && !p.name.starts_with('#'))
        .map(|p| p.name.clone())
        .collect()
}

fn fn_params(item: &Item) -> Option<Vec<String>> {
    match item {
        Item::Fn(f) => Some(call_params(f, false)),
        _ => None,
    }
}

/// `f`'s call arguments from its source, else from its HIR.
fn hir_params(a: &Analysis, f: &HirFunction, method: bool) -> Vec<String> {
    if let Some(def) = a.fn_def(f.span) {
        return call_params(def, method);
    }
    f.params
        .iter()
        .filter(|p| !(p.name.starts_with('#') || method && p.name == "self"))
        .map(|p| p.name.clone())
        .collect()
}

/// The items named `partial..` not in scope that one `use` brings in,
/// one path per name (a name two items have is left out), at most
/// `MAX_IMPORTS`: the public items of the packages `open` takes and of
/// the user package's modules but the buffer's own.
fn imports(a: &Analysis, key: &str, partial: &str, open: &dyn Fn(&str) -> bool) -> Vec<Candidate> {
    let own: HashSet<&str> = a
        .sources
        .iter()
        .filter(|f| f.package.is_empty())
        .filter_map(|f| f.module.first().map(String::as_str))
        .collect();
    let here = a
        .sources
        .iter()
        .find(|f| f.path == Path::new(key))
        .map_or_else(String::new, |f| f.module.join("::"));
    // A `pub use` stands for the item it names.
    let target: HashMap<(&str, &str), &str> = a
        .reexports
        .iter()
        .map(|(m, n, p)| ((m.as_str(), n.as_str()), p.as_str()))
        .collect();
    // name -> (item, written path, kind, full path)
    let mut by_name: HashMap<String, Vec<(String, String, u32, String)>> = HashMap::default();
    for (module, name, kind) in a.public_items() {
        let hidden = |s: &str| s.starts_with("__");
        if kind == MODULE
            || !name.starts_with(partial)
            || hidden(&name)
            || module.split("::").any(hidden)
        {
            continue;
        }
        let root = module.split("::").next().unwrap_or("");
        let full = if module.is_empty() {
            name.clone()
        } else {
            format!("{module}::{name}")
        };
        let written = if module.is_empty() || own.contains(root) {
            if module == here {
                continue;
            }
            format!("pkg::{full}")
        } else if open(root) {
            full.clone()
        } else {
            continue;
        };
        let item = target
            .get(&(module.as_str(), name.as_str()))
            .map_or_else(|| full.clone(), |p| (*p).to_owned());
        by_name
            .entry(name)
            .or_default()
            .push((item, written, kind, full));
    }
    let mut out = Vec::new();
    for (name, mut found) in by_name {
        found.sort_by(|x, y| {
            (x.1.matches("::").count(), &x.1).cmp(&(y.1.matches("::").count(), &y.1))
        });
        if found.iter().any(|f| f.0 != found[0].0) {
            continue;
        }
        let (_, written, kind, full) = found.swap_remove(0);
        let params = a.item_by_path(&full).and_then(fn_params);
        let mut c = Candidate::new(&name, kind, format!("use {written};"), Origin::Import);
        c.import = Some(written);
        out.push(c.doc(DocKey::Path(full)).params(params));
    }
    out.sort_by(|x, y| x.label.cmp(&y.label));
    out.truncate(MAX_IMPORTS);
    out
}

/// The doc of a candidate (`Candidate::doc`) as Markdown: its
/// signature in a `nabi` fence, then its doc text. `text` is buffer
/// `key` now; `a` a check of it.
pub fn doc(a: Option<&Analysis>, text: &str, key: &str, what: &DocKey) -> Option<String> {
    match what {
        DocKey::Own(name) => {
            let program = parse_doc(text, key);
            let item = program
                .items
                .iter()
                .find(|i| i.name() == Some(name.as_str()) && item_kind(i).is_some())?;
            let sig = match item {
                Item::Fn(f) => crate::doc::fn_sig_text(f, name),
                _ => item_sig(item, None),
            };
            Some(doc_block(&sig, item.attrs()))
        }
        DocKey::Path(path) => {
            let a = a?;
            a.item_doc(path, Some(path)).or_else(|| a.path_doc(path))
        }
        DocKey::Member(ty, name) => {
            let a = a?;
            let index = Members::of(a);
            let m = index.get(ty).find(|m| m.name == *name)?;
            let code = format!("```nabi\n{}\n```", m.sig);
            Some(if m.doc.is_empty() {
                code
            } else {
                format!("{code}\n\n{}", m.doc)
            })
        }
    }
}

/// `text` up to `off`, each open bracket closed (a block's after a `;`
/// that ends the statement being typed).
pub fn closed(text: &str, off: usize) -> String {
    let mut out = text[..off].to_owned();
    let (toks, _) = nabic_lexer::Lexer::new(&out, String::new()).lex_all();
    let mut open = Vec::new();
    for t in &toks {
        match &t.kind {
            K::LParen => open.push(")"),
            K::LBracket | K::HashLBracket | K::HashBangLBracket => open.push("]"),
            K::LBrace => open.push(";}"),
            K::HoleStart => open.push("}"),
            K::FStrStart(triple) => open.push(if *triple { "\"\"\"" } else { "\"" }),
            K::RParen | K::RBracket | K::RBrace | K::HoleEnd | K::FStrEnd(_) => {
                open.pop();
            }
            _ => {}
        }
    }
    for c in open.iter().rev() {
        out.push_str(c);
    }
    out.push(';');
    out
}

/// The last good compile; without one, the buffer without the line
/// being typed (`blank`), else an empty one: what has the library.
pub fn checked<'a>(
    good: Option<&'a Analysis>,
    fresh: &'a mut Option<Analysis>,
    compile: &impl Fn(&str) -> Analysis,
    blank: &str,
) -> Option<&'a Analysis> {
    if good.is_some() {
        return good;
    }
    for t in [blank, ""] {
        let a = compile(t);
        if a.library.is_some() || !a.sources.is_empty() {
            return Some(fresh.insert(a));
        }
    }
    None
}

/// Fields and methods after the `.` at `dot`.
fn members(
    text: &str,
    key: &str,
    dot: usize,
    off: usize,
    compile: &impl Fn(&str) -> Analysis,
    good: Option<&Analysis>,
    push: &mut impl FnMut(Candidate),
) {
    receiver(text, key, dot, off, compile, good, |a, ty| {
        list_members(a, ty, push);
    });
}

/// `f` of the type of the receiver of the `.` at `dot`: recompile
/// without `.partial` (up to `off`) and take the outermost expression
/// starting where the receiver does, else the last good compile's.
pub fn receiver<R>(
    text: &str,
    key: &str,
    dot: usize,
    off: usize,
    compile: &impl Fn(&str) -> Analysis,
    good: Option<&Analysis>,
    f: impl FnOnce(&Analysis, &HirTy) -> R,
) -> Option<R> {
    let start = receiver_start(text, dot);
    // Typing on one line after a receiver the last good compile has as
    // written: its type is there, no compile needed.
    let kept = good.and_then(|a| {
        let old = a.text_of(key)?;
        let d = Delta::new(old, text);
        let one_line =
            !text[d.pre..d.new_end].contains('\n') && !old[d.pre..d.old_end].contains('\n');
        if dot > d.pre || !one_line {
            return None;
        }
        let exact = |s: Span| s.start as usize == start && s.end as usize == dot;
        a.find_expr(key, exact, true)
            .map(|e| e.ty.clone())
            .or_else(|| {
                let name = &text[start..dot];
                name.chars()
                    .all(is_ident_char)
                    .then(|| local_ty(a, key, start, name))?
            })
    });
    if let (Some(a), Some(ty)) = (good, kept) {
        return Some(f(a, &ty));
    }
    // At a line end the receiver ends a statement: close it.
    let rest = &text[off..];
    let at_end = rest.split('\n').next().is_some_and(|l| l.trim().is_empty());
    let edited = format!("{}{}{rest}", &text[..dot], if at_end { ";" } else { "" });
    let fresh = compile(&edited);
    // Ends before the dot: the last good compile has `h.count` where
    // `h.co|` is being completed.
    let starts = |s: Span| s.start as usize == start && s.end as usize <= dot;
    let found = fresh
        .find_expr(key, starts, true)
        .map(|e| (&fresh, e.ty.clone()))
        .or_else(|| {
            let a = good?;
            Some((a, a.find_expr(key, starts, true)?.ty.clone()))
        });
    let (a, ty) = found?;
    Some(f(a, &ty))
}

/// The type of local `name` at byte `at` in `a`, when the function
/// around `at` has one local of that name: no shadowing to tell apart.
fn local_ty(a: &Analysis, key: &str, at: usize, name: &str) -> Option<HirTy> {
    let hir = a.hir.as_ref()?;
    let mut best: Option<(u32, &nabic_hir::HirFunction)> = None;
    for f in &hir.functions {
        let Some(body) = &f.body else { continue };
        each_block(body, &mut |e| {
            let s = e.span;
            if a.in_file(s, key) && s.start as usize <= at && at < s.end as usize {
                let size = s.end - s.start;
                if best.is_none_or(|(b, _)| size < b) {
                    best = Some((size, f));
                }
            }
        });
    }
    let f = best?.1;
    let mut found: Vec<(nabic_ir_common::LocalId, &HirTy)> = f
        .locals
        .iter()
        .filter(|l| l.name.as_deref() == Some(name))
        .map(|l| (l.id, &l.ty))
        .collect();
    for p in f.params.iter().filter(|p| p.name == name) {
        if !found.iter().any(|(id, _)| *id == p.local) {
            found.push((p.local, &p.ty));
        }
    }
    match found.as_slice() {
        [(_, ty)] => Some((*ty).clone()),
        _ => None,
    }
}

/// The fields and methods of `ty`.
fn list_members(a: &Analysis, ty: &HirTy, push: &mut impl FnMut(Candidate)) {
    let hir = a.hir.as_ref().expect("find_expr needs HIR");
    let index = Members::of(a);
    let name = ty_name(hir, ty);
    let owner = type_key(&name);
    let key = |m: &str| DocKey::Member(owner.to_owned(), m.to_owned());
    let mut any = false;
    for m in index.get(&name) {
        any = true;
        match m.kind {
            Kind::Method => {
                let detail = match &m.via_trait {
                    Some(t) => format!("{} (trait {t})", m.sig),
                    None => m.sig.clone(),
                };
                let params = a.fn_def(m.span).map(|f| call_params(f, true));
                let c = Candidate::new(&m.name, METHOD, detail, Origin::Item);
                push(c.doc(key(&m.name)).params(params));
            }
            Kind::Field => {
                let c = Candidate::new(&m.name, FIELD, m.sig.clone(), Origin::Item);
                push(c.doc(key(&m.name)));
            }
            Kind::Assoc => {}
        }
    }
    if any {
        return;
    }
    // No source (a prebuilt dependency's type): its HIR.
    let hidden = a.hidden_spans();
    if let HirTy::Struct(id) = ty {
        if let Some(s) = hir.structs.iter().find(|s| s.id == *id) {
            for f in &s.fields {
                let detail = ty_name(hir, &f.ty);
                push(Candidate::new(&f.name, FIELD, detail, Origin::Item));
            }
        }
    }
    for f in &hir.functions {
        if f.params
            .first()
            .is_some_and(|p| p.name == "self" && p.ty == *ty)
            && !hidden.contains(&f.span)
        {
            let sig = signature(hir, f);
            let c = Candidate::new(short_name(&f.name), METHOD, sig, Origin::Item);
            push(c.params(Some(hir_params(a, f, true))));
        }
    }
}

/// Which HIR items a path completion offers: not `#[doc(hidden)]` or
/// `#[internal]`; of the library or another package, only what is public
/// (an item, or a shown member for `Type__method`). Items with no source are kept.
fn visible(a: &Analysis) -> impl Fn(&str, Span) -> bool + '_ {
    let hidden = a.hidden_spans();
    let mut own = HashSet::default();
    let mut foreign = HashSet::default();
    for f in &a.sources {
        if f.package.is_empty() {
            own.insert(f.file_id);
        } else {
            foreign.insert(f.file_id);
        }
    }
    for item in a.library.iter().flat_map(|p| &p.items) {
        foreign.insert(item.span().file);
    }
    let public: HashSet<String> = a
        .public_items()
        .into_iter()
        .map(|(m, n, _)| if m.is_empty() { n } else { format!("{m}::{n}") })
        .collect();
    let index = Members::of(a);
    move |name: &str, span: Span| {
        if hidden.contains(&span) {
            return false;
        }
        if own.contains(&span.file) || !foreign.contains(&span.file) {
            return true;
        }
        let base = name.split_once("__mono__").map_or(name, |(b, _)| b);
        if public.contains(base) {
            return true;
        }
        base.split_once("__")
            .is_some_and(|(ty, m)| index.get(ty).any(|x| x.name == short_name(m)))
    }
}

/// `a::b::` -> the next segments of every item path under it, plus the
/// associated functions / variants of a type named by the path: those
/// `shown` takes (by HIR name and span).
fn path_completions(
    a: &Analysis,
    shown: &dyn Fn(&str, Span) -> bool,
    segs: &[&str],
    push: &mut impl FnMut(Candidate),
) {
    let Some(hir) = &a.hir else { return };
    let n = segs.len();
    let mut names: Vec<(&str, u32, Option<&HirFunction>)> = Vec::new();
    names.extend(
        hir.functions
            .iter()
            .filter(|f| !f.name.contains("__") && !f.name.contains('.') && shown(&f.name, f.span))
            .map(|f| (f.name.as_str(), FUNCTION, Some(f))),
    );
    names.extend(
        hir.structs
            .iter()
            .filter(|s| shown(&s.name, s.span))
            .map(|s| (s.name.as_str(), 22, None)),
    );
    names.extend(
        hir.enums
            .iter()
            .filter(|e| shown(&e.name, e.span))
            .map(|e| (e.name.as_str(), 13, None)),
    );
    for (name, kind, f) in names {
        let name = name.split("__").next().unwrap_or(name);
        let parts: Vec<&str> = name.split("::").collect();
        if parts.len() > n && parts[..n] == *segs {
            if parts.len() > n + 1 {
                push(Candidate::new(
                    parts[n],
                    MODULE,
                    name.to_owned(),
                    Origin::Item,
                ));
                continue;
            }
            let params = f.map(|f| hir_params(a, f, false));
            let c = Candidate::new(parts[n], kind, name.to_owned(), Origin::Item);
            push(c.doc(DocKey::Path(name.to_owned())).params(params));
        }
    }
    // `Type::` - its impl functions are named `<key>__<method>`.
    let last = segs[n - 1];
    let mut keys = vec![last.to_owned()];
    for s in &hir.structs {
        if short_name(&s.name) == last || s.name.rsplit("::").next() == Some(last) {
            keys.push(format!("Struct{}", s.id.0));
        }
    }
    for e in &hir.enums {
        if e.name.rsplit("::").next() == Some(last) && shown(&e.name, e.span) {
            keys.push(format!("Enum{}", e.id.0));
            for v in &e.variants {
                push(Candidate::new(&v.name, 20, e.name.clone(), Origin::Item));
            }
        }
    }
    let assoc = |name: &str, f: &HirFunction| {
        let c = Candidate::new(name, FUNCTION, signature(hir, f), Origin::Item);
        c.params(Some(hir_params(a, f, false)))
    };
    for f in hir.functions.iter().filter(|f| shown(&f.name, f.span)) {
        if let Some((key, method)) = f.name.split_once("__") {
            if keys
                .iter()
                .any(|k| k == key || Some(k.as_str()) == key.rsplit("::").next())
            {
                push(assoc(short_name(method), f));
            }
        }
        // A dependency's method: `<module>::<Type>.<method>`.
        if let Some((ty, _)) = f.name.rsplit("::").next().and_then(|l| l.split_once('.')) {
            if ty == last {
                push(assoc(short_name(&f.name), f));
            }
        }
    }
}

/// `a::b::` -> the public modules and items below `a::b` (what `use`
/// can name), from the ASTs.
fn module_paths(a: &Analysis, segs: &[&str], push: &mut impl FnMut(Candidate)) {
    let n = segs.len();
    for (module, name, kind) in a.public_items() {
        let full = if module.is_empty() {
            name
        } else {
            format!("{module}::{name}")
        };
        let parts: Vec<&str> = full.split("::").collect();
        if parts.len() > n && parts[..n] == *segs {
            if parts.len() > n + 1 {
                push(Candidate::new(parts[n], MODULE, full.clone(), Origin::Item));
                continue;
            }
            let params = a.item_by_path(&full).and_then(fn_params);
            let c = Candidate::new(parts[n], kind, full.clone(), Origin::Item);
            push(c.doc(DocKey::Path(full.clone())).params(params));
        }
    }
}

/// A name's kind by its case: types are capitalised.
pub(crate) fn guess_kind(name: &str) -> u32 {
    if name.starts_with(char::is_uppercase) {
        CLASS
    } else {
        FUNCTION
    }
}

pub(crate) const fn item_kind(item: &Item) -> Option<u32> {
    Some(match item {
        Item::Fn(_) => FUNCTION,
        Item::Struct(_) | Item::Union(_) => 22,
        Item::Enum(_) => 13,
        Item::Trait(_) => 8,
        Item::Const(_) => 21,
        Item::Static(_) => VARIABLE,
        Item::TypeAlias(_) => CLASS,
        Item::Mod(_) => MODULE,
        Item::Impl(_) | Item::Use(_) | Item::Extern(_) => return None,
    })
}
