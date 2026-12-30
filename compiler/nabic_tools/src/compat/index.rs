//! Every module of a compile, private ones too, and what a path written
//! in one of them names.

use crate::doc::item_info;
use crate::doc::model::File;
use crate::doc::sig;
use nabic_ast::{ExternItem, FnDef, ImplDef, Item, StaticDef, doc_hidden};
use nabic_core::{HashMap, Visibility};
use nabic_diagnostic::Span;

/// Globs and re-exports followed from one name.
const DEPTH: usize = 12;

/// The module every file sees the names of.
const PRELUDE: &str = "core::prelude";

/// A declaration.
#[derive(Clone, Copy)]
pub(crate) enum Node<'a> {
    Item(&'a Item),
    /// In an `extern` block.
    Fn(&'a FnDef),
    Static(&'a StaticDef),
}

pub(crate) struct Decl<'a> {
    pub(crate) name: &'a str,
    pub(crate) public: bool,
    pub(crate) hidden: bool,
    pub(crate) node: Node<'a>,
}

impl Decl<'_> {
    /// `t` or `v`: the name space it is in.
    const fn ns(&self) -> char {
        match self.node {
            Node::Item(
                Item::Struct(_)
                | Item::Union(_)
                | Item::Enum(_)
                | Item::Trait(_)
                | Item::TypeAlias(_),
            ) => 't',
            _ => 'v',
        }
    }
}

pub(crate) struct Use {
    pub(crate) path: Vec<String>,
    /// The name it binds; `*` for a glob, whose `path` is its base.
    pub(crate) name: String,
    pub(crate) public: bool,
    pub(crate) hidden: bool,
}

#[derive(Default)]
pub(crate) struct Mod<'a> {
    pub(crate) path: String,
    pub(crate) root: String,
    pub(crate) decls: Vec<Decl<'a>>,
    pub(crate) uses: Vec<Use>,
    /// Name, `pub`, hidden.
    pub(crate) children: Vec<(String, bool, bool)>,
    pub(crate) impls: Vec<&'a ImplDef>,
}

/// What a path names.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Found {
    Mod(String),
    /// A declaration: its name space, module and name.
    Decl(char, String, String),
}

impl Found {
    pub(crate) fn id(&self) -> String {
        match self {
            Self::Mod(p) => format!("m {p}"),
            Self::Decl(ns, m, n) => format!("{ns} {m}::{n}"),
        }
    }
}

pub(crate) struct Index<'a> {
    pub(crate) mods: HashMap<String, Mod<'a>>,
}

pub(crate) fn up(p: &str) -> &str {
    p.rfind("::").map_or("", |k| &p[..k])
}

impl<'a> Index<'a> {
    pub(crate) fn new(files: &'a [File<'_>]) -> Self {
        let mut ix = Self {
            mods: HashMap::default(),
        };
        for f in files {
            let path = (f.rel.iter()).fold(f.root.clone(), |a, b| format!("{a}::{b}"));
            ix.scan(&f.root, &path, &f.file.items);
        }
        ix
    }

    fn scan(&mut self, root: &str, path: &str, items: &'a [Item]) {
        let m = self.mods.entry(path.to_owned()).or_default();
        path.clone_into(&mut m.path);
        root.clone_into(&mut m.root);
        let mut inner = Vec::new();
        for item in items.iter().filter(|i| !i.is_local()) {
            match item {
                Item::Mod(d) => {
                    m.children.push((
                        d.name.clone(),
                        d.vis == Visibility::Pub,
                        doc_hidden(&d.attrs),
                    ));
                    if let Some(items) = &d.items {
                        inner.push((format!("{path}::{}", d.name), items));
                    }
                }
                Item::Use(u) => {
                    let mut paths = Vec::new();
                    sig::use_tree(&u.tree, &mut paths);
                    for (p, name) in paths {
                        let p = p.trim_end_matches("::*").trim_end_matches('*');
                        m.uses.push(Use {
                            path: p.split("::").map(str::to_owned).collect(),
                            name,
                            public: u.vis == Visibility::Pub,
                            hidden: doc_hidden(&u.attrs),
                        });
                    }
                }
                Item::Impl(im) => m.impls.push(im),
                Item::Extern(b) => {
                    for x in &b.items {
                        let (name, vis, attrs, node) = match x {
                            ExternItem::Fn(f) => (&f.name, f.vis, &f.attrs, Node::Fn(f)),
                            ExternItem::Static(s) => (&s.name, s.vis, &s.attrs, Node::Static(s)),
                        };
                        m.decls.push(Decl {
                            name,
                            public: vis == Visibility::Pub,
                            hidden: doc_hidden(attrs),
                            node,
                        });
                    }
                }
                _ => {
                    if let Some((_, name, vis, attrs)) = item_info(item) {
                        m.decls.push(Decl {
                            name,
                            public: vis == Visibility::Pub,
                            hidden: doc_hidden(attrs),
                            node: Node::Item(item),
                        });
                    }
                }
            }
        }
        for (path, items) in inner {
            self.scan(root, &path, items);
        }
    }

    pub(crate) fn decl(&self, module: &str, name: &str, ns: char) -> Option<&Decl<'a>> {
        (self.mods.get(module)?.decls.iter()).find(|d| d.name == name && d.ns() == ns)
    }

    /// What the path `segs`, written in `m`, names among types (`ns`
    /// `t`), values (`v`) or modules (`m`).
    pub(crate) fn find(&self, m: &Mod<'a>, segs: &[String], ns: char) -> Option<Found> {
        self.find_at(m, segs, ns, DEPTH)
    }

    fn find_at(&self, m: &Mod<'a>, segs: &[String], ns: char, depth: usize) -> Option<Found> {
        let depth = depth.checked_sub(1)?;
        let (head, rest) = segs.split_first()?;
        let module = |p: &str| self.mods.contains_key(p).then(|| p.to_owned());
        let at = match head.as_str() {
            "" => {
                let (root, rest) = rest.split_first()?;
                return self.walk(module(root)?, rest, ns, depth);
            }
            "pkg" | "crate" if !rest.is_empty() => module(&m.root),
            "sup" | "super" if !rest.is_empty() => module(up(&m.path)),
            "self" if !rest.is_empty() => module(&m.path),
            _ => None,
        };
        if let Some(at) = at {
            return self.walk(at, rest, ns, depth);
        }
        if rest.is_empty() {
            return self
                .member(m, head, ns, depth)
                .or_else(|| (ns == 'm').then(|| module(head).map(Found::Mod))?)
                .or_else(|| self.member(self.mods.get(PRELUDE)?, head, ns, depth));
        }
        let prelude = || match self.member(self.mods.get(PRELUDE)?, head, 'm', depth)? {
            Found::Mod(p) => Some(p),
            Found::Decl(..) => None,
        };
        let at = match self.member(m, head, 'm', depth) {
            Some(Found::Mod(p)) => p,
            _ => module(head).or_else(prelude)?,
        };
        self.walk(at, rest, ns, depth)
    }

    fn walk(&self, at: String, rest: &[String], ns: char, depth: usize) -> Option<Found> {
        let Some((name, rest)) = rest.split_first() else {
            return (ns == 'm').then_some(Found::Mod(at));
        };
        let m = self.mods.get(&at)?;
        if rest.is_empty() {
            return self.member(m, name, ns, depth);
        }
        match self.member(m, name, 'm', depth)? {
            Found::Mod(p) => self.walk(p, rest, ns, depth),
            Found::Decl(..) => None,
        }
    }

    /// `name` in `m`: declared, else imported, else by a glob.
    fn member(&self, m: &Mod<'a>, name: &str, ns: char, depth: usize) -> Option<Found> {
        let depth = depth.checked_sub(1)?;
        if ns == 'm' {
            let child = format!("{}::{name}", m.path);
            if self.mods.contains_key(&child) {
                return Some(Found::Mod(child));
            }
        } else if self.decl(&m.path, name, ns).is_some() {
            return Some(Found::Decl(ns, m.path.clone(), name.to_owned()));
        }
        // `use a::{self}` aside, a `use` of its own name (`use json;`)
        // names the package.
        let named = m.uses.iter().filter(|u| u.name == name).find_map(|u| {
            if let [one] = u.path.as_slice()
                && one == name
            {
                return (ns == 'm' && self.mods.contains_key(name))
                    .then(|| Found::Mod(name.to_owned()));
            }
            self.find_at(m, &u.path, ns, depth)
        });
        named.or_else(|| {
            m.uses.iter().filter(|u| u.name == "*").find_map(|u| {
                match self.find_at(m, &u.path, 'm', depth)? {
                    Found::Mod(p) if p != m.path => {
                        self.member(self.mods.get(&p)?, name, ns, depth)
                    }
                    _ => None,
                }
            })
        })
    }
}

/// A path that leads to a declaration.
pub(crate) struct Public {
    pub(crate) ns: char,
    pub(crate) path: String,
    pub(crate) id: String,
    pub(crate) hidden: bool,
}

impl Index<'_> {
    /// Every path users of the package `root` can write.
    pub(crate) fn exports(&self, root: &str) -> Vec<Public> {
        let mut out = Vec::new();
        let mut seen = HashMap::default();
        self.export(root, root, false, &mut Vec::new(), &mut out, &mut seen);
        out
    }

    /// Those of module `at`, as `shown`; `on` is the modules being shown.
    fn export(
        &self,
        at: &str,
        shown: &str,
        hidden: bool,
        on: &mut Vec<String>,
        out: &mut Vec<Public>,
        seen: &mut HashMap<(char, String), usize>,
    ) {
        let Some(m) = self.mods.get(at) else { return };
        if on.iter().any(|p| p == at) || on.len() > DEPTH {
            return;
        }
        on.push(at.to_owned());
        // False when an earlier, nearer name took it.
        let mut add = |ns: char, name: &str, id: String, hidden: bool| {
            let path = format!("{shown}::{name}");
            let key = (ns, path.clone());
            if seen.contains_key(&key) {
                return false;
            }
            seen.insert(key, out.len());
            out.push(Public {
                ns,
                path,
                id,
                hidden,
            });
            true
        };
        let mut mods = Vec::new();
        for d in m.decls.iter().filter(|d| d.public) {
            let id = format!("{} {at}::{}", d.ns(), d.name);
            add(d.ns(), d.name, id, hidden || d.hidden);
        }
        for (name, _, h) in m.children.iter().filter(|c| c.1) {
            let p = format!("{at}::{name}");
            if add('m', name, format!("m {p}"), hidden || *h) {
                mods.push((p, format!("{shown}::{name}"), hidden || *h));
            }
        }
        for u in m.uses.iter().filter(|u| u.public && u.name != "*") {
            let hidden = hidden || u.hidden;
            let mut any = false;
            for ns in ['t', 'v', 'm'] {
                let Some(f) = self.find(m, &u.path, ns) else {
                    continue;
                };
                any = true;
                let new = add(ns, &u.name, f.id(), hidden);
                if let Found::Mod(p) = f
                    && new
                    && self.mods.get(&p).is_some_and(|q| q.root == m.root)
                {
                    mods.push((p, format!("{shown}::{}", u.name), hidden));
                }
            }
            // A variant, or what no index holds.
            if !any {
                add(
                    'v',
                    &u.name,
                    format!("x {}", self.written(m, &u.path)),
                    hidden,
                );
            }
        }
        let globs: Vec<(Option<Found>, String, bool)> = (m.uses.iter())
            .filter(|u| u.public && u.name == "*")
            .map(|u| {
                let text = self.written(m, &u.path);
                (self.find(m, &u.path, 'm'), text, hidden || u.hidden)
            })
            .collect();
        for (f, text, hidden) in &globs {
            let own = |p: &String| self.mods.get(p).is_some_and(|q| q.root == m.root);
            if !matches!(f, Some(Found::Mod(p)) if own(p)) {
                add(
                    'v',
                    &format!("* of {text}"),
                    format!("x {text}::*"),
                    *hidden,
                );
            }
        }
        for (p, shown, h) in mods {
            self.export(&p, &shown, h, on, out, seen);
        }
        for (f, _, h) in globs {
            if let Some(Found::Mod(p)) = f
                && self.mods.get(&p).is_some_and(|q| q.root == m.root)
            {
                self.export(&p, shown, h, on, out, seen);
            }
        }
        on.pop();
    }

    /// `segs` as an absolute path as far as it resolves: `Shape::Circle`
    /// of `use Shape::Circle` is `k::Shape::Circle`.
    pub(crate) fn written(&self, m: &Mod<'_>, segs: &[String]) -> String {
        for k in (1..segs.len()).rev() {
            let head = (self.find(m, &segs[..k], 't')).or_else(|| self.find(m, &segs[..k], 'm'));
            if let Some(f) = head {
                let id = f.id();
                return format!("{}::{}", &id[2..], segs[k..].join("::"));
            }
        }
        segs.join("::")
    }
}

/// The span of a declaration.
pub(crate) const fn span_of(n: Node<'_>) -> Span {
    match n {
        Node::Item(i) => i.span(),
        Node::Fn(f) => f.span,
        Node::Static(s) => s.span,
    }
}
