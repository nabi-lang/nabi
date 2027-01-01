//! The check pipeline (`nabic check`, `nabi lint`, the language server)
//! and the queries the language server and the REPL run on its result.

pub use nabic_hir::each_block;

use crate::complete::{MODULE, guess_kind, item_kind};
use crate::lint::{self, Levels};
use nabic_ast::{ImplItem, Item, TraitItem, doc_hidden};
use nabic_core::HashSet;
use nabic_core::Visibility::Pub;
use nabic_diagnostic::{Code, NabiDiagnostic, Span};
use nabic_hir::{HirExpr, HirFunction, HirModule, HirTy};
use nabic_interface::{BuildOptions, CompileResult, Session, SourceFile};
use std::path::Path;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{RecvTimeoutError, Sender, channel};
use std::time::Duration;

/// Front end, lints at `levels`, then with `codegen` the backend's
/// lowering (no code).
///
/// Codegen rejects what the backend can't lower. `source`: the root file's
/// text (`None`: read `path`). Diagnostics in report order; the parsed
/// files are kept.
pub fn check(
    session: &mut Session,
    source: Option<&str>,
    path: &Path,
    levels: &Levels,
    codegen: Option<&BuildOptions>,
) -> (CompileResult, Vec<NabiDiagnostic>) {
    session.set_keep_ast(true);
    session.set_library_items(true);
    session.set_hir_only(codegen.is_none());
    let result = nabic_diagnostic::time("front end", || match source {
        Some(s) => session.compile_source(s, path, nabic_interface::SourceMap::new()),
        None => session.compile_file(path),
    });
    if result.has_errors() {
        let diags = result
            .warnings
            .iter()
            .chain(&result.errors)
            .cloned()
            .collect();
        return (result, diags);
    }
    let mut diags = lint::run(&result, levels);
    if let Some(opts) = codegen {
        let codegen = result.check_codegen(opts).err();
        diags.extend(codegen.into_iter().flat_map(NabiDiagnostic::into_all));
    }
    (result, diags)
}

thread_local! {
    /// A panic here is fatal, not parked (`isolate`).
    static CALLER: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Panics on this thread stay fatal, as on a thread that called `isolate`.
pub fn fatal_here() {
    CALLER.with(|c| c.set(true));
}

/// Run compile `f` on the compile thread; a panic there or on a thread it
/// spawns is `Err(message)` and the caller goes on.
///
/// Compiles run one at a time on one long-lived thread, so per-thread
/// state carries over (a REPL cell's front end, then its codegen). The
/// toolchain aborts on panic, so a panicking thread is parked forever (the
/// next compile gets a new thread); what it holds leaks, and a late panic
/// of an abandoned compile may be blamed on the current one. A panic on
/// the thread that called `isolate` stays fatal.
pub fn isolate<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> Result<T, String> {
    isolate_or_stop(&AtomicBool::new(false), f)
}

/// What `isolate_or_stop` returns for a compile `stop` ended.
pub const INTERRUPTED: &str = "interrupted";

/// `isolate`, given up once `stop` is set: `Err(INTERRUPTED)`.
///
/// `stop` is checked every 20 ms. The compile runs on in the background,
/// on the old thread, to its end; its result is dropped and the next
/// compile gets a new thread.
pub fn isolate_or_stop<T: Send + 'static>(
    stop: &AtomicBool,
    f: impl FnOnce() -> T + Send + 'static,
) -> Result<T, String> {
    type Job = Box<dyn FnOnce() + Send>;
    type Fail = Box<dyn FnOnce(String) + Send>;
    static WORKER: Mutex<Option<Sender<Job>>> = Mutex::new(None);
    /// Fails the running compile.
    static FAIL: Mutex<Option<Fail>> = Mutex::new(None);
    static HOOK: std::sync::Once = std::sync::Once::new();
    fn lock<V>(m: &Mutex<V>) -> std::sync::MutexGuard<'_, V> {
        m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }
    // No threads on wasm, and a panic traps: the compile runs here.
    if cfg!(target_family = "wasm") {
        if stop.load(Ordering::Relaxed) {
            return Err(INTERRUPTED.to_owned());
        }
        return Ok(f());
    }
    HOOK.call_once(|| {
        let fatal = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            // A closed stdout / stderr ends the process, not just the compile.
            if CALLER.with(std::cell::Cell::get) || nabic_diagnostic::output_closed(info) {
                return fatal(info);
            }
            let fail = lock(&FAIL).take();
            match fail {
                Some(fail) => fail(info.to_string()),
                None => eprintln!(
                    "{}: internal compiler error: {info}",
                    nabic_core::cli::invoked_as()
                ),
            }
            loop {
                std::thread::park();
            }
        }));
    });
    fatal_here();
    if stop.load(Ordering::Relaxed) {
        return Err(INTERRUPTED.to_owned());
    }
    let (tx, rx) = channel::<Result<T, String>>();
    let failed = tx.clone();
    let job: Job = Box::new(move || drop(tx.send(Ok(f()))));
    // Callers on several threads wait here; `FAIL` belongs to the one
    // holding the worker.
    let mut worker = lock(&WORKER);
    *lock(&FAIL) = Some(Box::new(move |e| drop(failed.send(Err(e)))));
    let send = worker.get_or_insert_with(|| {
        let (jobs, next) = channel::<Job>();
        // The compiler's thread stack (address space until used).
        std::thread::Builder::new()
            .name("compile".into())
            .stack_size(1 << 30)
            .spawn(move || {
                nabic_core::pool::started_with(1 << 30);
                for job in next {
                    job();
                }
            })
            .expect("spawn the compile thread");
        jobs
    });
    send.send(job).expect("the compile thread waits for jobs");
    let r = loop {
        if stop.load(Ordering::Relaxed) {
            break Err(INTERRUPTED.to_owned());
        }
        match rx.recv_timeout(Duration::from_millis(20)) {
            Ok(r) => break r,
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => panic!("a compile replies or fails"),
        }
    };
    lock(&FAIL).take();
    if r.is_err() {
        // Parked, waiting on a parked thread, or abandoned.
        *worker = None;
    }
    r
}

/// `(module path, name, LSP kind)` of public items.
pub type Names = Vec<(String, String, u32)>;

/// The name of a `pub` item that is not `#[doc(hidden)]` or `#[internal]`.
fn shown(item: &Item) -> Option<&str> {
    let (vis, attrs, name) = match item {
        Item::Fn(x) => (x.vis, &x.attrs, &x.name),
        Item::Struct(x) => (x.vis, &x.attrs, &x.name),
        Item::Enum(x) => (x.vis, &x.attrs, &x.name),
        Item::Union(x) => (x.vis, &x.attrs, &x.name),
        Item::Trait(x) => (x.vis, &x.attrs, &x.name),
        Item::Const(x) => (x.vis, &x.attrs, &x.name),
        Item::Static(x) => (x.vis, &x.attrs, &x.name),
        Item::TypeAlias(x) => (x.vis, &x.attrs, &x.name),
        Item::Mod(x) => (x.vis, &x.attrs, &x.name),
        _ => return None,
    };
    (vis == Pub && !doc_hidden(attrs)).then_some(name.as_str())
}

/// One check of a buffer.
pub struct Analysis {
    pub diags: Vec<NabiDiagnostic>,
    /// The source files of this compile.
    pub source_map: nabic_interface::SourceMap,
    /// Present when the program type-checked, or (`partial`) what a
    /// check with type errors lowered.
    pub hir: Option<HirModule>,
    /// `hir` is from a check with type errors: its expressions with
    /// errors have no type.
    pub partial: bool,
    pub sources: Vec<SourceFile>,
    /// The items of the library files `sources` leaves out.
    pub library: Option<&'static nabic_ast::Program>,
    /// `(module, name, path)` of each `pub use`.
    pub reexports: Vec<(String, String, String)>,
}

/// `core::prelude`'s source: the names every user file sees.
const PRELUDE: &str = include_str!("../../../library/core/src/prelude.nabi");

/// Check `source` as the root file `path` (no codegen), `isolate`d: an
/// internal compiler error is the analysis's one diagnostic.
pub fn analyze(mut session: Session, source: &str, path: &Path, levels: &Levels) -> Analysis {
    let (source, path, levels) = (source.to_owned(), path.to_owned(), levels.clone());
    isolate(move || {
        nabic_interface::keep_partial(true);
        let (r, diags) = check(&mut session, Some(&source), &path, &levels, None);
        nabic_interface::keep_partial(false);
        let partial = nabic_interface::take_partial().filter(|_| r.modules.is_empty());
        let (hir, sources, is_partial) = match (r.modules.into_iter().next(), partial) {
            (Some(m), _) => (Some(m.hir), r.sources, false),
            (None, Some((hir, sources))) => (Some(hir), sources, true),
            (None, None) => (None, r.sources, false),
        };
        Analysis {
            diags,
            source_map: r.source_map,
            hir,
            partial: is_partial,
            sources,
            library: r.library,
            reexports: r.reexports,
        }
    })
    .unwrap_or_else(|e| Analysis {
        diags: vec![ice(&e)],
        source_map: nabic_interface::SourceMap::new(),
        hir: None,
        partial: false,
        sources: Vec::new(),
        library: None,
        reexports: Vec::new(),
    })
}

/// The diagnostic of an `isolate`d compile's panic.
pub fn ice(message: &str) -> NabiDiagnostic {
    NabiDiagnostic::error(
        Code::INTERNAL,
        Span::default(),
        format!("internal compiler error: {message}"),
    )
}

impl Analysis {
    /// Path and text of a span's file.
    pub fn file(&self, span: Span) -> Option<&(String, String)> {
        self.source_map.file(span.file)
    }

    /// The text file `path` had in this check.
    pub fn text_of(&self, path: &str) -> Option<&str> {
        self.source_map
            .files()
            .iter()
            .find(|(p, _)| p == path)
            .map(|(_, t)| t.as_str())
    }

    /// Item lists that may hold an item of file `file`: its parse, and
    /// the library's items.
    fn items_of(&self, file: u32) -> impl Iterator<Item = &[Item]> {
        self.sources
            .iter()
            .filter(move |f| f.file_id == file)
            .map(|f| f.items.as_slice())
            .chain(self.library.map(|p| p.items.as_slice()))
    }

    pub(crate) fn in_file(&self, span: Span, path: &str) -> bool {
        self.file(span).is_some_and(|(p, _)| p == path)
    }

    /// Spans of the functions and types marked `#[doc(hidden)]` or
    /// `#[internal]`, or inside a module so marked: completion leaves
    /// them out.
    pub fn hidden_spans(&self) -> HashSet<Span> {
        fn walk(items: &[Item], all: bool, out: &mut HashSet<Span>) {
            for item in items {
                let mut mark = |attrs: &[nabic_ast::Attribute], span: Span| {
                    if all || doc_hidden(attrs) {
                        out.insert(span);
                    }
                };
                match item {
                    Item::Fn(f) => mark(&f.attrs, f.span),
                    Item::Struct(x) => mark(&x.attrs, x.span),
                    Item::Enum(x) => mark(&x.attrs, x.span),
                    Item::Impl(i) => {
                        for ii in &i.items {
                            if let ImplItem::Method(m) = ii {
                                mark(&m.attrs, m.span);
                            }
                        }
                    }
                    Item::Trait(t) => {
                        for ti in &t.items {
                            if let TraitItem::Method(m) = ti {
                                mark(&m.attrs, m.span);
                            }
                        }
                    }
                    Item::Mod(m) => walk(
                        m.items.as_deref().unwrap_or_default(),
                        all || doc_hidden(&m.attrs),
                        out,
                    ),
                    _ => {}
                }
            }
        }
        let mut out = HashSet::default();
        for f in &self.sources {
            walk(&f.items, false, &mut out);
        }
        if let Some(p) = self.library {
            walk(&p.items, false, &mut out);
        }
        out
    }

    /// The function (or method) defined at `span`.
    pub fn fn_def(&self, span: Span) -> Option<&nabic_ast::FnDef> {
        fn find(items: &[Item], span: Span) -> Option<&nabic_ast::FnDef> {
            items.iter().find_map(|item| match item {
                Item::Fn(f) if f.span == span => Some(f),
                Item::Impl(i) => i.items.iter().find_map(|ii| match ii {
                    ImplItem::Method(m) if m.span == span => Some(m),
                    _ => None,
                }),
                Item::Trait(t) => t.items.iter().find_map(|ti| match ti {
                    TraitItem::Method(m) if m.span == span => Some(m),
                    _ => None,
                }),
                Item::Mod(m) => find(m.items.as_deref().unwrap_or_default(), span),
                _ => None,
            })
        }
        self.items_of(span.file).find_map(|items| find(items, span))
    }

    /// The item a full path names (`std::fs::read_to_str`,
    /// `util::Point`), of the library or a package; not an impl's.
    pub fn item_by_path(&self, path: &str) -> Option<&Item> {
        fn find<'a>(items: &'a [Item], segs: &[&str]) -> Option<&'a Item> {
            let (first, rest) = segs.split_first()?;
            items.iter().find_map(|item| match item {
                Item::Mod(m) if !rest.is_empty() && m.name == *first => {
                    find(m.items.as_deref().unwrap_or_default(), rest)
                }
                _ if rest.is_empty() && item.name() == Some(*first) => Some(item),
                _ => None,
            })
        }
        let library = self.library.map_or_default(|p| p.items.as_slice());
        let segs: Vec<&str> = path.split("::").collect();
        library
            .iter()
            .find(|i| item_kind(i).is_some() && i.name() == Some(path))
            .or_else(|| {
                self.sources.iter().find_map(|f| {
                    let module: Vec<&str> = f.module.iter().map(String::as_str).collect();
                    find(&f.items, segs.strip_prefix(module.as_slice())?)
                })
            })
    }

    /// The doc of the item a full path names: its signature in a `nabi`
    /// fence, then its doc text.
    pub fn path_doc(&self, path: &str) -> Option<String> {
        let item = self.item_by_path(path)?;
        Some(doc_block(&item_sig(item, None), item.attrs()))
    }

    /// The doc comment of the function defined at `span`.
    pub fn fn_doc(&self, span: Span) -> String {
        self.fn_def(span)
            .map_or_default(|f| crate::doc::doc_text(&f.attrs))
    }

    /// The `some ..` a function defined at `span` writes as its return
    /// type, or the named `some` type (`type X = some Tr;`) it returns.
    pub fn opaque_ret(&self, span: Span) -> Option<String> {
        let f = self.fn_def(span)?;
        let t = f.ret_ty.as_ref()?;
        let shown = match &t.kind {
            nabic_ast::TyKind::Some(_) => true,
            nabic_ast::TyKind::Path(p) => p
                .segments
                .last()
                .is_some_and(|s| self.names_some(span.file, &s.name)),
            _ => false,
        };
        shown.then(|| nabic_ast::print::print_ty(t))
    }

    /// `type name = some ..;` as declared in the compile's sources.
    pub fn some_alias(&self, name: &str) -> Option<String> {
        fn find(items: &[Item], name: &str) -> Option<String> {
            items.iter().find_map(|item| match item {
                Item::TypeAlias(a)
                    if a.name == name && matches!(a.ty.kind, nabic_ast::TyKind::Some(_)) =>
                {
                    Some(format!(
                        "type {name} = {}",
                        nabic_ast::print::print_ty(&a.ty)
                    ))
                }
                Item::Mod(m) => find(m.items.as_deref().unwrap_or_default(), name),
                _ => None,
            })
        }
        self.sources.iter().find_map(|f| find(&f.items, name))
    }

    /// Whether `file` declares `type name = some ..;`.
    fn names_some(&self, file: u32, name: &str) -> bool {
        fn find(items: &[Item], name: &str) -> bool {
            items.iter().any(|item| match item {
                Item::TypeAlias(a) => {
                    a.name == name && matches!(a.ty.kind, nabic_ast::TyKind::Some(_))
                }
                Item::Mod(m) => find(m.items.as_deref().unwrap_or_default(), name),
                _ => false,
            })
        }
        self.items_of(file).any(|items| find(items, name))
    }

    /// The `some ..` parameters of the function defined at `span`, by
    /// name.
    pub fn some_params(&self, span: Span) -> Vec<(String, String)> {
        let Some(f) = self.fn_def(span) else {
            return Vec::new();
        };
        f.params
            .iter()
            .filter_map(|p| {
                let t = p.ty.as_ref()?;
                matches!(t.kind, nabic_ast::TyKind::Some(_)).then(|| {
                    let name = nabic_core::mark::written(&p.name).into_owned();
                    (name, nabic_ast::print::print_ty(t))
                })
            })
            .collect()
    }

    /// `t` as the user knows it: the `some ..` of a function returning
    /// that concrete type, else its name.
    pub fn shown_ty(&self, hir: &HirModule, t: &HirTy) -> String {
        let name = ty_name(hir, t);
        let ok = |r: &HirTy| match r {
            HirTy::Throws { ok, .. } => ty_name(hir, ok),
            r => ty_name(hir, r),
        };
        hir.functions
            .iter()
            .filter(|f| ok(&f.ret_ty) == name)
            .find_map(|f| self.opaque_ret(f.span))
            .unwrap_or(name)
    }

    /// The doc comment of field `name` of the struct defined at `span`.
    pub fn field_doc(&self, span: Span, name: &str) -> String {
        fn find<'a>(
            items: &'a [Item],
            span: Span,
            name: &str,
        ) -> Option<&'a [nabic_ast::Attribute]> {
            items.iter().find_map(|item| match item {
                Item::Struct(s) if s.span == span => match &s.kind {
                    nabic_ast::StructKind::Named(fs) => fs
                        .iter()
                        .find(|f| f.name == name)
                        .map(|f| f.attrs.as_slice()),
                    _ => None,
                },
                Item::Mod(m) => find(m.items.as_deref().unwrap_or_default(), span, name),
                _ => None,
            })
        }
        self.items_of(span.file)
            .find_map(|items| find(items, span, name))
            .map_or_default(crate::doc::doc_text)
    }

    /// Names the root file can use without a path besides its own: the
    /// prelude's (implicit `use core::prelude::*;`) and those its
    /// `use` items bring in. Sorted, without duplicates.
    pub fn scope_names(&self) -> Vec<String> {
        self.scope_items().into_iter().map(|(n, _)| n).collect()
    }

    /// `scope_names` with the full path each name stands for (the
    /// first by path of a name brought in twice).
    pub fn scope_items(&self) -> Vec<(String, String)> {
        // `**` brings in the items of every module below, but only the
        // modules right below by name.
        fn glob(names: &Names, path: &str, deep: bool, out: &mut Vec<(String, String)>) {
            let under = format!("{path}::");
            for (m, n, kind) in names {
                if m == path || (deep && *kind != MODULE && m.starts_with(&under)) {
                    out.push((n.clone(), format!("{m}::{n}")));
                }
            }
        }
        fn uses(
            names: &Names,
            t: &nabic_ast::UseTree,
            base: &str,
            out: &mut Vec<(String, String)>,
        ) {
            let mut path = base.to_owned();
            for s in &t.prefix.segments {
                if !path.is_empty() {
                    path.push_str("::");
                }
                path.push_str(&s.name);
            }
            match &t.kind {
                nabic_ast::UseTreeKind::Simple(alias) => {
                    let last = t.prefix.segments.last().map(|s| s.name.clone());
                    if let Some(n) = alias.clone().or(last) {
                        out.push((n, path));
                    }
                }
                nabic_ast::UseTreeKind::Glob => glob(names, &path, false, out),
                nabic_ast::UseTreeKind::GlobRecursive => glob(names, &path, true, out),
                nabic_ast::UseTreeKind::Group(ts) => {
                    for t in ts {
                        uses(names, t, &path, out);
                    }
                }
            }
        }
        let names = self.public_items();
        let mut out = Vec::new();
        // The prelude is `pub use`s with full paths, shipped
        // with this toolchain.
        let (tokens, _) = nabic_lexer::Lexer::new(PRELUDE, "prelude.nabi".to_owned()).lex_all();
        let (prelude, _) = nabic_parser::parse_program(&tokens, "prelude.nabi");
        for item in &prelude.items {
            if let Item::Use(u) = item {
                uses(&names, &u.tree, "", &mut out);
            }
        }
        let root = self.sources.iter().filter(|f| f.package.is_empty());
        if let Some(f) = root.min_by_key(|f| f.module.len()) {
            for item in &f.items {
                if let Item::Use(u) = item {
                    uses(&names, &u.tree, "", &mut out);
                }
            }
        }
        out.sort();
        out.dedup_by(|a, b| a.0 == b.0);
        out
    }

    /// Doc of the public item a written path names (`json::parse`,
    /// `regex::Regex`, `regex::Regex::new`), found in the sources and
    /// packages by name, so a re-export, a generic or an uncalled item
    /// has one too: its signature in a `nabi` fence, then its doc text.
    /// `resolved` is the full path the compiler resolved `path` to, if
    /// any; it wins over a name the package defines elsewhere.
    pub fn item_doc(&self, path: &str, resolved: Option<&str>) -> Option<String> {
        let segs: Vec<&str> = path.split("::").collect();
        let (root, name) = (*segs.first()?, *segs.last()?);
        // `List::new`: a prelude type's member, from any package.
        let bare_type = segs.len() == 2 && root.starts_with(|c: char| c.is_uppercase());
        let owner = if bare_type {
            Some(root)
        } else {
            // `regex::Regex::new`: a type's member; `stats::axis::mean`
            // is a module's item.
            segs.len()
                .checked_sub(2)
                .filter(|&i| i > 0)
                .map(|i| segs[i])
                .filter(|s| s.starts_with(|c: char| c.is_uppercase()))
        };
        let last = |n: &str| n.rsplit("::").next().unwrap_or(n).to_owned();
        let in_root = |m: &str| bare_type || m == root || m.starts_with(&format!("{root}::"));
        let library = self.library.map_or_default(|p| p.items.as_slice());
        // Private modules: a root name from one is a re-export, which a
        // public module's item of the same name is not.
        let hidden: HashSet<&str> = library
            .iter()
            .filter_map(|i| match i {
                Item::Mod(m) if shown(i).is_none() => Some(m.name.as_str()),
                _ => None,
            })
            .collect();
        // (rank: 2 the path or what it resolved to, 1 a re-export, 0
        // another item of that name; signature; attrs)
        let mut found: Vec<(u8, String, &[nabic_ast::Attribute])> = Vec::new();
        let mut items: Vec<(&Item, String)> = Vec::new();
        for f in self.sources.iter().filter(|f| f.package == root) {
            fn flat<'a>(items: &'a [Item], module: &str, out: &mut Vec<(&'a Item, String)>) {
                for item in items {
                    if let Item::Mod(m) = item {
                        let sub = m.items.as_deref().unwrap_or_default();
                        flat(sub, &format!("{module}::{}", m.name), out);
                    } else {
                        out.push((item, module.to_owned()));
                    }
                }
            }
            flat(&f.items, &f.module.join("::"), &mut items);
        }
        // The packages' items are flat, named by their full path.
        for item in library {
            let module = match item {
                Item::Impl(i) => i.module.clone(),
                _ => shown(item)
                    .and_then(|n| n.rsplit_once("::"))
                    .map_or_else(String::new, |m| m.0.to_owned()),
            };
            if in_root(&module) {
                items.push((item, module));
            }
        }
        for (item, module) in items {
            match item {
                Item::Impl(i) if owner.is_some() => {
                    let nabic_ast::TyKind::Path(p) = &i.self_ty.kind else {
                        continue;
                    };
                    if p.segments.last().map(|s| s.name.as_str()) != owner {
                        continue;
                    }
                    for ii in &i.items {
                        let ImplItem::Method(m) = ii else { continue };
                        let open = m.vis == Pub || i.trait_path.is_some();
                        if last(&m.name) == name && open && !doc_hidden(&m.attrs) {
                            let exact = resolved.is_some_and(|r| {
                                r.ends_with(&format!("{}.{name}", owner.unwrap_or("")))
                            });
                            found.push((u8::from(exact) * 2, item_sig(item, Some(m)), &m.attrs));
                        }
                    }
                }
                Item::Impl(_) | Item::Mod(_) | Item::Use(_) => {}
                _ if owner.is_none() => {
                    let Some(shown) = shown(item) else { continue };
                    if last(shown) != name {
                        continue;
                    }
                    let full = format!("{module}::{name}");
                    let rank = if full == path || resolved == Some(full.as_str()) {
                        2
                    } else {
                        u8::from(hidden.contains(module.as_str()))
                    };
                    found.push((rank, item_sig(item, None), item.attrs()));
                }
                _ => {}
            }
        }
        // The first of the best rank.
        let best = found.iter().map(|f| f.0).max()?;
        let (_, sig, attrs) = found.iter().find(|f| f.0 == best)?;
        Some(doc_block(sig, attrs))
    }

    /// `(module path, name, kind)` of each public item of the library and
    /// the packages, `pub use` re-exports among them.
    pub fn public_items(&self) -> Names {
        // `out`: the public items under a public `path`; `every`: each
        // item by full path, its kind and whether it is hidden
        // (`#[doc(hidden)]`, `#[internal]`).
        fn walk(items: &[Item], path: &str, out: Option<&mut Names>, every: &mut Every) {
            let mut out = out;
            for item in items {
                let (Some(name), Some(kind)) = (item.name(), item_kind(item)) else {
                    continue;
                };
                let full = if path.is_empty() {
                    name.to_owned()
                } else {
                    format!("{path}::{name}")
                };
                every.insert(full, (kind, doc_hidden(item.attrs())));
                let shown = shown(item).is_some();
                if let (true, Some(o)) = (shown, out.as_deref_mut()) {
                    o.push((path.to_owned(), name.to_owned(), kind));
                }
                if let Item::Mod(m) = item {
                    let sub = m.items.as_deref().unwrap_or_default();
                    let o = out.as_deref_mut().filter(|_| shown);
                    walk(sub, &format!("{path}::{name}"), o, every);
                }
            }
        }
        type Every = nabic_core::HashMap<String, (u32, bool)>;
        let mut every = Every::default();
        let mut names = Names::new();
        // The library's items are flat, named by their full path; a
        // module's stub carries its visibility.
        let library = self.library.map_or_default(|p| p.items.as_slice());
        let hidden: HashSet<&str> = library
            .iter()
            .filter_map(|i| match i {
                Item::Mod(m) if shown(i).is_none() => Some(m.name.as_str()),
                _ => None,
            })
            .collect();
        for item in library {
            if let (Some(name), Some(kind)) = (item.name(), item_kind(item)) {
                every.insert(name.to_owned(), (kind, doc_hidden(item.attrs())));
            }
            let Some((module, name)) = shown(item).and_then(|n| n.rsplit_once("::")) else {
                continue;
            };
            let mut up = Some(module);
            while let Some(m) = up {
                if hidden.contains(m) {
                    break;
                }
                up = m.rsplit_once("::").map(|(p, _)| p);
            }
            if let (None, Some(kind)) = (up, item_kind(item)) {
                names.push((module.to_owned(), name.to_owned(), kind));
            }
        }
        for f in &self.sources {
            walk(&f.items, &f.module.join("::"), Some(&mut names), &mut every);
        }
        // `pub use`s, of the kind of the item they name (from a private
        // module too), not of a hidden one; a name of its own wins.
        let mut more = Names::new();
        for (module, name, path) in &self.reexports {
            let kind = match every.get(path) {
                Some((_, true)) => continue,
                Some((k, false)) => *k,
                None => guess_kind(name),
            };
            if !names.iter().any(|x| x.0 == *module && x.1 == *name) {
                more.push((module.clone(), name.clone(), kind));
            }
        }
        names.extend(more);
        names
    }

    /// The path a diagnostic belongs to (explicit, else its primary span's).
    pub fn diag_path(&self, d: &NabiDiagnostic) -> Option<String> {
        d.file
            .clone()
            .or_else(|| Some(self.file(d.primary.as_ref()?.span)?.0.clone()))
    }

    /// A typed expression of `path` at `pick`: the innermost (smallest span,
    /// deepest on ties), or with `outer` the outermost. Compound
    /// expressions span from their first token, so ties are common.
    pub fn find_expr(
        &self,
        path: &str,
        pick: impl Fn(Span) -> bool,
        outer: bool,
    ) -> Option<&HirExpr> {
        let hir = self.hir.as_ref()?;
        let mut best: Option<&HirExpr> = None;
        let size = |s: Span| s.end.saturating_sub(s.start);
        for f in &hir.functions {
            let Some(body) = &f.body else { continue };
            each_block(body, &mut |e| {
                if !e.span.is_dummy()
                    && self.in_file(e.span, path)
                    && pick(e.span)
                    && !matches!(e.ty, HirTy::Unknown)
                    && best.is_none_or(|b| {
                        if outer {
                            size(e.span) > size(b.span)
                        } else {
                            size(e.span) <= size(b.span)
                        }
                    })
                {
                    best = Some(e);
                }
            });
        }
        best
    }
}

/// Type source `text` with each item path in it by its public path
/// (`units::quantity::Quantity<f64>` -> `units::Quantity<f64>`).
pub fn public_paths(hir: &HirModule, text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut word = String::new();
    let flush = |w: &mut String, out: &mut String| {
        out.push_str(hir.visible_paths.get(w.as_str()).unwrap_or(w));
        w.clear();
    };
    for c in text.chars() {
        if c.is_alphanumeric() || c == '_' || c == ':' {
            word.push(c);
        } else {
            flush(&mut word, &mut out);
            out.push(c);
        }
    }
    flush(&mut word, &mut out);
    out
}

/// User-facing type name (struct / enum by name, generics as `<..>`).
pub fn ty_name(hir: &HirModule, ty: &HirTy) -> String {
    ty_text(hir, ty, false)
}

/// `ty_name` with struct / enum by their full public path (`core::..`),
/// which names them from any module without a `use`.
pub fn ty_path(hir: &HirModule, ty: &HirTy) -> String {
    ty_text(hir, ty, true)
}

fn ty_text(hir: &HirModule, ty: &HirTy, full: bool) -> String {
    let rec = |t: &HirTy| ty_text(hir, t, full);
    let list = |ts: &[HirTy]| ts.iter().map(rec).collect::<Vec<_>>().join(", ");
    // Types by their own name (`List<i32>`, not the module path), as
    // the REPL shows them.
    let generic = |name: &str, args: &[HirTy]| {
        let base = name.split("__").next().unwrap_or(name);
        // An item in a block by its own name.
        let base = if full {
            // Its public path (`units::Quantity`), not the private one.
            std::borrow::Cow::Borrowed(hir.visible_paths.get(base).map_or(base, String::as_str))
        } else {
            nabic_core::local::leaf(base.rsplit("::").next().unwrap_or(base))
        };
        if args.is_empty() {
            base.into_owned()
        } else {
            format!("{base}<{}>", list(args))
        }
    };
    match ty {
        HirTy::Unknown => "{unknown}".to_owned(),
        HirTy::Unit => "()".to_owned(),
        HirTy::Never => "!".to_owned(),
        HirTy::Prim(p) => p.name().to_owned(),
        HirTy::Any => "any".to_owned(),
        HirTy::AnyTrait(b) if b.is_empty() => "any".to_owned(),
        HirTy::AnyTrait(b) => {
            let b: Vec<String> = b.iter().map(|r| r.render(&r.path, rec)).collect();
            match b.as_slice() {
                [one] => format!("any {one}"),
                _ => format!("any ({})", b.join(" + ")),
            }
        }
        HirTy::Path(p) => p.join("::"),
        HirTy::None => "none".to_owned(),
        HirTy::Const(v, _) => v.to_string(),
        HirTy::OpenConst(n) => n.clone(),
        HirTy::NoThrow | HirTy::Var(_) | HirTy::Param(_) => "_".to_owned(),
        HirTy::Sum(_) => ty.sum_name(rec),
        HirTy::Tuple(ts) => format!("({})", list(ts)),
        HirTy::Struct(id) => hir.structs.iter().find(|s| s.id == *id).map_or_else(
            || "{struct}".to_owned(),
            |s| generic(&s.name, &s.generic_args),
        ),
        HirTy::Enum(id) => hir.enums.iter().find(|e| e.id == *id).map_or_else(
            || "{enum}".to_owned(),
            |e| generic(&e.name, &e.generic_args),
        ),
        HirTy::Array(t, n) => format!("[{}; {n}]", rec(t)),
        HirTy::GcBuf(t) => format!("GcBuf<{}>", rec(t)),
        HirTy::Rest(t) => format!("..{}", rec(t)),
        HirTy::Fn(args, ret, _) => format!("fn({}) -> {}", list(args), rec(ret)),
        HirTy::Closure { args, ret, .. } => format!("closure({}) -> {}", list(args), rec(ret)),
        HirTy::Throws { ok, err } => format!("throws ({}) -> {}", rec(err), rec(ok)),
    }
}

/// `fn name(a: T, ..) -> R`.
pub fn signature(hir: &HirModule, f: &HirFunction) -> String {
    let params: Vec<String> = f
        .params
        .iter()
        // `#caller` (`#[track_caller]`) is hidden.
        .filter(|p| !p.name.starts_with('#'))
        .map(|p| {
            let name = nabic_core::mark::written(&p.name);
            format!("{name}: {}", ty_name(hir, &p.ty))
        })
        .collect();
    format!(
        "fn {}({}) -> {}",
        short_name(&f.name),
        params.join(", "),
        ty_name(hir, &f.ret_ty)
    )
}

/// The name a user writes for a HIR function: the last `::` segment, the
/// method name of an `<Type>__method` (a dependency's
/// `<module>::<Type>.method[__by_Trait]`), a nested fn's own name.
///
/// A generic instance (`<name>__mono__<args>`) goes by its function's.
pub fn short_name(name: &str) -> &str {
    let name = name.split_once("__mono__").map_or(name, |(f, _)| f);
    let last = name.rsplit("::").next().unwrap_or(name);
    let mut segs = last.rsplit('/');
    let mut last = segs.next().unwrap_or(last);
    // `f/g/2`: a repeated name's counter.
    if last.bytes().all(|b| b.is_ascii_digit()) {
        last = segs.next().unwrap_or(last);
    }
    if let Some((_, method)) = last.split_once('.') {
        return method.split("__").next().unwrap_or(method);
    }
    last.rsplit("__").next().unwrap_or(last)
}

/// The text of package `file`'s root: of a prebuilt `.nabihir`, or of
/// its `lib.nabi` source.
fn root_text(file: &Path) -> Option<String> {
    if file.extension().is_some_and(|e| e == "nabi") {
        return std::fs::read_to_string(file).ok();
    }
    let lib = nabic_interface::nabihir::Nabihir::load(file).ok()?;
    let (_, text) = lib.files.into_iter().find(|(p, _)| p == "lib.nabi")?;
    Some(text)
}

/// The doc text (`//!`) of package `file` (`root_text`).
pub fn package_doc(file: &Path) -> Option<String> {
    let text = root_text(file)?;
    let doc = crate::doc::doc_text(&crate::cursor::parse_doc(&text, "lib.nabi").attrs);
    (!doc.is_empty()).then_some(doc)
}

/// What the root `pub use` of package `pkg` (its `file`, `root_text`)
/// binds `name` to, as a path from the package
/// (`stats::descriptive::mean`).
pub fn reexport(pkg: &str, file: &Path, name: &str) -> Option<String> {
    let text = root_text(file)?;
    let program = crate::cursor::parse_doc(&text, "lib.nabi");
    program.items.iter().find_map(|item| {
        let Item::Use(u) = item else { return None };
        if u.vis != Pub {
            return None;
        }
        let mut bound = Vec::new();
        crate::doc::sig::use_tree(&u.tree, &mut bound);
        let (path, _) = bound.into_iter().find(|(_, b)| b == name)?;
        Some(format!("{pkg}::{path}"))
    })
}

/// Markdown doc: `sig` in a `nabi` fence, then the doc text of `attrs`.
pub(crate) fn doc_block(sig: &str, attrs: &[nabic_ast::Attribute]) -> String {
    let doc = crate::doc::doc_text(attrs);
    let code = format!("```nabi\n{sig}\n```");
    if doc.is_empty() {
        code
    } else {
        format!("{code}\n\n{doc}")
    }
}

/// The signature of a public item (or of `method` of the impl `item`),
/// named as a user writes it.
pub(crate) fn item_sig(item: &Item, method: Option<&nabic_ast::FnDef>) -> String {
    let short = |n: &str| n.rsplit("::").next().unwrap_or(n).to_owned();
    let fn_sig = |f: &nabic_ast::FnDef| {
        let mut f = f.clone();
        f.name = short(&f.name);
        crate::doc::sig::fn_sig(&f, false)
    };
    if let Some(m) = method {
        return fn_sig(m);
    }
    match item {
        Item::Fn(f) => fn_sig(f),
        Item::Struct(s) => format!(
            "pub struct {}{}",
            short(&s.name),
            crate::doc::sig::generics(&s.generics)
        ),
        Item::Enum(e) => format!(
            "pub enum {}{}",
            short(&e.name),
            crate::doc::sig::generics(&e.generics)
        ),
        Item::Trait(t) => format!(
            "pub trait {}{}",
            short(&t.name),
            crate::doc::sig::generics(&t.generics)
        ),
        Item::Const(c) => format!(
            "pub const {}: {}",
            short(&c.name),
            crate::doc::sig::ty(&c.ty)
        ),
        Item::Static(s) => format!(
            "pub static {}: {}",
            short(&s.name),
            crate::doc::sig::ty(&s.ty)
        ),
        Item::TypeAlias(a) => format!("pub type {}", short(&a.name)),
        _ => shown(item).map_or_default(short),
    }
}
