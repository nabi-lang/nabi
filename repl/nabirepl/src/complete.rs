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

/// The `:` commands, as Tab completes them.
const COMMANDS: [&str; 20] = [
    ":add", ":asm", ":bench", ":deps", ":doc", ":edit", ":emit", ":exit", ":help", ":load", ":mir",
    ":opt", ":quit", ":reload", ":remove", ":reset", ":save", ":time", ":type", ":vars",
];

impl Repl {
    /// Completions of the word ending at byte `end` of the cell `code`:
    /// where the word starts and the candidates with their kinds, sorted:
    /// the language server's completion, with the session's names. The
    /// terminal and the kernel share it.
    pub fn complete(&self, code: &str, end: usize) -> (usize, Vec<Candidate>) {
        if code.starts_with(':') {
            return self.complete_command(code, end);
        }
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

    /// Completions in a `:` command: its name, `:emit`'s form, the
    /// function `:emit` / `:mir` / `:asm` take, or the code `:type`,
    /// `:time`, `:bench` and `:doc` take.
    fn complete_command(&self, code: &str, end: usize) -> (usize, Vec<Candidate>) {
        let line = &code[..end];
        let words = |start: usize, from: &[&str]| {
            let typed = &line[start..];
            let found = from
                .iter()
                .filter(|w| w.starts_with(typed))
                .map(|w| Candidate::new(*w, Kind::Keyword))
                .collect();
            (start, found)
        };
        let Some((cmd, _)) = line.split_once(char::is_whitespace) else {
            return words(0, &COMMANDS);
        };
        // Where the word being typed starts.
        let start = line
            .rfind(|c: char| c.is_whitespace())
            .map_or(line.len(), |i| i + 1);
        // The words before the one being typed.
        let args = line[cmd.len()..].split_whitespace().count() - usize::from(start < line.len());
        match cmd {
            ":emit" if args == 0 => words(start, &FORMS),
            _ if args == usize::from(cmd == ":emit")
                && [":emit", ":mir", ":asm"].contains(&cmd) =>
            {
                let mut names = self.fn_names();
                names.retain(|n| n.starts_with(&line[start..]));
                let found = names
                    .into_iter()
                    .map(|n| {
                        let kind = self.kind_of(&n).unwrap_or(Kind::Function);
                        Candidate::new(n, kind)
                    })
                    .collect();
                (start, found)
            }
            ":type" | ":t" | ":time" | ":bench" | ":doc" => {
                // The code, past `:bench`'s options.
                let mut at = cmd.len();
                loop {
                    at += code[at..].len() - code[at..].trim_start().len();
                    if cmd != ":bench" || !code[at..].starts_with("--") {
                        break;
                    }
                    match code[at..].find(char::is_whitespace) {
                        Some(i) if at + i < end => at += i,
                        _ => return (end, Vec::new()),
                    }
                }
                if at > end {
                    return (end, Vec::new());
                }
                let (s, found) = self.complete(&code[at..], end - at);
                (s + at, found)
            }
            _ => (end, Vec::new()),
        }
    }

    /// The names `:emit` takes: the session's functions and types.
    fn fn_names(&self) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for item in &self.state.items {
            let word = item.key.as_deref().and_then(|k| k.split_once(' '));
            let name = match word {
                Some(("fn" | "struct" | "enum" | "union", n)) => n.to_owned(),
                _ if past_attrs(&item.text).starts_with("impl") => item.code_name(),
                _ => continue,
            };
            if !out.contains(&name) {
                out.push(name);
            }
        }
        out.sort();
        out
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
