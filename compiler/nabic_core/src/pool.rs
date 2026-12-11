//! The threads of the compiler's parallel passes, one pool per process.
//!
//! Workers start as work first needs them and are then kept, never more
//! than [`jobs`](crate::jobs). Each thread costs a stack mapping and,
//! under glibc, a malloc arena of its own, so passes hand work to these
//! instead of starting threads.
//!
//! glibc's arena of a thread other than the main one grows by one
//! `mprotect` per allocation that outruns it, a page or a few at a
//! time: ~20 000 calls for a small compile, which are cheap on Linux but
//! slow under gVisor. Each compiler thread ([`started_with`], the
//! workers) grows its arena up front instead ([`prime`]).
//!
//! A job sees the pass stack of the thread that handed it over
//! (`timing::adopt`) and nothing else of it: thread-local state a job
//! sets stays on the worker for the next job, so a job that sets any
//! puts it back before it returns.

use std::any::Any;
use std::cell::Cell;
use std::collections::VecDeque;
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};

/// The stack of a worker: what the deepest pass needs (lowering and
/// decoding nest as deep as parsing did). Only address space until used.
pub const STACK: usize = 1 << 30;

thread_local! {
    /// Bytes of stack this thread is known to have; 0 when unknown.
    static HERE: Cell<usize> = const { Cell::new(0) };
    /// This thread is one of the pool's.
    static WORKER: Cell<bool> = const { Cell::new(false) };
}

/// Note that the calling thread was started with `bytes` of stack, so
/// work needing no more runs on it instead of on a worker, and ready
/// its malloc arena (a compile thread).
pub fn started_with(bytes: usize) {
    HERE.set(bytes);
    // Most of a compile's memory: as much of the arena's first heap
    // (64 MiB) as two blocks take.
    prime(2);
}

/// Grow this thread's glibc malloc arena by `blocks` of `BLOCK` bytes,
/// a step each, so the allocations that later fill it need no
/// `mprotect`. Blocks up to `MMAP` come from the arena, not from an
/// `mmap` of their own.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
fn prime(blocks: usize) {
    const M_MMAP_THRESHOLD: i32 = -3;
    const MMAP: i32 = 32 << 20;
    const BLOCK: usize = 30 << 20;
    unsafe extern "C" {
        fn mallopt(param: i32, value: i32) -> i32;
        fn malloc(size: usize) -> *mut std::ffi::c_void;
        fn free(p: *mut std::ffi::c_void);
    }
    static SET: std::sync::Once = std::sync::Once::new();
    // SAFETY: a documented parameter, set before any block it changes
    // is freed (the threshold only picks where a block comes from).
    SET.call_once(|| unsafe {
        mallopt(M_MMAP_THRESHOLD, MMAP);
    });
    // SAFETY: blocks of our own, untouched, freed at once (null when
    // the arena cannot grow: then nothing changes).
    unsafe {
        let held: Vec<*mut std::ffi::c_void> = (0..blocks).map(|_| malloc(BLOCK)).collect();
        for p in held {
            free(std::hint::black_box(p));
        }
    }
}

#[cfg(not(all(target_os = "linux", target_env = "gnu")))]
const fn prime(_: usize) {}

/// `f` on a stack of at least `bytes` (at most [`STACK`]): on this
/// thread when it has one, else on a worker.
pub fn deep<T: Send>(bytes: usize, f: impl FnOnce() -> T + Send) -> T {
    if HERE.get() >= bytes || cfg!(target_family = "wasm") {
        return f();
    }
    let f = Mutex::new(Some(f));
    let mut out = each(1, 1, bytes, |_| lock(&f).take().expect("run once")());
    out.pop().expect("one result")
}

/// `job(i)` for each `i < n` on up to `width` workers; the results by `i`.
///
/// Runs here instead, one after another, when this thread is a worker
/// (no worker waits on another) or when one thread would do and this
/// one has `stack` bytes (at most [`STACK`]).
pub fn each<T: Send>(
    n: usize,
    width: usize,
    stack: usize,
    job: impl Fn(usize) -> T + Sync,
) -> Vec<T> {
    let width = width.min(n).min(crate::jobs());
    if n == 0 || cfg!(target_family = "wasm") || WORKER.get() || (width <= 1 && HERE.get() >= stack)
    {
        return (0..n).map(job).collect();
    }
    let slots: Vec<Mutex<Option<T>>> = (0..n).map(|_| Mutex::new(None)).collect();
    let run = |i: usize| {
        let r = job(i);
        *lock(&slots[i]) = Some(r);
    };
    let run: &(dyn Fn(usize) + Send + Sync) = &run;
    // SAFETY: only the lifetime changes. `wait` returns once every index
    // below `n` ran, and a worker calls `run` for no other: it is not
    // called after this frame ends.
    #[allow(clippy::transmute_ptr_to_ptr)] // `cast` cannot change a `dyn` lifetime
    let run = unsafe {
        std::mem::transmute::<
            *const (dyn Fn(usize) + Send + Sync + '_),
            *const (dyn Fn(usize) + Send + Sync + 'static),
        >(run)
    };
    let b = Arc::new(Batch::new(Run::Each(Borrowed(run)), n));
    if !submit(&b, width.max(1)) {
        return (0..n).map(job).collect();
    }
    if let Some(e) = b.wait() {
        resume_unwind(e);
    }
    slots
        .into_iter()
        .map(|s| {
            s.into_inner()
                .unwrap_or_else(PoisonError::into_inner)
                .expect("every job ran")
        })
        .collect()
}

/// `f` on a worker, not waited for (dropping what the compile no longer
/// needs); here when no worker can start.
pub fn detach(f: impl FnOnce() + Send + 'static) {
    if cfg!(target_family = "wasm") {
        return f();
    }
    let f: Box<dyn FnOnce() + Send> = Box::new(f);
    let b = Arc::new(Batch::new(Run::Once(Mutex::new(Some(f))), 1));
    if !submit(&b, 1) {
        work(&b);
    }
}

enum Run {
    Each(Borrowed),
    Once(Mutex<Option<Box<dyn FnOnce() + Send>>>),
}

/// The `Fn` of an `each`, alive until its batch's `wait` returns.
struct Borrowed(*const (dyn Fn(usize) + Send + Sync));

// SAFETY: the closure is `Send` and `Sync`; it is called only while its
// owner waits (`each`).
unsafe impl Send for Borrowed {}
// SAFETY: as for `Send`.
unsafe impl Sync for Borrowed {}

struct Batch {
    run: Run,
    n: usize,
    /// The next index to take.
    next: AtomicUsize,
    /// Indices run, and the first panic.
    done: Mutex<(usize, Option<Box<dyn Any + Send>>)>,
    finished: Condvar,
    /// The pass stack of the thread that handed the batch over.
    passes: Vec<String>,
}

impl Batch {
    fn new(run: Run, n: usize) -> Self {
        Self {
            run,
            n,
            next: AtomicUsize::new(0),
            done: Mutex::new((0, None)),
            finished: Condvar::new(),
            passes: crate::timing::passes(),
        }
    }

    /// Until every index ran; the first panic, if any.
    fn wait(&self) -> Option<Box<dyn Any + Send>> {
        let mut d = lock(&self.done);
        while d.0 < self.n {
            d = self
                .finished
                .wait(d)
                .unwrap_or_else(PoisonError::into_inner);
        }
        d.1.take()
    }
}

struct State {
    /// One entry per worker a batch may use.
    queue: VecDeque<Arc<Batch>>,
    workers: usize,
    idle: usize,
}

static STATE: Mutex<State> = Mutex::new(State {
    queue: VecDeque::new(),
    workers: 0,
    idle: 0,
});
static WAKE: Condvar = Condvar::new();

/// Queue `b` for up to `width` workers, starting workers it lacks;
/// false (nothing queued) when none is running or can start.
fn submit(b: &Arc<Batch>, width: usize) -> bool {
    let mut s = lock(&STATE);
    let want = width.saturating_sub(s.idle);
    let room = crate::jobs().saturating_sub(s.workers);
    for _ in 0..want.min(room) {
        let started = std::thread::Builder::new()
            .name("nabic-worker".into())
            .stack_size(STACK)
            .spawn(worker);
        if started.is_err() {
            break;
        }
        s.workers += 1;
    }
    if s.workers == 0 {
        return false;
    }
    for _ in 0..width {
        s.queue.push_back(Arc::clone(b));
    }
    drop(s);
    WAKE.notify_all();
    true
}

fn worker() {
    WORKER.set(true);
    HERE.set(STACK);
    prime(1);
    let mut s = lock(&STATE);
    loop {
        if let Some(b) = s.queue.pop_front() {
            drop(s);
            work(&b);
            drop(b);
            s = lock(&STATE);
            continue;
        }
        s.idle += 1;
        s = WAKE.wait(s).unwrap_or_else(PoisonError::into_inner);
        s.idle -= 1;
    }
}

/// Indices of `b` until none is left.
fn work(b: &Batch) {
    crate::timing::adopt(b.passes.clone());
    loop {
        let i = b.next.fetch_add(1, Ordering::Relaxed);
        if i >= b.n {
            break;
        }
        let r = catch_unwind(AssertUnwindSafe(|| match &b.run {
            // SAFETY: the owner waits until index `i` is done (`each`).
            Run::Each(f) => unsafe { (*f.0)(i) },
            Run::Once(f) => {
                let f = lock(f).take();
                if let Some(f) = f {
                    f();
                }
            }
        }));
        let mut d = lock(&b.done);
        d.0 += 1;
        if let Err(e) = r {
            d.1.get_or_insert(e);
        }
        if d.0 == b.n {
            b.finished.notify_all();
        }
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn results_come_back_by_index() {
        let got = each(1000, 8, STACK, |i| i * 2);
        assert_eq!(got, (0..1000).map(|i| i * 2).collect::<Vec<_>>());
    }

    #[test]
    fn threads_are_kept() {
        let names = |n| {
            each(n, 4, STACK, |_| {
                std::thread::current().name().map(str::to_owned)
            })
        };
        for _ in 0..50 {
            names(16);
        }
        assert!(lock(&STATE).workers <= crate::jobs());
    }

    #[test]
    fn nested_work_runs_on_the_worker() {
        let got: Vec<usize> = each(8, 8, STACK, |i| {
            each(4, 4, STACK, move |k| i * 4 + k).iter().sum()
        });
        let want: Vec<usize> = (0..8).map(|i| (0..4).map(|k| i * 4 + k).sum()).collect();
        assert_eq!(got, want);
    }

    #[test]
    fn deep_runs_on_a_deep_stack() {
        assert!(deep(STACK, || HERE.get() >= STACK));
    }

    #[test]
    fn a_panic_reaches_the_caller() {
        let r = catch_unwind(|| each(64, 4, STACK, |i| assert!(i != 40)));
        assert!(r.is_err());
        // The pool still works.
        assert_eq!(each(3, 3, STACK, |i| i), [0, 1, 2]);
    }

    #[test]
    fn detached_work_runs() {
        let (tx, rx) = std::sync::mpsc::channel();
        detach(move || tx.send(7).unwrap());
        assert_eq!(rx.recv().unwrap(), 7);
    }
}
