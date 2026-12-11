//! Vendored sources, copied into the package by `nabi vendor`.
//!
//! It copies every git and registry package the lock pins into one
//! directory, and `vendor: "<dir>"` in the root's `nabi.nabion` makes
//! resolution take them from there: no index, git fetch or archive
//! download. Native packages are not vendored.
//!
//! ```text
//! <dir>/vendor.nabion          what is there (below)
//! <dir>/<name>-<version>/      a registry package's files
//! <dir>/<name>-<commit 12>/    a git package's files
//! ```
//!
//! ```nabion
//! Vendor {
//!     packages: [
//!         Vendored { name: "num", version: "1.1.0", source: "<index>", commit: "<c>", tree: "<t>", dir: "num-1.1.0", sha256: "<hex>", entry: Package { .. } },
//!         Vendored { name: "g", source: "<git url>", commit: "<c>", tree: "<t>", dir: "g-0123456789ab", sha256: "<hex>" },
//!     ],
//! }
//! ```
//!
//! `entry` is the index line a registry package was resolved from;
//! `sha256` is [`files_hash`] of the copy, checked each time it is used.

use crate::registry::{self, Entry};
use nabic_core::hash::{hex, sha256};
use nabic_nabion::{Doc, Value};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

/// The list in a vendor directory.
pub const FILE: &str = "vendor.nabion";

/// One vendored package.
#[derive(Clone, Debug)]
pub struct Vendored {
    pub name: String,
    /// A registry package's version (`None`: a git package).
    pub version: Option<String>,
    /// The index, or the git repository.
    pub url: String,
    pub commit: String,
    pub tree: String,
    /// Its directory, relative to the vendor directory.
    pub dir: String,
    pub sha256: String,
    /// A registry package's index entry.
    pub entry: Option<Entry>,
}

/// A vendor directory and what it holds.
pub struct Vendor {
    pub root: PathBuf,
    pub packages: Vec<Vendored>,
}

/// The directory name of a vendored package: `<name>-<version>`, or
/// `<name>-<commit 12>` for a git package.
pub fn dir_name(name: &str, version: Option<&str>, commit: &str) -> String {
    match version {
        Some(v) => format!("{name}-{v}"),
        None => format!("{name}-{}", &commit[..commit.len().min(12)]),
    }
}

impl Vendor {
    /// The vendor directory `root`, from its `vendor.nabion`.
    pub fn load(root: &Path) -> Result<Self, String> {
        let file = root.join(FILE);
        let text = std::fs::read_to_string(&file).map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                format!(
                    "nabi.nabion says `vendor: {:?}`, but {} is missing: run `nabi vendor`",
                    root.file_name().unwrap_or_default().to_string_lossy(),
                    file.display()
                )
            } else {
                format!("cannot read {}: {e}", file.display())
            }
        })?;
        let name = file.display().to_string();
        let doc = Doc::parse(&text, &name)?;
        let r = doc.root().record("Vendor")?;
        crate::skipped(&name, &r.known(&["packages"]));
        let mut packages = Vec::new();
        for d in r
            .opt("packages")
            .map(|d| d.list())
            .transpose()?
            .unwrap_or_default()
        {
            let p = d.record("Vendored")?;
            let s = |f: &str| p.req(f).and_then(|v| v.string());
            let entry = match p.opt("entry") {
                Some(e) => {
                    let line = nabic_nabion::to_line(e.value());
                    registry::parse_file(&line, &name)?.into_iter().next()
                }
                None => None,
            };
            let dir = s("dir")?;
            if dir.is_empty() || dir.contains(['/', '\\']) || dir.starts_with('.') {
                return Err(format!("{name}: `dir: {dir:?}` is not a directory name"));
            }
            packages.push(Vendored {
                name: s("name")?,
                version: p.opt("version").map(|v| v.string()).transpose()?,
                url: s("source")?,
                commit: s("commit")?,
                tree: s("tree")?,
                dir,
                sha256: s("sha256")?,
                entry,
            });
        }
        Ok(Self {
            root: root.to_path_buf(),
            packages,
        })
    }

    /// `vendor.nabion`'s text, packages by name.
    pub fn to_text(&self) -> String {
        let mut pkgs: Vec<&Vendored> = self.packages.iter().collect();
        pkgs.sort_by(|a, b| (&a.name, &a.dir).cmp(&(&b.name, &b.dir)));
        let list = pkgs
            .into_iter()
            .map(|p| {
                let mut f = vec![("name", Value::str(&p.name))];
                if let Some(v) = &p.version {
                    f.push(("version", Value::str(v)));
                }
                f.extend([
                    ("source", Value::str(&p.url)),
                    ("commit", Value::str(&p.commit)),
                    ("tree", Value::str(&p.tree)),
                    ("dir", Value::str(&p.dir)),
                    ("sha256", Value::str(&p.sha256)),
                ]);
                if let Some(e) = p.entry.as_ref().map(Entry::to_line)
                    && let Ok(v) = nabic_nabion::parse(&e)
                {
                    f.push(("entry", v));
                }
                Value::record(Some("Vendored"), f)
            })
            .collect();
        let v = Value::record(
            Some("Vendor"),
            vec![("packages", Value::new(nabic_nabion::Kind::List(list)))],
        );
        format!("{}\n", nabic_nabion::to_string(&v))
    }

    /// The vendored versions of registry package `name` of index `url`;
    /// an error when there is none.
    pub fn entries(&self, url: &str, name: &str) -> Result<Vec<Entry>, String> {
        let out: Vec<Entry> = (self.packages.iter())
            .filter(|p| registry::same_index(&p.url, url) && crate::manifest::same(&p.name, name))
            .filter_map(|p| p.entry.clone())
            .collect();
        if out.is_empty() {
            return Err(self.missing(name));
        }
        Ok(out)
    }

    /// The checked copy of registry package `name` `version` of `url`.
    pub fn registry_dir(&self, url: &str, name: &str, version: &str) -> Result<PathBuf, String> {
        let p = self.packages.iter().find(|p| {
            registry::same_index(&p.url, url)
                && crate::manifest::same(&p.name, name)
                && p.version.as_deref() == Some(version)
        });
        self.checked(p.ok_or_else(|| self.missing(&format!("{name} {version}")))?)
    }

    /// The checked copy of git package `name` at `commit` of `url`.
    pub fn git_dir(&self, url: &str, name: &str, commit: &str) -> Result<PathBuf, String> {
        let p = self.packages.iter().find(|p| {
            p.version.is_none()
                && p.url == url
                && crate::manifest::same(&p.name, name)
                && p.commit == commit
        });
        self.checked(p.ok_or_else(|| self.missing(name))?)
    }

    fn missing(&self, what: &str) -> String {
        format!(
            "`{what}` is not vendored in {}: run `nabi vendor` to copy the dependencies again",
            self.root.display()
        )
    }

    /// `p`'s directory, once its files hash to what `vendor.nabion` says.
    fn checked(&self, p: &Vendored) -> Result<PathBuf, String> {
        let dir = self.root.join(&p.dir);
        let got = files_hash(&dir)?;
        if got != p.sha256 {
            return Err(format!(
                "{} has SHA-256 {got}, but {} says {}: the copy was changed; run `nabi vendor` \
                 to copy it again",
                dir.display(),
                self.root.join(FILE).display(),
                p.sha256
            ));
        }
        Ok(dir)
    }
}

/// The files under `dir` (`.git` left out), relative, sorted, with `/`.
fn files(dir: &Path) -> Result<Vec<String>, String> {
    fn walk(dir: &Path, rel: &str, out: &mut Vec<String>) -> Result<(), String> {
        let rd = std::fs::read_dir(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        for e in rd {
            let e = e.map_err(|e| format!("{}: {e}", dir.display()))?;
            let name = e.file_name().to_string_lossy().into_owned();
            if name == ".git" {
                continue;
            }
            let path = e.path();
            let r = if rel.is_empty() {
                name
            } else {
                format!("{rel}/{name}")
            };
            if path.is_dir() {
                walk(&path, &r, out)?;
            } else if path.is_file() {
                out.push(r);
            }
        }
        Ok(())
    }
    let mut out = Vec::new();
    walk(dir, "", &mut out)?;
    out.sort();
    Ok(out)
}

/// The SHA-256 of the files under `dir` (`.git` left out): of one
/// `<path>\0<sha256 of its bytes>\n` line per file, by path.
pub fn files_hash(dir: &Path) -> Result<String, String> {
    let mut list = String::new();
    for f in files(dir)? {
        let path = dir.join(&f);
        let bytes = std::fs::read(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        let _ = writeln!(list, "{f}\0{}", hex(&sha256(&bytes)));
    }
    Ok(hex(&sha256(list.as_bytes())))
}

/// Copy the files under `from` (`.git` left out) to the new directory
/// `to`; their [`files_hash`].
pub fn copy(from: &Path, to: &Path) -> Result<String, String> {
    for f in files(from)? {
        let (src, dst) = (from.join(&f), to.join(&f));
        if let Some(parent) = dst.parent() {
            std::fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
        }
        std::fs::copy(&src, &dst)
            .map_err(|e| format!("{} -> {}: {e}", src.display(), dst.display()))?;
    }
    files_hash(to)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hash_skips_git_and_sees_edits() {
        let dir = nabic_core::tmp::test_dir("vendor-hash");
        let a = dir.join("a");
        std::fs::create_dir_all(a.join("src")).unwrap();
        std::fs::create_dir_all(a.join(".git")).unwrap();
        std::fs::write(a.join("src/lib.nabi"), "pub fn f() {}\n").unwrap();
        std::fs::write(a.join(".git/HEAD"), "x").unwrap();
        let b = dir.join("b");
        let sum = copy(&a, &b).unwrap();
        assert_eq!(sum, files_hash(&a).unwrap());
        assert!(!b.join(".git").exists());
        std::fs::write(b.join("src/lib.nabi"), "pub fn g() {}\n").unwrap();
        assert_ne!(files_hash(&b).unwrap(), sum);
        assert_eq!(dir_name("num", Some("1.0.0"), ""), "num-1.0.0");
        assert_eq!(dir_name("g", None, &"ab".repeat(20)), "g-abababababab");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
