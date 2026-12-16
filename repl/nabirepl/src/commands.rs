//! `:` commands and session queries.

#[allow(clippy::wildcard_imports)]
use crate::*;

impl Repl {
    /// A `:` command; `false` to stop.
    pub(crate) fn command(&mut self, cmd: &str, arg: &str) -> bool {
        let needs = |what: &str, example: &str| {
            eprintln!("error: `{cmd}` takes {what}: `{cmd} {example}`");
        };
        match cmd {
            ":q" | ":quit" | ":exit" => return false,
            ":reset" => self.reset(),
            ":help" | ":h" => print!("{HELP}"),
            ":type" | ":t" if arg.is_empty() => needs("an expression", "1 + 2"),
            ":type" | ":t" => {
                arg.clone_into(&mut self.input);
                if let Some(ty) = self.type_of(arg, false) {
                    println!("{ty}");
                }
            }
            ":add" if arg.is_empty() => {
                needs("a package", "json");
                eprintln!(
                    "  also `:add json@0.1`, `:add <name> --path <dir>`, `:add <name> --git <url>`"
                );
            }
            ":add" => self.add_dep(arg),
            ":remove" if arg.is_empty() => needs("a package", "json"),
            ":remove" => self.remove_dep(arg),
            ":deps" => self.list_deps(),
            ":doc" => {
                let start = arg
                    .trim_end_matches(|c: char| c.is_alphanumeric() || c == '_')
                    .len();
                if start == arg.len() {
                    needs("a name", "xs.len");
                    return true;
                }
                // Only the session's packages: `:doc units` of one it
                // does not have says how to add it.
                let root = arg.split("::").next().unwrap_or(arg);
                let have = self.externs.iter().any(|(n, _)| n == root)
                    || self.packages.names.iter().any(|n| n == root);
                if is_path(arg)
                    && !have
                    && !self.defines(root)
                    && let Some(e) = Self::not_in_session(root)
                {
                    eprintln!("error: {e}");
                    return true;
                }
                // A package: its own doc.
                let package = self
                    .externs
                    .iter()
                    .chain(self.unbuilt())
                    .find(|(n, _)| n == arg);
                let text = package
                    .and_then(|(_, f)| nabic_tools::analysis::package_doc(f))
                    .map(|d| shown_doc(&format!("```\npackage {arg}\n```\n\n{d}")))
                    .or_else(|| self.item_doc(arg))
                    .or_else(|| self.help(arg, start, arg.len()))
                    // A method is found in a call.
                    .or_else(|| self.help(&format!("{arg}()"), start, arg.len()));
                // A module or package: its items.
                let items = if is_path(arg) {
                    let code = format!("{arg}::");
                    self.complete(&code, code.len()).1
                } else {
                    Vec::new()
                };
                if let Some(text) = &text {
                    println!("{text}");
                }
                if !items.is_empty() {
                    let names: Vec<&str> = items.iter().map(|c| c.text.as_str()).collect();
                    println!("items: {}", names.join(", "));
                }
                if text.is_none() && items.is_empty() {
                    eprintln!(
                        "error: the session defines no `{arg}`; `:vars` lists what it does, `:add <package>` adds one"
                    );
                }
            }
            ":time" if arg.is_empty() => needs("an expression", "fib(30)"),
            ":time" => {
                let t = std::time::Instant::now();
                self.timing = true;
                self.next_cell();
                let r = self.eval(arg);
                self.timing = false;
                if let Ok(Some(shown)) = r {
                    println!("{shown}");
                }
                eprintln!("[repl] total: {:.1}ms", t.elapsed().as_secs_f64() * 1e3);
            }
            ":emit" if arg.is_empty() => needs("a form", "asm"),
            ":emit" => {
                let (form, name) = arg.split_once(char::is_whitespace).unwrap_or((arg, ""));
                self.emit(form, name.trim());
            }
            ":mir" => self.emit("mir", arg),
            ":asm" => self.emit("asm", arg),
            ":bench" if arg.is_empty() => needs("an expression", "fib(20)"),
            ":bench" => self.bench(arg),
            ":vars" => self.vars(),
            ":load" if arg.is_empty() => needs("a file", "prog.nabi"),
            ":load" if std::path::Path::new(arg).is_dir() => eprintln!(
                "error: `:load` takes a `.nabi` file; for a package directory start `nabi repl {arg}`"
            ),
            ":load" => {
                self.load_program(std::path::Path::new(arg), true);
            }
            ":reload" => match self.loaded.clone() {
                Some((path, anonymous)) => {
                    self.load_program(&path, anonymous);
                }
                None => eprintln!("error: no program loaded yet; load one with `:load <file>`"),
            },
            ":edit" => return self.edit(),
            ":save" if arg.is_empty() => needs("a file", "session.nabi"),
            ":save" => self.save(arg),
            ":opt" => match arg {
                "" => println!("-O{}", self.opts.opt_level),
                "0" | "1" | "2" | "3" | "s" => {
                    arg.clone_into(&mut self.opts.opt_level);
                    // Code built at the old level is built again.
                    self.known.clear();
                }
                _ => eprintln!(
                    "error: `:opt` takes 0, 1, 2, 3 or s (as `-O`), not `{arg}`: `:opt 2`"
                ),
            },
            _ => eprintln!("unknown command `{cmd}` (:help lists them)"),
        }
        true
    }

    /// `:reset`: forget every cell, then run the prelude again.
    pub(crate) fn reset(&mut self) {
        self.state = State::default();
        self.bindings.clear();
        self.statics.clear();
        self.any_types.clear();
        self.history.clear();
        self.last = None;
        if let Some(p) = self.prelude.clone() {
            self.run_prelude(&p);
        }
    }

    /// Whether the session's own code names `name`: a binding (not `it`),
    /// an item, or a `use` of it.
    pub(crate) fn defines(&self, name: &str) -> bool {
        self.bindings.iter().any(|b| b.name == name && !b.is_it)
            || self.state.items.iter().any(|i| match &i.key {
                Some(k) => !k.starts_with("impl ") && k.split(' ').nth(1) == Some(name),
                None => i.text.starts_with("use ") && names(&i.text, name),
            })
    }

    /// Doc of the package item the path `path` names, as `help` shows it.
    pub(crate) fn item_doc(&self, path: &str) -> Option<String> {
        if !is_path(path) || !path.contains("::") {
            return None;
        }
        // What the compiler resolves the path to, when it is a function.
        let (src, base) = self.source(&format!("{path};"));
        let (a, key) = self.analyze(&src);
        let at = base + path.len() - 1;
        let resolved = a
            .find_expr(
                &key,
                |s| (s.start as usize..s.end as usize).contains(&at),
                false,
            )
            .and_then(|e| match &e.kind {
                nabic_hir::HirExprKind::FnRef(f)
                | nabic_hir::HirExprKind::Call { callee: f, .. } => {
                    let f = a.hir.as_ref()?.functions.iter().find(|x| x.id == *f)?;
                    Some(
                        f.name
                            .split("__mono__")
                            .next()
                            .unwrap_or(&f.name)
                            .to_owned(),
                    )
                }
                _ => None,
            });
        // `pkg::name` the package re-exports from a module.
        let resolved = resolved.or_else(|| {
            let (pkg, name) = path.split_once("::").filter(|(_, n)| !n.contains("::"))?;
            let (_, file) = self
                .externs
                .iter()
                .chain(self.unbuilt())
                .find(|(n, _)| n == pkg)?;
            nabic_tools::analysis::reexport(pkg, file, name)
        });
        // A path that is no expression (a type) leaves that check without
        // the packages' items: look them up in the session as it is.
        let md = a.item_doc(path, resolved.as_deref()).or_else(|| {
            let (src, _) = self.source("");
            self.analyze(&src).0.item_doc(path, resolved.as_deref())
        })?;
        Some(shown_doc(&md))
    }

    /// Help for the name at `code[start..end]`: the language
    /// server's hover as text, from the cell checked in the session, else
    /// from the expression ending at the name alone.
    pub fn help(&self, code: &str, start: usize, end: usize) -> Option<String> {
        let at = |body: &str, off: usize| {
            let (src, base) = self.source(body);
            let (a, key) = self.analyze(&src);
            nabic_tools::hover::hover(&a, &key, &src, base + off)
        };
        let from = nabic_tools::cursor::receiver_start(code, end);
        let md = at(code, start).or_else(|| at(&format!("{};", &code[from..end]), start - from))?;
        Some(shown_doc(&md))
    }

    /// `:vars`: the bindings as `name: type`, types aligned, then the
    /// named items' headers.
    pub(crate) fn vars(&self) {
        let rows: Vec<(String, String)> = self
            .bindings
            .iter()
            .map(|b| (format!("{}:", b.name), b.shown_ty.clone()))
            .collect();
        print!("{}", nabic_core::term::list(&rows, None, ""));
        let named = self
            .state
            .items
            .iter()
            .filter(|i| i.key.as_deref().is_some_and(|k| !k.starts_with("impl ")));
        for item in named {
            println!("{}", header(&item.text));
        }
        // The dependencies, then the session's own packages.
        let built = |f: &PathBuf| self.built_packages.iter().any(|(_, b)| b == f);
        let mut rows = if self.externs.iter().any(|(_, f)| !built(f))
            && let Some((direct, ..)) = Self::deps()
        {
            direct
        } else {
            Vec::new()
        };
        let shown = self.packages.shown();
        if !shown.is_empty() {
            rows.push(shown);
        }
        if !rows.is_empty() {
            println!("packages: {}", rows.join(", "));
        }
    }

    /// `:edit`: cells written in `$EDITOR` run as typed; `false` to stop.
    /// The text of a run that failed opens again.
    pub(crate) fn edit(&mut self) -> bool {
        let file = self.tmp.path().join("edit.nabi");
        if !file.exists()
            && let Err(e) = std::fs::write(&file, "")
        {
            eprintln!("error: cannot write {}: {e}", file.display());
            return true;
        }
        let editor = ["VISUAL", "EDITOR"]
            .iter()
            .filter_map(std::env::var_os)
            .find(|e| !e.is_empty())
            .and_then(|e| e.into_string().ok())
            .unwrap_or_else(|| if cfg!(windows) { "notepad" } else { "vi" }.to_owned());
        let mut words = editor.split_whitespace();
        let Some(exe) = words.next() else { return true };
        match Command::new(exe).args(words).arg(&file).status() {
            Ok(s) if s.success() => {}
            Ok(s) => {
                eprintln!("error: `{editor}` failed ({s}); nothing ran");
                return true;
            }
            Err(e) => {
                eprintln!("error: cannot run `{editor}`: {e}; set `EDITOR` to your editor");
                return true;
            }
        }
        let text = std::fs::read_to_string(&file).unwrap_or_default();
        for c in split_cells(&text) {
            let r = if c.starts_with(':') || EXIT.contains(&c.as_str()) {
                if !self.cell(&c) {
                    return false;
                }
                Ok(None)
            } else {
                self.next_cell();
                self.eval(&c)
            };
            match r {
                Ok(Some(shown)) => println!("{shown}"),
                Ok(None) => {}
                Err(()) => return true,
            }
        }
        let _ = std::fs::write(&file, "");
        true
    }

    /// `:save <file>`: the session's items, then the cells that ran, as a
    /// script. An expression cell is a statement, or `let it = ..` where a
    /// later cell reads `it`. A throwing call gets the `try` its cell's
    /// own `try` gave it (`with_try`).
    pub(crate) fn save(&self, path: &str) {
        let (script, added) = self.with_try(self.script());
        match std::fs::write(path, script) {
            Ok(()) if added == 0 => eprintln!("wrote {path}"),
            Ok(()) => {
                let calls = if added == 1 { "call" } else { "calls" };
                eprintln!("wrote {path} (added `try` to {added} throwing {calls} for `nabi run`)");
            }
            Err(e) => eprintln!("error: cannot write {path}: {e}"),
        }
    }

    /// `script` with `try ` before each throwing call it leaves unmarked
    /// (E0062) as `nabi run` checks it, again until none is left (a call
    /// inside one marked in the same pass waits for the next); the count
    /// added.
    pub(crate) fn with_try(&self, mut script: String) -> (String, usize) {
        let mut added = 0;
        // Each pass marks at least one call; the bound stops a fix that
        // does not take.
        for _ in 0..64 {
            let (a, path) = self.analyze(&script);
            let here = |s: Span| a.file(s).is_some_and(|(p, _)| *p == path);
            let marks: Vec<(u32, Option<Span>)> = a
                .diags
                .iter()
                .filter(|d| d.code == nabic_diagnostic::Code::UNHANDLED_ERROR)
                .flat_map(|d| {
                    let call = d.primary.as_ref().map(|l| l.span);
                    d.fixes
                        .iter()
                        .filter(move |f| f.text == "try " && f.span.start == f.span.end)
                        .filter(|f| here(f.span))
                        .map(move |f| (f.span.start, call))
                })
                .collect();
            let inner = |at: u32| {
                marks
                    .iter()
                    .any(|&(o, call)| o < at && call.is_some_and(|c| c.start <= at && at < c.end))
            };
            let mut at: Vec<usize> = marks
                .iter()
                .map(|&(o, _)| o)
                .filter(|&o| !inner(o))
                .map(|o| o as usize)
                .filter(|&o| script.is_char_boundary(o))
                .collect();
            at.sort_unstable();
            at.dedup();
            if at.is_empty() {
                break;
            }
            script = insert_try(&script, &at);
            added += at.len();
        }
        (script, added)
    }

    /// The session as a script (`:save`): each cell as typed, a
    /// redeclared name a new binding as in a file. `SAVED` heads it and
    /// `CELL` marks each cell, so `:load` replays the cells (`replay`).
    pub(crate) fn script(&self) -> String {
        let mut out = format!("{SAVED}\n");
        for item in &self.state.items {
            out.push_str(&item.text);
            out.push('\n');
        }
        for (i, s) in self.history.iter().enumerate() {
            let mut read = false;
            for later in &self.history[i + 1..] {
                let text = format!("{}{}", later.stmts, later.expr.as_deref().unwrap_or(""));
                read = s.it && names(&text, "it");
                if read || later.it {
                    break;
                }
            }
            let _ = writeln!(out, "{CELL}");
            match s.stmts.strip_suffix("\n;") {
                Some(t) => {
                    let _ = write!(out, "{t};");
                }
                None => out.push_str(&s.stmts),
            }
            // `it` is declared only where a later cell reads it.
            match &s.expr {
                Some(e) if read => {
                    let _ = write!(out, "let it = {e};");
                }
                Some(e) => {
                    let _ = write!(out, "{e};");
                }
                None => {}
            }
            out.push('\n');
        }
        out
    }

    /// Run the prelude (`repl <lib>`), as no numbered cell.
    pub fn run_prelude(&mut self, cell: &str) {
        let n = std::mem::take(&mut self.cell_no);
        if let Ok(Some(shown)) = self.eval(cell) {
            println!("{shown}");
        }
        self.cell_no = n;
    }

    /// One cell: what it shows (the value, or its type), or `Err`
    /// after its errors went to stderr.
    #[allow(clippy::result_unit_err)]
    pub fn eval(&mut self, cell: &str) -> Result<Option<String>, ()> {
        // Diagnostics quote the cell as typed (`regions`).
        cell.clone_into(&mut self.input);
        // Each step below reads the whole cell: an interrupt is taken
        // between them, not only once the compile runs.
        let cell = code(cell);
        self.go_on()?;
        let cell = &close_stmt(cell);
        self.go_on()?;
        self.load_packages(cell)?;
        self.go_on()?;
        if let Cell::Item(_) = classify(cell) {
            return self.item(cell).then_some(None).ok_or(());
        }
        // The cell's value is its last top-level statement's.
        let (stmts, last) = split_last(cell);
        self.go_on()?;
        let saved = |stmts: &str, expr: Option<&str>, it: bool| Saved {
            stmts: stmts.to_owned(),
            expr: expr.map(str::to_owned),
            it,
        };
        let (r, ran) = match classify(last) {
            // A statement (a `let` too) shows nothing.
            Cell::Item(_) | Cell::Let | Cell::Stmt => {
                (self.run_once(cell, None, false), saved(cell, None, false))
            }
            Cell::Expr => {
                // A trailing `?` on a bare top-level expression asks for the
                // `Debug` form: error propagation needs a `throws` context,
                // which a top-level expression has not, so the slot is free.
                let (expr, debug) = match last.trim_end().strip_suffix('?') {
                    Some(e) => (e.trim_end(), true),
                    None => (last, false),
                };
                let before = self.it().map(str::to_owned);
                let r = self.run_once(
                    &format!("{stmts}let {VALUE} = ({expr});"),
                    Some(VALUE),
                    debug,
                );
                if r.is_err() && self.diverged.take() {
                    let text = format!("{stmts}{expr};");
                    (self.run_once(&text, None, false), saved(&text, None, false))
                } else {
                    let it = self.it().is_some() && self.it() != before.as_deref();
                    (r, saved(stmts, Some(expr), it))
                }
            }
        };
        if r.is_ok() {
            self.history.push(ran);
        }
        r
    }

    /// The slot of the session's `it`.
    pub(crate) fn it(&self) -> Option<&str> {
        let b = self.bindings.iter().find(|b| b.is_it)?;
        Some(&b.sym)
    }

    /// The type of `expr` in the session, without running it; `quiet`
    /// keeps its errors unreported.
    pub(crate) fn type_of(&self, expr: &str, quiet: bool) -> Option<String> {
        let src = self.session(&self.state, &format!("let {VALUE} = ({expr});"), None);
        self.compile(&self.state, &src, quiet)
            .and_then(|r| binding_ty(&r, VALUE))
    }

    /// The names the session defines: bindings, then items.
    pub(crate) fn names(&self) -> Vec<&str> {
        let items = self.state.items.iter().filter_map(|i| i.key.as_deref());
        let items = items
            .filter(|k| !k.starts_with("impl "))
            .filter_map(|k| k.split(' ').nth(1));
        self.bindings
            .iter()
            .map(|b| b.name.as_str())
            .chain(items)
            .collect()
    }
}

/// Hover markdown for a terminal: the signature first, then the text;
/// code blocks indented, without their hidden (`# `) lines.
fn shown_doc(md: &str) -> String {
    let mut out = Vec::new();
    let mut fence = 0;
    for l in md.lines() {
        if l.trim_start().starts_with("```") {
            fence += 1;
            continue;
        }
        let code = fence % 2 == 1;
        // The first fence is the signature; later ones are examples.
        if code && fence > 1 {
            let t = l.trim_start();
            if t == "#" || t.starts_with("# ") {
                continue;
            }
            out.push(format!("    {l}"));
        } else {
            out.push(l.to_owned());
        }
    }
    out.join("\n")
}

/// Whether `s` is a path of names (`json`, `json::Value`), not an
/// expression.
fn is_path(s: &str) -> bool {
    s.split("::").all(|p| {
        p.starts_with(|c: char| c.is_alphabetic() || c == '_')
            && p.chars().all(|c| c.is_alphanumeric() || c == '_')
    })
}

/// `text` with `try ` at each offset of `at` (ascending).
pub(crate) fn insert_try(text: &str, at: &[usize]) -> String {
    let mut out = String::with_capacity(text.len() + 4 * at.len());
    let mut from = 0;
    for &o in at {
        out.push_str(&text[from..o]);
        out.push_str("try ");
        from = o;
    }
    out.push_str(&text[from..]);
    out
}

/// The first line of a `:save` script, and the line before each cell.
pub(crate) const SAVED: &str = "// nabi repl session (:save); :load replays it cell by cell";

pub(crate) const CELL: &str = "// :cell";

/// The cells of a `:save` script (`Repl::script`): its items, then the
/// text after each `CELL` line.
pub(crate) fn saved_cells(text: &str) -> Vec<String> {
    let mut cells = vec![String::new()];
    for line in text.lines().skip(1) {
        if line == CELL {
            cells.push(String::new());
        } else if let Some(c) = cells.last_mut() {
            c.push_str(line);
            c.push('\n');
        }
    }
    cells
        .into_iter()
        .filter(|c| !blank(c))
        .map(|c| c.trim().to_owned())
        .collect()
}
