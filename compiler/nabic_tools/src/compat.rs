//! The public API of a package as data, and what of it a later version
//! breaks: `nabi compat`, and `nabi publish`'s check.
//!
//! `write` lowers one compiled package to an `Api` file; `compare` reads
//! two of them. Both sides come from one toolchain, so the file has no
//! stable layout and no reader but `compare`.
//!
//! Types compare by what their names resolve to, not as written, and an
//! item that moved behind its re-exports is the same item. Type
//! parameters compare by position.

mod diff;
mod index;
mod shape;
mod wire;

use crate::doc::files_of;
use crate::doc::sig::Texts;
use nabic_diagnostic::Json;
use nabic_interface::CompileResult;
use std::path::{Path, PathBuf};
use wire::Wire;

/// The end of an `Api` file's name, `<package>.compat.json`.
pub const FILE: &str = "compat.json";

/// One breaking change.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Change {
    /// The public path of the item or member (`k::Shown::new`).
    pub path: String,
    /// What is wrong, for a line after the path.
    pub what: String,
    /// The signatures, on one line; empty where there is none.
    pub old: String,
    pub new: String,
}

/// What `compare` found.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Report {
    pub breaking: Vec<Change>,
    /// New public items and members.
    pub added: usize,
}

/// Write the API of the user package `name` of `result` to
/// `out/<name>.compat.json`; returns that file.
pub fn write(result: &CompileResult, name: &str, out: &Path) -> std::io::Result<PathBuf> {
    let scope = crate::doc::Scope {
        user: true,
        std: true,
        version: String::new(),
    };
    let code = nabic_interface::code_name(name);
    let files = files_of(result, &code, &scope);
    let api = shape::api(&code, &files, &Texts(result.source_map.files()));
    std::fs::create_dir_all(out)?;
    let file = out.join(format!("{name}.{FILE}"));
    std::fs::write(&file, api.put().to_string())?;
    Ok(file)
}

/// What the API file text `new` breaks for users of `old`.
pub fn compare(old: &str, new: &str) -> Result<Report, String> {
    Ok(diff::compare(&read(old)?, &read(new)?))
}

fn read(text: &str) -> Result<wire::Api, String> {
    let bad = || "not an API file of this toolchain".to_owned();
    wire::Api::get(&Json::parse(text)?).ok_or_else(bad)
}

#[cfg(test)]
mod tests;
