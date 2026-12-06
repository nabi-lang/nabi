//! The extra spawn settings of `nabi_os_spawn` / `nabi_os_exec`, shared
//! by the POSIX and Windows halves.

use nabir_common::header::HEADER_SIZE;

/// Start a new session (`setsid`).
#[cfg_attr(windows, allow(dead_code))]
pub const SETSID: i64 = 1;
/// Set the user id.
#[cfg_attr(windows, allow(dead_code))]
pub const UID: i64 = 2;
/// Set the group id.
#[cfg_attr(windows, allow(dead_code))]
pub const GID: i64 = 4;
/// Set the file mode creation mask.
#[cfg_attr(windows, allow(dead_code))]
pub const UMASK: i64 = 8;
/// Run on a new pseudo-terminal.
pub const PTY: i64 = 16;

/// Words before the limits: flags, uid, gid, umask, columns, rows, the
/// pty's read end, write end and console (written back), the limit count.
const HEAD: usize = 10;

/// Most limits one spawn sets: one per `os::unix::process::Resource`.
pub const LIMITS: usize = 9;

/// The library's `GcBuf<i64>` of spawn settings: `HEAD` words, then
/// `(resource, soft, hard)` per limit (-1: unlimited).
#[cfg_attr(windows, allow(dead_code))] // only the pty is used there
pub struct Launch {
    pub flags: i64,
    pub uid: u32,
    pub gid: u32,
    pub umask: u32,
    pub cols: u16,
    pub rows: u16,
    pub limits: [(i32, i64, i64); LIMITS],
    pub nlimits: usize,
}

impl Launch {
    /// # Safety
    /// `buf` must be a live `GcBuf<i64>` of `HEAD` words plus three per
    /// limit it counts.
    #[allow(clippy::cast_ptr_alignment)] // GC payloads are 8-aligned
    pub unsafe fn read(buf: *const u8) -> Self {
        // SAFETY: caller contract.
        let w = |i: usize| unsafe { *buf.add(HEADER_SIZE).cast::<i64>().add(i) };
        let nlimits = (w(9).max(0) as usize).min(LIMITS);
        let mut limits = [(0, 0, 0); LIMITS];
        for (i, l) in limits.iter_mut().enumerate().take(nlimits) {
            *l = (
                w(HEAD + 3 * i) as i32,
                w(HEAD + 3 * i + 1),
                w(HEAD + 3 * i + 2),
            );
        }
        Self {
            flags: w(0),
            uid: w(1) as u32,
            gid: w(2) as u32,
            umask: w(3) as u32,
            cols: w(4) as u16,
            rows: w(5) as u16,
            limits,
            nlimits,
        }
    }

    pub const fn has(&self, flag: i64) -> bool {
        self.flags & flag != 0
    }

    /// Whether anything here needs more than a plain spawn.
    #[cfg_attr(windows, allow(dead_code))]
    pub const fn any(&self) -> bool {
        self.flags != 0 || self.nlimits > 0
    }
}

/// Store the pty's read end, write end and console in `buf`.
///
/// # Safety
/// `buf` must be a live `GcBuf<i64>` of at least `HEAD` words.
#[allow(clippy::cast_ptr_alignment)] // GC payloads are 8-aligned
pub unsafe fn put_pty(buf: *mut u8, reader: i64, writer: i64, console: i64) {
    // SAFETY: caller contract.
    unsafe {
        let p = buf.add(HEADER_SIZE).cast::<i64>();
        *p.add(6) = reader;
        *p.add(7) = writer;
        *p.add(8) = console;
    }
}
