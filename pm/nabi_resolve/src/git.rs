//! The git cache, shared by every project and environment:
//!
//! ```text
//! $NABI_HOME/cache/git/db/<repo>-<hash of url>/   bare clone, one per url
//! $NABI_HOME/cache/git/checkouts/<commit>/        a commit's files
//! $NABI_HOME/cache/registry/db/<repo>-<hash>/     bare clone of a registry index
//! $NABI_HOME/cache/registry/sparse/<name>-<hash>/ files of a sparse index (see `sparse`)
//! ```
//!
//! All through the `git` CLI, but a sparse index's files through curl.

// `^{commit}` / `^{tree}` are git revision syntax, not format arguments.
#![allow(clippy::literal_string_with_formatting_args)]

use crate::manifest::GitRef;
use crate::sparse;
use nabic_core::hash::fnv;
use nabic_core::term::{self, Role, Stream};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Mutex, MutexGuard, PoisonError};

pub struct Cache {
    root: PathBuf,
    /// `(url, mirror)`: fetch `url` from `mirror` (`registry::sources`);
    /// the clone stays keyed by `url`.
    replace: Vec<(String, String)>,
    live: Mutex<Live>,
}

/// Sparse indexes fetched in this run, and the files read from them
/// since: a file of one is fetched once, when first read.
#[derive(Default)]
struct Live {
    urls: Vec<String>,
    read: Vec<(String, String)>,
}

/// `git -C dir args..` in a working tree (a package's, an index checkout's).
pub fn run(dir: &Path, args: &[&str]) -> Result<String, String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GCM_INTERACTIVE", "never")
        .output()
        .map_err(|e| format!("cannot run `git` (is it installed?): {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "`git {}` in {} failed: {}",
            args.join(" "),
            dir.display(),
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

fn git(dir: &Path, args: &[&str], index: Option<&Path>) -> Result<String, String> {
    let mut cmd = Command::new("git");
    // Checkouts are the committed bytes (the package hash covers them),
    // whatever `core.autocrlf` says.
    cmd.args(["-c", "core.autocrlf=false", "--git-dir"])
        .arg(dir)
        .args(args)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .env("GIT_TERMINAL_PROMPT", "0")
        // Git Credential Manager fails instead of opening a window.
        .env("GCM_INTERACTIVE", "never");
    if let Some(i) = index {
        cmd.env("GIT_INDEX_FILE", i);
    }
    let out = cmd
        .output()
        .map_err(|e| format!("cannot run `git` (is it installed?): {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "`git {}` failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

impl Cache {
    pub fn new(home: &Path) -> Self {
        Self {
            root: home.join("cache/git"),
            replace: Vec::new(),
            live: Mutex::default(),
        }
    }

    /// The cache of registry indexes (read in place, never checked out),
    /// fetched from the mirrors in `replace`.
    pub fn index(home: &Path, replace: Vec<(String, String)>) -> Self {
        Self {
            root: home.join("cache/registry"),
            replace,
            live: Mutex::default(),
        }
    }

    /// The cached files of `url` and where they are fetched from, when it
    /// (or its mirror) is a sparse index.
    fn sparse<'a>(&'a self, url: &'a str) -> Option<(PathBuf, &'a str)> {
        let base = sparse::base(self.remote(url))?;
        Some((self.root.join("sparse").join(dir_name(url)), base))
    }

    fn live(&self) -> MutexGuard<'_, Live> {
        self.live.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Where `url` is fetched from.
    fn remote<'a>(&'a self, url: &'a str) -> &'a str {
        self.replace
            .iter()
            .find(|(u, _)| u.trim_end_matches('/') == url.trim_end_matches('/'))
            .map_or(url, |(_, m)| m.as_str())
    }

    pub fn has(&self, url: &str) -> bool {
        match self.sparse(url) {
            Some((dir, _)) => dir.join("config.nabion").is_file(),
            None => self.db(url).join("HEAD").is_file(),
        }
    }

    /// File `path` at the fetched HEAD of `url`, or `None` when absent.
    /// Of a sparse index fetched in this run, the file is fetched first.
    pub fn show(&self, url: &str, path: &str) -> Result<Option<String>, String> {
        if let Some((dir, base)) = self.sparse(url) {
            let key = (url.to_owned(), path.to_owned());
            let fresh = {
                let mut live = self.live();
                let fresh = live.urls.iter().any(|u| u == url) && !live.read.contains(&key);
                if fresh {
                    live.read.push(key);
                }
                fresh
            };
            return if fresh {
                sparse::get(&dir, base, path, url)
            } else {
                sparse::read(&dir, path)
            };
        }
        let db = self.db(url);
        let spec = format!("refs/nabi/HEAD:{path}");
        if git(&db, &["cat-file", "-e", &spec], None).is_err() {
            return Ok(None);
        }
        git(&db, &["cat-file", "blob", &spec], None).map(Some)
    }

    /// Every file path at the fetched HEAD of `url`.
    /// Of a sparse index, those cached.
    pub fn files(&self, url: &str) -> Result<Vec<String>, String> {
        if let Some((dir, _)) = self.sparse(url) {
            return Ok(sparse::files(&dir));
        }
        let out = git(
            &self.db(url),
            &["ls-tree", "-r", "--name-only", "refs/nabi/HEAD"],
            None,
        )?;
        Ok(out.lines().map(str::to_owned).collect())
    }

    fn db(&self, url: &str) -> PathBuf {
        self.root.join("db").join(dir_name(url))
    }

    /// Bring the bare clone of `url` up to date (branches, tags, HEAD).
    /// Of a sparse index, fetch its `config.nabion`; its other files are
    /// fetched as they are read.
    pub fn fetch(&self, url: &str) -> Result<(), String> {
        if let Some((dir, base)) = self.sparse(url) {
            if sparse::get(&dir, base, "config.nabion", url)?.is_none() {
                return Err(format!(
                    "cannot fetch {url}: {base}/config.nabion is not there (not a sparse index; \
                     check the url)"
                ));
            }
            let mut live = self.live();
            live.urls.push(url.to_owned());
            live.read.push((url.to_owned(), "config.nabion".to_owned()));
            drop(live);
            return Ok(());
        }
        let db = self.db(url);
        if !db.join("HEAD").is_file() {
            std::fs::create_dir_all(&db).map_err(|e| format!("{}: {e}", db.display()))?;
            git(&db, &["init", "--quiet", "--bare"], None)?;
        }
        let from = self.remote(url);
        // The default index is public: no credential helper runs for it
        // (a mirror of it may need one). One that asks (Git for Windows'
        // helper selector, a window) would hang a lookup the user never
        // asked for when the host refuses.
        let helpers: &[&str] = if from == crate::registry::DEFAULT {
            &["-c", "credential.helper="]
        } else {
            &[]
        };
        git(
            &db,
            &[
                helpers,
                &[
                    "fetch",
                    "--quiet",
                    "--force",
                    from,
                    "+refs/heads/*:refs/heads/*",
                    "+refs/tags/*:refs/tags/*",
                    "+HEAD:refs/nabi/HEAD",
                ],
            ]
            .concat(),
            None,
        )
        .map(drop)
        .map_err(|e| {
            // git's own words, without the refspecs we gave it.
            let why = e.split_once("` failed: ").map_or(e.as_str(), |(_, w)| w);
            let hint = if why.contains("Could not resolve host") || why.contains("unable to access")
            {
                "\n(cannot reach the host; with a cached clone, `--offline` works without it)"
            } else if why.contains("not found")
                || why.contains("does not exist")
                || why.contains("could not read Username")
                || why.contains("does not appear to be a git repository")
            {
                "\n(no such repository, or it needs credentials; check the url)"
            } else {
                ""
            };
            if from == url {
                format!("cannot fetch {url}: {why}{hint}")
            } else {
                format!("cannot fetch {url} from its mirror {from} (sources.nabion): {why}{hint}")
            }
        })
    }

    /// The commit `reference` names in the cached clone of `url`.
    pub fn resolve(&self, url: &str, reference: &GitRef) -> Result<String, String> {
        let spec = match reference {
            GitRef::Default => "refs/nabi/HEAD".to_owned(),
            GitRef::Branch(b) => format!("refs/heads/{b}"),
            GitRef::Tag(t) => format!("refs/tags/{t}"),
            GitRef::Rev(r) => r.clone(),
        };
        let db = self.db(url);
        if !db.join("HEAD").is_file() {
            return Err(format!("{url} is not in the cache"));
        }
        git(
            &db,
            &["rev-parse", "--verify", "--quiet", &(spec + "^{commit}")],
            None,
        )
        .map_err(|_| {
            let what = reference.pair().map_or_else(
                || "its default branch".to_owned(),
                |(k, v)| format!("{k} `{v}`"),
            );
            format!("{url} has no {what}")
        })
    }

    pub fn has_commit(&self, url: &str, commit: &str) -> bool {
        let db = self.db(url);
        db.join("HEAD").is_file()
            && git(
                &db,
                &["cat-file", "-e", &(commit.to_owned() + "^{commit}")],
                None,
            )
            .is_ok()
    }

    /// The hash of the tree at `path` (`/`-separated) in `commit`.
    pub fn tree_at(&self, url: &str, commit: &str, path: &str) -> Result<String, String> {
        git(
            &self.db(url),
            &["rev-parse", &format!("{commit}:{path}")],
            None,
        )
    }

    /// `commit`'s files in `checkouts/<commit>/` (re-extracted if changed)
    /// and its tree hash.
    pub fn checkout(&self, url: &str, commit: &str) -> Result<(PathBuf, String), String> {
        let db = self.db(url);
        let tree = git(&db, &["rev-parse", &(commit.to_owned() + "^{tree}")], None)?;
        let dir = self.root.join("checkouts").join(commit);
        if dir.is_dir() {
            if self.disk_tree(&db, &dir)? == tree {
                return Ok((dir, tree));
            }
            eprintln!(
                "nabi: {} {} was modified; checking it out again",
                term::label(Stream::Stderr, Role::Warning),
                dir.display()
            );
            std::fs::remove_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        }
        let tmp = self
            .root
            .join("checkouts")
            .join(format!(".tmp-{commit}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).map_err(|e| format!("{}: {e}", tmp.display()))?;
        let index = tmp.with_extension("index");
        git(&db, &["read-tree", commit], Some(&index))?;
        let work = format!("--work-tree={}", tmp.display());
        git(
            &db,
            &[&work, "checkout-index", "--all", "--force"],
            Some(&index),
        )?;
        let _ = std::fs::remove_file(&index);
        // Another process may have won the race: theirs is as good.
        if std::fs::rename(&tmp, &dir).is_err() {
            let _ = std::fs::remove_dir_all(&tmp);
        }
        Ok((dir, tree))
    }

    /// The git tree hash of what is on disk in `dir`.
    fn disk_tree(&self, db: &Path, dir: &Path) -> Result<String, String> {
        let index = self
            .root
            .join(format!(".verify-{}.index", std::process::id()));
        let _ = std::fs::remove_file(&index);
        let work = format!("--work-tree={}", dir.display());
        git(db, &[&work, "add", "--all", "--force", "."], Some(&index))?;
        let tree = git(db, &["write-tree"], Some(&index));
        let _ = std::fs::remove_file(&index);
        tree
    }
}

/// `<last name>-<hash of url>`: the cache directory of `url`.
fn dir_name(url: &str) -> String {
    let base = url
        .trim_end_matches('/')
        .rsplit(['/', ':', '\\'])
        .next()
        .unwrap_or("repo")
        .trim_end_matches(".git");
    let base: String = base
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
        .collect();
    format!("{base}-{:016x}", fnv(url.as_bytes()))
}
