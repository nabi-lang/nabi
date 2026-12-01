//! Tab completion, shared by the terminal and the kernel.
//!
//! An official package a cell names (`use units::`, `units::m`) that the
//! session has not added completes as if added: its sources come from
//! the toolchain's copy (`nabi --offline deps` of a scratch manifest
//! needing it), checked with the session but never added to it, so Tab
//! has no side effects; running the cell adds it (`add_official`).

#[allow(clippy::wildcard_imports)]
use crate::*;
use nabirepl_lineedit::{Candidate, Kind};

/// LSP `CompletionItemKind` of a variable.
const VARIABLE: u32 = 6;

/// Packages a completion checks with the session without adding them:
/// `name=<lib.nabi>` externs and their `(name, feature)`s.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Peek {
    pub externs: Vec<(String, PathBuf)>,
    pub features: Vec<(String, String)>,
}

impl Peek {
    /// The `nabi deps` lines `text` (`name=<root>`, then
    /// `--extern-feature=name=f`; native and linker lines skipped).
    pub fn parse(text: &str) -> Self {
        let mut p = Self::default();
        for l in text.lines() {
            if let Some((n, f)) = l
                .strip_prefix("--extern-feature=")
                .and_then(|v| v.split_once('='))
            {
                p.features.push((n.to_owned(), f.to_owned()));
            } else if let Some((n, root)) = l.split_once('=') {
                if !l.starts_with(['#', '-']) {
                    p.externs.push((n.to_owned(), PathBuf::from(root)));
                }
            }
        }
        p
    }

    fn add(&mut self, other: &Self) {
        for e in &other.externs {
            if !self.externs.iter().any(|(n, _)| *n == e.0) {
                self.externs.push(e.clone());
            }
        }
        for f in &other.features {
            if !self.features.contains(f) {
                self.features.push(f.clone());
            }
        }
    }
}

impl Repl {
    /// Completions of the word ending at byte `end` of the cell `code`:
    /// where the word starts and the candidates with their kinds, sorted:
    /// the language server's completion, with the session's names. The
    /// terminal and the kernel share it.
    pub fn complete(&self, code: &str, end: usize) -> (usize, Vec<Candidate>) {
        let peek = self.peek(code);
        let session = self.source("").0;
        // The session's last check, kept while neither it nor the
        // packages change.
        let id = format!("{session}\0{:?}\0{peek:?}", self.externs);
        let mut checked = self.checked.borrow_mut();
        if checked.as_ref().is_none_or(|(s, ..)| *s != id) {
            let (a, key) = self.check_with(&session, &peek);
            *checked = Some((id, a, key));
        }
        let (_, good, key) = checked.as_ref().expect("checked above");
        let (src, at) = self.source(code);
        let compile = |t: &str| self.check_with(t, &peek).0;
        let names = self.names();
        let (start, found) =
            nabic_tools::complete::complete(&src, key, at + end, compile, Some(good), &names);
        let mut found: Vec<Candidate> = found
            .into_iter()
            .map(|(l, k, _)| {
                // The session's names come as variables.
                let own = if k == VARIABLE {
                    self.kind_of(&l)
                } else {
                    None
                };
                let kind = own.unwrap_or_else(|| Kind::from_lsp(k));
                Candidate::new(l, kind)
            })
            .collect();
        found.sort_by(|a, b| a.text.cmp(&b.text));
        (start - at, found)
    }

    /// The kind of a name the session defines: a binding, else by the
    /// keyword of its item (`fn twice`).
    fn kind_of(&self, name: &str) -> Option<Kind> {
        if self.bindings.iter().any(|b| b.name == name) {
            return Some(Kind::Variable);
        }
        let key = self.state.items.iter().filter_map(|i| i.key.as_deref());
        let word = key
            .filter_map(|k| k.split_once(' '))
            .find(|(_, n)| *n == name)?
            .0;
        Some(match word {
            "fn" => Kind::Function,
            "struct" | "union" => Kind::Struct,
            "enum" => Kind::Enum,
            "trait" => Kind::Trait,
            "type" => Kind::Type,
            "const" => Kind::Constant,
            "static" => Kind::Variable,
            _ => return None,
        })
    }

    /// Check `src` (`analyze`) with the `peek` packages beside the
    /// session's.
    fn check_with(&self, src: &str, peek: &Peek) -> (Analysis, String) {
        if peek.externs.is_empty() {
            return self.analyze(src);
        }
        let (mut s, path) = self.compiler();
        for (n, p) in &peek.externs {
            s.add_extern(n.clone(), p.clone());
        }
        for (n, f) in &peek.features {
            s.add_extern_feature(n.clone(), f.clone());
        }
        let a =
            nabic_tools::analysis::analyze(s, src, &path, &nabic_tools::lint::Levels::default());
        (a, path.display().to_string())
    }

    /// The official packages the session with the cell `code` names as
    /// path roots and neither declares nor has, each looked up once.
    fn peek(&self, code: &str) -> Peek {
        let mut out = Peek::default();
        for root in nabic_tools::roots::missing_roots([self.source(code).0.as_str()]) {
            if self.externs.iter().any(|(n, _)| *n == root) {
                continue;
            }
            let mut seen = self.peeked.borrow_mut();
            let p = seen
                .entry(root.clone())
                .or_insert_with(|| self.official(&root));
            out.add(p);
        }
        // A package the session has keeps its built copy.
        out.externs
            .retain(|(n, _)| !self.externs.iter().any(|(m, _)| m == n));
        out
    }

    /// The sources of official package `root` and of what it needs, as
    /// `nabi deps` resolves them offline for a scratch package in the
    /// session's temporary directory; empty when it is not official or
    /// not at hand.
    fn official(&self, root: &str) -> Peek {
        let Some(nabi) = nabic_core::handoff_var("NABI") else {
            return Peek::default();
        };
        let run = |args: &[&str]| {
            Command::new(&nabi)
                .arg("--offline")
                .args(args)
                .stdin(Stdio::null())
                .stderr(Stdio::null())
                .output()
                .ok()
                .filter(|o| o.status.success())
                .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        };
        let Some(out) = run(&["__official", root]) else {
            return Peek::default();
        };
        let Some((name, req)) = out.trim().split_once(' ') else {
            return Peek::default();
        };
        let dir = self.tmp.path().join("peek").join(root);
        let manifest =
            format!("Package {{ name: \"repl-peek\", deps: {{ \"{name}\": \"{req}\" }} }}\n");
        let wrote = std::fs::create_dir_all(dir.join("src"))
            .and_then(|()| std::fs::write(dir.join("src/lib.nabi"), ""))
            .and_then(|()| std::fs::write(dir.join("nabi.nabion"), manifest));
        if wrote.is_err() {
            return Peek::default();
        }
        run(&["deps", &dir.display().to_string()]).map_or_else(Peek::default, |t| Peek::parse(&t))
    }
}
