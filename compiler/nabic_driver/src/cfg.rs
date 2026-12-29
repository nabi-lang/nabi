//! `#[cfg(...)]` item filtering. The environment is the `--cfg` flags plus
//! the target's `target_*` keys; an excluded inline `mod` goes with its
//! subtree. Members and statements are dropped by the parser.
//!
//! A dropped item leaves an empty `extern` block marked `CFG_OFF_ATTR` in
//! its place (one per name a dropped `use` binds; the parser marks an
//! impl's dropped methods on the impl), so
//! not-found errors can say where it exists (`nabic_hir::note_dropped`).

pub use nabic_parser::CfgEnv;

use nabic_ast::{AttrArg, AttrBody, Attribute, ExternBlock, ImplItem, Item};
use nabic_parser::cfg::Known;
use std::sync::{Arc, LazyLock};

/// The value of a `--cfg feature=<f>` flag (quotes optional).
#[must_use]
pub fn feature_of(flag: &str) -> Option<&str> {
    let (k, v) = flag.split_once('=')?;
    (k.trim() == "feature").then(|| v.trim().trim_matches('"'))
}

/// The target's cfg keys; `target_family` / `target_env` / `target_abi`
/// only when the target has one.
pub fn add_target(env: &mut CfgEnv, target: &nabic_mir::Target) {
    env.add_pair("target_os", &target.os);
    env.add_pair("target_arch", &target.arch);
    env.add_pair("target_pointer_width", &target.pointer_width.to_string());
    env.add_pair("target_endian", &target.endian);
    for (k, v) in [
        ("target_family", &target.family),
        ("target_env", &target.env),
        ("target_abi", &target.abi),
    ] {
        if !v.is_empty() {
            env.add_pair(k, v);
        }
    }
}

/// The `target_*` keys and values of the built-in targets, for the
/// `unknown_cfg` warning.
pub fn known() -> Arc<Known> {
    static KNOWN: LazyLock<Arc<Known>> = LazyLock::new(|| {
        let specs = nabic_target::BUILTIN.iter();
        let specs = specs.filter_map(|n| nabic_target::TargetSpec::builtin(n));
        Arc::new(Known::new(specs.map(|s| target_env(&s, &[]))))
    });
    Arc::clone(&KNOWN)
}

/// The cfg of a build for `spec`: its target keys and the `--cfg`
/// `flags`.
#[must_use]
pub fn target_env(spec: &nabic_mir::TargetSpec, flags: &[String]) -> CfgEnv {
    let mut env = CfgEnv::new();
    add_target(&mut env, &nabic_mir::Target::new(spec.clone()));
    for f in flags {
        env.add(f);
    }
    env
}

/// Whether the attribute lines `attrs` (`#[cfg(feature = "x")]`) let an
/// item through in `env`; lines that do not parse do (the compile
/// reports them).
#[must_use]
pub fn attr_lines_pass(attrs: &[String], env: &CfgEnv) -> bool {
    if attrs.is_empty() {
        return true;
    }
    let text = format!("{}\nfn x() {{}}\n", attrs.join("\n"));
    let (tokens, _) = nabic_lexer::Lexer::new(&text, "<cfg>").lex_all();
    let (program, diags) = nabic_parser::parse_program(&tokens, "<cfg>");
    match program.items.first() {
        Some(item) if diags.is_empty() => item_passes(item, env),
        _ => true,
    }
}

/// Drop items whose `#[cfg]` is false, recursing into inline modules.
#[must_use]
pub fn filter_items(items: Vec<Item>, env: &CfgEnv) -> Vec<Item> {
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        if !item_passes(&item, env) {
            out.extend(stand_ins(&item));
            continue;
        }
        let item = match item {
            Item::Mod(mut m) => {
                if let Some(inner) = m.items.take() {
                    m.items = Some(filter_items(inner, env));
                }
                Item::Mod(m)
            }
            other => other,
        };
        out.push(item);
    }
    out
}

fn item_passes(item: &Item, env: &CfgEnv) -> bool {
    let attrs = item.attrs();
    // `#[test]` implies `#[cfg(test)]`; so does `#[bench]`
    // (a bench build is a test build, as with cargo).
    (env.has_flag("test")
        || !(crate::harness::is_test(attrs) || crate::harness::has_attr(attrs, "bench")))
        && attrs_pass(attrs, env)
}

/// Whether every `#[cfg(..)]` among `attrs` holds.
pub fn attrs_pass(attrs: &[Attribute], env: &CfgEnv) -> bool {
    env.attrs_pass(attrs)
}

/// The marked empty `extern` blocks standing in for dropped `item`: one
/// per name it declared (each method of an impl).
fn stand_ins(item: &Item) -> Vec<Item> {
    let preds = nabic_hir::cfg_preds(item.attrs());
    if preds.is_empty() {
        return Vec::new();
    }
    let block = |kind: Vec<String>, name: &str, extra: &[AttrArg]| {
        let mut args = vec![AttrArg::Word(name.to_owned())];
        args.extend(preds.iter().cloned());
        args.extend(extra.iter().cloned());
        let mut path = vec![nabic_ast::CFG_OFF_ATTR.to_owned()];
        path.extend(kind);
        Item::Extern(ExternBlock {
            attrs: vec![Attribute {
                path,
                body: AttrBody::Args(args),
                inner: false,
                span: item.span(),
            }],
            abi: "C".to_owned(),
            items: Vec::new(),
            span: item.span(),
            wit: None,
            headers: None,
        })
    };
    match item {
        Item::Impl(i) => {
            let owner = nabic_ast::print::print_ty(&i.self_ty);
            i.items
                .iter()
                .filter_map(|m| match m {
                    ImplItem::Method(f) => Some(block(
                        vec!["method".to_owned(), owner.clone()],
                        &f.name,
                        &nabic_hir::cfg_preds(&f.attrs),
                    )),
                    _ => None,
                })
                .collect()
        }
        Item::Mod(m) => vec![block(vec!["mod".to_owned()], &m.name, &[])],
        Item::Use(u) => {
            let mut names = Vec::new();
            nabic_hir::use_names(&u.tree, &mut names);
            names.iter().map(|n| block(Vec::new(), n, &[])).collect()
        }
        Item::Extern(e) => e
            .items
            .iter()
            .filter_map(|x| match x {
                nabic_ast::ExternItem::Fn(f) => Some(block(Vec::new(), &f.name, &[])),
                nabic_ast::ExternItem::Static(_) => None,
            })
            .collect(),
        other => other
            .name()
            .map(|n| block(Vec::new(), n, &[]))
            .into_iter()
            .collect(),
    }
}
