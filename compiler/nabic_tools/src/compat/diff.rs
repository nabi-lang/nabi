//! What of an API a later one breaks. A change that cannot be told to be
//! safe is breaking: `--allow-breaking` is there for it.

use crate::compat::wire::{
    Api, Def, Export, Field, Func, Generic, Impl, Member, Pred, Ty, Variant,
};
use crate::compat::{Change, Report};
use nabic_core::HashMap;
use std::collections::{BTreeMap, BTreeSet, HashSet};

/// The public paths of a declaration, by its id.
type Names<'a> = HashMap<&'a str, &'a [String]>;

struct Diff<'a> {
    old: Names<'a>,
    new: Names<'a>,
    out: Report,
}

pub(crate) fn compare(old: &Api, new: &Api) -> Report {
    let mut d = Diff {
        old: names(old),
        new: names(new),
        out: Report::default(),
    };
    d.items(old, new);
    d.impls(old, new);
    d.out
}

fn names(a: &Api) -> Names<'_> {
    (a.names.iter())
        .map(|n| (n.id.as_str(), n.paths.as_slice()))
        .collect()
}

/// The first two words of a tag: the third is a name for messages.
fn key(tag: &str) -> &str {
    match tag.strip_prefix("p ").and_then(|t| t.split_once(' ')) {
        // `p f0 T::Item` keeps the `::Item`.
        Some((n, name)) if !name.contains("::") => &tag[..2 + n.len()],
        _ => tag,
    }
}

/// `T::Item` of a parameter: its number and what follows the name.
fn projection(tag: &str) -> Option<(&str, &str)> {
    let (n, name) = tag.strip_prefix("p ")?.split_once(' ')?;
    Some((n, &name[name.find("::")?..]))
}

const fn kind_name(kind: &str) -> &str {
    match kind.as_bytes() {
        b"fn" => "function",
        b"type" => "type alias",
        b"const" => "constant",
        _ => kind,
    }
}

/// `a struct`, `an enum`.
fn article(kind: &str) -> String {
    let n = kind_name(kind);
    let an = n.starts_with(['a', 'e', 'i', 'o']);
    format!("{} {n}", if an { "an" } else { "a" })
}

/// Who calls a function, and who implements it.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Role {
    /// Called only.
    Called,
    /// A trait's, which other packages implement too.
    Open,
}

impl Diff<'_> {
    fn push(&mut self, path: &str, what: impl Into<String>, old: &str, new: &str) {
        self.out.breaking.push(Change {
            path: path.to_owned(),
            what: what.into(),
            old: old.to_owned(),
            new: new.to_owned(),
        });
    }

    fn items(&mut self, old: &Api, new: &Api) {
        let index = |a: &'_ Api| -> BTreeMap<(String, String), Export> {
            (a.items.iter())
                .map(|e| ((e.path.clone(), e.ns.clone()), e.clone()))
                .collect()
        };
        let (olds, news) = (index(old), index(new));
        let defs = |a| -> HashMap<&str, &Def> { by_id(a) };
        let (old_defs, new_defs) = (defs(old), defs(new));
        let mut gone: Vec<String> = Vec::new();
        let mut done: HashSet<(&str, &str)> = HashSet::new();
        // Shortest paths first: a declaration is reported where users see
        // it best, once.
        let mut order: Vec<&Export> = olds.values().filter(|e| !e.hidden).collect();
        order.sort_by_key(|e| (e.path.matches("::").count(), e.ns != "m"));
        for e in order {
            if gone.iter().any(|g| e.path.starts_with(g)) {
                continue;
            }
            let was = old_defs.get(e.id.as_str());
            let sig = was.map_or("", |d| d.sig.as_str());
            let Some(n) = news.get(&(e.path.clone(), e.ns.clone())) else {
                self.gone(e, was.copied(), &news, &new_defs);
                if e.ns == "m" {
                    gone.push(format!("{}::", e.path));
                }
                continue;
            };
            if e.ns == "m" || !done.insert((&e.id, &n.id)) {
                continue;
            }
            match (was, new_defs.get(n.id.as_str())) {
                (Some(a), Some(b)) => self.def(&e.path, a, b),
                (None, None) if self.same_id(&e.id, &n.id) => {}
                (_, now) => {
                    let to = |id: &str| format!("pub use {}", id.get(2..).unwrap_or(id));
                    let was = if sig.is_empty() {
                        to(&e.id)
                    } else {
                        sig.to_owned()
                    };
                    let now = now.map_or_else(|| to(&n.id), |d| d.sig.clone());
                    self.push(&e.path, "is another item now", &was, &now);
                }
            }
        }
        self.out.added += (news.iter())
            .filter(|(k, e)| !e.hidden && !olds.contains_key(*k))
            .count();
    }

    /// `e` is not in the new API under its path and name space.
    fn gone(
        &mut self,
        e: &Export,
        was: Option<&Def>,
        news: &BTreeMap<(String, String), Export>,
        defs: &HashMap<&str, &Def>,
    ) {
        let sig = was.map_or("", |d| d.sig.as_str());
        if e.ns == "m" {
            self.push(&e.path, "module removed", "", "");
            return;
        }
        let other = if e.ns == "t" { "v" } else { "t" };
        let now =
            (news.get(&(e.path.clone(), other.to_owned()))).and_then(|n| defs.get(n.id.as_str()));
        if let (Some(was), Some(now)) = (was, now) {
            let what = format!("was {}, is {} now", article(&was.kind), article(&now.kind));
            self.push(&e.path, what, sig, &now.sig);
            return;
        }
        let kind = was.map_or("re-export", |d| kind_name(&d.kind));
        // The same declaration under another path.
        let at = (news.values()).find(|n| !n.hidden && n.ns == e.ns && n.id == e.id);
        let what = match at {
            Some(n) => format!(
                "{kind} moved to `{}`; keep a `pub use` at the old path",
                n.path
            ),
            None => format!("{kind} removed"),
        };
        self.push(&e.path, what, sig, "");
    }

    /// Whether the ids of an old and a new declaration name one item: a
    /// public path in common, or one place.
    fn same_id(&self, a: &str, b: &str) -> bool {
        match (self.old.get(a), self.new.get(b)) {
            (Some(x), Some(y)) if !x.is_empty() && !y.is_empty() => x.iter().any(|p| y.contains(p)),
            _ => a == b,
        }
    }

    fn same(&self, a: &Ty, b: &Ty) -> bool {
        let tags = key(&a.tag) == key(&b.tag)
            || (projection(&a.tag).is_some() && projection(&a.tag) == projection(&b.tag))
            || (a.tag.starts_with("t ") && b.tag.starts_with("t ")
                || a.tag.starts_with("v ") && b.tag.starts_with("v "))
                && self.same_id(&a.tag, &b.tag);
        if !tags {
            return false;
        }
        // `A | B` and `A + B` have no order.
        if matches!(a.tag.as_str(), "sum" | "any" | "some" | "auto") {
            return self.same_set(&a.kids, &b.kids);
        }
        a.kids.len() == b.kids.len() && a.kids.iter().zip(&b.kids).all(|(a, b)| self.same(a, b))
    }

    fn same_opt(&self, a: Option<&Ty>, b: Option<&Ty>) -> bool {
        match (a, b) {
            (Some(a), Some(b)) => self.same(a, b),
            (None, None) => true,
            _ => false,
        }
    }

    /// `some (A + B)` to `some A`: a parameter that asks for less.
    fn takes_more(&self, a: Option<&Ty>, b: Option<&Ty>) -> bool {
        let (Some(a), Some(b)) = (a, b) else {
            return false;
        };
        a.tag == "some"
            && b.tag == "some"
            && (b.kids.iter()).all(|y| a.kids.iter().any(|x| self.same(x, y)))
    }

    fn same_set(&self, a: &[Ty], b: &[Ty]) -> bool {
        a.iter().all(|x| b.iter().any(|y| self.same(x, y)))
            && b.iter().all(|y| a.iter().any(|x| self.same(x, y)))
    }

    /// The first bound of `new` that `old` has not.
    fn bound_added<'t>(&self, old: &[Pred], new: &'t [Pred]) -> Option<(&'t Ty, &'t Ty)> {
        let has = |t: &Ty, b: &Ty| {
            (old.iter())
                .filter(|p| p.ty.as_ref().is_some_and(|o| self.same(o, t)))
                .any(|p| p.bounds.iter().any(|o| self.same(o, b)))
        };
        (new.iter())
            .filter_map(|p| Some((p.ty.as_ref()?, &p.bounds)))
            .flat_map(|(t, bs)| bs.iter().map(move |b| (t, b)))
            .find(|(t, b)| !has(t, b))
    }

    /// The first bound of `old` that `new` has not.
    fn bound_removed<'t>(&self, old: &'t [Pred], new: &[Pred]) -> Option<(&'t Ty, &'t Ty)> {
        let has = |t: &Ty, b: &Ty| {
            (new.iter())
                .filter(|p| p.ty.as_ref().is_some_and(|n| self.same(t, n)))
                .any(|p| p.bounds.iter().any(|n| self.same(b, n)))
        };
        (old.iter())
            .filter_map(|p| Some((p.ty.as_ref()?, &p.bounds)))
            .flat_map(|(t, bs)| bs.iter().map(move |b| (t, b)))
            .find(|(t, b)| !has(t, b))
    }

    fn generics(&self, a: &[Generic], b: &[Generic]) -> Option<String> {
        if a.len() < b.len() {
            return Some("a generic parameter was added".to_owned());
        }
        if a.len() > b.len() {
            return Some("a generic parameter was removed".to_owned());
        }
        for (a, b) in a.iter().zip(b) {
            if !self.same_opt(a.konst.as_ref(), b.konst.as_ref()) {
                return Some("a generic parameter changed".to_owned());
            }
            if a.default.is_some() && !self.same_opt(a.default.as_ref(), b.default.as_ref()) {
                return Some("a generic parameter's default changed".to_owned());
            }
        }
        None
    }

    fn def(&mut self, path: &str, a: &Def, b: &Def) {
        if a.kind != b.kind {
            let what = format!("was {}, is {} now", article(&a.kind), article(&b.kind));
            self.push(path, what, &a.sig, &b.sig);
            return;
        }
        let mut why: Vec<String> = Vec::new();
        why.extend(self.generics(&a.generics, &b.generics));
        if let Some((t, bound)) = self.bound_added(&a.preds, &b.preds) {
            why.push(format!(
                "the bound `{}: {}` was added",
                show(t),
                show(bound)
            ));
        }
        if b.non_exhaustive && !a.non_exhaustive {
            why.push(if a.kind == "enum" {
                "`#[non_exhaustive]` was added: a `match` on it needs a `_` arm now".to_owned()
            } else {
                "`#[non_exhaustive]` was added: a pattern of it needs `..` now".to_owned()
            });
        }
        if let (Some(f), Some(g)) = (&a.func, &b.func) {
            why.extend(self.func(f, g, Role::Called));
        } else if !self.same_opt(a.ty.as_ref(), b.ty.as_ref()) {
            why.push(if a.kind == "type" {
                "it stands for another type".to_owned()
            } else {
                "its type changed".to_owned()
            });
        }
        if a.kind == "static" && a.is_mut != b.is_mut {
            why.push("its mutability changed".to_owned());
        }
        if a.kind == "static" && b.is_unsafe && !a.is_unsafe {
            why.push("it needs `unsafe` now".to_owned());
        }
        if a.kind == "trait" {
            let open = !a.sealed;
            if open && b.sealed {
                why.push("`#[sealed]` was added: other packages cannot implement it".to_owned());
            }
            if open && a.is_unsafe != b.is_unsafe {
                why.push("`unsafe` changed: so must every impl".to_owned());
            }
            if !self.same_set(&a.supers, &b.supers) {
                why.push("its supertraits changed".to_owned());
            }
        }
        if !why.is_empty() {
            self.push(path, why.join("; "), &a.sig, &b.sig);
        }
        match a.kind.as_str() {
            "struct" | "union" => self.record(path, a, b),
            "enum" => self.variants(path, a, b),
            _ => {}
        }
        if a.kind == "trait" {
            self.trait_items(path, a, b);
        } else {
            self.methods(path, a, b);
        }
    }

    /// The fields of a struct.
    fn record(&mut self, path: &str, a: &Def, b: &Def) {
        // A user can write it: every field that must be given is public.
        let literal = match a.form.as_str() {
            "named" => (a.fields.iter()).all(|f| f.default || f.public && !f.hidden),
            _ => a.fields.iter().all(|f| f.public && !f.hidden),
        };
        let shown = |d: &Def| d.fields.iter().any(|f| f.public && !f.hidden);
        if a.form != b.form {
            if literal || shown(a) {
                let what = format!("was a {} struct, is a {} one now", a.form, b.form);
                self.push(path, what, &a.sig, &b.sig);
            }
            return;
        }
        let find = |fs: &[Field], n: &str| fs.iter().find(|f| f.name == n).cloned();
        for f in a.fields.iter().filter(|f| f.public && !f.hidden) {
            let at = format!("{path}::{}", f.name);
            match find(&b.fields, &f.name) {
                None => self.push(&at, "field removed", &f.sig, ""),
                Some(g) if !g.public => {
                    self.push(&at, "field is not `pub` any more", &f.sig, &g.sig);
                }
                Some(g) if !self.same_opt(f.ty.as_ref(), g.ty.as_ref()) => {
                    self.push(&at, "field's type changed", &f.sig, &g.sig);
                }
                Some(_) => {}
            }
        }
        for g in &b.fields {
            let was = find(&a.fields, &g.name);
            let must = literal && a.kind == "struct" && !g.default;
            if was.is_none() && !must && g.public && !g.hidden {
                self.out.added += 1;
            }
            if !must {
                continue;
            }
            let at = format!("{path}::{}", g.name);
            if a.form == "tuple" {
                if was.is_none() {
                    self.push(
                        &at,
                        "field added: every value and pattern of it names all fields",
                        "",
                        &g.sig,
                    );
                }
            } else if was.is_none() {
                let what = "field added without a default, which every literal must give; \
                            give it one";
                self.push(&at, what, "", &g.sig);
            } else if let Some(f) = was.filter(|f| f.default) {
                self.push(&at, "field has no default any more", &f.sig, &g.sig);
            }
        }
    }

    fn variants(&mut self, path: &str, a: &Def, b: &Def) {
        for v in a.variants.iter().filter(|v| !v.hidden) {
            let at = format!("{path}::{}", v.name);
            match b.variants.iter().find(|w| w.name == v.name) {
                None => self.push(&at, "variant removed", &v.sig, ""),
                Some(w) if !self.same_variant(v, w) => {
                    self.push(&at, "variant's payload changed", &v.sig, &w.sig);
                }
                Some(_) => {}
            }
        }
        for w in &b.variants {
            if a.variants.iter().any(|v| v.name == w.name) {
                continue;
            }
            if a.non_exhaustive {
                self.out.added += usize::from(!w.hidden);
            } else {
                let what = "variant added to an enum that is not `#[non_exhaustive]`";
                self.push(&format!("{path}::{}", w.name), what, "", &w.sig);
            }
        }
    }

    fn same_variant(&self, a: &Variant, b: &Variant) -> bool {
        let find = |f: &Field| match b.form.as_str() {
            "named" => b.fields.iter().find(|g| g.name == f.name),
            _ => b.fields.get(f.name.parse::<usize>().ok()?),
        };
        a.form == b.form
            && a.fields.len() == b.fields.len()
            && a.fields.iter().all(|f| {
                find(f).is_some_and(|g| {
                    self.same_opt(f.ty.as_ref(), g.ty.as_ref()) && (g.default || !f.default)
                })
            })
    }

    fn trait_items(&mut self, path: &str, a: &Def, b: &Def) {
        let open = !a.sealed;
        let role = if open { Role::Open } else { Role::Called };
        for m in a.members.iter().filter(|m| !m.hidden) {
            let at = format!("{path}::{}", m.name);
            let Some(n) = b.members.iter().find(|n| n.name == m.name) else {
                self.push(&at, format!("{} removed", item_name(m)), &m.sig, "");
                continue;
            };
            let mut why = self.member(m, n, role);
            if open && m.default && !n.default {
                why.push("it has no default any more: every impl must give it".to_owned());
            }
            if m.kind == "type" && n.kind == "type" && !self.same_set(&m.bounds, &n.bounds) {
                why.push("its bounds changed".to_owned());
            }
            if !why.is_empty() {
                self.push(&at, why.join("; "), &m.sig, &n.sig);
            }
        }
        for n in &b.members {
            if a.members.iter().any(|m| m.name == n.name) {
                continue;
            }
            if open && !n.default {
                let what = format!(
                    "{} added without a default, which every impl must give; give it one",
                    item_name(n)
                );
                self.push(&format!("{path}::{}", n.name), what, "", &n.sig);
            } else {
                self.out.added += usize::from(!n.hidden);
            }
        }
    }

    /// The methods and constants of a type.
    fn methods(&mut self, path: &str, a: &Def, b: &Def) {
        for m in a.members.iter().filter(|m| !m.hidden) {
            let at = format!("{path}::{}", m.name);
            let named: Vec<&Member> = b.members.iter().filter(|n| n.name == m.name).collect();
            // That of the same impl (`Buf<i32>`), else the only one.
            let same = named.iter().find(|n| self.same_args(&m.args, &n.args));
            let n = match (same, named.as_slice()) {
                (Some(n), _) => n,
                (None, []) => {
                    self.push(&at, format!("{} removed", item_name(m)), &m.sig, "");
                    continue;
                }
                (None, [n, ..]) => {
                    if let [n] = named.as_slice()
                        && n.args.iter().all(|t| t.tag.starts_with("p s"))
                        && self.member(m, n, Role::Called).is_empty()
                    {
                        // For every argument now.
                        continue;
                    }
                    self.push(&at, "it is of other type arguments now", &m.sig, &n.sig);
                    continue;
                }
            };
            let why = self.member(m, n, Role::Called);
            if !why.is_empty() {
                self.push(&at, why.join("; "), &m.sig, &n.sig);
            }
        }
        let old: BTreeSet<&str> = a.members.iter().map(|m| m.name.as_str()).collect();
        self.out.added += (b.members.iter())
            .filter(|n| !n.hidden && !old.contains(n.name.as_str()))
            .count();
    }

    fn same_args(&self, a: &[Ty], b: &[Ty]) -> bool {
        a.len() == b.len() && a.iter().zip(b).all(|(a, b)| self.same(a, b))
    }

    fn member(&self, m: &Member, n: &Member, role: Role) -> Vec<String> {
        if m.kind != n.kind {
            return vec![format!(
                "was {}, is {} now",
                article(&m.kind),
                article(&n.kind)
            )];
        }
        if let (Some(f), Some(g)) = (&m.func, &n.func) {
            return self.func(f, g, role);
        }
        if self.same_opt(m.ty.as_ref(), n.ty.as_ref()) {
            Vec::new()
        } else {
            vec!["its type changed".to_owned()]
        }
    }

    /// Why callers of `a` (and with `Open`, who implements it) do not
    /// build with `b`.
    fn func(&self, a: &Func, b: &Func, role: Role) -> Vec<String> {
        let mut why: Vec<String> = Vec::new();
        why.extend(self.params(a, b, role));
        why.extend(self.generics(&a.generics, &b.generics));
        if let Some((t, bound)) = self.bound_added(&a.preds, &b.preds) {
            why.push(format!(
                "the bound `{}: {}` was added",
                show(t),
                show(bound)
            ));
        }
        if role == Role::Open
            && let Some((t, bound)) = self.bound_removed(&a.preds, &b.preds)
        {
            why.push(format!(
                "the bound `{}: {}` was removed, which impls may write",
                show(t),
                show(bound)
            ));
        }
        if !self.same_opt(a.ret.as_ref(), b.ret.as_ref()) {
            why.push("the return type changed".to_owned());
        }
        if a.throws.is_empty() != b.throws.is_empty() {
            why.push(if b.throws.is_empty() {
                "it does not throw any more".to_owned()
            } else {
                "it throws now".to_owned()
            });
        } else if !self.same_set(&a.throws, &b.throws) {
            why.push("what it throws changed".to_owned());
        }
        for (old, new, word) in [
            (a.is_async, b.is_async, "async"),
            (a.is_generator, b.is_generator, "yield"),
            (a.is_unsafe, b.is_unsafe, "unsafe"),
        ] {
            if old != new {
                let to = if new { "is" } else { "is not" };
                why.push(format!("it {to} `{word}` now"));
            }
        }
        if a.is_const && !b.is_const {
            why.push("it is not `const` any more".to_owned());
        }
        if a.abi != b.abi {
            why.push("its ABI changed".to_owned());
        }
        why
    }

    fn params(&self, a: &Func, b: &Func, role: Role) -> Option<String> {
        let names = |f: &Func| -> Vec<String> { f.params.iter().map(|p| p.name.clone()).collect() };
        let (olds, news) = (names(a), names(b));
        let named = |ns: &[String]| {
            let mut v: Vec<String> = ns.iter().filter(|n| !n.is_empty()).cloned().collect();
            v.sort();
            v
        };
        if olds != news && olds.len() == news.len() && named(&olds) == named(&news) {
            return Some("the parameters are in another order".to_owned());
        }
        for (i, p) in a.params.iter().enumerate() {
            let at = |n: &str| match n {
                "" => format!("parameter {}", i + 1),
                n => format!("parameter `{n}`"),
            };
            let Some(q) = b.params.get(i) else {
                return Some(format!("{} was removed", at(&p.name)));
            };
            if !p.name.is_empty() && p.name != q.name {
                if olds.len() > news.len() && !news.contains(&p.name) {
                    return Some(format!("{} was removed", at(&p.name)));
                }
                if olds.len() < news.len() && news.contains(&p.name) {
                    return Some(format!("{} was added before `{}`", at(&q.name), p.name));
                }
                let to = if q.name.is_empty() {
                    "is a pattern now".to_owned()
                } else {
                    format!("is `{}` now", q.name)
                };
                return Some(format!("{} {to}: calls may name it", at(&p.name)));
            }
            let ty = self.same_opt(p.ty.as_ref(), q.ty.as_ref())
                || role == Role::Called && self.takes_more(p.ty.as_ref(), q.ty.as_ref());
            if !ty || p.variadic != q.variadic {
                return Some(format!("the type of {} changed", at(&p.name)));
            }
            if p.by_ref != q.by_ref {
                let to = if q.by_ref { "is" } else { "is not" };
                return Some(format!("{} {to} `ref` now", at(&p.name)));
            }
            if p.default && !q.default {
                return Some(format!("{} has no default any more", at(&p.name)));
            }
        }
        let more = &b.params[a.params.len()..];
        let first = more.first()?;
        if role == Role::Open {
            return Some(format!(
                "parameter `{}` was added: every impl must take it",
                first.name
            ));
        }
        if let Some(p) = more.iter().find(|p| !p.default && !p.variadic) {
            return Some(format!(
                "parameter `{}` was added without a default",
                p.name
            ));
        }
        // `f(x) { .. }` fills the last parameter.
        let last = a.params.last()?;
        if a.is_closure(last.ty.as_ref()) {
            return Some(format!(
                "parameter `{}` was added after `{}`, which a trailing closure fills",
                first.name, last.name
            ));
        }
        None
    }

    fn impls(&mut self, old: &Api, new: &Api) {
        let public = |a: &Api| -> BTreeMap<String, String> {
            let mut out = BTreeMap::new();
            for e in a.items.iter().filter(|e| !e.hidden) {
                let p = out.entry(e.id.clone()).or_insert_with(|| e.path.clone());
                if e.path.len() < p.len() {
                    p.clone_from(&e.path);
                }
            }
            out
        };
        let (olds, news) = (public(old), public(new));
        // The path to report `i` at; none when its type or trait is gone,
        // which is reported itself.
        let at = |i: &Impl| -> Option<String> {
            let mut path = None;
            for t in [&i.ty, &i.tr].into_iter().flatten() {
                if let Some(p) = olds.get(&t.tag) {
                    let kept = news.keys().any(|id| self.same_id(&t.tag, id));
                    if !kept {
                        return None;
                    }
                    path = path.or_else(|| Some(p.clone()));
                }
            }
            path
        };
        let same = |i: &Impl, j: &Impl| {
            i.negative == j.negative
                && self.same_opt(i.tr.as_ref(), j.tr.as_ref())
                && self.same_opt(i.ty.as_ref(), j.ty.as_ref())
        };
        let mut out = Vec::new();
        for i in &old.impls {
            let Some(path) = at(i) else { continue };
            let found: Vec<&Impl> = new.impls.iter().filter(|j| same(i, j)).collect();
            if found.is_empty() {
                // A negative impl gone gives users more.
                if !i.negative {
                    out.push((
                        path,
                        "impl removed".to_owned(),
                        i.sig.clone(),
                        String::new(),
                    ));
                }
                continue;
            }
            if i.negative {
                continue;
            }
            let why = |j: &Impl| {
                if let Some((t, b)) = self.bound_added(&i.preds, &j.preds) {
                    return Some(format!("the bound `{}: {}` was added", show(t), show(b)));
                }
                let changed = i.types.iter().find(|x| {
                    let y = j.types.iter().find(|y| y.name == x.name);
                    y.is_none_or(|y| !self.same_opt(x.ty.as_ref(), y.ty.as_ref()))
                });
                changed.map(|x| format!("its associated type `{}` changed", x.name))
            };
            if found.iter().all(|j| why(j).is_some()) {
                let what = why(found[0]).unwrap_or_default();
                out.push((path, what, i.sig.clone(), found[0].sig.clone()));
            }
        }
        for j in new.impls.iter().filter(|j| j.negative) {
            let known = j.ty.as_ref().and_then(|t| {
                let old = olds.iter().find(|(id, _)| self.same_id(id, &t.tag))?;
                Some(old.1.clone())
            });
            if let Some(path) = known
                && !old.impls.iter().any(|i| same(i, j))
            {
                out.push((
                    path,
                    "negative impl added".to_owned(),
                    String::new(),
                    j.sig.clone(),
                ));
            }
        }
        for (path, what, a, b) in out {
            self.push(&path, what, &a, &b);
        }
    }
}

fn by_id(a: &Api) -> HashMap<&str, &Def> {
    a.defs.iter().map(|d| (d.id.as_str(), d)).collect()
}

impl Func {
    /// Whether `t` is a function type, or a parameter bounded by one.
    fn is_closure(&self, t: Option<&Ty>) -> bool {
        let is = |t: &Ty| t.tag == "fn" || t.tag.starts_with("fn ");
        t.is_some_and(|t| {
            is(t)
                || t.tag == "some" && t.kids.iter().any(is)
                || (self.preds.iter())
                    .filter(|p| p.ty.as_ref() == Some(t))
                    .any(|p| p.bounds.iter().any(is))
        })
    }
}

fn item_name(m: &Member) -> &'static str {
    match m.kind.as_str() {
        "fn" => "method",
        "const" => "constant",
        _ => "associated type",
    }
}

/// `t` for a message.
fn show(t: &Ty) -> String {
    let list = |ts: &[Ty], sep: &str| ts.iter().map(show).collect::<Vec<_>>().join(sep);
    let (kind, rest) = t.tag.split_once(' ').unwrap_or((&t.tag, ""));
    let args = |name: &str| {
        if t.kids.is_empty() {
            name.to_owned()
        } else {
            format!("{name}<{}>", list(&t.kids, ", "))
        }
    };
    match kind {
        "p" => match rest.split_once(' ') {
            Some((_, "_")) => "some ..".to_owned(),
            Some((_, name)) => args(name),
            None => args(rest),
        },
        "t" | "v" => args(rest.rsplit("::").next().unwrap_or(rest)),
        "x" | "lit" | "expr" => args(rest),
        "sum" => list(&t.kids, " | "),
        "tuple" => format!("({})", list(&t.kids, ", ")),
        "any" | "some" if t.kids.is_empty() => t.tag.clone(),
        "any" | "some" => format!("{kind} {}", list(&t.kids, " + ")),
        "fn" => {
            let (ret, args) = t.kids.split_first().map_or_default(|(r, a)| (show(r), a));
            format!("fn({}) -> {ret}", list(args, ", "))
        }
        "bind" => format!("{rest} = {}", list(&t.kids, "")),
        "self" => "Self".to_owned(),
        "never" => "!".to_owned(),
        "array" => format!("[{}]", list(&t.kids, "; ")),
        "as" => match t.kids.as_slice() {
            [a, b] => format!("<{} as {}>::{rest}", show(a), show(b)),
            _ => rest.to_owned(),
        },
        _ => args(kind),
    }
}
