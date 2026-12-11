//! Unused imports and dead code.

#[allow(clippy::wildcard_imports)]
use crate::lint::*;
use nabic_hir::HirPattern;

impl Cx<'_> {
    pub(crate) fn unused_imports(&mut self, items: &[Item]) {
        // `use a::inner; use inner::f;` - a path's first segment may be an
        // earlier import.
        for item in items {
            if let Item::Use(u) = item
                && let Some(first) = u.tree.prefix.segments.first()
            {
                self.file_names.insert(first.name.clone());
            }
        }
        for item in items {
            match item {
                Item::Use(u) if u.vis == Visibility::Private => {
                    let mut leaves = Vec::new();
                    use_leaves(&u.tree, &mut Vec::new(), &mut leaves);
                    let alone = leaves.len() == 1;
                    for (name, path, span) in leaves {
                        if !self.file_names.contains(&name) && !self.traits.contains(&name) {
                            let span = if span.is_dummy() { u.span } else { span };
                            let fix = alone.then(|| self.use_line(u.span)).flatten();
                            self.hit_fix(
                                "unused_imports",
                                span,
                                format!("unused import `{path}`"),
                                fix,
                            );
                        }
                    }
                }
                Item::Mod(m) => self.unused_imports(m.items.as_deref().unwrap_or(&[])),
                _ => {}
            }
        }
    }
}

impl Cx<'_> {
    /// The line of the `use` at `at`, deleted: only when the line holds
    /// that one `use` and nothing else, with no attribute above it.
    fn use_line(&self, at: Span) -> Option<(Span, String, String)> {
        let (_, text) = self
            .texts
            .get(usize::try_from(at.file).ok()?.checked_sub(1)?)?;
        let start = usize::try_from(at.start).ok()?;
        let line = text[..start].rfind('\n').map_or(0, |i| i + 1);
        if !text[line..start].trim().is_empty() || !text[start..].starts_with("use ") {
            return None;
        }
        let semi = start + text[start..].find(';')?;
        let end = text[semi..].find('\n').map_or(text.len(), |i| semi + i + 1);
        if !text[semi + 1..end].trim().is_empty() || text[start..semi].contains('\n') {
            return None;
        }
        let above = text[..line].trim_end().rsplit('\n').next().unwrap_or("");
        if above.trim_start().starts_with("#[") {
            return None;
        }
        // No blank line left at the top or doubled.
        let mut end = end;
        if text[end..].starts_with('\n') && (line == 0 || text[..line].ends_with("\n\n")) {
            end += 1;
        }
        let span = Span {
            start: u32::try_from(line).ok()?,
            end: u32::try_from(end).ok()?,
            ..at
        };
        Some((span, String::new(), "delete the `use`".to_owned()))
    }
}

impl Cx<'_> {
    /// `dead_code`: non-`pub` free functions and inherent methods whose
    /// name no user file mentions.
    pub(crate) fn dead_code(&mut self, user: &[&SourceFile]) {
        fn walk(cx: &mut Cx<'_>, items: &[Item]) {
            for item in items {
                match item {
                    Item::Fn(f) => cx.dead_fn(f),
                    Item::Impl(im) if im.trait_path.is_none() => {
                        for ii in &im.items {
                            if let ImplItem::Method(m) = ii {
                                cx.dead_fn(m);
                            }
                        }
                    }
                    Item::Mod(m) => walk(cx, m.items.as_deref().unwrap_or(&[])),
                    _ => {}
                }
            }
        }
        for f in user {
            walk(self, &f.items);
        }
    }

    pub(crate) fn dead_fn(&mut self, f: &FnDef) {
        const ROOTS: &[&str] = &[
            "test",
            "bench",
            "export_name",
            "no_mangle",
            "lang",
            "intrinsic",
            "infix",
            "prefix",
            "postfix",
            "literal",
            "keyword",
        ];
        // A fn in a block by its own name.
        let name = nabic_core::local::leaf(&f.name);
        if f.vis != Visibility::Pub
            && name != "main"
            && !name.starts_with('_')
            && !has_attr(&f.attrs, ROOTS)
            && !self.all_names.contains(&*name)
        {
            let at = word_after(self.texts, f.span, "fn", &name).unwrap_or(f.span);
            self.hit("dead_code", at, format!("function `{name}` is never used"));
        }
    }
}

impl Cx<'_> {
    pub(crate) fn mark_used(&mut self, name: &str) {
        for s in self.scopes.iter_mut().rev() {
            if let Some(b) = s.bindings.iter_mut().rev().find(|b| b.name == name) {
                b.used = true;
                // `A(v) | B(v)`: the other alternatives' `v` is this one.
                let Some(g) = self.or_peers.get(&key(b.span)).copied() else {
                    return;
                };
                for b in s.bindings.iter_mut().filter(|b| b.name == name) {
                    if self.or_peers.get(&key(b.span)) == Some(&g) {
                        b.used = true;
                    }
                }
                return;
            }
        }
    }

    /// `name` written (assigned, or captured by `ref`): a use when it is a
    /// `ref` parameter.
    pub(crate) fn mark_written(&mut self, name: &str) {
        for s in self.scopes.iter_mut().rev() {
            if let Some(b) = s.bindings.iter_mut().rev().find(|b| b.name == name) {
                b.used |= b.by_ref;
                return;
            }
        }
    }
}

/// `(bound name, written path, span)` for each non-glob leaf of a `use`.
pub(crate) fn use_leaves(
    t: &UseTree,
    prefix: &mut Vec<String>,
    out: &mut Vec<(String, String, Span)>,
) {
    let n = prefix.len();
    prefix.extend(t.prefix.segments.iter().map(|s| s.name.clone()));
    match &t.kind {
        UseTreeKind::Simple(alias) => {
            let last = match prefix.last().map(String::as_str) {
                Some("self") => prefix.len().checked_sub(2).map(|i| prefix[i].clone()),
                l => l.map(str::to_owned),
            };
            if let Some(name) = alias.clone().or(last) {
                out.push((name, prefix.join("::"), t.prefix.span));
            }
        }
        UseTreeKind::Group(children) => {
            for c in children {
                use_leaves(c, prefix, out);
            }
        }
        UseTreeKind::Glob | UseTreeKind::GlobRecursive => {}
    }
    prefix.truncate(n);
}

/// Attributes that leave a struct's fields to the lint: documentation,
/// lint levels and `cfg`. Anything else (a derive, `repr`, a meta
/// attribute) may read the fields where the lint cannot see.
const PLAIN_ATTRS: &[&str] = &[
    "doc",
    "allow",
    "warn",
    "deny",
    "cfg",
    "deprecated",
    "must_use",
];

/// The named struct fields `unused_fields` looks at in `items`, with
/// their struct's full name.
fn private_fields<'i>(
    items: &'i [Item],
    at: &mut Vec<&'i str>,
    out: &mut Vec<(String, &'i nabic_ast::NamedField)>,
) {
    let plain = |attrs: &[Attribute]| attrs.iter().all(|a| PLAIN_ATTRS.contains(&a.name()));
    for i in items {
        match i {
            Item::Struct(s) if plain(&s.attrs) => {
                let nabic_ast::StructKind::Named(fs) = &s.kind else {
                    continue;
                };
                let full: Vec<&str> = at.iter().copied().chain([s.name.as_str()]).collect();
                let full = full.join("::");
                for f in fs {
                    if f.vis == Visibility::Private && !f.name.starts_with('_') && plain(&f.attrs) {
                        out.push((full.clone(), f));
                    }
                }
            }
            Item::Mod(m) => {
                at.push(&m.name);
                private_fields(m.items.as_deref().unwrap_or(&[]), at, out);
                at.pop();
            }
            _ => {}
        }
    }
}

/// Whether `text` has `.name` as a member access: the body of a generic
/// function nothing instantiates has no HIR, so its reads are only in
/// the source.
fn member_in(text: &str, name: &str) -> bool {
    let ident = |c: char| c.is_alphanumeric() || c == '_';
    text.match_indices(name).any(|(i, _)| {
        let before = text[..i].trim_end_matches([' ', '\t']);
        let after = text[i + name.len()..].chars().next();
        before.ends_with('.') && !before.ends_with("..") && !after.is_some_and(ident)
    })
}

/// The struct fields pattern `p` reads.
fn pattern_reads(p: &HirPattern, read: &mut dyn FnMut(nabic_hir::StructId, u32)) {
    match p {
        HirPattern::Struct { struct_id, fields } => {
            for (i, sub) in fields {
                if !matches!(sub, HirPattern::Wildcard) {
                    read(*struct_id, *i);
                }
                pattern_reads(sub, read);
            }
        }
        HirPattern::At { sub, .. } | HirPattern::SumMember { sub, .. } => pattern_reads(sub, read),
        HirPattern::Or(ps) | HirPattern::Tuple(ps) | HirPattern::EnumVariant { args: ps, .. } => {
            for p in ps {
                pattern_reads(p, read);
            }
        }
        HirPattern::Slice(s) => s.items().for_each(|(_, p)| pattern_reads(p, read)),
        _ => {}
    }
}

impl Cx<'_> {
    /// `unused_fields`: a private field of a named struct of the package
    /// that no body reads (a field access or a struct pattern). Writes
    /// and struct literals are not reads.
    pub(crate) fn unused_fields(&mut self, hir: &nabic_hir::HirModule, user: &[&SourceFile]) {
        let mut fields = Vec::new();
        for f in user {
            let mut at: Vec<&str> = std::iter::once(f.package.as_str())
                .chain(f.module.iter().map(String::as_str))
                .filter(|s| !s.is_empty())
                .collect();
            private_fields(&f.items, &mut at, &mut fields);
        }
        if fields.is_empty() {
            return;
        }
        let own: HashSet<String> = user.iter().map(|f| f.path.display().to_string()).collect();
        let texts: Vec<&str> = self
            .texts
            .iter()
            .filter(|(p, _)| own.contains(p))
            .map(|(_, t)| t.as_str())
            .collect();
        let base = |id: nabic_hir::StructId| {
            hir.structs
                .get(id.0 as usize)
                .map(|s| nabic_hir::enum_base_name(&s.name))
        };
        // A struct a type descriptor describes (`any`, reflection) may be
        // read field by field at run time.
        let reflected: HashSet<&str> = hir
            .type_descs
            .iter()
            .filter_map(|d| match d.ty {
                HirTy::Struct(id) => base(id),
                _ => None,
            })
            .collect();
        let mut read: HashSet<(&str, &str)> = HashSet::default();
        let mut mark = |id: nabic_hir::StructId, i: u32| {
            let Some(s) = hir.structs.get(id.0 as usize) else {
                return;
            };
            if let Some(f) = s.fields.get(i as usize) {
                read.insert((nabic_hir::enum_base_name(&s.name), f.name.as_str()));
            }
        };
        for f in &hir.functions {
            let Some(body) = &f.body else { continue };
            nabic_hir::each_block(body, &mut |e| match &e.kind {
                HirExprKind::FieldRead {
                    struct_id,
                    field_index,
                    ..
                } => mark(*struct_id, *field_index),
                HirExprKind::Match { arms, .. } => {
                    for a in arms {
                        pattern_reads(&a.pat, &mut mark);
                    }
                }
                _ => {}
            });
        }
        for (ty, f) in fields {
            if reflected.contains(ty.as_str())
                || read.contains(&(ty.as_str(), f.name.as_str()))
                || texts.iter().any(|t| member_in(t, &f.name))
            {
                continue;
            }
            let leaf = ty.rsplit("::").next().unwrap_or(&ty);
            let name = &f.name;
            let at = Span {
                end: f.span.start + u32::try_from(name.len()).unwrap_or(0),
                ..f.span
            };
            self.hit(
                "unused_fields",
                at,
                format!("field `{name}` of `{leaf}` is never read"),
            );
            if let Some(h) = self.findings.last_mut() {
                h.notes.push(format!(
                    "help: read it, remove it, or name it `_{name}` to keep it unread"
                ));
            }
        }
    }
}
