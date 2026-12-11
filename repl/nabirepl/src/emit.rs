//! `:emit`, `:mir`, `:asm`: the code the session builds, at its `:opt`
//! level; `:bench`: an expression timed as `nabi bench` times one.

#[allow(clippy::wildcard_imports)]
use crate::*;
use nabic_interface::EmitKind;

/// What `:emit` shows when no function is named: the last cell.
#[derive(Clone)]
pub(crate) enum Last {
    /// A cell that ran: its text as typed, the body built and the text
    /// of the value it showed.
    Cell {
        input: String,
        body: String,
        show: Option<String>,
    },
    /// A cell that defined items: their names (`f`, `P`).
    Items(Vec<String>),
}

/// The forms `:emit` shows.
pub(crate) const FORMS: [&str; 3] = ["mir", "asm", "listing"];

/// Samples `:bench` takes unless `--samples` says.
const SAMPLES: u64 = 20;

/// Which functions of the code `:emit` shows.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Pick {
    /// A function by name: `f`, `P::m`, `core::cmp::max`.
    Fn(String),
    /// A type's methods, or a cell (`main`) with its closures.
    Scope(String),
}

impl Pick {
    /// Whether the function named `name` (`P::m`, as `source_name`
    /// gives it) is picked.
    fn takes(&self, name: &str) -> bool {
        match self {
            Self::Fn(n) => name == n || name.ends_with(&format!("::{n}")),
            Self::Scope(n) => {
                name == n
                    || name.starts_with(&format!("{n}::"))
                    || name.starts_with(&format!("<{n} as "))
            }
        }
    }
}

impl Repl {
    /// `:emit <form> [<fn>]`: the form of function `name` (its instances
    /// with it; a type's methods), else of the last cell.
    pub(crate) fn emit(&mut self, form: &str, name: &str) {
        let Some(kind) = FORMS
            .contains(&form)
            .then(|| EmitKind::parse(form))
            .flatten()
        else {
            eprintln!(
                "error: `:emit` takes {}, not `{form}`: `:emit asm twice`",
                FORMS.join(", ")
            );
            return;
        };
        let cmd = if form == "listing" {
            ":emit listing"
        } else {
            &format!(":{form}")
        };
        let (input, body, show, picks) = if name.is_empty() {
            match self.last.clone() {
                Some(Last::Cell { input, body, show }) => {
                    (input, body, show, vec![Pick::Scope("main".to_owned())])
                }
                Some(Last::Items(names)) => match self.picks(&names, cmd) {
                    Some((body, picks)) => (body.clone(), body, None, picks),
                    None => return,
                },
                None => {
                    eprintln!(
                        "error: no cell has run yet; `{cmd} <fn>` shows a function the session defines"
                    );
                    return;
                }
            }
        } else {
            match self.picks(&[name.to_owned()], cmd) {
                Some((body, picks)) => (body.clone(), body, None, picks),
                None => return,
            }
        };
        input.clone_into(&mut self.input);
        let src = self.session(&self.state, &body, show.as_deref());
        let Some(r) = self.compile(&self.state, &src, false) else {
            return;
        };
        // As `nabic --emit -O<level>` builds it: MIR optimized too, where
        // a running cell's is not (a later cell may redefine what it
        // would inline).
        let opts = BuildOptions {
            repl: None,
            ..self.opts.clone()
        };
        // Err hands the unit back with its diagnostic.
        #[allow(clippy::result_large_err)]
        let emit = move || r.emit(kind, &opts).map_err(|d| (d, r));
        let out = nabic_tools::analysis::isolate_or_stop(self.stop.flag(), emit);
        let text = match out {
            Ok(Ok(bytes)) => String::from_utf8_lossy(&bytes).into_owned(),
            Ok(Err((d, r))) => {
                r.report(&d);
                return;
            }
            Err(e) => {
                self.compile_failed(&e);
                return;
            }
        };
        let shown = pick(&text, kind, &picks);
        if shown.is_empty() {
            let what = if name.is_empty() {
                "the last cell".to_owned()
            } else {
                format!("`{name}`")
            };
            eprintln!(
                "error: no code for {what} at -O{}; `:opt 0` keeps what higher levels fold away",
                self.opts.opt_level
            );
            return;
        }
        print!("{shown}");
    }

    /// The body that makes the functions `names` name built (a reference
    /// to each), and how to pick them out; `None` after an error.
    pub(crate) fn picks(&self, names: &[String], cmd: &str) -> Option<(String, Vec<Pick>)> {
        let mut body = String::new();
        let mut picks = Vec::new();
        let mut refs = 0;
        let mut take = |body: &mut String, path: &str| {
            let _ = write!(body, "let __nabi_repl_e{refs} = {path};");
            refs += 1;
        };
        for name in names {
            // `f::<i64>`: an instance of generic `f`.
            let base = name.split_once("::<").map_or(name.as_str(), |(b, _)| b);
            let fns = self.methods(base);
            if let Some(fns) = fns.filter(|_| !base.contains("::")) {
                for f in &fns {
                    take(&mut body, &format!("{base}::{f}"));
                }
                picks.push(Pick::Scope(base.to_owned()));
                continue;
            }
            let root = base.split("::").next().unwrap_or(base);
            if !base.contains("::") && !self.defines(root) {
                eprintln!("error: the session defines no `{base}`; `:vars` lists what it does");
                return None;
            }
            if self.generic(base) && base == name {
                eprintln!("error: `{base}` is generic: name an instance, `{cmd} {base}::<i64>`");
                return None;
            }
            take(&mut body, name);
            picks.push(Pick::Fn(base.to_owned()));
        }
        Some((body, picks))
    }

    /// The non-generic methods the session's impls give type `ty`;
    /// `None` when it defines no such type.
    fn methods(&self, ty: &str) -> Option<Vec<String>> {
        let mut found = false;
        let mut out = Vec::new();
        for item in &self.state.items {
            let key = item.key.as_deref().unwrap_or("");
            let word = key.split(' ').nth(1);
            let is_type = matches!(key.split(' ').next(), Some("struct" | "enum" | "union"))
                && word == Some(ty);
            found |= is_type;
            if !past_attrs(&item.text).starts_with("impl") || item.code_name() != ty {
                continue;
            }
            found = true;
            out.extend(fns_of(&item.text));
        }
        found.then_some(out)
    }

    /// Whether the session's function `name` is generic.
    fn generic(&self, name: &str) -> bool {
        let key = format!("fn {name}");
        self.state
            .items
            .iter()
            .filter(|i| i.key.as_deref() == Some(&key))
            .any(|i| header(&i.text).contains(&format!("fn {name}<")))
    }

    /// `:bench [--iters=N] [--samples=N] <expr>`: `expr` measured by
    /// `core::bench`, which `nabi bench` drives: calibrated (unless
    /// `--iters`), warmed up, sampled; the median +/- MAD.
    pub(crate) fn bench(&mut self, arg: &str) {
        let (mut iters, mut samples) = (0, SAMPLES);
        let mut expr = arg;
        while let Some(rest) = expr.strip_prefix("--") {
            let (opt, after) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
            let (key, value) = opt.split_once('=').unwrap_or((opt, ""));
            let n = value.parse::<u64>().ok().filter(|n| *n > 0);
            match (key, n) {
                ("iters", Some(n)) => iters = n,
                ("samples", Some(n)) => samples = n,
                _ => {
                    eprintln!(
                        "error: `:bench` takes `--iters=<n>` and `--samples=<n>` (n > 0), not `--{opt}`"
                    );
                    return;
                }
            }
            expr = after.trim_start();
        }
        if expr.is_empty() {
            eprintln!("error: `:bench` takes an expression: `:bench fib(20)`");
            return;
        }
        let name: String = expr.split_whitespace().collect::<Vec<_>>().join(" ");
        let quoted: String = name
            .chars()
            .flat_map(|c| match c {
                '"' | '\\' => vec!['\\', c],
                c => vec![c],
            })
            .collect();
        let body =
            format!("core::bench::measure(\"{quoted}\", {iters}i64, {samples}i64, || ({expr}));");
        // Not a cell `:emit` shows, nor one `:save` writes.
        let last = self.last.take();
        expr.clone_into(&mut self.input);
        self.next_cell();
        let _ = self.run_once(&body, None, false);
        self.last = last;
    }
}

/// The functions `fn` at the top of the body of impl `text`, but
/// generic ones.
fn fns_of(text: &str) -> Vec<String> {
    let (tokens, _) = nabic_lexer::Lexer::new(text, REPL_FILE).lex_all();
    let mut depth = 0;
    let mut out = Vec::new();
    for w in tokens.windows(3) {
        match &w[0].kind {
            T::LBrace => depth += 1,
            T::RBrace => depth -= 1,
            T::Fn if depth == 1 => {
                if let (T::Ident(n), false) = (&w[1].kind, w[2].kind == T::Lt) {
                    out.push(n.clone());
                }
            }
            _ => {}
        }
    }
    out
}

/// The functions of `text`, a whole module's `kind`, that `picks` take,
/// each with its trailing blank line.
fn pick(text: &str, kind: EmitKind, picks: &[Pick]) -> String {
    let mut out = String::new();
    for (name, chunk) in chunks(text, kind) {
        if picks.iter().any(|p| p.takes(&name)) {
            out.push_str(chunk.trim_end());
            out.push_str("\n\n");
        }
    }
    out
}

/// `text` cut into functions: each one's source name and its lines.
fn chunks(text: &str, kind: EmitKind) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    for line in text.lines() {
        if let Some(name) = starts_fn(line, kind) {
            out.push((name, String::new()));
        }
        if let Some((_, chunk)) = out.last_mut() {
            chunk.push_str(line);
            chunk.push('\n');
        }
    }
    if kind == EmitKind::Asm {
        // What precedes the next function (`.globl`, alignment) is not
        // this one's.
        for (_, chunk) in &mut out {
            let mut lines: Vec<&str> = chunk.lines().collect();
            // ELF puts the next function's `.section`, `.type` and `.size`
            // after this one's end: cut at the end of its frame.
            if let Some(end) = lines.iter().rposition(|l| {
                let t = l.trim();
                t.starts_with(".cfi_endproc") || t.starts_with(".seh_endproc")
            }) {
                lines.truncate(end + 1);
            }
            while lines.last().is_some_and(|l| trailer(l)) {
                lines.pop();
            }
            *chunk = lines.join("\n") + "\n";
        }
    }
    out
}

/// Whether asm line `l` belongs before the next function: a directive
/// that does not end this one, or nothing.
fn trailer(l: &str) -> bool {
    let t = l.trim();
    t.is_empty()
        || (t.starts_with('.')
            && !t.starts_with(".cfi_endproc")
            && !t.starts_with(".size")
            && !t.starts_with(".seh_endproc"))
}

/// The source name of the function `line` starts in `kind`'s text.
fn starts_fn(line: &str, kind: EmitKind) -> Option<String> {
    match kind {
        EmitKind::Mir => line.strip_prefix("fn ").map(mir_name),
        EmitKind::Listing => {
            let sym = line.strip_prefix('<')?.strip_suffix(">:")?;
            symbol(sym)
        }
        _ => {
            if line.starts_with(char::is_whitespace) {
                return None;
            }
            symbol(line.strip_suffix(':')?)
        }
    }
}

/// A Nabi symbol's source name (`P::m`); `None` for any other symbol.
fn symbol(sym: &str) -> Option<String> {
    // Mach-O puts `_` before every symbol.
    let sym = sym
        .strip_prefix('_')
        .filter(|s| s.starts_with("_Y"))
        .unwrap_or(sym);
    nabild::trace::demangle(sym)
}

/// A MIR function's source name as `symbol` gives it, from its line
/// (`P__m(..)`, `core::hash::RandomState.new(..)`, `id__mono__Prim(I64)(..)`).
fn mir_name(line: &str) -> String {
    let name = match line.find("__mono__") {
        Some(i) => &line[..i],
        None => line.split('(').next().unwrap_or(line),
    };
    let name = name.replace('.', "::");
    let parts: Vec<&str> = name.split("__").filter(|p| !p.is_empty()).collect();
    parts.join("::")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn functions_go_by_their_source_names() {
        assert_eq!(mir_name("sq(_0: i32) -> i32 {"), "sq");
        assert_eq!(mir_name("P__dbl(_0: Struct#1{i32}) -> i32 {"), "P::dbl");
        assert_eq!(
            mir_name("core::hash::RandomState.new() -> Struct#59{u64, u64} {"),
            "core::hash::RandomState::new"
        );
        assert_eq!(mir_name("id__mono__Prim(I64)(_0: i64) -> i64 {"), "id");
        assert_eq!(
            mir_name("main::{closure#0}(_0: i32) -> i32 {"),
            "main::{closure#0}"
        );
        assert_eq!(
            mir_name("sq__fnval(_0: gcref, _1: i32) -> i32 {"),
            "sq::fnval"
        );
        assert_eq!(symbol("__Ye5557ccc__P_0_0dbl_").as_deref(), Some("P::dbl"));
        assert_eq!(symbol("_Ye5557ccc__sq_").as_deref(), Some("sq"));
        assert_eq!(symbol("_main"), None);
        assert_eq!(symbol("LBB0_1"), None);
        let f = Pick::Fn("sq".to_owned());
        assert!(f.takes("sq") && f.takes("m::sq"));
        assert!(!f.takes("sq::fnval") && !f.takes("sqr"));
        let s = Pick::Scope("P".to_owned());
        assert!(s.takes("P::dbl") && s.takes("<P as Display>::fmt"));
        assert!(!s.takes("Q::dbl") && !s.takes("PP::dbl"));
    }

    #[test]
    fn elf_asm_drops_the_next_functions_header() {
        let asm = "\t.section\t.text._Yab12cd34__sq_,\"ax\",@progbits\n\t.globl\t_Yab12cd34__sq_\n\
                   _Yab12cd34__sq_:\n\t.cfi_startproc\n\tret\n\t.cfi_endproc\n\n\
                   \t.section\t.text._Yab12cd34__main_,\"ax\",@progbits\n\t.p2align\t4\n\
                   \t.globl\t_Yab12cd34__main_\n\t.type\t_Yab12cd34__main_,@function\n\
                   \t.size\t_Yab12cd34__main_, 63\n_Yab12cd34__main_:\n\tret\n";
        let got = chunks(asm, EmitKind::Asm);
        assert_eq!(
            got[0].1,
            "_Yab12cd34__sq_:\n\t.cfi_startproc\n\tret\n\t.cfi_endproc\n"
        );
    }

    #[test]
    fn module_text_cuts_into_functions() {
        let mir = "fn sq(_0: i32) -> i32 {\n    bb0:\n        return _0\n}\n\n\
                   fn main() -> () {\n    bb0:\n        return\n}\n";
        let only = pick(mir, EmitKind::Mir, &[Pick::Fn("sq".to_owned())]);
        assert_eq!(
            only,
            "fn sq(_0: i32) -> i32 {\n    bb0:\n        return _0\n}\n\n"
        );
        let asm = "\t.text\n\t.globl\t_Yab12cd34__sq_\n_Yab12cd34__sq_:\n\t.cfi_startproc\n\
                   .L0:\n\tret\n\t.cfi_endproc\n\t.p2align\t4\n\t.globl\t_Yab12cd34__main_\n\
                   _Yab12cd34__main_:\n\tret\n";
        assert_eq!(
            pick(asm, EmitKind::Asm, &[Pick::Fn("sq".to_owned())]),
            "_Yab12cd34__sq_:\n\t.cfi_startproc\n.L0:\n\tret\n\t.cfi_endproc\n\n"
        );
        let lst = "\n<_Yab12cd34__sq_>:\n       0: c3   \tret\n\n<_Yab12cd34__main_>:\n       0: c3   \tret\n";
        assert_eq!(
            pick(lst, EmitKind::Listing, &[Pick::Scope("main".to_owned())]),
            "<_Yab12cd34__main_>:\n       0: c3   \tret\n\n"
        );
        assert_eq!(
            fns_of("impl P { fn a(self) {} fn b<T>(self, t: T) {} fn c() { fn d() {} } }"),
            ["a", "c"]
        );
    }
}
