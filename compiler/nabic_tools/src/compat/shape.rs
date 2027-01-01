//! A package's declarations lowered to `wire`: names resolved, bounds
//! gathered, type parameters numbered.

use crate::compat::index::{Found, Index, Mod, Node, Public, span_of, up};
use crate::compat::wire::{
    Api, Assoc, Def, Export, Field, Func, Generic, Impl, Member, Name, Param, Pred, Ty, Variant,
};
use crate::doc::item_info;
use crate::doc::model::File;
use crate::doc::sig::{self, End, Texts};
use nabic_ast::{
    Attribute, CONST_FN_ATTR, CORO_FN_ATTR, ConstExpr, EnumVariantKind, ExprKind, FnDef,
    GenericParam, Generics, ImplDef, ImplItem, Item, Literal, NamedField, SOME_PARAM_PREFIX,
    StructKind, ThrowsKind, TraitItem, TyKind, WherePred, doc_hidden, extern_fn_abi,
};
use nabic_core::{HashMap, Visibility, in_toolchain, mark};
use std::collections::{BTreeMap, BTreeSet};

/// Aliases followed from an impl's type.
const ALIASES: usize = 8;

/// The API of the package `root` among `files`.
pub(crate) fn api(root: &str, files: &[File<'_>], texts: &Texts<'_>) -> Api {
    let ix = Index::new(files);
    let exports = ix.exports(root);
    let mut public: BTreeMap<&str, Vec<&Public>> = BTreeMap::new();
    for e in &exports {
        public.entry(&e.id).or_default().push(e);
    }
    let own = |id: &str| {
        id.get(2..)
            .is_some_and(|p| ix.mods.get(up(p)).is_some_and(|m| m.root == root))
    };
    let mut defs: BTreeMap<String, Def> = BTreeMap::new();
    for id in public.keys().filter(|id| own(id)) {
        let (Some(ns @ ('t' | 'v')), Some(p)) = (id.chars().next(), id.get(2..)) else {
            continue;
        };
        let m = &ix.mods[up(p)];
        if let Some(d) = ix.decl(up(p), p.rsplit("::").next().unwrap_or(p), ns) {
            defs.insert((*id).to_owned(), def(&ix, m, id, d.node, texts));
        }
    }
    let mut impls = Vec::new();
    let mut paths: Vec<&String> = (ix.mods.values())
        .filter(|m| m.root == root)
        .map(|m| &m.path)
        .collect();
    paths.sort();
    for m in paths.into_iter().map(|p| &ix.mods[p]) {
        for im in &m.impls {
            let Some((target, i)) = lower_impl(&ix, m, im) else {
                continue;
            };
            if let Impl { tr: None, .. } = i {
                if let Some(d) = target.as_ref().and_then(|t| defs.get_mut(t)) {
                    inherent(&ix, m, im, texts, d);
                }
                continue;
            }
            // Users see it when they can name its trait and its type.
            let seen = |t: &Option<Ty>| {
                t.as_ref().is_none_or(|t| {
                    !t.tag.starts_with("t ") || !own(&t.tag) || public.contains_key(t.tag.as_str())
                })
            };
            if seen(&i.tr) && seen(&i.ty) && !doc_hidden(&im.attrs) {
                impls.push(i);
            }
        }
    }
    let defs: Vec<Def> = defs.into_values().collect();
    let names = names(&ix, root, &exports, &defs, &impls);
    let items = exports
        .into_iter()
        .map(|e| Export {
            ns: e.ns.to_string(),
            path: e.path,
            id: e.id,
            hidden: e.hidden,
        })
        .collect();
    Api {
        items,
        defs,
        impls,
        names,
    }
}

/// The public paths of what the types of `defs` and `impls` name, the
/// toolchain's own aside: both sides see the same one.
fn names(ix: &Index<'_>, root: &str, own: &[Public], defs: &[Def], impls: &[Impl]) -> Vec<Name> {
    let mut used = BTreeSet::new();
    for d in defs {
        def_names(d, &mut used);
    }
    for i in impls {
        for t in (i.tr.iter())
            .chain(&i.ty)
            .chain(i.types.iter().flat_map(|t| &t.ty))
        {
            ty_names(t, &mut used);
        }
        pred_names(&i.preds, &mut used);
    }
    let mut packages: HashMap<String, Vec<Public>> = HashMap::default();
    let mut out = Vec::new();
    for id in used {
        let Some(pkg) = ix.mods.get(up(&id[2..])).map(|m| m.root.clone()) else {
            continue;
        };
        if in_toolchain(&pkg) {
            continue;
        }
        let all = if pkg == root {
            own
        } else {
            (packages.entry(pkg.clone())).or_insert_with(|| ix.exports(&pkg))
        };
        let paths = all.iter().filter(|e| e.id == id);
        let paths = paths.map(|e| e.path.clone()).collect();
        out.push(Name { id, paths });
    }
    out
}

fn ty_names(t: &Ty, out: &mut BTreeSet<String>) {
    if t.tag.starts_with("t ") || t.tag.starts_with("v ") {
        out.insert(t.tag.clone());
    }
    for k in &t.kids {
        ty_names(k, out);
    }
}

fn pred_names(ps: &[Pred], out: &mut BTreeSet<String>) {
    for t in ps.iter().flat_map(|p| p.ty.iter().chain(&p.bounds)) {
        ty_names(t, out);
    }
}

fn func_names(f: &Func, out: &mut BTreeSet<String>) {
    let params = f.params.iter().filter_map(|p| p.ty.as_ref());
    for t in params.chain(&f.ret).chain(&f.throws) {
        ty_names(t, out);
    }
    pred_names(&f.preds, out);
}

fn def_names(d: &Def, out: &mut BTreeSet<String>) {
    let fields = (d.fields.iter()).chain(d.variants.iter().flat_map(|v| &v.fields));
    let members = d.members.iter();
    for t in (d.ty.iter())
        .chain(&d.supers)
        .chain(fields.filter_map(|f| f.ty.as_ref()))
        .chain(members.clone().filter_map(|m| m.ty.as_ref()))
        .chain(members.clone().flat_map(|m| m.bounds.iter().chain(&m.args)))
    {
        ty_names(t, out);
    }
    pred_names(&d.preds, out);
    for f in d.func.iter().chain(members.filter_map(|m| m.func.as_ref())) {
        func_names(f, out);
    }
}

/// Where a type is written: the module, and the type parameters in scope.
#[derive(Clone)]
struct Scope<'a> {
    ix: &'a Index<'a>,
    m: &'a Mod<'a>,
    params: HashMap<String, String>,
    /// What `Self` stands for in an inherent impl.
    this: Option<Ty>,
}

impl Scope<'_> {
    /// Bring `g`'s parameters in, numbered after `kind`.
    fn bind(&mut self, g: &Generics, kind: &str) {
        let (mut n, mut hidden) = (0, 0);
        for name in g.params.iter().map(param_name) {
            let tag = if is_hidden(name) {
                hidden += 1;
                format!("p {kind}${} _", hidden - 1)
            } else {
                n += 1;
                format!("p {kind}{} {name}", n - 1)
            };
            self.params.insert(name.to_owned(), tag);
        }
    }

    fn generics(&self, g: &Generics) -> Vec<Generic> {
        (g.params.iter())
            .filter_map(|p| match p {
                GenericParam::Type { name, .. } if is_hidden(name) => None,
                GenericParam::Type { default, .. } => Some(Generic {
                    konst: None,
                    default: default.as_ref().map(|t| self.ty(t)),
                }),
                GenericParam::Const { ty, .. } => Some(Generic {
                    konst: Some(self.ty(ty)),
                    default: None,
                }),
            })
            .collect()
    }

    /// The bounds of `g` and `w`, one entry a type.
    fn preds(&self, g: &Generics, w: &[WherePred]) -> Vec<Pred> {
        let mut out: Vec<Pred> = Vec::new();
        let mut add =
            |ty: Ty, bounds: Vec<Ty>| match out.iter_mut().find(|p| p.ty.as_ref() == Some(&ty)) {
                Some(p) => p.bounds.extend(bounds),
                None if bounds.is_empty() => {}
                None => out.push(Pred {
                    ty: Some(ty),
                    bounds,
                }),
            };
        for p in &g.params {
            if let GenericParam::Type { name, bounds, .. } = p {
                let tag = self.params.get(name).map_or(name.as_str(), String::as_str);
                add(Ty::leaf(tag), self.tys(bounds));
            }
        }
        for p in w {
            add(self.ty(&p.ty), self.tys(&p.bounds));
        }
        out
    }

    fn tys(&self, ts: &[nabic_ast::Ty]) -> Vec<Ty> {
        ts.iter().map(|t| self.ty(t)).collect()
    }

    fn ty(&self, t: &nabic_ast::Ty) -> Ty {
        match &t.kind {
            TyKind::Nest(t) => self.ty(t),
            TyKind::Rest(t) => Ty::new("rest", vec![self.ty(t)]),
            TyKind::Path(p) => self.path(p, 't'),
            TyKind::QPath(q) => Ty::new(
                format!("as {}", q.item),
                [self.ty(&q.self_ty), self.path(&q.trait_path, 't')]
                    .into_iter()
                    .chain(self.tys(&q.args))
                    .collect(),
            ),
            TyKind::Sum(ts) => {
                let mut kids = Vec::new();
                for t in self.tys(ts) {
                    if t.tag == "sum" {
                        kids.extend(t.kids);
                    } else {
                        kids.push(t);
                    }
                }
                Ty::new("sum", kids)
            }
            TyKind::Tuple(ts) => Ty::new("tuple", self.tys(ts)),
            TyKind::Fn(args, ret, b) => {
                let mut tag = "fn".to_owned();
                for (on, word) in [
                    (b.unsafe_fn, " unsafe"),
                    (b.system, " system"),
                    (b.c_abi && !b.system, " C"),
                ] {
                    if on {
                        tag.push_str(word);
                    }
                }
                let mut kids = vec![self.ty(ret)];
                kids.extend(self.tys(args));
                if !b.auto.is_empty() {
                    let auto = b.auto.iter().map(|p| self.path(p, 't')).collect();
                    kids.push(Ty::new("auto", auto));
                }
                Ty::new(tag, kids)
            }
            TyKind::Binding(name, t) => Ty::new(format!("bind {name}"), vec![self.ty(t)]),
            TyKind::Throws { ok, err } => Ty::new("throws", vec![self.ty(ok), self.ty(err)]),
            TyKind::Array(t, n) => Ty::new("array", vec![self.ty(t), self.konst(n)]),
            TyKind::Any => Ty::leaf("any"),
            TyKind::AnyTrait(ps) => Ty::new("any", ps.iter().map(|p| self.path(p, 't')).collect()),
            TyKind::Some(ts) => Ty::new("some", self.tys(ts)),
            TyKind::None => Ty::leaf("none"),
            TyKind::SelfUpper => self.this.clone().unwrap_or_else(|| Ty::leaf("self")),
            TyKind::Never => Ty::leaf("never"),
            TyKind::Const(c) => self.konst(c),
        }
    }

    fn konst(&self, c: &ConstExpr) -> Ty {
        match c {
            ConstExpr::Literal(Literal::Int(n)) => {
                let digits: String = n.chars().filter(|c| *c != '_').collect();
                // `3` and `3usize` alike.
                let end = digits.find(['i', 'u']).unwrap_or(digits.len());
                Ty::leaf(format!("lit {}", &digits[..end]))
            }
            ConstExpr::Literal(l) => Ty::leaf(format!("lit {l:?}")),
            ConstExpr::Path(p) => self.path(p, 'v'),
            ConstExpr::Expr(e) => match &e.kind {
                ExprKind::Literal(l) => self.konst(&ConstExpr::Literal(l.clone())),
                ExprKind::Path(p) => self.path(p, 'v'),
                _ => Ty::leaf(format!("expr {}", nabic_ast::print::print_expr(e))),
            },
        }
    }

    fn path(&self, p: &nabic_ast::Path, ns: char) -> Ty {
        let kids: Vec<Ty> = p
            .segments
            .iter()
            .flat_map(|s| self.tys(&s.generics))
            .collect();
        let segs: Vec<String> = p.segments.iter().map(|s| s.name.clone()).collect();
        let text = segs.join("::");
        // `T`, `T::Item`: not of a path the compiler or a template wrote.
        if p.origin.is_none()
            && let Some(tag) = segs.first().and_then(|s| self.params.get(s))
        {
            let tag = std::iter::once(tag).chain(&segs[1..]);
            let tag: Vec<&str> = tag.map(String::as_str).collect();
            return Ty::new(tag.join("::"), kids);
        }
        if segs.first().is_some_and(|s| s == "Self") {
            return Ty::new(format!("x {text}"), kids);
        }
        // A derive's or a template's path resolves in its own module.
        let home = p.home().and_then(|h| {
            let inner = format!("{}::{h}", self.m.root);
            self.ix
                .mods
                .get(h)
                .or_else(|| (self.ix.mods).get(if h.is_empty() { &self.m.root } else { &inner }))
        });
        let found = (home.and_then(|h| self.ix.find(h, &segs, ns)))
            .or_else(|| self.ix.find(self.m, &segs, ns));
        match found {
            Some(f @ Found::Decl(..)) => Ty::new(f.id(), kids),
            _ => Ty::new(format!("x {}", self.ix.written(self.m, &segs)), kids),
        }
    }

    fn func(&self, f: &FnDef, outer: &[Pred]) -> Func {
        let mut s = self.clone();
        s.bind(&f.generics, "f");
        let has = |attr: &str| f.attrs.iter().any(|a| a.name() == attr);
        let mut preds = outer.to_vec();
        preds.extend(s.preds(&f.generics, &f.where_clause));
        Func {
            generics: s.generics(&f.generics),
            preds,
            params: (f.params.iter())
                .map(|p| Param {
                    name: if mark::is_marked(&p.name) || p.name.starts_with('#') {
                        String::new()
                    } else {
                        p.name.clone()
                    },
                    ty: p.ty.as_ref().map(|t| {
                        if p.pack {
                            Ty::new("rest", vec![s.ty(t)])
                        } else {
                            s.ty(t)
                        }
                    }),
                    by_ref: p.by_ref,
                    default: p.default.is_some(),
                    variadic: p.variadic,
                })
                .collect(),
            // No `->` is `-> ()`.
            ret: Some((f.ret_ty.as_ref()).map_or_else(|| Ty::leaf("tuple"), |t| s.ty(t))),
            throws: match &f.throws {
                ThrowsKind::None => Vec::new(),
                ThrowsKind::Untyped => vec![Ty::leaf("any error")],
                ThrowsKind::Typed(ts) if ts.iter().any(nabic_ast::is_untyped_throws) => {
                    vec![Ty::leaf("any error")]
                }
                ThrowsKind::Typed(ts) => {
                    let flat = s.tys(ts).into_iter().flat_map(|t| match t.tag.as_str() {
                        "sum" => t.kids,
                        _ => vec![t],
                    });
                    flat.collect()
                }
            },
            is_async: f.is_async || has(CORO_FN_ATTR),
            is_generator: f.is_generator,
            is_unsafe: f.is_unsafe,
            is_const: has(CONST_FN_ATTR),
            abi: extern_fn_abi(&f.attrs).unwrap_or_default().to_owned(),
        }
    }

    /// Fields with a name: a struct's, or (`payload`) a variant's, which
    /// are as public as their enum.
    fn fields(&self, fs: &[NamedField], texts: &Texts<'_>, payload: bool) -> Vec<Field> {
        fs.iter()
            .map(|f| {
                let written = texts.header(f.span, &[&f.name], End::Semi);
                let written = written.unwrap_or_else(|| format!("{}: {}", f.name, sig::ty(&f.ty)));
                let mut sig = line(&written);
                let public = f.vis == Visibility::Pub;
                // On the struct's own line it is taken from its name.
                if public && !sig.starts_with("pub") {
                    sig.insert_str(0, "pub ");
                }
                Field {
                    name: f.name.clone(),
                    sig,
                    ty: Some(self.ty(&f.ty)),
                    public: public || payload,
                    hidden: doc_hidden(&f.attrs),
                    default: f.default.is_some(),
                }
            })
            .collect()
    }
}

/// A type parameter no source names: a `some Tr`'s, a `rethrows`'s.
fn is_hidden(name: &str) -> bool {
    name.starts_with(SOME_PARAM_PREFIX) || name.starts_with('#')
}

/// `sig` on one line, as it would be written there.
fn line(sig: &str) -> String {
    let code = sig.lines().map(|l| l.find("//").map_or(l, |k| &l[..k]));
    let words: Vec<&str> = code.flat_map(str::split_whitespace).collect();
    let mut out = words.join(" ");
    for (from, to) in [
        ("( ", "("),
        (", )", ")"),
        (" )", ")"),
        ("< ", "<"),
        (", >", ">"),
    ] {
        out = out.replace(from, to);
    }
    out
}

fn flag(attrs: &[Attribute], name: &str) -> bool {
    attrs.iter().any(|a| a.name() == name)
}

/// The header of declaration `n` as written, else `or`.
fn head(texts: &Texts<'_>, n: Node<'_>, kw: &str, name: &str, or: String) -> String {
    let end = if matches!(kw, "const" | "static") {
        End::Semi
    } else {
        End::Body
    };
    line(&texts.header(span_of(n), &[kw, name], end).unwrap_or(or))
}

fn def(ix: &Index<'_>, module: &Mod<'_>, id: &str, n: Node<'_>, texts: &Texts<'_>) -> Def {
    let mut scope = Scope {
        ix,
        m: module,
        params: HashMap::default(),
        this: None,
    };
    let mut out = Def {
        id: id.to_owned(),
        ..Def::default()
    };
    let item = match n {
        Node::Fn(f) => {
            "fn".clone_into(&mut out.kind);
            out.sig = head(texts, n, "fn", &f.name, sig::fn_sig(f, true));
            let mut func = scope.func(f, &[]);
            // Every function of an `extern` block is.
            func.is_unsafe = true;
            out.func = Some(func);
            return out;
        }
        Node::Static(x) => {
            "static".clone_into(&mut out.kind);
            let or = format!("pub static {}: {}", x.name, sig::ty(&x.ty));
            out.sig = head(texts, n, "static", &x.name, or);
            out.ty = Some(scope.ty(&x.ty));
            out.is_mut = x.is_mut;
            out.is_unsafe = true;
            return out;
        }
        Node::Item(i) => i,
    };
    let Some((kind, name, _, attrs)) = item_info(item) else {
        return out;
    };
    kind.clone_into(&mut out.kind);
    out.non_exhaustive = flag(attrs, "non_exhaustive");
    out.sealed = flag(attrs, "sealed");
    let mut generic = |g: &Generics, w: &[WherePred]| {
        scope.bind(g, "s");
        out.generics = scope.generics(g);
        out.preds = scope.preds(g, w);
        format!("pub {kind} {name}{}", sig::generics(g))
    };
    let or = match item {
        Item::Fn(f) => {
            out.func = Some(scope.func(f, &[]));
            sig::fn_sig(f, true)
        }
        Item::Struct(x) => {
            let or = generic(&x.generics, &x.where_clause);
            match &x.kind {
                StructKind::Unit => {
                    "unit".clone_into(&mut out.form);
                    or
                }
                StructKind::Named(fs) => {
                    "named".clone_into(&mut out.form);
                    out.fields = scope.fields(fs, texts, false);
                    or
                }
                StructKind::Tuple(fs) => {
                    "tuple".clone_into(&mut out.form);
                    let fields = fs.iter().enumerate().map(|(i, f)| Field {
                        name: i.to_string(),
                        sig: if f.vis == Visibility::Pub {
                            format!("pub {}", sig::ty(&f.ty))
                        } else {
                            sig::ty(&f.ty)
                        },
                        ty: Some(scope.ty(&f.ty)),
                        public: f.vis == Visibility::Pub,
                        hidden: doc_hidden(&f.attrs),
                        default: false,
                    });
                    out.fields = fields.collect();
                    let tys: Vec<String> = fs.iter().map(|f| sig::ty(&f.ty)).collect();
                    format!("{or}({})", tys.join(", "))
                }
            }
        }
        Item::Union(x) => {
            let or = generic(&x.generics, &x.where_clause);
            "named".clone_into(&mut out.form);
            out.fields = scope.fields(&x.fields, texts, false);
            or
        }
        Item::Enum(x) => {
            let or = generic(&x.generics, &x.where_clause);
            let variants = x.variants.iter().map(|v| {
                let (form, fields) = match &v.kind {
                    EnumVariantKind::Unit | EnumVariantKind::Value(_) => ("unit", Vec::new()),
                    EnumVariantKind::Named(fs) => ("named", scope.fields(fs, texts, true)),
                    EnumVariantKind::Tuple(ts) => {
                        let fields = ts.iter().enumerate().map(|(i, t)| Field {
                            name: i.to_string(),
                            sig: sig::ty(t),
                            ty: Some(scope.ty(t)),
                            public: true,
                            hidden: false,
                            default: false,
                        });
                        ("tuple", fields.collect())
                    }
                };
                let shape: Vec<&str> = fields.iter().map(|f: &Field| f.sig.as_str()).collect();
                let shape = match form {
                    "tuple" => format!("({})", shape.join(", ")),
                    "named" => format!(" {{ {} }}", shape.join(", ")),
                    _ => String::new(),
                };
                Variant {
                    sig: format!("{}{shape}", v.name),
                    name: v.name.clone(),
                    hidden: doc_hidden(&v.attrs),
                    form: form.to_owned(),
                    fields,
                }
            });
            out.variants = variants.collect();
            or
        }
        Item::Trait(x) => {
            let or = generic(&x.generics, &x.where_clause);
            out.is_unsafe = x.is_unsafe;
            out.supers = scope.tys(&x.supertraits);
            out.members = x
                .items
                .iter()
                .map(|i| trait_item(&scope, i, texts))
                .collect();
            if x.supertraits.is_empty() {
                or
            } else {
                let supers: Vec<String> = x.supertraits.iter().map(sig::ty).collect();
                format!("{or}: {}", supers.join(" + "))
            }
        }
        Item::TypeAlias(x) => {
            let or = generic(&x.generics, &x.where_clause);
            out.ty = Some(scope.ty(&x.ty));
            format!("{or} = {}", sig::ty(&x.ty))
        }
        Item::Const(x) => {
            out.ty = Some(scope.ty(&x.ty));
            format!("pub const {name}: {}", sig::ty(&x.ty))
        }
        Item::Static(x) => {
            out.ty = Some(scope.ty(&x.ty));
            out.is_mut = x.is_mut;
            format!("pub static {name}: {}", sig::ty(&x.ty))
        }
        Item::Impl(_) | Item::Mod(_) | Item::Use(_) | Item::Extern(_) => String::new(),
    };
    out.sig = head(texts, n, kind, name, or);
    out
}

fn trait_item(s: &Scope<'_>, i: &TraitItem, texts: &Texts<'_>) -> Member {
    match i {
        TraitItem::Method(f) => Member {
            kind: "fn".to_owned(),
            hidden: doc_hidden(&f.attrs),
            default: f.body.is_some(),
            ..method(s, f, &[], texts)
        },
        TraitItem::AssocType {
            name,
            generics,
            bounds,
            default,
        } => {
            let mut sig = format!("type {name}{}", sig::generics(generics));
            if !bounds.is_empty() {
                let b: Vec<String> = bounds.iter().map(sig::ty).collect();
                sig = format!("{sig}: {}", b.join(" + "));
            }
            Member {
                kind: "type".to_owned(),
                name: name.clone(),
                sig,
                default: default.is_some(),
                bounds: s.tys(bounds),
                ..Member::default()
            }
        }
        TraitItem::Const { name, ty, default } => Member {
            kind: "const".to_owned(),
            name: name.clone(),
            sig: format!("const {name}: {}", sig::ty(ty)),
            default: default.is_some(),
            ty: Some(s.ty(ty)),
            ..Member::default()
        },
    }
}

fn method(s: &Scope<'_>, f: &FnDef, outer: &[Pred], texts: &Texts<'_>) -> Member {
    let written = texts.header(f.span, &["fn", &f.name], End::Body);
    Member {
        kind: "fn".to_owned(),
        name: f.name.clone(),
        sig: line(&written.unwrap_or_else(|| sig::fn_sig(f, true))),
        hidden: doc_hidden(&f.attrs),
        func: Some(s.func(f, outer)),
        ..Member::default()
    }
}

/// The scope of `im` in `m`, and its type through aliases. A parameter
/// that is an argument of the type (`T` of `impl<T> Buf<T>`) is numbered
/// as the type's own.
fn impl_scope<'a>(ix: &'a Index<'a>, module: &'a Mod<'a>, im: &ImplDef) -> (Scope<'a>, Ty) {
    let mut scope = Scope {
        ix,
        m: module,
        params: HashMap::default(),
        this: None,
    };
    scope.bind(&im.generics, "i");
    if let TyKind::Path(p) = &im.self_ty.kind {
        for (i, t) in p.segments.iter().flat_map(|s| &s.generics).enumerate() {
            let name = match &t.kind {
                TyKind::Path(p) | TyKind::Const(ConstExpr::Path(p)) => p.param(),
                _ => None,
            };
            if let Some(name) = name
                && let Some(tag) = scope.params.get_mut(name)
                && tag.starts_with("p i")
            {
                *tag = format!("p s{i} {name}");
            }
        }
    }
    // The others in the order given.
    let mut others = 0;
    for name in im.generics.params.iter().map(param_name) {
        if let Some(tag) = (scope.params.get_mut(name)).filter(|t| t.starts_with("p i")) {
            *tag = format!("p i{others} {name}");
            others += 1;
        }
    }
    let mut ty = scope.ty(&im.self_ty);
    for _ in 0..ALIASES {
        let Some(p) = ty.tag.strip_prefix("t ") else {
            break;
        };
        let name = p.rsplit("::").next().unwrap_or(p);
        let Some(Node::Item(Item::TypeAlias(a))) = ix.decl(up(p), name, 't').map(|d| d.node) else {
            break;
        };
        let names: Vec<&str> = a.generics.params.iter().map(param_name).collect();
        let tag = |n: &&str| format!("p a {n}");
        let at = Scope {
            ix,
            m: &ix.mods[up(p)],
            params: names.iter().map(|n| ((*n).to_owned(), tag(n))).collect(),
            this: None,
        };
        let mut to = at.ty(&a.ty);
        let tags: Vec<String> = names.iter().map(tag).collect();
        put(&mut to, &tags, &ty.kids);
        ty = to;
    }
    (scope, ty)
}

fn param_name(p: &GenericParam) -> &str {
    let (GenericParam::Type { name, .. } | GenericParam::Const { name, .. }) = p;
    name
}

/// `args` for the parameters `names` in `t`.
fn put(t: &mut Ty, names: &[String], args: &[Ty]) {
    if let Some(a) = names
        .iter()
        .position(|n| *n == t.tag)
        .and_then(|i| args.get(i))
    {
        *t = a.clone();
        return;
    }
    for k in &mut t.kids {
        put(k, names, args);
    }
}

/// `im` lowered, without its trait when it has none; and the declaration
/// its type names.
fn lower_impl(ix: &Index<'_>, m: &Mod<'_>, im: &ImplDef) -> Option<(Option<String>, Impl)> {
    let (mut s, ty) = impl_scope(ix, m, im);
    s.this = Some(ty.clone());
    let target = ty.tag.starts_with("t ").then(|| ty.tag.clone());
    if im.trait_path.is_none() && target.is_none() {
        return None;
    }
    let types = im.items.iter().filter_map(|i| match i {
        ImplItem::AssocType { name, ty, .. } => Some(Assoc {
            name: name.clone(),
            ty: Some(s.ty(ty)),
        }),
        _ => None,
    });
    let types = types.collect();
    let i = Impl {
        sig: line(&sig::impl_header(im)),
        tr: im.trait_path.as_ref().map(|p| s.path(p, 't')),
        ty: Some(ty),
        negative: im.negative,
        preds: s.preds(&im.generics, &im.where_clause),
        types,
    };
    Some((target, i))
}

/// The public methods and constants of the inherent `im`, into `d`.
fn inherent(ix: &Index<'_>, m: &Mod<'_>, im: &ImplDef, texts: &Texts<'_>, d: &mut Def) {
    let (mut s, ty) = impl_scope(ix, m, im);
    s.this = Some(ty.clone());
    let preds = s.preds(&im.generics, &im.where_clause);
    for i in &im.items {
        let member = match i {
            ImplItem::Method(f) if f.vis == Visibility::Pub => method(&s, f, &preds, texts),
            ImplItem::Const(c) if c.vis == Visibility::Pub => {
                let written = texts.header(c.span, &["const", &c.name], End::Semi);
                let or = || format!("pub const {}: {}", c.name, sig::ty(&c.ty));
                Member {
                    kind: "const".to_owned(),
                    name: c.name.clone(),
                    sig: line(&written.unwrap_or_else(or)),
                    hidden: doc_hidden(&c.attrs),
                    ty: Some(s.ty(&c.ty)),
                    ..Member::default()
                }
            }
            _ => continue,
        };
        d.members.push(Member {
            args: ty.kids.clone(),
            ..member
        });
    }
}
