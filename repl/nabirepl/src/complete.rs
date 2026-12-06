//! Tab completion, shared by the terminal and the kernel.
//!
//! Only the session's packages complete: its dependencies, and the
//! packages it has not built yet (`Packages`), which the check sees
//! once the code names them.

#[allow(clippy::wildcard_imports)]
use crate::*;
use nabirepl_lineedit::{Candidate, Kind};

/// LSP `CompletionItemKind` of a variable.
const VARIABLE: u32 = 6;

impl Repl {
    /// Completions of the word ending at byte `end` of the cell `code`:
    /// where the word starts and the candidates with their kinds, sorted:
    /// the language server's completion, with the session's names. The
    /// terminal and the kernel share it.
    pub fn complete(&self, code: &str, end: usize) -> (usize, Vec<Candidate>) {
        let (src, at) = self.source(code);
        // The unbuilt packages the cell names are checked with the session.
        let named = self.named_packages(&src);
        let session = self.source("").0;
        // The session's last check, kept while neither it nor the
        // packages change.
        let id = format!("{session}\0{:?}\0{named:?}", self.externs);
        let mut checked = self.checked.borrow_mut();
        if checked.as_ref().is_none_or(|(s, ..)| *s != id) {
            let (a, key) = self.check(&session, &named);
            *checked = Some((id, a, key));
        }
        let (_, good, key) = checked.as_ref().expect("checked above");
        let compile = |t: &str| self.check(t, &named).0;
        // The packages not built yet are names too.
        let mut names = self.names();
        names.extend(self.unbuilt().map(|(n, _)| n.as_str()));
        let (start, found) =
            nabic_tools::complete::complete(&src, key, at + end, compile, Some(good), &names);
        let mut found: Vec<Candidate> = found
            .into_iter()
            .map(|c| {
                let (l, k) = (c.label, c.kind);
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
        if self.unbuilt().any(|(n, _)| n == name) {
            return Some(Kind::Module);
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
}
