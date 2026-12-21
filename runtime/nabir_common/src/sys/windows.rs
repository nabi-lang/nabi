//! OS primitives shared by the runtime crates: Windows (`x86_64` /
//! `aarch64` `pc-windows-msvc`, Windows 10 1803+).
//!
//! fds 0 / 1 / 2 stand for the standard handles; any other "fd" the
//! runtime hands out is a kernel handle value (a multiple of 4, so the
//! two never collide; handles fit in 32 bits by design), or a socket
//! with bit 0 set.
//!
//! Text crossing the API is WTF-8 on the nabi side (UTF-8, plus
//! encoded lone surrogates) and UTF-16 on the Windows side.

// `static` primitives: `const fn new` is the constructor.
#![allow(clippy::new_without_default)]

pub use crate::wtf8::*;

use crate::win::{self, BOOL, DWORD, HANDLE};
use core::cell::UnsafeCell;
use core::ffi::c_void;
use core::ptr;
use core::sync::atomic::{AtomicBool, AtomicI64, AtomicPtr, AtomicU32, AtomicU64, Ordering};

/// The calling thread's last Win32 error.
pub fn errno() -> i32 {
    // SAFETY: no preconditions.
    unsafe { win::GetLastError() as i32 }
}

/// The handle behind runtime fd `fd`.
pub fn handle(fd: i32) -> HANDLE {
    let std = match fd {
        0 => win::STD_INPUT_HANDLE,
        1 => win::STD_OUTPUT_HANDLE,
        2 => win::STD_ERROR_HANDLE,
        _ => return fd as HANDLE,
    };
    // SAFETY: no preconditions.
    unsafe { win::GetStdHandle(std) }
}

/// Whether `h` is a console (text must go through `*ConsoleW`).
pub fn is_console(h: HANDLE) -> bool {
    let mut mode = 0;
    // SAFETY: valid out-pointer; any handle value is accepted.
    unsafe { win::GetConsoleMode(h, &raw mut mode) != 0 }
}

/// Whether `fd` is a terminal.
pub fn is_terminal(fd: i32) -> bool {
    is_console(handle(fd))
}

/// `WriteFile` all of `bytes` to `h`: 0 or `-error`.
pub fn write_handle(h: HANDLE, mut bytes: &[u8]) -> i32 {
    while !bytes.is_empty() {
        let n = bytes.len().min(1 << 30) as DWORD;
        let mut done = 0;
        // SAFETY: `bytes` is readable for `n` bytes.
        if unsafe { win::WriteFile(h, bytes.as_ptr().cast(), n, &raw mut done, ptr::null_mut()) }
            == 0
        {
            return -errno();
        }
        bytes = &bytes[done as usize..];
    }
    0
}

/// The incomplete UTF-8 sequence the last console write to fd 1 / 2
/// ended with, finished by the next one: its length, then its bytes.
static CARRY: [AtomicU32; 2] = [AtomicU32::new(0), AtomicU32::new(0)];

fn carry(to: &AtomicU32, tail: &[u8]) {
    let mut v = [0u8; 4];
    v[0] = tail.len() as u8;
    v[1..=tail.len()].copy_from_slice(tail);
    to.store(u32::from_le_bytes(v), Ordering::Relaxed);
}

/// UTF-8 `bytes` to the console `h` as UTF-16 (invalid sequences show
/// as U+FFFD). With `held`, a character split across two writes is
/// written whole by the second.
fn write_console(h: HANDLE, mut bytes: &[u8], held: Option<&AtomicU32>) -> i32 {
    let mut buf = [0u16; 1024];
    let mut n = 0;
    if let Some(held) = held {
        let was = held.swap(0, Ordering::Relaxed).to_le_bytes();
        let k = usize::from(was[0]);
        if k > 0 {
            let mut head = [0u8; 7];
            let more = bytes.len().min(4);
            head[..k].copy_from_slice(&was[1..=k]);
            head[k..k + more].copy_from_slice(&bytes[..more]);
            let head = &head[..k + more];
            if incomplete_tail(head) == head.len() {
                carry(held, head);
                return 0;
            }
            let mut d = Decoder { s: head, i: 0 };
            n = d.next().map_or(0, |c| encode_utf16(c, &mut buf));
            bytes = &bytes[d.i - k..];
        }
        let cut = bytes.len() - incomplete_tail(bytes);
        carry(held, &bytes[cut..]);
        bytes = &bytes[..cut];
    }
    let mut d = Decoder { s: bytes, i: 0 };
    loop {
        while n + 2 <= buf.len() {
            let Some(c) = d.next() else { break };
            n += encode_utf16(c, &mut buf[n..]);
        }
        if n == 0 {
            return 0;
        }
        let mut at = 0;
        while at < n {
            let mut done = 0;
            // SAFETY: `buf[at..n]` is initialized.
            let ok = unsafe {
                win::WriteConsoleW(
                    h,
                    buf[at..].as_ptr(),
                    (n - at) as DWORD,
                    &raw mut done,
                    ptr::null_mut(),
                )
            };
            if ok == 0 {
                return -errno();
            }
            at += done as usize;
        }
        n = 0;
    }
}

/// Write `parts` to `fd` back to back: 0 or `-error`.
pub fn write_all(fd: i32, parts: &[&[u8]]) -> i32 {
    let h = handle(fd);
    let console = is_console(h);
    let held = match fd {
        1 | 2 => Some(&CARRY[fd as usize - 1]),
        _ => None,
    };
    for p in parts {
        let r = if console {
            write_console(h, p, held)
        } else {
            write_handle(h, p)
        };
        if r < 0 {
            return r;
        }
    }
    0
}

/// One read of stdin into `dst` (`len` bytes): the count (0 at the
/// end) or `-error`.
///
/// A console reads UTF-16 and hands out UTF-8; in line mode a line
/// starting with Ctrl-Z ends the input (raw mode reads it as byte 26).
///
/// # Safety
/// `dst` must be writable for `len` bytes.
pub unsafe fn read_stdin(dst: *mut u8, len: usize) -> isize {
    let h = handle(0);
    if !is_console(h) {
        let mut n = 0;
        let want = len.min(1 << 30) as DWORD;
        // SAFETY: caller contract.
        if unsafe { win::ReadFile(h, dst.cast(), want, &raw mut n, ptr::null_mut()) } == 0 {
            let e = errno();
            return if e == win::ERROR_BROKEN_PIPE {
                0
            } else {
                -(e as isize)
            };
        }
        return n as isize;
    }
    // Each UTF-16 unit becomes at most 3 bytes.
    let mut wide = [0u16; 2048];
    let want = (len / 3).clamp(1, wide.len());
    let mut n = 0;
    // SAFETY: `wide` is writable for `want` units.
    let ok = unsafe {
        win::ReadConsoleW(
            h,
            wide.as_mut_ptr(),
            want as DWORD,
            &raw mut n,
            ptr::null_mut(),
        )
    };
    if ok == 0 {
        return -(errno() as isize);
    }
    let wide = &wide[..n as usize];
    if wide.first() == Some(&0x1A) {
        let mut mode = 0;
        // SAFETY: a console handle; valid out-pointer.
        if unsafe { win::GetConsoleMode(h, &raw mut mode) } == 0
            || mode & win::ENABLE_LINE_INPUT != 0
        {
            return 0;
        }
    }
    let mut out = 0;
    for c in (Utf16 { s: wide, i: 0 }) {
        let mut b = [0u8; 4];
        let k = encode_wtf8(c, &mut b);
        if out + k > len {
            break;
        }
        // SAFETY: `out + k <= len`.
        unsafe { ptr::copy_nonoverlapping(b.as_ptr(), dst.add(out), k) };
        out += k;
    }
    out as isize
}

/// Run `f` at `exit`.
pub fn atexit(f: extern "C" fn()) {
    // SAFETY: registers a plain `extern "C"` function with the UCRT.
    unsafe { win::crt_atexit(f) };
}

/// A mutex usable from a `static` (an SRW lock).
pub struct Lock(UnsafeCell<usize>);

// SAFETY: SRW locks are designed for shared use.
unsafe impl Sync for Lock {}

impl Lock {
    pub const fn new() -> Self {
        Self(UnsafeCell::new(0))
    }

    pub fn lock(&self) {
        // SAFETY: an SRWLOCK_INIT lock that never moves (a `static`).
        unsafe { win::AcquireSRWLockExclusive(self.0.get()) };
    }

    /// Take the lock if it is free.
    pub fn try_lock(&self) -> bool {
        // SAFETY: as above.
        unsafe { win::TryAcquireSRWLockExclusive(self.0.get()) != 0 }
    }

    /// The caller holds the lock.
    pub fn unlock(&self) {
        // SAFETY: caller contract.
        unsafe { win::ReleaseSRWLockExclusive(self.0.get()) };
    }
}

/// A condition variable usable from a `static` (or a stack slot that
/// does not move while waited on).
///
/// Untimed waits sleep on an SRW condvar. Timed ones sleep on an event
/// and a high-resolution waitable timer, linked on `timed` for
/// `broadcast` to set: the condvar only times out on the tick, up to a
/// millisecond late, where the timer is within tens of microseconds.
pub struct Cond {
    cv: UnsafeCell<usize>,
    /// SRW lock over `timed` and its nodes.
    q: UnsafeCell<usize>,
    /// The timed waiters, newest first (under `q`; read bare only to see
    /// whether there are any).
    timed: AtomicPtr<Timed>,
}

/// A thread in [`Cond::wait_timeout`]: a node on its stack.
struct Timed {
    event: HANDLE,
    /// Set by the `broadcast` that unlinked it (under `q`).
    woken: bool,
    next: *mut Self,
}

// SAFETY: the condvar is designed for shared use; `timed` and its nodes
// are only touched under `q`.
unsafe impl Sync for Cond {}

impl Cond {
    pub const fn new() -> Self {
        Self {
            cv: UnsafeCell::new(0),
            q: UnsafeCell::new(0),
            timed: AtomicPtr::new(ptr::null_mut()),
        }
    }

    /// Release `lock` (held by the caller), sleep until woken (or
    /// spuriously), take it again.
    pub fn wait(&self, lock: &Lock) {
        // SAFETY: caller holds `lock`.
        unsafe { win::SleepConditionVariableSRW(self.cv.get(), lock.0.get(), win::INFINITE, 0) };
    }

    /// [`Self::wait`] for at most `ns` nanoseconds.
    pub fn wait_timeout(&self, lock: &Lock, ns: u64) {
        fine_timers();
        // Relative, in 100 ns units (0 would be an absolute time).
        let due = -(ns.div_ceil(100).max(1) as i64);
        // Re-arming also clears a firing left over from the last wait.
        // SAFETY: the calling thread's own timer.
        let armed = Alarm::get().filter(|w| unsafe {
            win::SetWaitableTimer(
                w.timer,
                &raw const due,
                0,
                ptr::null_mut(),
                ptr::null_mut(),
                0,
            ) != 0
        });
        let Some(w) = armed else {
            // No high-resolution timer: the condvar, to the millisecond.
            let ms = ns.div_ceil(1_000_000).min(u64::from(win::INFINITE - 1)) as DWORD;
            // SAFETY: caller holds `lock`.
            unsafe { win::SleepConditionVariableSRW(self.cv.get(), lock.0.get(), ms, 0) };
            return;
        };
        let mut me = Timed {
            event: w.event,
            woken: false,
            next: ptr::null_mut(),
        };
        let me_p = &raw mut me;
        // SAFETY: caller holds `lock`; `me` is linked before `lock` is
        // released (a broadcast after that sees it) and unlinked, by us
        // or a broadcast, under `q` before it goes out of scope.
        unsafe {
            self.lock_q();
            (*me_p).next = self.timed.load(Ordering::Relaxed);
            self.timed.store(me_p, Ordering::Release);
            self.unlock_q();
            lock.unlock();
            let hs = [w.event, w.timer];
            let r = win::WaitForMultipleObjects(2, hs.as_ptr(), 0, win::INFINITE);
            self.lock_q();
            if !(*me_p).woken {
                self.unlink(me_p);
            } else if r != win::WAIT_OBJECT_0 {
                // Timed out as a broadcast set the event: clear it for
                // the next wait.
                win::ResetEvent(w.event);
            }
            self.unlock_q();
        }
        lock.lock();
    }

    pub fn broadcast(&self) {
        // SAFETY: a CONDITION_VARIABLE_INIT condvar that never moves.
        unsafe { win::WakeAllConditionVariable(self.cv.get()) };
        // A waiter links itself while holding the caller's lock: one that
        // must be woken is seen here.
        if self.timed.load(Ordering::Acquire).is_null() {
            return;
        }
        // SAFETY: nodes stay alive until their owner sees `woken` or
        // unlinks itself, both under `q`.
        unsafe {
            self.lock_q();
            let mut t = self.timed.swap(ptr::null_mut(), Ordering::Relaxed);
            while !t.is_null() {
                let next = (*t).next;
                (*t).woken = true;
                win::SetEvent((*t).event);
                t = next;
            }
            self.unlock_q();
        }
    }

    fn lock_q(&self) {
        // SAFETY: an SRWLOCK_INIT lock that never moves while in use.
        unsafe { win::AcquireSRWLockExclusive(self.q.get()) };
    }

    fn unlock_q(&self) {
        // SAFETY: held by the caller.
        unsafe { win::ReleaseSRWLockExclusive(self.q.get()) };
    }

    /// # Safety
    /// The caller holds `q`; `me` is linked.
    unsafe fn unlink(&self, me: *mut Timed) {
        // SAFETY: caller contract.
        unsafe {
            let head = self.timed.load(Ordering::Relaxed);
            if head == me {
                self.timed.store((*me).next, Ordering::Relaxed);
                return;
            }
            let mut t = head;
            while (*t).next != me {
                t = (*t).next;
            }
            (*t).next = (*me).next;
        }
    }
}

/// The calling thread's event and high-resolution timer, for its timed
/// waits.
///
/// Each thread has its own pair, made on its first timed wait and closed
/// when it ends (an FLS callback): never shared, never closed while the
/// thread lives. A REPL rollback that puts a thread's memory back can so
/// only bring back its own live handles, or none (a new pair is made; the
/// old one stays open, unused).
struct Alarm {
    event: HANDLE,
    timer: HANDLE,
}

/// FLS slots holding the calling thread's event and timer (FLS callbacks
/// close them at thread end).
static EVENT_SLOT: AtomicU32 = AtomicU32::new(win::FLS_OUT_OF_INDEXES);
static TIMER_SLOT: AtomicU32 = AtomicU32::new(win::FLS_OUT_OF_INDEXES);

/// No high-resolution timers (before Windows 10 1803) or no FLS slot:
/// timed waits keep to the condvar.
static COARSE: AtomicBool = AtomicBool::new(false);

unsafe extern "system" fn close_slot(h: *mut c_void) {
    // SAFETY: a handle this thread made for its slot.
    unsafe { win::CloseHandle(h as HANDLE) };
}

/// `slot`'s FLS index, allocated on first use.
fn fls_slot(slot: &AtomicU32) -> Option<DWORD> {
    let s = slot.load(Ordering::Acquire);
    if s != win::FLS_OUT_OF_INDEXES {
        return Some(s);
    }
    // SAFETY: `close_slot` is a plain function.
    let s = unsafe { win::FlsAlloc(Some(close_slot)) };
    if s == win::FLS_OUT_OF_INDEXES {
        return None;
    }
    match slot.compare_exchange(
        win::FLS_OUT_OF_INDEXES,
        s,
        Ordering::AcqRel,
        Ordering::Acquire,
    ) {
        Ok(_) => Some(s),
        Err(won) => {
            // SAFETY: ours, never set.
            unsafe { win::FlsFree(s) };
            Some(won)
        }
    }
}

/// The handle in FLS slot `slot`, else one made by `make` and stored
/// there (0: none).
fn slot_handle(slot: DWORD, make: impl FnOnce() -> HANDLE) -> HANDLE {
    // SAFETY: a live slot.
    let h = unsafe { win::FlsGetValue(slot) } as HANDLE;
    if h != 0 {
        return h;
    }
    let h = make();
    // SAFETY: a live slot; the callback closes `h` at thread end.
    if h != 0 && unsafe { win::FlsSetValue(slot, h as *mut c_void) } == 0 {
        // SAFETY: ours, unused.
        unsafe { win::CloseHandle(h) };
        return 0;
    }
    h
}

impl Alarm {
    /// The calling thread's pair, made on first use: `None` where timed
    /// waits keep to the condvar.
    fn get() -> Option<Self> {
        if COARSE.load(Ordering::Relaxed) {
            return None;
        }
        let (Some(es), Some(ts)) = (fls_slot(&EVENT_SLOT), fls_slot(&TIMER_SLOT)) else {
            COARSE.store(true, Ordering::Relaxed);
            return None;
        };
        let mut fine = true;
        // SAFETY: plain object creation.
        let timer = slot_handle(ts, || unsafe {
            let t = win::CreateWaitableTimerExW(
                ptr::null_mut(),
                ptr::null(),
                win::CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
                win::TIMER_ALL_ACCESS,
            );
            // Before 1803 the flag is an invalid parameter.
            fine = t != 0 || win::GetLastError() as i32 != win::ERROR_INVALID_PARAMETER;
            t
        });
        if !fine {
            COARSE.store(true, Ordering::Relaxed);
        }
        if timer == 0 {
            return None;
        }
        // SAFETY: as above; an auto-reset event, unset.
        let event = slot_handle(es, || unsafe {
            win::CreateEventW(ptr::null_mut(), 0, 0, ptr::null())
        });
        (event != 0).then_some(Self { event, timer })
    }
}

/// Millisecond timeouts (the condvar fallback, `Sleep`) run on the
/// system tick (15.6 ms by default); 1 ms matches the executor's timer
/// tick. Set once, on the first timed wait.
fn fine_timers() {
    static SET: AtomicBool = AtomicBool::new(false);
    if !SET.swap(true, Ordering::Relaxed) {
        let mut cur = 0;
        // SAFETY: valid out-pointer; 10000 x 100 ns = 1 ms.
        unsafe { win::NtSetTimerResolution(10_000, 1, &raw mut cur) };
    }
}

/// `QueryPerformanceFrequency`, read once.
fn qpc_freq() -> i64 {
    static FREQ: AtomicI64 = AtomicI64::new(0);
    let f = FREQ.load(Ordering::Relaxed);
    if f != 0 {
        return f;
    }
    let mut f = 0;
    // SAFETY: valid out-pointer; never fails on Windows XP+.
    unsafe { win::QueryPerformanceFrequency(&raw mut f) };
    FREQ.store(f, Ordering::Relaxed);
    f
}

/// Monotonic nanoseconds (`QueryPerformanceCounter`).
pub fn monotonic_ns() -> i64 {
    let mut t = 0;
    // SAFETY: valid out-pointer.
    unsafe { win::QueryPerformanceCounter(&raw mut t) };
    let f = qpc_freq();
    (t / f) * 1_000_000_000 + (t % f) * 1_000_000_000 / f
}

/// 100 ns ticks between 1601-01-01 and 1970-01-01.
pub const FILETIME_UNIX: i64 = 116_444_736_000_000_000;

/// Wall clock, nanoseconds since the Unix epoch.
pub fn realtime_ns() -> i64 {
    let mut ft = win::FILETIME { lo: 0, hi: 0 };
    // SAFETY: valid out-pointer.
    unsafe { win::GetSystemTimePreciseAsFileTime(&raw mut ft) };
    filetime_ticks(ft).saturating_sub(FILETIME_UNIX) * 100
}

/// A `FILETIME` as 100 ns ticks.
pub const fn filetime_ticks(ft: win::FILETIME) -> i64 {
    ((ft.hi as i64) << 32) | ft.lo as i64
}

/// Time since boot: the `Instant` clock.
pub fn boot_ns() -> i64 {
    monotonic_ns()
}

/// CPU time of the calling thread, nanoseconds.
pub fn thread_cpu_ns() -> i64 {
    let mut t = [win::FILETIME { lo: 0, hi: 0 }; 4];
    let [created, exited, kernel, user] = &mut t;
    // SAFETY: valid out-pointers; the pseudo handle needs no closing.
    unsafe { win::GetThreadTimes(win::GetCurrentThread(), created, exited, kernel, user) };
    (filetime_ticks(t[2]) + filetime_ticks(t[3])) * 100
}

/// Set by `nabi_watch_writes`: the heap's own memory is write-watched
/// (`MEM_WRITE_WATCH`), so the REPL host saves only what changed.
static WATCH: AtomicBool = AtomicBool::new(false);

/// Bumped when write-watched pages change without a write (a reset) or
/// a watched block is released (its address may come back as another).
#[unsafe(no_mangle)]
pub static nabi_page_epoch: AtomicU64 = AtomicU64::new(0);

/// Before the runtime starts (the REPL host): reservations and large
/// blocks are write-watched from now on.
#[unsafe(no_mangle)]
pub extern "C" fn nabi_watch_writes() {
    WATCH.store(true, Ordering::Relaxed);
}

fn watch() -> DWORD {
    if WATCH.load(Ordering::Relaxed) {
        win::MEM_WRITE_WATCH
    } else {
        0
    }
}

/// Reserve `len` bytes of address space, inaccessible: null on failure.
pub fn reserve(len: usize) -> *mut u8 {
    // SAFETY: a fresh reservation; nothing is touched.
    unsafe {
        win::VirtualAlloc(
            ptr::null_mut(),
            len,
            win::MEM_RESERVE | watch(),
            win::PAGE_NOACCESS,
        )
    }
    .cast()
}

/// Commit the page-aligned range `p..p + len` of a reservation, read /
/// write and zero-filled.
///
/// # Safety
/// The range must lie inside a [`reserve`]d region.
pub unsafe fn commit(p: *mut u8, len: usize) -> bool {
    // SAFETY: caller contract.
    !unsafe { win::VirtualAlloc(p.cast(), len, win::MEM_COMMIT, win::PAGE_READWRITE) }.is_null()
}

/// Give the committed page-aligned range back to the OS: it stays
/// accessible and reads as fresh zero pages.
///
/// # Safety
/// The range must be committed and hold nothing anyone still uses.
pub unsafe fn reset(p: *mut u8, len: usize) -> bool {
    nabi_page_epoch.fetch_add(1, Ordering::Release);
    // SAFETY: caller contract.
    unsafe { win::VirtualFree(p.cast(), len, win::MEM_DECOMMIT) != 0 && commit(p, len) }
}

/// Pages of their own for `len` bytes aligned to `align` (a power of
/// two), zero-filled; given back with [`unmap`]. Null on failure.
pub fn map(len: usize, align: usize) -> *mut u8 {
    // Allocations start on the 64 KiB allocation granularity.
    if align <= 1 << 16 {
        let kind = win::MEM_RESERVE | win::MEM_COMMIT | watch();
        // SAFETY: a fresh allocation.
        return unsafe { win::VirtualAlloc(ptr::null_mut(), len, kind, win::PAGE_READWRITE) }
            .cast();
    }
    let Some(total) = len.checked_add(align) else {
        return ptr::null_mut();
    };
    let base = reserve(total);
    if base.is_null() {
        return base;
    }
    let at = base.wrapping_add(base.align_offset(align));
    // SAFETY: `at..at + len` lies inside the fresh reservation.
    if unsafe { commit(at, len) } {
        return at;
    }
    // SAFETY: our own reservation, released whole.
    unsafe { win::VirtualFree(base.cast(), 0, win::MEM_RELEASE) };
    ptr::null_mut()
}

/// # Safety
/// `p` must be a [`map`] result nobody uses any more.
pub unsafe fn unmap(p: *mut u8, _len: usize) {
    // SAFETY: a zeroed out-buffer; `p` lies in its allocation.
    let mut m: win::MEMORY_BASIC_INFORMATION = unsafe { core::mem::zeroed() };
    // SAFETY: as above.
    unsafe {
        win::VirtualQuery(
            p.cast(),
            &raw mut m,
            size_of::<win::MEMORY_BASIC_INFORMATION>(),
        )
    };
    nabi_page_epoch.fetch_add(1, Ordering::Release);
    // SAFETY: caller contract; the whole allocation `p` came from.
    unsafe { win::VirtualFree(m.AllocationBase, 0, win::MEM_RELEASE) };
}

/// Blocks from this size on are their own write-watched allocations
/// while writes are watched.
const WATCHED_BLOCK: usize = 1 << 20;

/// `size` bytes aligned to `align` (a power of two), freed with
/// [`free_aligned`]: null on failure.
pub fn alloc_aligned(size: usize, align: usize) -> *mut u8 {
    if watch() != 0 && size >= WATCHED_BLOCK && align <= 1 << 16 {
        let kind = win::MEM_RESERVE | win::MEM_COMMIT | win::MEM_WRITE_WATCH;
        // SAFETY: a fresh allocation (64 KiB-aligned).
        return unsafe { win::VirtualAlloc(ptr::null_mut(), size, kind, win::PAGE_READWRITE) }
            .cast();
    }
    // SAFETY: plain UCRT call.
    unsafe { libc::aligned_malloc(size, align.max(16)) }.cast()
}

/// # Safety
/// `p` must be null or from [`alloc_aligned`].
pub unsafe fn free_aligned(p: *mut u8) {
    // A block of its own starts its allocation; a UCRT block never does
    // (its heap header comes first).
    // SAFETY: a zeroed out-buffer; any address may be queried.
    let mut m: win::MEMORY_BASIC_INFORMATION = unsafe { core::mem::zeroed() };
    let own = !p.is_null()
        && (p as usize).trailing_zeros() >= 16
        // SAFETY: as above.
        && unsafe { win::VirtualQuery(p.cast(), &raw mut m, size_of::<win::MEMORY_BASIC_INFORMATION>()) } != 0
        && m.AllocationBase == p.cast();
    if own {
        nabi_page_epoch.fetch_add(1, Ordering::Release);
        // SAFETY: our own allocation, released whole.
        unsafe { win::VirtualFree(p.cast(), 0, win::MEM_RELEASE) };
        return;
    }
    // SAFETY: caller contract.
    unsafe { libc::aligned_free(p.cast()) };
}

/// Start a detached OS thread running `f()` (default stack): false if
/// it could not be created.
pub fn spawn_detached(f: extern "C" fn()) -> bool {
    unsafe extern "system" fn start(arg: *mut c_void) -> DWORD {
        // SAFETY: `arg` is the `extern "C" fn()` passed below.
        let f: extern "C" fn() = unsafe { core::mem::transmute(arg) };
        f();
        0
    }
    // SAFETY: plain thread creation; the handle is not needed.
    unsafe {
        let h = win::CreateThread(
            ptr::null_mut(),
            0,
            start,
            f as *mut c_void,
            0,
            ptr::null_mut(),
        );
        if h == 0 {
            return false;
        }
        win::CloseHandle(h);
    }
    true
}

/// Let another thread run.
pub fn yield_now() {
    // SAFETY: no preconditions.
    unsafe { win::SwitchToThread() };
}

/// Block the calling thread until the process exits.
pub fn park_forever() -> ! {
    loop {
        // SAFETY: plain sleep.
        unsafe { win::Sleep(win::INFINITE) };
    }
}

/// `BOOL` as `bool`.
pub const fn ok(b: BOOL) -> bool {
    b != 0
}

/// Call `f(buf, cap)` (a Win32 "fill this buffer" query returning the
/// length written, or the size needed when `cap` is too small, or 0 on
/// failure) until the result fits: the units, or `-error`.
pub fn fill_wide(mut f: impl FnMut(*mut u16, DWORD) -> DWORD) -> Result<Wide, i32> {
    let mut w = Wide::new();
    let mut cap = 512usize;
    loop {
        w.reserve(cap);
        // SAFETY: plain call; `f` may leave the error unset on success.
        unsafe { win::SetLastError(0) };
        // `w` has `cap` units of room.
        let n = f(w.as_mut_ptr(), cap as DWORD) as usize;
        if n == 0 {
            let e = errno();
            if e != 0 {
                return Err(e);
            }
        }
        if n < cap {
            // SAFETY: `f` wrote `n` units.
            unsafe { w.set_len(n) };
            return Ok(w);
        }
        cap = n.max(cap * 2);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::AtomicBool;
    use std::time::{Duration, Instant};
    use std::vec::Vec;

    extern crate std;

    // The condvar alone would wake a 300 us wait after 1 to 2 ms, never
    // sooner.
    #[test]
    fn timed_wait_is_fine() {
        static L: Lock = Lock::new();
        static C: Cond = Cond::new();
        let mut took = Vec::new();
        L.lock();
        for _ in 0..41 {
            let t = Instant::now();
            C.wait_timeout(&L, 300_000);
            took.push(t.elapsed());
        }
        L.unlock();
        took.sort();
        assert!(took[0] >= Duration::from_micros(290), "{took:?}");
        // A loaded runner delays most wakes; some still beat the tick.
        assert!(took[4] < Duration::from_micros(900), "{took:?}");
    }

    #[test]
    fn broadcast_wakes_timed_wait() {
        struct S {
            lock: Lock,
            cond: Cond,
            go: AtomicBool,
        }
        let s = Arc::new(S {
            lock: Lock::new(),
            cond: Cond::new(),
            go: AtomicBool::new(false),
        });
        let s2 = s.clone();
        let t = Instant::now();
        let waiter = std::thread::spawn(move || {
            s2.lock.lock();
            while !s2.go.load(Ordering::Relaxed) {
                s2.cond.wait_timeout(&s2.lock, 20_000_000_000);
            }
            s2.lock.unlock();
        });
        std::thread::sleep(Duration::from_millis(20));
        s.lock.lock();
        s.go.store(true, Ordering::Relaxed);
        s.cond.broadcast();
        s.lock.unlock();
        waiter.join().unwrap();
        assert!(t.elapsed() < Duration::from_secs(10));
        assert!(s.cond.timed.load(Ordering::Relaxed).is_null());
    }

    // A alarm woken by its event keeps a timer that may fire later:
    // arming it again must clear that.
    #[test]
    fn rearmed_timer_starts_unset() {
        let w = Alarm::get().unwrap();
        let arm = |ns: i64| {
            let due = -(ns / 100);
            // SAFETY: our own timer.
            unsafe {
                win::SetWaitableTimer(
                    w.timer,
                    &raw const due,
                    0,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    0,
                )
            };
        };
        arm(1_000_000);
        std::thread::sleep(Duration::from_millis(10));
        arm(50_000_000);
        let t = Instant::now();
        // SAFETY: our own timer.
        assert_eq!(
            unsafe { win::WaitForSingleObject(w.timer, win::INFINITE) },
            win::WAIT_OBJECT_0
        );
        assert!(
            t.elapsed() >= Duration::from_millis(45),
            "{:?}",
            t.elapsed()
        );
    }

    // One pair per thread, the same each wait, never another thread's.
    #[test]
    fn alarm_per_thread() {
        let a = Alarm::get().unwrap();
        let b = Alarm::get().unwrap();
        assert_eq!((a.event, a.timer), (b.event, b.timer));
        let (e, t) = std::thread::spawn(|| {
            let o = Alarm::get().unwrap();
            (o.event, o.timer)
        })
        .join()
        .unwrap();
        assert_ne!(e, a.event);
        assert_ne!(t, a.timer);
    }
}
