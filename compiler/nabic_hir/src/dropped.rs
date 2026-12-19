//! Items `#[cfg]` left out of the build, named in the errors
//! of a lookup that would have found them: "`process_group` is only
//! available on unix (`#[cfg(unix)]`)".

use nabic_ast::{AttrArg, Literal};
use nabic_diagnostic::NabiDiagnostic;

/// An item, method or module the build's cfg dropped.
#[derive(Clone, Debug)]
pub struct CfgDropped {
    /// Its module (`std::process`; empty at a package root): for
    /// `is_mod`, the parent of the module dropped.
    pub module: String,
    /// A method's type as its impl writes it (`Command`, `Wrap<T>`).
    pub owner: Option<String>,
    pub name: String,
    pub is_mod: bool,
    /// The predicates of its `#[cfg(..)]` attributes.
    pub preds: Vec<AttrArg>,
}

nabic_core::codec_struct!(CfgDropped {
    module,
    owner,
    name,
    is_mod,
    preds
});

/// The `#[cfg(..)]` predicates among `attrs`.
#[must_use]
pub fn cfg_preds(attrs: &[nabic_ast::Attribute]) -> Vec<AttrArg> {
    attrs
        .iter()
        .filter(|a| a.path == ["cfg"])
        .filter_map(|a| match &a.body {
            nabic_ast::AttrBody::Args(args) if args.len() == 1 => Some(args[0].clone()),
            _ => None,
        })
        .collect()
}

/// The names `use` tree `t` binds: each leaf's alias or last segment
/// (`a::{self}` binds `a`); globs and `as _` bind none.
pub fn use_names(t: &nabic_ast::UseTree, out: &mut Vec<String>) {
    use_names_in(t, None, out);
}

fn use_names_in(t: &nabic_ast::UseTree, parent: Option<&str>, out: &mut Vec<String>) {
    let last = t.prefix.segments.last().map(|s| s.name.as_str());
    match &t.kind {
        nabic_ast::UseTreeKind::Simple(alias) => {
            let bound = match (alias.as_deref(), last) {
                (Some(a), _) => Some(a),
                (None, Some("self")) => t
                    .prefix
                    .segments
                    .iter()
                    .rev()
                    .nth(1)
                    .map(|s| s.name.as_str())
                    .or(parent),
                (None, l) => l,
            };
            if let Some(n) = bound.filter(|n| *n != "_") {
                out.push(n.to_owned());
            }
        }
        nabic_ast::UseTreeKind::Group(children) => {
            for c in children {
                use_names_in(c, last.or(parent), out);
            }
        }
        nabic_ast::UseTreeKind::Glob | nabic_ast::UseTreeKind::GlobRecursive => {}
    }
}

/// What the `CFG_OFF_ATTR` markers among `items` (with their modules)
/// say was dropped. A name another, kept item still declares (`mod sys`
/// once per target) is left out: it exists, so no note names its cfg.
pub fn cfg_dropped<'a>(
    items: impl IntoIterator<Item = (&'a str, &'a nabic_ast::Item)>,
) -> Vec<CfgDropped> {
    let mut out = Vec::new();
    // (module, owner, name, is_mod) of each kept declaration.
    let mut kept: std::collections::HashSet<(&str, Option<String>, &str, bool)> =
        std::collections::HashSet::new();
    // (module, name) of each kept `use`'s binding.
    let mut kept_uses: std::collections::HashSet<(&str, String)> = std::collections::HashSet::new();
    for (module, item) in items {
        let impl_ty = match item {
            nabic_ast::Item::Impl(d) => Some(nabic_ast::print::print_ty(&d.self_ty)),
            _ => None,
        };
        match item {
            nabic_ast::Item::Impl(d) => {
                for m in &d.items {
                    if let nabic_ast::ImplItem::Method(f) = m {
                        kept.insert((module, impl_ty.clone(), &f.name, false));
                    }
                }
            }
            nabic_ast::Item::Extern(e) => {
                for x in &e.items {
                    if let nabic_ast::ExternItem::Fn(f) = x {
                        kept.insert((module, None, &f.name, false));
                    }
                }
            }
            nabic_ast::Item::Mod(m) => {
                kept.insert((module, None, &m.name, true));
            }
            nabic_ast::Item::Use(u) => {
                let mut names = Vec::new();
                use_names(&u.tree, &mut names);
                for n in names {
                    kept_uses.insert((module, n));
                }
            }
            other => {
                if let Some(n) = other.name() {
                    kept.insert((module, None, n, false));
                }
            }
        }
        for a in item.attrs() {
            let Some(kind) = a
                .path
                .split_first()
                .filter(|(p, _)| *p == nabic_ast::CFG_OFF_ATTR)
                .map(|(_, k)| k)
            else {
                continue;
            };
            let nabic_ast::AttrBody::Args(args) = &a.body else {
                continue;
            };
            let Some((AttrArg::Word(name), preds)) = args.split_first() else {
                continue;
            };
            let owner = match kind {
                [m] if m == "method" => impl_ty.clone(),
                [m, t] if m == "method" => Some(t.clone()),
                _ => None,
            };
            let is_mod = matches!(kind, [m] if m == "mod");
            out.push(CfgDropped {
                module: module.to_owned(),
                owner,
                name: name.clone(),
                is_mod,
                preds: preds.to_vec(),
            });
        }
    }
    out.retain(|d| {
        let key = (
            d.module.as_str(),
            d.owner.clone(),
            d.name.as_str(),
            d.is_mod,
        );
        let bound_by_use = !d.is_mod
            && d.owner.is_none()
            && kept_uses.contains(&(d.module.as_str(), d.name.clone()));
        !kept.contains(&key) && !bound_by_use
    });
    out
}

/// Add a note to each not-found error naming an item `dropped` holds.
pub fn note_dropped(diags: &mut [NabiDiagnostic], dropped: &[CfgDropped]) {
    if dropped.is_empty() {
        return;
    }
    for d in diags {
        let Some(hit) = lookup(&d.message, dropped) else {
            continue;
        };
        let pred = match hit.preds.as_slice() {
            [one] => nabic_ast::print::print_attr_arg(one),
            many => format!(
                "all({})",
                many.iter()
                    .map(nabic_ast::print::print_attr_arg)
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        };
        let what = if hit.is_mod {
            format!("module `{}`", hit.name)
        } else {
            format!("`{}`", hit.name)
        };
        let note = format!(
            "{what} is only available {} (`#[cfg({pred})]`)",
            where_(&hit.preds)
        );
        if d.notes.contains(&note) {
            continue;
        }
        // It exists: no help to declare or fetch it.
        d.notes.retain(|n| {
            !(n.starts_with("help: add `fn ") || n.starts_with("help: run `nabi add "))
        });
        d.notes.push(note);
        d.notes.push(format!(
            "help: put the code that uses it under the same `#[cfg({pred})]`"
        ));
    }
}

/// The dropped item a not-found message names.
fn lookup<'d>(msg: &str, dropped: &'d [CfgDropped]) -> Option<&'d CfgDropped> {
    let quoted = |i: usize| msg.split('`').nth(i);
    if let Some(rest) = msg.strip_prefix("no method `") {
        let method = rest.split('`').next()?;
        let ty = msg.split(" for type `").nth(1)?.split('`').next()?;
        let base = |t: &str| {
            let t = t.split('<').next().unwrap_or(t);
            t.rsplit("::").next().unwrap_or(t).trim().to_owned()
        };
        return dropped
            .iter()
            .find(|x| x.name == method && x.owner.as_deref().is_some_and(|o| base(o) == base(ty)));
    }
    if !(msg.starts_with("cannot find ") || msg.starts_with("unresolved import: `")) {
        return None;
    }
    let path = quoted(1)?;
    let segs: Vec<&str> = path.split("::").filter(|s| !s.is_empty()).collect();
    let (last, prefix) = segs.split_last()?;
    // A module on the way: `os::unix::CommandExt` with `unix` dropped.
    for (i, seg) in prefix.iter().enumerate() {
        if let Some(m) = dropped
            .iter()
            .find(|x| x.is_mod && x.name == *seg && module_matches(&x.module, &prefix[..i]))
        {
            return Some(m);
        }
    }
    dropped
        .iter()
        .find(|x| x.owner.is_none() && x.name == *last && module_matches(&x.module, prefix))
}

/// Whether module `module` can be the one path prefix `prefix` names: its
/// tail, or, for a bare name, a module of the user's own package.
fn module_matches(module: &str, prefix: &[&str]) -> bool {
    if prefix.is_empty() {
        return !nabic_core::in_toolchain(module);
    }
    let segs: Vec<&str> = module.split("::").filter(|s| !s.is_empty()).collect();
    let want: Vec<&str> = prefix
        .iter()
        .copied()
        .filter(|s| !matches!(*s, "crate" | "self" | "super" | "pkg"))
        .collect();
    segs.ends_with(&want)
}

/// Where the predicates hold, in words: "on unix", "with feature `tls`".
fn where_(preds: &[AttrArg]) -> String {
    match preds {
        [one] => where_one(one),
        _ => "when its `cfg` holds".to_owned(),
    }
}

fn where_one(p: &AttrArg) -> String {
    match p {
        AttrArg::Word(w) if w == "test" => "in test builds".to_owned(),
        AttrArg::Word(w) => format!("on {w}"),
        AttrArg::KeyValue(k, Literal::Str(v) | Literal::RawStr(v)) => match k.as_str() {
            "target_os" | "target_family" | "target_arch" | "target_env" => format!("on {v}"),
            "feature" => format!("with feature `{v}`"),
            _ => format!("when `{k} = \"{v}\"`"),
        },
        _ => "when its `cfg` holds".to_owned(),
    }
}
