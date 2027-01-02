//! Builds by codegen units: a package's objects from its units
//! (`nabic_codegen::units`), each recompiled only when its key changed.
//!
//! A standard library unit is kept in the function cache (`fncache`) for
//! every build of the toolchain, the package's own in its incremental
//! directory:
//!
//! - `stamp`: compiler and options the rest is for (a change empties it);
//! - `<key>.o`: a unit's object.
//!
//! Units use a placeholder for the package hash, patched before the link.
//! Unused entries are deleted.

use crate::{BuildOptions, CompiledModule, incr};
use nabic_codegen::units::{self, Plan, PlanOptions};
use nabic_diagnostic::{Code, NabiDiagnostic, SourceMap};
use nabic_ir_common::Summary;
use std::fmt::Write as _;
use std::fs::{File, TryLockError};
use std::path::{Path, PathBuf};

/// What units a build compiled, and how many it reused.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct UnitCounts {
    /// The names of the units compiled (their home modules).
    pub compiled: Vec<String>,
    /// Those a code generator component compiled (`-C codegen-backend`,
    /// `-C codegen-backend-mix`).
    pub by_component: Vec<String>,
    pub reused: usize,
}

/// Whether `module` builds by units: a program or library with an
/// incremental directory, a program with the function cache, or any
/// build with a separately installed code generator; not a REPL cell.
///
/// A dependency's build makes one object.
pub fn applies(module: &CompiledModule, opts: &BuildOptions) -> bool {
    let program = module.mir.link.lib.is_none();
    // A plugin's or host's descriptor holds the real package hashes.
    opts.repl.is_none()
        && module.mir.plugin.mode == nabic_mir::plugin::Mode::None
        && (opts.incremental.is_some()
            || (program && crate::fncache::shared().is_some())
            || opts.external_backend())
}

/// What `objects` built: the objects, the units compiled, how many GC
/// types there are, and a library's summaries (`Nabihir::facts`).
pub type Objects = (Vec<Vec<u8>>, UnitCounts, u32, Vec<(String, Summary)>);

/// The objects of `module` (`applies`), from the function cache and the
/// incremental directory `dir` where its units are unchanged, and how many
/// GC types it has. `own`: the functions of `module`, taken out of it.
pub fn objects(
    module: &CompiledModule,
    own: Option<Vec<nabic_mir::MirFunction>>,
    sources: &SourceMap,
    opts: &BuildOptions,
    dir: Option<&Path>,
) -> Result<Objects, NabiDiagnostic> {
    // Every unit but the glue goes to the component, or under
    // `-C codegen-backend-mix` those `by_component` picks. The plan's keys
    // name the component and the mix, so they pick the same units whatever
    // build of the component is installed; its identity keys its entries
    // (`entry`) and the directory's stamp.
    let component = if opts.external_backend() {
        Some(crate::component::find(&opts.codegen_backend)?)
    } else {
        None
    };
    let mut salt = salt(opts, &module.mir.target.spec);
    if let Some(c) = &component {
        let _ = writeln!(salt, "backend {}", c.name);
        if opts.codegen_mix {
            salt.push_str("mix\n");
        }
    }
    let in_use = match dir {
        Some(dir) => {
            let stamp = match &component {
                Some(c) => format!("{salt}{}\n", c.identity),
                None => salt.clone(),
            };
            open(dir, &stamp)?
        }
        None => None,
    };
    // Without it where a build with other options is at work in it.
    let dir = dir.filter(|_| in_use.is_some());
    let memo = Memo {
        store: dir.map(|dir| incr::Store::open(dir.join("opt.nabiopt"), OPT)),
        library: dir.map(|dir| incr::Store::open(dir.join("lib.nabiopt"), OPT)),
        shared: crate::fncache::shared(),
        ids: incr::Ids::of(sources),
    };
    let optimized = crate::codegen::mir_with(module, own, opts, Some(&memo));
    let mir = &*optimized;
    if incr::verify().is_some() {
        verify(&crate::codegen::mir(module, opts), mir)?;
    }
    if let Some(why) = nabic_codegen_native::unsupported(mir) {
        return Err(err(Code::UNSUPPORTED, why));
    }
    let plan = nabic_diagnostic::time("units", || {
        units::plan(
            mir,
            &PlanOptions {
                salt: &salt,
                debug: opts.debug,
                sources,
            },
        )
    });
    let (objects, counts, keep) = nabic_diagnostic::time("native", || {
        by_unit(mir, sources, opts, &plan, dir, component.as_ref())
    })?;
    if let Some(dir) = dir {
        prune(dir, &keep);
    }
    for s in [&memo.store, &memo.library].into_iter().flatten() {
        s.save(OPT);
    }
    // The function cache's new entries may pass the cap.
    crate::cache::settle();
    let real = mir
        .link
        .packages
        .iter()
        .find(|(p, _)| p == units::own_package(&mir.link))
        .map_or("", |(_, h)| h.as_str());
    let objects = nabic_diagnostic::time("rehash", || {
        objects
            .into_iter()
            .map(|o| rehash(o, plan.placeholder(), real))
            .collect()
    });
    let facts = if module.interface.is_some() {
        nabic_mir::summary::export(mir, &plan.core.quiet)
    } else {
        Vec::new()
    };
    Ok((objects, counts, plan.gc_tables.len() as u32, facts))
}

/// Magic of the store of optimized functions.
const OPT: &str = "NABIOPT";

/// The optimized functions of earlier builds (`nabic_mir::Memo`): the
/// standard library's in the function cache, the package's in its store.
struct Memo {
    store: Option<incr::Store>,
    /// The standard library's this package uses, again in one file: the
    /// function cache has a file for each, thousands a build.
    library: Option<incr::Store>,
    shared: Option<&'static crate::fncache::FnCache>,
    ids: incr::Ids,
}

impl Memo {
    fn keep(&self, store: Option<&incr::Store>, key: u64, value: &[u8]) {
        if let Some(s) = store {
            s.put_with(key, &self.ids, |e| {
                e.bytes(value);
                true
            });
        }
    }
}

impl nabic_mir::Memo for Memo {
    fn get(&self, key: u64, shared: bool) -> Option<Vec<u8>> {
        let from = |s: &incr::Store| s.get_with(key, &self.ids, |d| d.bytes().map(<[u8]>::to_vec));
        let Some(c) = self.shared.filter(|_| shared) else {
            return from(self.store.as_ref()?);
        };
        if let Some(v) = self.library.as_ref().and_then(from) {
            return Some(v);
        }
        let v = c.get(crate::fncache::Kind::Opt, &format!("{key:016x}"))?;
        self.keep(self.library.as_ref(), key, &v);
        Some(v)
    }

    fn put(&self, key: u64, shared: bool, value: &[u8]) {
        match self.shared.filter(|_| shared) {
            Some(c) => {
                c.put(crate::fncache::Kind::Opt, &format!("{key:016x}"), value);
                self.keep(self.library.as_ref(), key, value);
            }
            None => self.keep(self.store.as_ref(), key, value),
        }
    }

    fn path(&self, file: u32) -> Option<&str> {
        self.ids.path(file)
    }

    fn file(&self, path: &str) -> Option<u32> {
        self.ids.id(path)
    }
}

/// `NABI_INCREMENTAL_VERIFY=1`: the functions optimized with the
/// store are those of a clean optimization.
fn verify(
    clean: &nabic_mir::MirModule,
    cached: &nabic_mir::MirModule,
) -> Result<(), NabiDiagnostic> {
    let differ = clean
        .functions
        .iter()
        .zip(&cached.functions)
        .find(|(a, b)| format!("{a:?}") != format!("{b:?}"))
        .map(|(a, _)| a.name.clone())
        .or_else(|| {
            (clean.functions.len() != cached.functions.len())
                .then(|| format!("{} functions", cached.functions.len()))
        });
    match differ {
        Some(what) => Err(err(
            Code::INTERNAL,
            format!(
                "NABI_INCREMENTAL_VERIFY: the optimized MIR from the store differs from a clean one at `{what}`"
            ),
        )),
        None => Ok(()),
    }
}

/// What units' entries are for: compiler, target, code-changing options;
/// under `-g` also the base directory of source paths and the path rules
/// (debug info is absolute or remapped, unit keys hold their own spans'
/// paths).
fn salt(opts: &BuildOptions, t: &nabic_mir::TargetSpec) -> String {
    let mut s = format!(
        "{}\nopt {}\noverflow {:?}\nreassoc {}\nlvb {:?}\ndebug {}\ntarget {:016x}\n",
        crate::nabihir::producer(),
        opts.opt_level,
        opts.overflow_checks,
        opts.float_reassoc,
        opts.load_barrier,
        opts.debug,
        t.hash(),
    );
    if opts.debug {
        let cwd = std::env::current_dir().unwrap_or_default();
        let _ = write!(s, "{}\n{:?}\n", cwd.display(), opts.remap);
    }
    s
}

/// `dir`, emptied when its stamp is not `salt`'s, and the lock that keeps
/// it so: builds with one salt share it, and one that would empty it under
/// another gets `None`.
fn open(dir: &Path, salt: &str) -> Result<Option<File>, NabiDiagnostic> {
    let cannot = |e| err(Code::IO, format!("cannot create {}: {e}", dir.display()));
    std::fs::create_dir_all(dir).map_err(cannot)?;
    let stamp = dir.join("stamp");
    let ours = || std::fs::read_to_string(&stamp).ok().as_deref() == Some(salt);
    let lock = (File::options().create(true).truncate(false).write(true))
        .open(dir.join(LOCK))
        .map_err(cannot)?;
    // Another may empty it between the two locks.
    for _ in 0..3 {
        // An error: a file system without locks.
        let locks = lock.lock_shared().is_ok();
        if ours() {
            return Ok(Some(lock));
        }
        if locks {
            let _ = lock.unlock();
            if matches!(lock.try_lock(), Err(TryLockError::WouldBlock)) {
                return Ok(None);
            }
        }
        if !ours() {
            empty(dir);
            write(&stamp, salt.as_bytes())?;
        }
        let _ = lock.unlock();
    }
    Ok(None)
}

/// The file in an incremental directory its builds lock.
const LOCK: &str = "lock";

/// Deletes what is in `dir`, but for its lock.
fn empty(dir: &Path) {
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        if e.file_name() == LOCK {
            continue;
        }
        let p = e.path();
        if e.file_type().is_ok_and(|t| t.is_dir()) {
            let _ = std::fs::remove_dir_all(p);
        } else {
            let _ = std::fs::remove_file(p);
        }
    }
}

/// `path` holds `bytes`, or what it held: written beside it, then
/// renamed over it.
fn write(path: &Path, bytes: &[u8]) -> Result<(), NabiDiagnostic> {
    let tmp = path.with_extension(format!("tmp{}", nabic_core::pid()));
    let put = || std::fs::write(&tmp, bytes).and_then(|()| std::fs::rename(&tmp, path));
    // Another build may have emptied the directory meanwhile.
    put()
        .or_else(|e| match path.parent() {
            Some(dir) if e.kind() == std::io::ErrorKind::NotFound => {
                std::fs::create_dir_all(dir).and_then(|()| put())
            }
            _ => Err(e),
        })
        .map_err(|e| err(Code::IO, format!("cannot write {}: {e}", path.display())))
}

/// Deletes the unit entries of `dir` other than `keep`, and scratch
/// files left for a minute.
fn prune(dir: &Path, keep: &[PathBuf]) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for e in entries.flatten() {
        let p = e.path();
        // Another build of this directory may be writing a scratch file.
        let stale = || {
            e.metadata()
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| t.elapsed().ok())
                .is_some_and(|age| age.as_secs() > 60)
        };
        let unit = p
            .extension()
            .is_some_and(|x| x == "o" || x.to_string_lossy().starts_with("tmp") && stale());
        if unit && !keep.contains(&p) {
            let _ = std::fs::remove_file(&p);
        }
    }
}

/// `object` with the placeholder package hash in its symbols replaced by
/// the real one (the same length: `_Y<8 hex>_`).
fn rehash(mut object: Vec<u8>, placeholder: &str, real: &str) -> Vec<u8> {
    let from = format!("_Y{placeholder}_");
    let to = format!("_Y{real}_");
    if from == to || from.len() != to.len() {
        return object;
    }
    let (from, to) = (from.as_bytes(), to.as_bytes());
    let mut i = 0;
    while let Some(at) = object[i..].windows(from.len()).position(|w| w == from) {
        let at = i + at;
        object[at..at + to.len()].copy_from_slice(to);
        i = at + to.len();
    }
    object
}

/// Runs `job` for each index below `n` on the pool (each with a deep
/// stack, as the compile thread has).
fn in_parallel<T: Send>(
    n: usize,
    job: impl Fn(usize) -> Result<T, NabiDiagnostic> + Sync,
) -> Result<Vec<T>, NabiDiagnostic> {
    crate::on_cores(n, 256 << 20, job).into_iter().collect()
}

type Built = (Vec<Vec<u8>>, UnitCounts, Vec<PathBuf>);

/// Objects by the native backend, or those `by_component` picks by
/// `component`; a unit's object is its entry, in the function cache for
/// a standard library unit, else in `dir`.
fn by_unit(
    mir: &nabic_mir::MirModule,
    sources: &SourceMap,
    opts: &BuildOptions,
    plan: &Plan,
    dir: Option<&Path>,
    component: Option<&crate::component::Component>,
) -> Result<Built, NabiDiagnostic> {
    let nopts = crate::codegen::options(opts);
    // The component's inputs, kept with `--keep`.
    let scratch = match component {
        Some(_) => Some(crate::TempDir::new(opts.keep_temps)?),
        None => None,
    };
    let mopts = nabic_mirfile::Options {
        opt_level: opts.opt_level.clone(),
        overflow_checks: opts.overflow_checks,
        load_barrier: opts.load_barrier,
        debug: opts.debug,
    };
    let producer = crate::nabihir::producer();
    let shared = crate::fncache::shared();
    let cached = |u: &units::Unit| shared.filter(|_| u.std);
    let by: Vec<Option<&crate::component::Component>> = plan
        .units
        .iter()
        .map(|u| component.filter(|_| by_component(u, opts.codegen_mix)))
        .collect();
    let keys: Vec<String> = plan
        .units
        .iter()
        .zip(&by)
        .map(|(u, c)| entry(u, *c))
        .collect();
    let paths: Vec<Option<PathBuf>> = plan
        .units
        .iter()
        .zip(&keys)
        .map(|(u, k)| {
            dir.filter(|_| cached(u).is_none())
                .map(|d| d.join(format!("{k}.o")))
        })
        .collect();
    let objects = in_parallel(plan.units.len(), |i| {
        let u = &plan.units[i];
        let fresh = match (cached(u), &paths[i]) {
            (Some(c), _) => c.get(crate::fncache::Kind::Object, &keys[i]),
            (None, Some(p)) => std::fs::read(p).ok(),
            (None, None) => None,
        };
        if let Some(o) = fresh {
            return Ok((o, false));
        }
        let o = match (by[i], &scratch) {
            (Some(c), Some(tmp)) => {
                let input = nabic_mirfile::Input {
                    module: mir,
                    plan,
                    unit: i,
                    options: &mopts,
                    sources,
                    producer: &producer,
                };
                crate::component::compile(c, &input, tmp.path())?
            }
            _ => nabic_codegen_native::compile_unit(mir, &nopts, sources, plan, i)?.object,
        };
        match (cached(u), &paths[i]) {
            (Some(c), _) => c.put(crate::fncache::Kind::Object, &keys[i], &o),
            (None, Some(p)) => write(p, &o)?,
            (None, None) => {}
        }
        Ok((o, true))
    })?;
    let by_component = (objects.iter().zip(&plan.units).zip(&by))
        .filter(|(((_, compiled), _), c)| *compiled && c.is_some())
        .map(|((_, u), _)| u.name.clone())
        .collect();
    let mut built = finish_counts(plan, objects, paths.into_iter().flatten().collect());
    built.1.by_component = by_component;
    Ok(built)
}

/// Whether the component compiles `u`: every unit but the glue, or under
/// `-C codegen-backend-mix` (`mix`) about half of them, by a bit of the
/// key. The key, not the name: a package's root and the standard library's
/// modules fall on either side from one program to the next.
fn by_component(u: &units::Unit, mix: bool) -> bool {
    !u.glue && (!mix || nabic_core::hash::fnv(u.key.as_bytes()) & 1 == 1)
}

/// The key of `u`'s entry: its unit key, with the identity of the
/// component `c` that compiles it.
fn entry(u: &units::Unit, c: Option<&crate::component::Component>) -> String {
    match c {
        Some(c) => {
            let id = nabic_core::hash::fnv(c.identity.as_bytes());
            format!("{}-{id:016x}", u.key)
        }
        None => u.key.clone(),
    }
}

fn finish_counts(plan: &Plan, objects: Vec<(Vec<u8>, bool)>, keep: Vec<PathBuf>) -> Built {
    let compiled: Vec<String> = objects
        .iter()
        .zip(&plan.units)
        .filter(|((_, c), _)| *c)
        .map(|(_, u)| u.name.clone())
        .collect();
    let counts = UnitCounts {
        reused: objects.len() - compiled.len(),
        compiled,
        by_component: Vec::new(),
    };
    (objects.into_iter().map(|(o, _)| o).collect(), counts, keep)
}

fn err(code: Code, msg: String) -> NabiDiagnostic {
    NabiDiagnostic::error(code, nabic_diagnostic::Span::DUMMY, msg)
}

#[cfg(test)]
mod tests {
    use crate::units::open;

    #[test]
    fn a_directory_in_use_is_not_emptied() {
        let dir = nabic_core::tmp::test_dir("units-open");
        let at = dir.join("incremental");
        let old = at.join("old.o");
        let one = open(&at, "one").expect("opens").expect("is free");
        std::fs::write(&old, "x").expect("writes");
        let same = open(&at, "one").expect("opens");
        assert!(same.is_some() && old.exists());
        assert!(open(&at, "two").expect("opens").is_none() && old.exists());
        drop((one, same));
        assert!(open(&at, "two").expect("opens").is_some() && !old.exists());
        let _ = std::fs::remove_dir_all(dir);
    }
}
