//! Hygiene: the names a template binds carry its expansion's mark
//! (`nabic_core::mark`), so none meets a name of the caller, of an
//! argument or of another expansion. A name it only uses is a local of
//! its own, else what its module sees.

#[allow(clippy::wildcard_imports)]
use crate::parser::*;
use nabic_ast::GenericParam;
use nabic_ast::rename::Renames;
use nabic_core::mark::{module, written};

/// What the names of an expansion's tokens turned out to be, for its text.
#[derive(Default)]
pub(crate) struct Names {
    /// Tokens naming a variable, and whether one is the `x` of `S { x }`.
    at: nabic_core::HashMap<usize, bool>,
    /// The names the expansions so far bind.
    bound: nabic_core::HashSet<String>,
}

impl Parser<'_> {
    /// A new expansion's mark; odd for a derive's or attribute's.
    pub(crate) fn next_mark(&mut self, macro_call: bool) -> u32 {
        self.marks += 1;
        self.marks * 2 + u32::from(!macro_call)
    }

    /// Token `at`, named `name`, binds a variable: the name it gets.
    pub(crate) fn bind_at(&mut self, at: usize, name: &str) -> String {
        let Some(t) = self.tokens.get(at) else {
            return name.to_owned();
        };
        let bound = t.bound(name);
        if bound != name {
            self.names.at.insert(at, false);
            self.names.bound.insert(bound.clone());
        }
        bound
    }

    /// Consume the name at the cursor, which binds a variable.
    pub(crate) fn bind_name(&mut self) -> Option<String> {
        let TokenKind::Ident(name) = self.peek().clone() else {
            return None;
        };
        let at = self.pos;
        self.bump();
        Some(self.bind_at(at, &name))
    }

    /// Consume the loop or block label at the cursor.
    pub(crate) fn label(&mut self) -> Option<String> {
        let TokenKind::Label(name) = self.peek().clone() else {
            return None;
        };
        let at = self.pos;
        self.bump();
        Some(self.bind_at(at, &name))
    }

    /// The name of a call at `at`, as `return@name` in its trailing closure
    /// gives it.
    pub(crate) fn callee_at(&self, at: usize, name: &str) -> String {
        (self.tokens.get(at)).map_or_else(|| name.to_owned(), |t| t.bound(name))
    }

    /// The `x` of `S { x }`, token `at`, binds a variable; `None`: under
    /// its own name.
    pub(crate) fn bind_short(&mut self, at: usize, name: &str) -> Option<String> {
        let bound = self.bind_at(at, name);
        (bound != name).then(|| {
            self.names.at.insert(at, true);
            bound
        })
    }

    /// Where the path token `at` starts comes from.
    pub(crate) fn origin_at(&self, at: usize) -> Option<nabic_ast::Origin> {
        let t = self.tokens.get(at)?;
        Some(nabic_ast::Origin {
            module: t.origin_module()?,
            mark: t.mark,
        })
    }

    /// `name`, a field's, as token `at` writes it.
    pub(crate) fn member<T>(&self, name: T, at: usize) -> nabic_ast::Member<T> {
        nabic_ast::Member {
            name,
            origin: self.origin_at(at),
        }
    }

    /// Note in `attrs` that the member of visibility `vis` declared at token
    /// `at` is a template's.
    pub(crate) fn declared_by(&self, at: usize, vis: Visibility, attrs: &mut Vec<Attribute>) {
        if vis != Visibility::Pub
            && let Some(o) = self.origin_at(at).filter(|o| o.mark != 0)
        {
            attrs.push(Attribute {
                path: vec![nabic_ast::TEMPLATE_ATTR.to_owned()],
                body: AttrBody::Value(Literal::Str(o.module)),
                inner: false,
                span: self.tokens[at].span,
            });
        }
    }

    /// Token `at` names a variable or an item; `short`: in `S { x }`.
    pub(crate) fn use_at(&mut self, at: usize, short: bool) {
        if self.tokens.get(at).is_some_and(|t| t.mark != 0) {
            self.names.at.insert(at, short);
        }
    }

    /// The parser of an expansion of `self`'s code, in expansion `key`.
    pub(crate) fn child<'t>(&mut self, tokens: &'t [Token], key: String) -> Parser<'t> {
        let mut p = Parser::new(tokens, self.file.clone());
        p.ext = self.ext.clone();
        p.meta = std::sync::Arc::clone(&self.meta);
        p.literals = std::sync::Arc::clone(&self.literals);
        p.cfg.clone_from(&self.cfg);
        // Use-site tokens look meta names up as the use site does; the
        // template's carry their definition's origin.
        p.package.clone_from(&self.package);
        p.meta_imports.clone_from(&self.meta_imports);
        p.meta_stack.clone_from(&self.meta_stack);
        p.meta_stack.push(key);
        p.marks = self.marks;
        p.next_destructure_temp = self.next_destructure_temp;
        p.names.bound = std::mem::take(&mut self.names.bound);
        p.lifted_names = std::mem::take(&mut self.lifted_names);
        p.declared = std::mem::take(&mut self.declared);
        p
    }

    /// Take back from child `p` what outlives it: its text is `tokens`
    /// with the calls inside expanded too.
    pub(crate) fn adopt(&mut self, p: &mut Parser<'_>, tokens: &[Token]) -> Vec<Token> {
        self.marks = p.marks;
        self.next_destructure_temp = p.next_destructure_temp;
        self.lifted_names = std::mem::take(&mut p.lifted_names);
        self.declared = std::mem::take(&mut p.declared);
        self.lifted.append(&mut p.lifted);
        let shown = meta::splice(&p.shown(tokens), std::mem::take(&mut p.spliced));
        self.names.bound = std::mem::take(&mut p.names.bound);
        shown
    }

    /// `tokens` with the variables the template binds under names of
    /// their own, so the text means what the expansion does.
    pub(crate) fn shown(&self, tokens: &[Token]) -> Vec<Token> {
        let mut out = tokens.to_vec();
        for (&at, &short) in &self.names.at {
            let Some(t) = out.get_mut(at) else { continue };
            let (TokenKind::Ident(n) | TokenKind::Label(n)) = &t.kind else {
                continue;
            };
            if self.names.bound.contains(&t.bound(n)) {
                let kind = if t.mark % 2 == 0 { "mac" } else { "meta" };
                t.kind = match &t.kind {
                    TokenKind::Label(_) => TokenKind::Label(format!("{n}__{kind}")),
                    _ if short => TokenKind::Ident(format!("{n}: {n}__{kind}")),
                    _ => TokenKind::Ident(format!("{n}__{kind}")),
                };
            }
        }
        out
    }

    /// Of `names`, bound in tokens `from..`, those a template binds, each
    /// with the name it keeps there: the written one, for a caller of the
    /// item, unless another name written alike is in those tokens.
    fn kept<'n>(
        &mut self,
        names: impl Iterator<Item = &'n String>,
        from: usize,
    ) -> nabic_core::HashMap<String, String> {
        let own: Vec<&String> = names.filter(|n| module(n).is_some()).collect();
        if own.is_empty() {
            return nabic_core::HashMap::default();
        }
        let mut to = nabic_core::HashMap::default();
        let tokens = self.tokens;
        let range = &tokens[from..self.pos.min(tokens.len())];
        for name in own {
            let plain = written(name);
            let same = |t: &Token| matches!(&t.kind, TokenKind::Ident(n) if *n == plain);
            if range.iter().all(|t| !same(t) || t.bound(&plain) == *name) {
                let kept = |at: usize| at < from || !tokens.get(at).is_some_and(same);
                self.names.at.retain(|at, _| kept(*at));
                to.insert(name.clone(), plain.into_owned());
            } else {
                to.insert(name.clone(), name.clone());
            }
        }
        to
    }

    /// The parameters of `f`, parsed from token `from` on, by the names
    /// its callers write.
    pub(crate) fn settle_fn(&mut self, f: &mut FnDef, from: usize) {
        let values = self.kept(f.params.iter().map(|p| &p.name), from);
        let mut types = self.kept(f.generics.params.iter().map(generic_name), from);
        // A template's `fn f<T>` in the impl of a caller's `W<T>`: its `T`
        // is another one, and stays so.
        for (name, to) in &mut types {
            if self.outer_params.contains(to) && !self.outer_params.contains(name) {
                to.clone_from(name);
            }
        }
        rename(types, values, |r| r.fn_def(f));
    }

    /// The type parameters and associated types of `item`, from token
    /// `from` on, by their written names.
    pub(crate) fn settle_item(&mut self, item: &mut Item, from: usize) {
        let mut own: Vec<String> = Vec::new();
        let generics = match &*item {
            Item::Struct(x) => Some(&x.generics),
            Item::Enum(x) => Some(&x.generics),
            Item::Union(x) => Some(&x.generics),
            Item::Trait(x) => Some(&x.generics),
            Item::Impl(x) => Some(&x.generics),
            Item::TypeAlias(x) => Some(&x.generics),
            _ => None,
        };
        own.extend(
            generics
                .iter()
                .flat_map(|g| &g.params)
                .map(generic_name)
                .cloned(),
        );
        // `X` in the body of its impl or trait is `Self::X`.
        let assoc: Vec<&String> = match &*item {
            Item::Trait(t) => (t.items.iter())
                .filter_map(|i| match i {
                    TraitItem::AssocType { name, .. } => Some(name),
                    _ => None,
                })
                .collect(),
            Item::Impl(i) => (i.items.iter())
                .filter_map(|i| match i {
                    ImplItem::AssocType { name, .. } => Some(name),
                    _ => None,
                })
                .collect(),
            _ => Vec::new(),
        };
        let mut types = self.kept(own.iter(), from);
        for t in self.tokens[from..self.pos.min(self.tokens.len())].windows(2) {
            if let (TokenKind::Ident(kw), TokenKind::Ident(n)) = (&t[0].kind, &t[1].kind)
                && kw == "type"
                && assoc.contains(&n)
            {
                types.insert(t[1].bound(n), n.clone());
            }
        }
        types.retain(|from, _| module(from).is_some());
        rename(types, nabic_core::HashMap::default(), |r| r.item(item));
    }
}

/// `f` with the renaming of `types`, which const parameters share with
/// the values, and `values`.
fn rename(
    types: nabic_core::HashMap<String, String>,
    mut values: nabic_core::HashMap<String, String>,
    f: impl FnOnce(&Renames),
) {
    for (from, to) in &types {
        values.entry(from.clone()).or_insert_with(|| to.clone());
    }
    let r = Renames {
        types,
        values,
        ..Renames::default()
    };
    if !r.is_empty() {
        f(&r);
    }
}

/// The names of `g`'s parameters.
pub(crate) fn generic_names(g: &nabic_ast::Generics) -> Vec<String> {
    g.params.iter().map(generic_name).cloned().collect()
}

const fn generic_name(p: &GenericParam) -> &String {
    let (GenericParam::Type { name, .. } | GenericParam::Const { name, .. }) = p;
    name
}
