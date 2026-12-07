//! Lowering work run ahead on worker threads. Each worker takes a copy
//! of the environment and of this thread's lowering state, and gives
//! back incremental units; the compile thread then goes through the
//! work in its order and replays a unit where it holds (`Incr::checked`),
//! so the result is the one a serial compile makes.

use crate::lower::incr::Incr;
use crate::lower::{Env, EnvIn};
use nabic_core::{HashMap, HashSet};
use std::sync::atomic::{AtomicUsize, Ordering};

/// The stack of a worker: bodies nest as deep as on the compile thread.
const STACK: usize = 1 << 30;

/// Items per worker below which a worker costs more than it saves (it
/// copies the environment first).
const PER: usize = 16;

/// The thread-local state lowering reads.
#[derive(Clone)]
struct Locals {
    scoping: crate::lower::resolve::Scoping,
    deployment: Option<(bool, (u32, u32, u32))>,
    attrs: HashMap<String, crate::lower::reflect::attrs::TypeAttrs>,
    hot: Vec<String>,
    trailing: HashSet<(u32, u32)>,
    type_names: [Vec<String>; 2],
    pointer_width: u32,
    stdcall_system: bool,
    passes: Vec<String>,
}

impl Locals {
    fn take() -> Self {
        Self {
            scoping: crate::lower::resolve::scoping(),
            deployment: crate::lower::objc::deployment(),
            attrs: crate::lower::reflect::attrs::all(),
            hot: crate::lower::reflect::desc::hot(),
            trailing: crate::lower::expr::trailing_closures(),
            type_names: crate::type_names(),
            pointer_width: crate::lower::consteval::pointer_width(),
            stdcall_system: crate::lower::consteval::stdcall_system(),
            passes: nabic_core::timing::passes(),
        }
    }

    fn install(self) {
        crate::lower::resolve::set_scoping(self.scoping);
        crate::lower::objc::set_deployment(self.deployment);
        crate::lower::reflect::attrs::set_all(self.attrs);
        crate::lower::reflect::desc::set_hot(self.hot);
        crate::lower::expr::set_trailing_closures(self.trailing);
        crate::set_type_names(self.type_names);
        crate::lower::consteval::set_pointer_width(self.pointer_width);
        crate::lower::consteval::set_stdcall_system(self.stdcall_system);
        nabic_core::timing::adopt(self.passes);
    }
}

/// `job` of each of `items` on up to `NABI_JOBS` workers, each with a
/// copy of `env` and of `incr`; by item, `None` where it gave none or
/// no worker ran. A job must leave its environment as it found it.
pub(crate) fn ahead<'a, T: Sync, R: Send>(
    env: &Env<'a>,
    incr: &Incr<'_>,
    items: &[T],
    job: impl Fn(&Env<'a>, &Incr<'_>, &T) -> Option<R> + Sync,
) -> Vec<Option<R>> {
    let mut out: Vec<Option<R>> = items.iter().map(|_| None).collect();
    let workers = nabic_core::jobs().min(items.len() / PER);
    if workers < 2 {
        return out;
    }
    let locals = Locals::take();
    let forks: Vec<_> = (0..workers)
        .map(|_| (env.t.clone(), incr.fork(), locals.clone()))
        .collect();
    let (sources, prec) = (env.sources, env.prec);
    let next = AtomicUsize::new(0);
    let (next, job) = (&next, &job);
    let done: Vec<(usize, R)> = std::thread::scope(|s| {
        // Collect first so every worker is spawned before any join.
        #[allow(clippy::needless_collect)]
        let handles: Vec<_> = forks
            .into_iter()
            .map(|(t, incr, locals)| {
                std::thread::Builder::new()
                    .stack_size(STACK)
                    .spawn_scoped(s, move || {
                        locals.install();
                        let env = EnvIn { sources, prec, t };
                        let mut out = Vec::new();
                        loop {
                            let i = next.fetch_add(1, Ordering::Relaxed);
                            let Some(item) = items.get(i) else { break };
                            if let Some(r) = job(&env, &incr, item) {
                                out.push((i, r));
                            }
                        }
                        out
                    })
                    .expect("start a type-check thread")
            })
            .collect();
        handles
            .into_iter()
            .flat_map(|h| h.join().unwrap_or_else(|e| std::panic::resume_unwind(e)))
            .collect()
    });
    for (i, r) in done {
        out[i] = Some(r);
    }
    out
}
