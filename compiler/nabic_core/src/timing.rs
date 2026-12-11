//! `-Z time-passes` (`NABI_TIME_PASSES=1`): each compiler pass's wall
//! time and the peak RSS at its end, summed per pass and printed as a
//! tree on stderr when the process exits.
//!
//! Passes nest by the thread's pass stack (`Pass`); a worker thread
//! started with [`adopt`] nests under its parent's. Rows of work spread
//! over threads sum each thread's time, so they may exceed their parent.

use crate::Pass;
use std::fmt::Write as _;
use std::io::Write as _;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

static ON: AtomicBool = AtomicBool::new(false);

/// When timing started: the `total` row.
static START: OnceLock<Instant> = OnceLock::new();

/// Passes in the order first entered.
static ROWS: Mutex<Vec<Row>> = Mutex::new(Vec::new());

struct Row {
    /// The pass and the passes it is in, outermost first.
    path: Vec<String>,
    wall: Duration,
    calls: u64,
    /// Peak RSS at the end of its last call, in bytes.
    rss: Option<u64>,
}

/// Turn timing on and print the table at exit.
pub fn enable() {
    if ON.swap(true, Ordering::Relaxed) {
        return;
    }
    START.get_or_init(Instant::now);
    #[cfg(any(unix, windows))]
    {
        unsafe extern "C" {
            fn atexit(f: extern "C" fn()) -> i32;
        }
        extern "C" fn at_exit() {
            print_once();
        }
        // SAFETY: registers a plain function.
        unsafe { atexit(at_exit) };
    }
}

/// Print the table on stderr, once per process.
fn print_once() {
    static DONE: AtomicBool = AtomicBool::new(false);
    if DONE.swap(true, Ordering::Relaxed) {
        return;
    }
    if let Some(t) = report() {
        let _ = std::io::stderr().write_all(t.as_bytes());
    }
}

/// `process::exit` that prints the table first: on Windows
/// `process::exit` is `ExitProcess`, which skips the C runtime's
/// `atexit` handlers.
pub fn exit(code: i32) -> ! {
    print_once();
    std::process::exit(code)
}

/// Whether passes are timed: `-Z time-passes` or `NABI_TIME_PASSES=1`.
#[must_use]
pub fn on() -> bool {
    static ENV: OnceLock<bool> = OnceLock::new();
    ON.load(Ordering::Relaxed)
        || *ENV.get_or_init(|| {
            let on = crate::env_flag("NABI_TIME_PASSES");
            if on {
                enable();
            }
            on
        })
}

/// Run `f` as pass `what`; timed when [`on`].
pub fn time<T>(what: &str, f: impl FnOnce() -> T) -> T {
    let _pass = Pass::enter(what);
    if !on() {
        return f();
    }
    let _t = Timer::begin();
    f()
}

/// Run `f` as pass `what` when timing is on and the thread is not in a
/// `what` already: for a pass that recurses into itself.
pub fn time_outer<T>(what: &str, f: impl FnOnce() -> T) -> T {
    if !on() || crate::PASSES.with(|p| p.borrow().iter().any(|n| n == what)) {
        return f();
    }
    time(what, f)
}

/// A pass timed from now until dropped (or [`Timer::end`]); `None`
/// when timing is off.
#[must_use]
pub fn start(what: &str) -> Option<(Pass, Timer)> {
    if !on() {
        return None;
    }
    let pass = Pass::enter(what);
    Some((pass, Timer::begin()))
}

/// A running pass: the innermost of the thread's stack when it began.
pub struct Timer {
    row: usize,
    at: Instant,
}

impl Timer {
    fn begin() -> Self {
        let path = crate::PASSES.with(|p| p.borrow().clone());
        let row = {
            let mut rows = ROWS.lock().unwrap_or_else(PoisonError::into_inner);
            rows.iter().position(|r| r.path == path).unwrap_or_else(|| {
                rows.push(Row {
                    path,
                    wall: Duration::ZERO,
                    calls: 0,
                    rss: None,
                });
                rows.len() - 1
            })
        };
        Self {
            row,
            at: Instant::now(),
        }
    }
}

impl Drop for Timer {
    fn drop(&mut self) {
        let wall = self.at.elapsed();
        let rss = peak_rss();
        // Gone when the table was printed meanwhile (an exit while
        // another thread was in a pass).
        if let Some(r) = ROWS
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get_mut(self.row)
        {
            r.wall += wall;
            r.calls += 1;
            r.rss = rss.or(r.rss);
        }
    }
}

/// The passes of the calling thread, for a worker to [`adopt`].
#[must_use]
pub fn passes() -> Vec<String> {
    crate::PASSES.with(|p| p.borrow().clone())
}

/// Start a worker thread's pass stack as `passes` (its parent's).
pub fn adopt(passes: Vec<String>) {
    crate::PASSES.with(|p| *p.borrow_mut() = passes);
}

/// The table of the passes timed so far, emptying it; `None` when none
/// were.
#[must_use]
pub fn report() -> Option<String> {
    let rows = std::mem::take(&mut *ROWS.lock().unwrap_or_else(PoisonError::into_inner));
    if rows.is_empty() {
        return None;
    }
    let mib = |b: Option<u64>| {
        b.map_or_else(
            || "-".to_owned(),
            |b| format!("{:.1}", b as f64 / f64::from(1 << 20)),
        )
    };
    let mut out = format!(
        "time: {:>10} {:>8} {:>7}  pass\n",
        "wall ms", "rss MiB", "calls"
    );
    for r in &rows {
        let depth = r.path.len().saturating_sub(1);
        let name = r.path.last().map_or("", String::as_str);
        let _ = writeln!(
            out,
            "time: {:>10.1} {:>8} {:>7}  {:depth$}{name}",
            r.wall.as_secs_f64() * 1e3,
            mib(r.rss),
            r.calls,
            "",
            depth = depth * 2,
        );
    }
    if let Some(s) = START.get() {
        let _ = writeln!(
            out,
            "time: {:>10.1} {:>8} {:>7}  total",
            s.elapsed().as_secs_f64() * 1e3,
            mib(peak_rss()),
            ""
        );
    }
    Some(out)
}

/// The process's peak resident set size in bytes, where cheaply known.
#[must_use]
pub fn peak_rss() -> Option<u64> {
    #[cfg(all(unix, target_pointer_width = "64"))]
    {
        unsafe extern "C" {
            fn getrusage(who: i32, usage: *mut [u64; 18]) -> i32;
        }
        // `struct rusage`: two `timeval`s (16 bytes each here), then
        // `ru_maxrss`.
        let mut u = [0u64; 18];
        // SAFETY: RUSAGE_SELF (0) into a buffer the size of `rusage`.
        if unsafe { getrusage(0, &raw mut u) } != 0 {
            return None;
        }
        let unit = if cfg!(target_vendor = "apple") {
            1
        } else {
            1024
        };
        Some(u[4] * unit)
    }
    #[cfg(windows)]
    {
        #[repr(C)]
        #[derive(Default)]
        struct Counters {
            cb: u32,
            page_faults: u32,
            peak_working_set: usize,
            rest: [usize; 7],
        }
        unsafe extern "system" {
            fn GetCurrentProcess() -> *mut std::ffi::c_void;
            fn K32GetProcessMemoryInfo(
                process: *mut std::ffi::c_void,
                counters: *mut Counters,
                cb: u32,
            ) -> i32;
        }
        let mut c = Counters {
            cb: size_of::<Counters>() as u32,
            ..Counters::default()
        };
        // SAFETY: the pseudo-handle of this process and a sized buffer.
        if unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &raw mut c, c.cb) } == 0 {
            return None;
        }
        Some(c.peak_working_set as u64)
    }
    #[cfg(not(any(all(unix, target_pointer_width = "64"), windows)))]
    {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nested_rows_indent() {
        enable();
        time("outer", || {
            time("inner", || ());
            time("inner", || ());
        });
        let t = report().unwrap();
        let outer = t.lines().find(|l| l.ends_with("  outer")).unwrap();
        let inner = t.lines().find(|l| l.ends_with("    inner")).unwrap();
        assert!(outer.contains("       1  "), "{t}");
        assert!(inner.contains("       2  "), "{t}");
        assert!(t.lines().last().unwrap().ends_with("total"), "{t}");
        if cfg!(any(all(unix, target_pointer_width = "64"), windows)) {
            assert!(peak_rss().is_some_and(|b| b > 0));
        }
    }
}
