//! The standard streams. Everything nabi writes to fd 1 goes through one
//! runtime buffer behind one lock, flushed when full, at a newline on a
//! terminal, by `nabi_stdio_flush`, at `exit`, before a stack-overflow
//! abort and when a termination signal the program does not handle ends
//! it (`os::flush_on_kill`). Stderr is unbuffered: one `writev` per
//! call, so a line never interleaves with another thread's. Stdin is one
//! shared read buffer.
//!
//! A thread that has to wait (for a lock or a syscall) does so parked
//! (`os::native`), so a collection never waits on it; the lock holder
//! only blocks parked. Results are 0 / a count, or `-errno`.

use crate::os::native;
use crate::str::NabiStr;
use core::cell::UnsafeCell;
use core::ptr;
use core::sync::atomic::{AtomicBool, AtomicI32, AtomicPtr, Ordering};
use nabir_common::header::HEADER_SIZE;
#[cfg(target_os = "none")]
use nabir_common::sys::libc;
use nabir_common::{sys, write_all};

const CAP: usize = 8192;

#[cfg(any(unix, target_family = "wasm", target_os = "none"))]
const BAD_FD: i32 = libc::EBADF;
#[cfg(windows)]
const BAD_FD: i32 = nabir_common::win::ERROR_INVALID_HANDLE;

struct Buf {
    lock: sys::Lock,
    data: UnsafeCell<[u8; CAP]>,
    /// stdout: bytes held; stdin: `[pos, end)` of unread bytes.
    pos: UnsafeCell<usize>,
    end: UnsafeCell<usize>,
}

// SAFETY: every field but `lock` is touched only with `lock` held.
unsafe impl Sync for Buf {}

impl Buf {
    const fn new() -> Self {
        Self {
            lock: sys::Lock::new(),
            data: UnsafeCell::new([0; CAP]),
            pos: UnsafeCell::new(0),
            end: UnsafeCell::new(0),
        }
    }

    /// Take the lock, parked if it is contended.
    fn lock(&self) -> Guard<'_> {
        if !self.lock.try_lock() {
            native(|| self.lock.lock());
        }
        Guard(self)
    }

    /// Take the lock without parking (no mutator needed).
    fn lock_raw(&self) -> Guard<'_> {
        self.lock.lock();
        Guard(self)
    }
}

struct Guard<'a>(&'a Buf);

impl Drop for Guard<'_> {
    fn drop(&mut self) {
        self.0.lock.unlock();
    }
}

impl Guard<'_> {
    #[allow(clippy::mut_from_ref)] // exclusive while the lock is held
    fn parts(&self) -> (&mut [u8; CAP], &mut usize, &mut usize) {
        // SAFETY: the lock is held, so nobody else touches these.
        unsafe {
            (
                &mut *self.0.data.get(),
                &mut *self.0.pos.get(),
                &mut *self.0.end.get(),
            )
        }
    }
}

static OUT: Buf = Buf::new();
static IN: Buf = Buf::new();
/// `flush_at_exit` is registered: set under `OUT`'s lock before the
/// first byte is buffered.
static AT_EXIT: AtomicBool = AtomicBool::new(false);
/// `flush_at_exit` ran (set under `OUT`'s lock): nothing flushes the
/// buffer again, so each later write goes out at once.
static FLUSHED: AtomicBool = AtomicBool::new(false);
/// `isatty(1)`: -1 unknown, then 0 / 1.
static TTY: AtomicI32 = AtomicI32::new(-1);
/// The last byte written to stdout was not `\n` (and no stdin read
/// came after it).
static MID_LINE: AtomicBool = AtomicBool::new(false);

fn tty() -> bool {
    let t = TTY.load(Ordering::Relaxed);
    if t >= 0 {
        return t != 0;
    }
    let t = sys::is_terminal(1);
    TTY.store(i32::from(t), Ordering::Relaxed);
    t
}

/// Write out the held bytes (lock held). They are dropped on failure,
/// so one bad write does not repeat.
fn drain(held: &[u8], len: &mut usize, parked: bool) -> i32 {
    if *len == 0 {
        return 0;
    }
    let r = if parked {
        native(|| write_all(1, &[&held[..*len]])).0
    } else {
        write_all(1, &[&held[..*len]])
    };
    *len = 0;
    r
}

extern "C" fn flush_at_exit() {
    let g = OUT.lock_raw();
    let (data, len, _) = g.parts();
    drain(data, len, false);
    FLUSHED.store(true, Ordering::Relaxed);
}

/// `parts` to stdout through the buffer.
#[optimize(size)]
fn out(parts: &[&[u8]]) -> i32 {
    let g = OUT.lock();
    if !AT_EXIT.load(Ordering::Relaxed) {
        sys::atexit(flush_at_exit);
        crate::os::flush_on_kill();
        AT_EXIT.store(true, Ordering::Relaxed);
    }
    let (data, len, _) = g.parts();
    let mut r = 0;
    let mut newline = false;
    for p in parts {
        if p.len() > CAP - *len {
            r = r.min(drain(data, len, true));
        }
        if p.len() >= CAP {
            r = r.min(native(|| write_all(1, &[p])).0);
        } else {
            data[*len..*len + p.len()].copy_from_slice(p);
            *len += p.len();
            newline |= p.contains(&b'\n');
        }
    }
    if let Some(last) = parts.iter().rev().find_map(|p| p.last()) {
        MID_LINE.store(*last != b'\n', Ordering::Relaxed);
    }
    if FLUSHED.load(Ordering::Relaxed) || newline && tty() {
        r = r.min(drain(data, len, true));
    }
    r
}

/// End stdout's line if the last write left it open: a REPL cell's
/// value does not follow its `print("a")` on the same line.
#[allow(dead_code)] // only the REPL host calls it
pub fn end_line() {
    if MID_LINE.load(Ordering::Relaxed) {
        out(&[b"\n"]);
    }
}

/// `parts` to fd 1 or 2.
pub fn write(fd: i32, parts: &[&[u8]]) -> i32 {
    match fd {
        1 => out(parts),
        2 => native(|| write_all(2, parts)).0,
        _ => -BAD_FD,
    }
}

/// Flush stdout from a signal handler (or a console control handler)
/// before the process ends: never parked, and never waiting long for a
/// lock holder, which may be the interrupted thread itself or stuck in
/// a write.
#[cfg(not(any(target_family = "wasm", target_os = "none")))]
pub fn flush_in_signal() {
    for _ in 0..100 {
        if OUT.lock.try_lock() {
            let g = Guard(&OUT);
            let (data, len, _) = g.parts();
            drain(data, len, false);
            return;
        }
        nap();
    }
}

/// A millisecond's wait a signal handler may make.
#[cfg(unix)]
fn nap() {
    // Zeroed, then set: some targets' `timespec` has private padding.
    // SAFETY: an all-zero `timespec` is valid.
    let mut ts: libc::timespec = unsafe { core::mem::zeroed() };
    ts.tv_nsec = 1_000_000;
    // SAFETY: `nanosleep` is async-signal-safe; `ts` is valid.
    unsafe { libc::nanosleep(&raw const ts, ptr::null_mut()) };
}

#[cfg(windows)]
fn nap() {
    // SAFETY: plain call.
    unsafe { nabir_common::win::Sleep(1) };
}

/// `s` (then `\n` if `newline != 0`) to fd 1 or 2: 0 or `-errno`.
#[unsafe(no_mangle)]
pub extern "C" fn nabi_stdio_write(fd: i32, s: NabiStr, newline: i32) -> i32 {
    let nl: &[u8] = if newline != 0 { b"\n" } else { b"" };
    write(fd, &[s.bytes(), nl])
}

/// `len` bytes of the `GcBuf<u8>` `buf` from `off` to fd 1 or 2.
///
/// # Safety
/// `buf` must be a live `GcBuf<u8>` with at least `off + len` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nabi_stdio_write_buf(
    fd: i32,
    buf: *mut u8,
    off: usize,
    len: usize,
) -> i32 {
    // SAFETY: caller contract; the caller roots `buf`, so it stays put.
    write(
        fd,
        &[unsafe { core::slice::from_raw_parts(buf.add(HEADER_SIZE + off), len) }],
    )
}

/// Whether `fd` is a terminal (on Windows a console): 1 or 0.
#[unsafe(no_mangle)]
pub extern "C" fn nabi_is_terminal(fd: i32) -> i32 {
    i32::from(sys::is_terminal(fd))
}

/// Write out the stdout buffer: 0 or `-errno`.
#[unsafe(no_mangle)]
pub extern "C" fn nabi_stdio_flush() -> i32 {
    let g = OUT.lock();
    let (data, len, _) = g.parts();
    drain(data, len, true)
}

/// Flush stdout at each newline, as on a terminal: the REPL session
/// host's cells show their output as they write it.
#[unsafe(no_mangle)]
pub extern "C" fn nabi_stdio_line_buffered() {
    TTY.store(1, Ordering::Relaxed);
}

/// What reads stdin in place of fd 0 (null: none).
static IN_HOOK: AtomicPtr<()> = AtomicPtr::new(ptr::null_mut());

/// Read stdin through `hook` (null: fd 0 again). The REPL session host
/// asks nabic for a cell's input this way. The hook fills `len` bytes at
/// most and returns the count (0 at the end of input) or `-errno`;
/// stdout is flushed before each call.
#[unsafe(no_mangle)]
pub extern "C" fn nabi_set_stdin_hook(hook: Option<extern "C" fn(*mut u8, usize) -> isize>) {
    IN_HOOK.store(
        hook.map_or(ptr::null_mut(), |h| h as *mut ()),
        Ordering::Release,
    );
}

/// One read of stdin, parked. A prompt before it counts as ended: the
/// terminal echoes the line typed after it.
pub fn read0(dst: *mut u8, len: usize) -> isize {
    MID_LINE.store(false, Ordering::Relaxed);
    let h = IN_HOOK.load(Ordering::Acquire);
    if h.is_null() {
        // SAFETY: caller passes a writable region of `len` bytes.
        return native(|| unsafe { sys::read_stdin(dst, len) }).0;
    }
    // SAFETY: only `nabi_set_stdin_hook` stores, a function of this type.
    let hook =
        unsafe { core::mem::transmute::<*mut (), extern "C" fn(*mut u8, usize) -> isize>(h) };
    nabi_stdio_flush();
    native(|| hook(dst, len)).0
}

/// Up to `len` bytes of stdin into the `GcBuf<u8>` `buf` at `off`,
/// stopping after the first `delim` byte (`delim < 0`: no stop). The
/// count (0 at the end of input) or `-errno`.
///
/// # Safety
/// `buf` must be a live `GcBuf<u8>` with at least `off + len` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nabi_stdin_read(
    buf: *mut u8,
    off: usize,
    len: usize,
    delim: i32,
) -> isize {
    // SAFETY: caller contract.
    let dst = unsafe { buf.add(HEADER_SIZE + off) };
    if len == 0 {
        return 0;
    }
    let g = IN.lock();
    let (data, pos, end) = g.parts();
    if *pos == *end {
        if delim < 0 && len >= CAP {
            return read0(dst, len);
        }
        let n = read0(data.as_mut_ptr(), CAP);
        if n <= 0 {
            return n;
        }
        (*pos, *end) = (0, n as usize);
    }
    // SAFETY: caller contract.
    unsafe { take(&g, dst, len, delim) }
}

/// Up to `len` held bytes into `dst`, stopping after `delim` (lock held,
/// something held).
///
/// # Safety
/// `dst` must be writable for `len` bytes.
unsafe fn take(g: &Guard<'_>, dst: *mut u8, len: usize, delim: i32) -> isize {
    let (data, pos, end) = g.parts();
    let avail = &data[*pos..*end];
    let mut n = avail.len().min(len);
    if let Some(i) = avail[..n].iter().position(|&b| i32::from(b) == delim) {
        n = i + 1;
    }
    // SAFETY: `dst` has room for `len >= n` bytes; distinct objects.
    unsafe { ptr::copy_nonoverlapping(avail.as_ptr(), dst, n) };
    *pos += n;
    n as isize
}

// Async stdio. The event loop waits for a pipe, socket or terminal
// (`nabi_stdio_mode` 1): a read is made only once `poll` says it will
// not block. Anything else (a regular file, `/dev/null`, a Windows
// console or pipe, a stdin hook) waits on the blocking lane
// (`nabi_stdin_fill`), whose bytes land in the shared buffer, so a read
// cancelled meanwhile loses nothing. fd 0 never becomes non-blocking:
// the flag would be shared with every process on the same terminal.

/// `-errno` of a stdin read that would wait for input.
#[cfg(any(unix, target_family = "wasm", target_os = "none"))]
const WOULD_BLOCK: i32 = libc::EAGAIN;
#[cfg(windows)]
const WOULD_BLOCK: i32 = nabir_common::win::WSAEWOULDBLOCK;

/// `-errno` of a stdin read that would wait for another reader (on
/// Windows, where every wait is on the blocking lane, `WOULD_BLOCK`).
#[cfg(any(unix, target_family = "wasm", target_os = "none"))]
const BUSY: i32 = libc::EBUSY;
#[cfg(windows)]
const BUSY: i32 = WOULD_BLOCK;

/// `nabi_stdio_mode` of fds 0-2 once known: -1 unknown, else 0 / 1.
static MODE: [AtomicI32; 3] = [const { AtomicI32::new(-1) }; 3];

/// How async stdio waits for `fd` (0-2): 1 on the event loop, 0 on the
/// blocking lane.
#[unsafe(no_mangle)]
pub extern "C" fn nabi_stdio_mode(fd: i32) -> i32 {
    if fd == 0 && !IN_HOOK.load(Ordering::Acquire).is_null() {
        return 0;
    }
    let Some(m) = usize::try_from(fd).ok().and_then(|i| MODE.get(i)) else {
        return 0;
    };
    let k = m.load(Ordering::Relaxed);
    if k >= 0 {
        return k;
    }
    let k = i32::from(pollable(fd));
    m.store(k, Ordering::Relaxed);
    k
}

/// Whether the poller takes `fd` and `poll` reports on it: a pipe, a
/// socket or a terminal. Not a regular file (always ready), nor a device
/// epoll refuses (`/dev/null`) or macOS `poll` does (`/dev/tty`).
#[cfg(unix)]
fn pollable(fd: i32) -> bool {
    // SAFETY: an all-zero `stat` is a valid out-buffer.
    let mut st: libc::stat = unsafe { core::mem::zeroed() };
    // SAFETY: valid out-pointer.
    if unsafe { libc::fstat(fd, &raw mut st) } < 0 {
        return false;
    }
    let t = st.st_mode & libc::S_IFMT;
    if t != libc::S_IFIFO && t != libc::S_IFSOCK && t != libc::S_IFCHR {
        return false;
    }
    let mut p = libc::pollfd {
        fd,
        events: libc::POLLIN,
        revents: 0,
    };
    // SAFETY: one valid pollfd.
    if unsafe { libc::poll(&raw mut p, 1, 0) } < 0 || p.revents & libc::POLLNVAL != 0 {
        return false;
    }
    crate::net::nabi_io_watch(fd, 3) == 0
}

#[cfg(not(unix))]
const fn pollable(_fd: i32) -> bool {
    false
}

/// Whether a read of fd 0 would not block now (input, its end, or an
/// error to report).
#[cfg(unix)]
fn stdin_ready() -> bool {
    let mut p = libc::pollfd {
        fd: 0,
        events: libc::POLLIN,
        revents: 0,
    };
    // SAFETY: one valid pollfd.
    unsafe { libc::poll(&raw mut p, 1, 0) > 0 }
}

#[cfg(not(unix))]
const fn stdin_ready() -> bool {
    false
}

/// `nabi_stdin_read` that never waits: the held bytes, else one read of
/// fd 0 when it is ready (`nabi_stdio_mode(0) == 1` only), else
/// `-WOULD_BLOCK`; `-BUSY` while another read holds the buffer.
///
/// # Safety
/// `buf` must be a live `GcBuf<u8>` with at least `off + len` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nabi_stdin_try_read(
    buf: *mut u8,
    off: usize,
    len: usize,
    delim: i32,
) -> isize {
    if len == 0 {
        return 0;
    }
    if !IN.lock.try_lock() {
        return -(BUSY as isize);
    }
    let g = Guard(&IN);
    let (data, pos, end) = g.parts();
    if *pos == *end {
        if nabi_stdio_mode(0) == 0 || !stdin_ready() {
            return -(WOULD_BLOCK as isize);
        }
        let n = read0(data.as_mut_ptr(), CAP);
        if n <= 0 {
            return n;
        }
        (*pos, *end) = (0, n as usize);
    }
    // SAFETY: caller contract.
    unsafe { take(&g, buf.add(HEADER_SIZE + off), len, delim) }
}

/// Wait (parked) until the stdin buffer holds bytes: their count, 0 at
/// the end of input, or `-errno`. For the blocking lane.
#[unsafe(no_mangle)]
pub extern "C" fn nabi_stdin_fill() -> isize {
    let g = IN.lock();
    let (data, pos, end) = g.parts();
    if *pos < *end {
        return (*end - *pos) as isize;
    }
    let n = read0(data.as_mut_ptr(), CAP);
    if n > 0 {
        (*pos, *end) = (0, n as usize);
    }
    n
}
