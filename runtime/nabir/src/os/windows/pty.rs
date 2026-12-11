//! Pseudo consoles (Windows 10 1809+) for `Command::pty`.
//!
//! The three functions are looked up at run time, so a program still
//! starts on an older Windows; there a pty spawn fails with
//! `ERROR_NOT_SUPPORTED`. When the child ends, a wait callback closes the
//! console: its output pipe then ends once drained, as a Unix pty's
//! master reads end of file after the last slave closes.

#[allow(clippy::wildcard_imports)]
use crate::os::windows::*;

type Create = unsafe extern "system" fn(win::COORD, HANDLE, HANDLE, u32, *mut isize) -> i32;
type Resize = unsafe extern "system" fn(isize, win::COORD) -> i32;
type Close = unsafe extern "system" fn(isize);

/// `kernel32`'s export `name` (NUL-terminated), if it has it.
fn export(name: &[u8]) -> *mut c_void {
    let k = ascii_w(b"kernel32.dll\0");
    // SAFETY: NUL-terminated names; kernel32 is always loaded.
    unsafe { win::GetProcAddress(win::GetModuleHandleW(k.as_ptr()), name.as_ptr()) }
}

const fn coord(cols: u16, rows: u16) -> win::COORD {
    win::COORD {
        X: cols as i16,
        Y: rows as i16,
    }
}

/// A new pseudo console and its pipes.
pub(crate) struct Pty {
    pub hpc: isize,
    /// The console's ends: its input's read end, its output's write end.
    pub theirs: [HANDLE; 2],
    /// Ours: the input's write end, the output's read end.
    pub ours: [HANDLE; 2],
}

impl Pty {
    /// A console of `cols` x `rows` over two new pipes.
    pub(crate) fn open(cols: u16, rows: u16) -> Result<Self, i32> {
        let p = export(b"CreatePseudoConsole\0");
        if p.is_null() {
            return Err(-win::ERROR_NOT_SUPPORTED);
        }
        // SAFETY: the export has this type.
        let create = unsafe { core::mem::transmute::<*mut c_void, Create>(p) };
        let mut h = [0 as HANDLE; 4];
        // SAFETY: valid out-pointers; every handle made is closed on
        // failure.
        unsafe {
            if win::CreatePipe(&raw mut h[0], &raw mut h[1], ptr::null_mut(), 0) == 0 {
                return Err(fail());
            }
            if win::CreatePipe(&raw mut h[2], &raw mut h[3], ptr::null_mut(), 0) == 0 {
                let e = fail();
                win::CloseHandle(h[0]);
                win::CloseHandle(h[1]);
                return Err(e);
            }
            let mut hpc = 0isize;
            let r = create(coord(cols, rows), h[0], h[3], 0, &raw mut hpc);
            if r < 0 {
                for x in h {
                    win::CloseHandle(x);
                }
                // An HRESULT from a Win32 error keeps the code in its low
                // word.
                return Err(-(r & 0xFFFF));
            }
            Ok(Self {
                hpc,
                theirs: [h[0], h[3]],
                ours: [h[1], h[2]],
            })
        }
    }

    /// Close the console's ends, which it holds its own copies of.
    pub(crate) fn release(&self) {
        for x in self.theirs {
            // SAFETY: ours.
            unsafe { win::CloseHandle(x) };
        }
    }

    /// Undo `open` after a failed spawn.
    pub(crate) fn discard(&self) {
        self.release();
        close_console(self.hpc);
        for x in self.ours {
            // SAFETY: ours.
            unsafe { win::CloseHandle(x) };
        }
    }
}

fn close_console(hpc: isize) {
    let p = export(b"ClosePseudoConsole\0");
    if hpc != 0 && !p.is_null() {
        // SAFETY: the export has this type; `hpc` is open.
        unsafe { core::mem::transmute::<*mut c_void, Close>(p)(hpc) };
    }
}

/// A console a child runs on, until `nabi_os_pty_close`.
struct Console {
    lock: sys::Lock,
    /// The console, 0 once closed.
    hpc: UnsafeCell<isize>,
    /// The registered wait on the child, 0 if none.
    wait: UnsafeCell<HANDLE>,
    /// Our copy of the child's process handle.
    process: HANDLE,
}

impl Console {
    /// The console, now closed to everyone else.
    fn take(&self) -> isize {
        self.lock.lock();
        // SAFETY: the lock is held.
        let h = unsafe { core::mem::replace(&mut *self.hpc.get(), 0) };
        self.lock.unlock();
        h
    }
}

/// The child has ended: close its console, so the output pipe ends.
unsafe extern "system" fn on_exit(ctx: *mut c_void, _timed_out: u8) {
    // SAFETY: a live `Console` until its wait is unregistered.
    let c = unsafe { &*ctx.cast::<Console>() };
    close_console(c.take());
}

/// Keep `hpc` for the child whose process handle is `process`: the
/// console's id for `nabi_os_pty_resize` / `nabi_os_pty_close`.
pub(crate) fn watch(hpc: isize, process: HANDLE) -> i64 {
    let mut mine = 0;
    // SAFETY: duplicates within this process; `c` is a malloc block
    // written before it is shared.
    unsafe {
        let me = win::GetCurrentProcess();
        win::DuplicateHandle(
            me,
            process,
            me,
            &raw mut mine,
            0,
            0,
            win::DUPLICATE_SAME_ACCESS,
        );
        let c = libc::malloc(size_of::<Console>()).cast::<Console>();
        if c.is_null() {
            nabir_common::oom();
        }
        c.write(Console {
            lock: sys::Lock::new(),
            hpc: UnsafeCell::new(hpc),
            wait: UnsafeCell::new(0),
            process: mine,
        });
        let mut wait = 0;
        if mine != 0
            && win::RegisterWaitForSingleObject(
                &raw mut wait,
                mine,
                on_exit,
                c.cast(),
                win::INFINITE,
                win::WT_EXECUTEONLYONCE,
            ) != 0
        {
            *(*c).wait.get() = wait;
        }
        c as i64
    }
}

/// Resize console `console` to `cols` x `rows`: 0 (also once it is
/// closed) or `-error`.
#[unsafe(no_mangle)]
pub extern "C" fn nabi_os_pty_resize(_fd: i32, console: i64, cols: u16, rows: u16) -> i32 {
    if console == 0 {
        return -win::ERROR_INVALID_HANDLE;
    }
    let p = export(b"ResizePseudoConsole\0");
    if p.is_null() {
        return -win::ERROR_NOT_SUPPORTED;
    }
    // SAFETY: a live `Console` from `watch`; the export has this type.
    unsafe {
        let c = &*(console as *const Console);
        c.lock.lock();
        let hpc = *c.hpc.get();
        let r = if hpc == 0 {
            0
        } else {
            core::mem::transmute::<*mut c_void, Resize>(p)(hpc, coord(cols, rows))
        };
        c.lock.unlock();
        if r < 0 { -(r & 0xFFFF) } else { 0 }
    }
}

/// Close console `console` (from `watch`) and free it, after its exit
/// callback if that has started. Close our read end first: the console
/// may wait for its output to be read before it closes.
#[unsafe(no_mangle)]
pub extern "C" fn nabi_os_pty_close(console: i64) -> i32 {
    if console == 0 {
        return 0;
    }
    let c = console as *mut Console;
    // SAFETY: a live `Console` from `watch`, freed here once.
    unsafe {
        let wait = *(*c).wait.get();
        if wait != 0 {
            win::UnregisterWaitEx(wait, win::INVALID_HANDLE_VALUE);
        }
        close_console((*c).take());
        if (*c).process != 0 {
            win::CloseHandle((*c).process);
        }
        libc::free(c.cast());
    }
    0
}
