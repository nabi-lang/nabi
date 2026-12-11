//! The terminal behind `std::terminal`: its size and raw mode.
//!
//! Raw mode is one process-wide state with a count: the first
//! `nabi_term_raw(1)` saves the terminal's settings (termios of fd 0;
//! Windows: the console modes of stdin and stdout) and switches, the last
//! `nabi_term_raw(0)` puts them back. Exit (a panic too) and a
//! termination signal the program does not handle put them back as well,
//! so a shell is never left without echo. Results are 0 or `-errno`.

use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicBool, Ordering};
use nabir_common::sys;
#[cfg(windows)]
use nabir_common::win;

/// The saved settings, written under `LOCK` before `RAW` is set.
struct Saved(UnsafeCell<State>);

// SAFETY: written only under `LOCK` while `RAW` is clear; read after
// `RAW` is seen set (Acquire).
unsafe impl Sync for Saved {}

static LOCK: sys::Lock = sys::Lock::new();
/// Guards alive (under `LOCK`).
static DEPTH: Depth = Depth(UnsafeCell::new(0));
/// The terminal is raw: `SAVED` holds what to put back.
static RAW: AtomicBool = AtomicBool::new(false);
/// `restore_at_exit` is registered.
static AT_EXIT: AtomicBool = AtomicBool::new(false);

struct Depth(UnsafeCell<u32>);

// SAFETY: only touched under `LOCK`.
unsafe impl Sync for Depth {}

/// Put the saved settings back if the terminal is raw; never parks or
/// locks, so a signal handler may call it.
pub fn restore_in_signal() {
    if RAW.swap(false, Ordering::AcqRel) {
        // SAFETY: `RAW` was set, so `SAVED` is complete.
        unsafe { put_back(&*SAVED.0.get()) };
    }
}

extern "C" fn restore_at_exit() {
    restore_in_signal();
}

/// Raw mode on (`on != 0`) or off, counted: 0 or `-errno` (not a
/// terminal: `-ENOTTY`, Windows `-ERROR_INVALID_HANDLE`).
#[unsafe(no_mangle)]
pub extern "C" fn nabi_term_raw(on: i32) -> i32 {
    LOCK.lock();
    // SAFETY: under `LOCK`.
    let depth = unsafe { &mut *DEPTH.0.get() };
    let mut r = 0;
    if on == 0 {
        *depth = depth.saturating_sub(1);
        if *depth == 0 {
            restore_in_signal();
        }
    } else if *depth > 0 {
        *depth += 1;
    } else {
        // SAFETY: under `LOCK` with `RAW` clear: nobody reads `SAVED`.
        r = unsafe { enter(&mut *SAVED.0.get()) };
        if r == 0 {
            *depth = 1;
            RAW.store(true, Ordering::Release);
            if !AT_EXIT.swap(true, Ordering::Relaxed) {
                sys::atexit(restore_at_exit);
                crate::os::flush_on_kill();
            }
        }
    }
    LOCK.unlock();
    r
}

/// The size of the terminal on stdout, else stderr, else stdin, as
/// `rows << 16 | columns`; `-errno` when none is a terminal (or one
/// reports no size).
#[unsafe(no_mangle)]
pub extern "C" fn nabi_term_size() -> i64 {
    let mut r = -i64::from(NOT_TERMINAL);
    for fd in [1, 2, 0] {
        r = size(fd);
        if r >= 0 {
            break;
        }
    }
    r
}

#[cfg(unix)]
type State = libc::termios;

#[cfg(unix)]
// SAFETY: an all-zero `termios` is plain data.
static SAVED: Saved = Saved(UnsafeCell::new(unsafe { core::mem::zeroed() }));

#[cfg(unix)]
const NOT_TERMINAL: i32 = libc::ENOTTY;

/// Save fd 0's termios into `saved`, then make it raw: no echo, no line
/// editing, no signal or flow-control keys, 8-bit bytes, one byte per
/// read. Output processing stays on: `\n` still starts a new line.
/// `TCSANOW` keeps input typed ahead.
///
/// # Safety
/// Nobody else may touch `saved`.
#[cfg(unix)]
unsafe fn enter(saved: &mut State) -> i32 {
    // SAFETY: valid out-pointer.
    if unsafe { libc::tcgetattr(0, saved) } < 0 {
        return -crate::os::errno();
    }
    let mut t = *saved;
    t.c_iflag &= !(libc::IGNBRK
        | libc::BRKINT
        | libc::PARMRK
        | libc::ISTRIP
        | libc::INLCR
        | libc::IGNCR
        | libc::ICRNL
        | libc::IXON);
    t.c_lflag &= !(libc::ECHO | libc::ECHONL | libc::ICANON | libc::ISIG | libc::IEXTEN);
    t.c_cflag &= !(libc::CSIZE | libc::PARENB);
    t.c_cflag |= libc::CS8;
    t.c_cc[libc::VMIN] = 1;
    t.c_cc[libc::VTIME] = 0;
    // SAFETY: a `termios` `tcgetattr` filled in.
    if unsafe { libc::tcsetattr(0, libc::TCSANOW, &raw const t) } < 0 {
        return -crate::os::errno();
    }
    0
}

/// # Safety
/// `saved` must be what `enter` saved.
#[cfg(unix)]
unsafe fn put_back(saved: &State) {
    // SAFETY: caller contract; `tcsetattr` is async-signal-safe.
    unsafe { libc::tcsetattr(0, libc::TCSANOW, saved) };
}

#[cfg(unix)]
fn size(fd: i32) -> i64 {
    // SAFETY: an all-zero `winsize` is plain data.
    let mut ws: libc::winsize = unsafe { core::mem::zeroed() };
    // SAFETY: `TIOCGWINSZ` fills a `winsize`.
    if unsafe { libc::ioctl(fd, libc::TIOCGWINSZ, &raw mut ws) } < 0 {
        return -i64::from(crate::os::errno());
    }
    if ws.ws_col == 0 || ws.ws_row == 0 {
        return -i64::from(libc::ENOTTY);
    }
    (i64::from(ws.ws_row) << 16) | i64::from(ws.ws_col)
}

/// The console handles and modes to put back: stdin, then stdout (a
/// null handle: stdout is not a console).
#[cfg(windows)]
type State = [(win::HANDLE, win::DWORD); 2];

#[cfg(windows)]
static SAVED: Saved = Saved(UnsafeCell::new([(0, 0); 2]));

#[cfg(windows)]
const NOT_TERMINAL: i32 = win::ERROR_INVALID_HANDLE;

/// Save the console modes into `saved`, then make the input raw: no line
/// editing, echo or Ctrl-C processing, keys as VT sequences
/// (`ENABLE_VIRTUAL_TERMINAL_INPUT`); stdout, if a console, interprets
/// VT sequences.
///
/// # Safety
/// Nobody else may touch `saved`.
#[cfg(windows)]
unsafe fn enter(saved: &mut State) -> i32 {
    let input = sys::handle(0);
    let mut m = 0;
    // SAFETY: any handle value is accepted; valid out-pointer.
    if unsafe { win::GetConsoleMode(input, &raw mut m) } == 0 {
        return -crate::os::errno();
    }
    let raw =
        (m & !(win::ENABLE_PROCESSED_INPUT | win::ENABLE_LINE_INPUT | win::ENABLE_ECHO_INPUT))
            | win::ENABLE_VIRTUAL_TERMINAL_INPUT;
    // SAFETY: a console handle.
    if unsafe { win::SetConsoleMode(input, raw) } == 0 {
        return -crate::os::errno();
    }
    saved[0] = (input, m);
    saved[1] = (0, 0);
    let output = sys::handle(1);
    let mut o = 0;
    // SAFETY: as above.
    if unsafe { win::GetConsoleMode(output, &raw mut o) } != 0
        // SAFETY: a console handle.
        && unsafe {
            win::SetConsoleMode(output, o | win::ENABLE_VIRTUAL_TERMINAL_PROCESSING)
        } != 0
    {
        saved[1] = (output, o);
    }
    0
}

/// # Safety
/// `saved` must be what `enter` saved.
#[cfg(windows)]
unsafe fn put_back(saved: &State) {
    for &(h, m) in saved {
        if h != 0 {
            // SAFETY: a console handle `GetConsoleMode` accepted.
            unsafe { win::SetConsoleMode(h, m) };
        }
    }
}

#[cfg(windows)]
fn size(fd: i32) -> i64 {
    // SAFETY: an all-zero structure is plain data.
    let mut info: win::CONSOLE_SCREEN_BUFFER_INFO = unsafe { core::mem::zeroed() };
    // SAFETY: valid out-pointer; any handle value is accepted.
    if unsafe { win::GetConsoleScreenBufferInfo(sys::handle(fd), &raw mut info) } == 0 {
        return -i64::from(crate::os::errno());
    }
    let w = &info.srWindow;
    let cols = i64::from(w.Right) - i64::from(w.Left) + 1;
    let rows = i64::from(w.Bottom) - i64::from(w.Top) + 1;
    if cols <= 0 || rows <= 0 {
        return -i64::from(NOT_TERMINAL);
    }
    (rows << 16) | cols
}

// WASI, the browser: no terminal to ask or switch.

#[cfg(not(any(unix, windows)))]
type State = ();

#[cfg(not(any(unix, windows)))]
static SAVED: Saved = Saved(UnsafeCell::new(()));

#[cfg(not(any(unix, windows)))]
const NOT_TERMINAL: i32 = libc::ENOSYS;

#[cfg(not(any(unix, windows)))]
const unsafe fn enter(_saved: &mut State) -> i32 {
    -NOT_TERMINAL
}

#[cfg(not(any(unix, windows)))]
#[allow(clippy::trivially_copy_pass_by_ref)] // as on the other targets
const unsafe fn put_back(_saved: &State) {}

#[cfg(not(any(unix, windows)))]
const fn size(_fd: i32) -> i64 {
    -(NOT_TERMINAL as i64)
}
