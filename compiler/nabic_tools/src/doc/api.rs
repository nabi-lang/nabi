//! `nabi doc --format nabion|json`: the package's public API as one
//! value, the modules as the pages show them (`model::pages`). In JSON a
//! struct is an object, its name dropped.
//!
//! ```nabion
//! Api {
//!     format_version: 1,
//!     package: "k",              // the manifest's name (`my-pkg`)
//!     version: "0.1.0",          // the manifest's; "" without one
//!     toolchain: "0.2.0",        // the nabi that wrote it
//!     modules: [Module {
//!         path: "k::open",       // public modules, the root first; paths
//!                                // as code spells them (`my_pkg::open`)
//!         file: "src/open.nabi", // relative to the package directory
//!         doc: "..",
//!         items: [Item {
//!             kind: "struct",    // fn struct enum trait type const static use
//!             name: "Shown",     // of a `use`: its tree, `a::{B, C as D}`
//!             sig: "pub struct Shown",
//!             doc: "..",
//!             line: 3,           // 1-based; 0 when not known
//!             file: "",          // its file when not the module's
//!             origin: "",        // shown inline: `k::buffer::Shown`
//!             members: [Member { name, sig, doc, line, file }],
//!             traits: ["impl Read for Shown"],
//!             uses: [Use { path: "k::open::Shown", name: "Shown" }],
//!             skip: [],          // of a `use`: names shown inline
//!         }],
//!         impls: [Item { kind: "impl", name: "i8", .. }],
//!         children: ["open"],    // public child modules
//!     }],
//! }
//! ```

use crate::doc::model::{Item, Member, Mods, Module, candidates};
use nabic_diagnostic::Json;
use nabic_nabion::{Kind, Value};

/// The version of the layout above; a change that drops or changes a
/// field bumps it.
pub const FORMAT_VERSION: i64 = 1;

/// The API of `package` (its root module `root`, the name code spells)
/// among `pages` (`model::pages` of `all`).
pub(crate) fn value(
    pages: &[Module],
    all: &[Module],
    (package, root): (&str, &str),
    version: &str,
) -> Value {
    let mods = Mods(all);
    let modules = pages
        .iter()
        .filter(|m| m.root == root)
        .map(|m| module(m, &mods))
        .collect();
    Value::record(
        Some("Api"),
        vec![
            ("format_version", int(FORMAT_VERSION)),
            ("package", Value::str(package)),
            ("version", Value::str(version)),
            ("toolchain", Value::str(env!("CARGO_PKG_VERSION"))),
            ("modules", Value::new(Kind::List(modules))),
        ],
    )
}

fn module(m: &Module, mods: &Mods<'_>) -> Value {
    Value::record(
        Some("Module"),
        vec![
            ("path", Value::str(&m.path)),
            ("file", Value::str(&m.file)),
            ("doc", Value::str(&m.doc)),
            ("items", list(m.items.iter().map(|it| item(it, m, mods)))),
            ("impls", list(m.impls.iter().map(|it| item(it, m, mods)))),
            ("children", list(m.children.iter().map(Value::str))),
        ],
    )
}

fn item(it: &Item, m: &Module, mods: &Mods<'_>) -> Value {
    let origin = it
        .origin
        .as_ref()
        .map_or_else(String::new, |(q, n)| format!("{q}::{n}"));
    let uses = it
        .paths
        .iter()
        .filter(|(_, n)| !it.skip.contains(n))
        .map(|(p, n)| {
            Value::record(
                Some("Use"),
                vec![
                    ("path", Value::str(absolute(m, mods, p, n))),
                    ("name", Value::str(n)),
                ],
            )
        });
    Value::record(
        Some("Item"),
        vec![
            ("kind", Value::str(it.kind)),
            ("name", Value::str(&it.name)),
            ("sig", Value::str(&it.sig)),
            ("doc", Value::str(&it.doc)),
            ("line", count(it.line)),
            ("file", Value::str(&it.file)),
            ("origin", Value::str(origin)),
            ("members", list(it.members.iter().map(member))),
            ("traits", list(it.traits.iter().map(Value::str))),
            ("uses", list(uses)),
            ("skip", list(it.skip.iter().map(Value::str))),
        ],
    )
}

fn member(x: &Member) -> Value {
    Value::record(
        Some("Member"),
        vec![
            ("name", Value::str(&x.name)),
            ("sig", Value::str(&x.sig)),
            ("doc", Value::str(&x.doc)),
            ("line", count(x.line)),
            ("file", Value::str(&x.file)),
        ],
    )
}

/// The absolute path a `use` in `m` of `p` (bound as `name`) names
/// when it names something documented; else `p` as written.
fn absolute(m: &Module, mods: &Mods<'_>, p: &str, name: &str) -> String {
    if name == "*" {
        let base = p.trim_end_matches("::*");
        return candidates(m, base)
            .into_iter()
            .find(|c| mods.at(c).is_some())
            .map_or_else(|| p.to_owned(), |c| c + "::*");
    }
    candidates(m, p)
        .into_iter()
        .find(|c| mods.lookup(c, 8).is_some())
        .unwrap_or_else(|| p.to_owned())
}

fn list(vs: impl Iterator<Item = Value>) -> Value {
    Value::new(Kind::List(vs.collect()))
}

fn int(n: i64) -> Value {
    Value::new(Kind::Int(n.into()))
}

fn count(n: usize) -> Value {
    Value::new(Kind::Int(n.try_into().unwrap_or(0)))
}

/// `v` as JSON: a struct is an object (its name dropped), a list an
/// array.
pub(crate) fn json(v: &Value) -> Json {
    match &v.kind {
        Kind::None => Json::Null,
        Kind::Bool(b) => Json::Bool(*b),
        // Lines and versions: far inside f64's exact integers.
        #[allow(clippy::cast_precision_loss)]
        Kind::Int(n) => Json::Num(*n as f64),
        Kind::Float(f) => Json::Num(*f),
        Kind::Char(c) => Json::Str(c.to_string()),
        Kind::Str(s) => Json::Str(s.clone()),
        Kind::List(vs) | Kind::Tuple(vs) => Json::Arr(vs.iter().map(json).collect()),
        Kind::Dict(ps) => Json::Obj(
            ps.iter()
                .map(|(k, v)| {
                    let k = match &k.kind {
                        Kind::Str(s) => s.clone(),
                        _ => nabic_nabion::to_line(k),
                    };
                    (k, json(v))
                })
                .collect(),
        ),
        Kind::Struct { fields, .. } => Json::Obj(
            fields
                .iter()
                .map(|f| (f.name.clone(), json(&f.value)))
                .collect(),
        ),
        Kind::Variant { path, .. } => Json::Str(path.clone()),
    }
}
