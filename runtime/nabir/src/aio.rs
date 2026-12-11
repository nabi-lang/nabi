//! Completion-based file reads and writes for `std::fs`'s async twins,
//! where the OS has them: `io_uring` on Linux, IOCP on Windows for a
//! handle opened overlapped. Elsewhere, and whenever these are off,
//! [`nabi_io_file_read`] / [`nabi_io_file_write`] return 0 and the
//! library takes the blocking lane as before.
//!
//! An op is malloc'd here and owns its byte buffer: the kernel only
//! ever reads or writes that buffer, never a GC object, so a collection
//! or a cancelled task cannot pull memory out from under a request in
//! flight. Two parties hold an op, the kernel (until its completion
//! arrives at the I/O driver) and the library (until
//! [`nabi_io_op_release`]); whichever lets go last frees it. The driver
//! wakes the parking key `op as usize` (8-aligned: never an fd's odd
//! key, and never a child's `pid * 8 + 4`).
//!
//! `NABIR_IO_LANE=1` turns completions off (file I/O and child waits
//! take the lane), and so does a REPL session host, whose forked or
//! restored copies must not share a ring or a port with requests in
//! flight.

#[cfg(windows)]
pub mod iocp;
#[cfg(target_os = "linux")]
pub mod uring;

use core::ptr;
use core::sync::atomic::{AtomicU8, AtomicU32, Ordering};
use nabir_common::header::HEADER_SIZE;
#[cfg(windows)]
use nabir_common::win;

/// The completion arrived; `res` is set.
const DONE: u32 = 1;
/// The library let go.
const RELEASED: u32 = 2;

/// One read or write in flight. On Windows the `OVERLAPPED` comes
/// first, so a completion's `lpOverlapped` is the op.
#[repr(C)]
pub struct Op {
    #[cfg(windows)]
    pub ov: win::OVERLAPPED,
    /// The live-op table's chain (`iocp`).
    #[cfg(windows)]
    pub next: *mut Self,
    /// The handle, for the position update in [`nabi_io_op_take`].
    #[cfg(windows)]
    pub hd: win::HANDLE,
    /// A disk file: the handle's file pointer is its position.
    #[cfg(windows)]
    pub disk: bool,
    state: AtomicU32,
    /// The count or `-error`, written before `DONE` is set.
    res: i64,
    /// Owned bytes (malloc'd, `len.max(1)`).
    pub buf: *mut u8,
    pub len: usize,
}

/// A fresh op with an uninitialized `len`-byte buffer.
#[cfg_attr(not(any(target_os = "linux", windows, test)), allow(dead_code))]
pub fn new_op(len: usize) -> *mut Op {
    // SAFETY: plain allocations, initialized before use.
    unsafe {
        let buf = libc::malloc(len.max(1)).cast::<u8>();
        let op = libc::malloc(size_of::<Op>()).cast::<Op>();
        if buf.is_null() || op.is_null() {
            nabir_common::oom();
        }
        op.write(Op {
            #[cfg(windows)]
            ov: core::mem::zeroed(),
            #[cfg(windows)]
            next: ptr::null_mut(),
            #[cfg(windows)]
            hd: 0,
            #[cfg(windows)]
            disk: false,
            state: AtomicU32::new(0),
            res: 0,
            buf,
            len,
        });
        op
    }
}

/// Free an op nobody else holds (a submit that failed, or the last
/// party letting go).
///
/// # Safety
/// `op` came from [`new_op`] and nothing reaches it any more.
pub unsafe fn free_op(op: *mut Op) {
    // SAFETY: caller contract.
    unsafe {
        libc::free((*op).buf.cast());
        libc::free(op.cast());
    }
}

/// The driver got `op`'s completion: `res` recorded, and the parking key
/// to wake, or 0 when the library already let go (the op is freed).
///
/// # Safety
/// `op` is an op in flight whose completion this is (once).
#[cfg_attr(not(any(target_os = "linux", windows, test)), allow(dead_code))]
pub unsafe fn complete(op: *mut Op, res: i64) -> usize {
    let key = op as usize;
    // SAFETY: the kernel's hold keeps `op` alive until the swap below.
    unsafe {
        (*op).res = res;
        if (*op).state.fetch_or(DONE, Ordering::AcqRel) & RELEASED != 0 {
            free_op(op);
            return 0;
        }
    }
    // From here the library may free `op`: only its address is used.
    key
}

/// Held by the unit tests that poll the I/O driver or reap the ring, so
/// one does not take the other's completions.
#[cfg(all(test, unix))]
pub static TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// 0 unknown, 1 on, 2 off: see [`enabled`].
static MODE: AtomicU8 = AtomicU8::new(0);

/// Whether completions may be used: not with `NABIR_IO_LANE=1`, not in
/// a REPL session host (checked each time: a host turns into one before
/// its first cell).
pub fn enabled() -> bool {
    #[cfg(not(target_family = "wasm"))]
    if crate::session::hosting() {
        return false;
    }
    match MODE.load(Ordering::Relaxed) {
        1 => true,
        2 => false,
        _ => {
            let on = !nabir_common::env_flag(c"NABIR_IO_LANE");
            MODE.store(if on { 1 } else { 2 }, Ordering::Relaxed);
            on
        }
    }
}

/// The parking key a child's end wakes (as `std::process` computes it):
/// `≡ 4 (mod 8)`, so never an fd's odd key or an 8-aligned address.
#[cfg_attr(target_family = "wasm", allow(dead_code))]
pub const fn child_key(pid: i32) -> usize {
    (pid as u32 as usize).wrapping_mul(8) | 4
}

/// Start one read of up to `len` bytes from `fd` at its position: the op
/// (its parking key), or 0 to use the blocking lane.
#[unsafe(no_mangle)]
pub extern "C" fn nabi_io_file_read(fd: i32, len: usize) -> usize {
    if !enabled() {
        return 0;
    }
    #[cfg(target_os = "linux")]
    return uring::submit(fd, len, None) as usize;
    #[cfg(windows)]
    return iocp::submit(fd, len, None) as usize;
    #[cfg(not(any(target_os = "linux", windows)))]
    {
        let _ = (fd, len);
        0
    }
}

/// Start one write of `buf[off..off + len]` (copied into the op) to
/// `fd` at its position: the op, or 0 to use the blocking lane.
///
/// # Safety
/// `buf` must be a live `GcBuf<u8>` with at least `off + len` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nabi_io_file_write(
    fd: i32,
    buf: *mut u8,
    off: usize,
    len: usize,
) -> usize {
    if !enabled() {
        return 0;
    }
    // SAFETY: caller contract.
    let src = unsafe { core::slice::from_raw_parts(buf.add(HEADER_SIZE + off), len) };
    #[cfg(target_os = "linux")]
    return uring::submit(fd, len, Some(src)) as usize;
    #[cfg(windows)]
    return iocp::submit(fd, len, Some(src)) as usize;
    #[cfg(not(any(target_os = "linux", windows)))]
    {
        let _ = (fd, src);
        0
    }
}

/// 1 once `op`'s completion arrived.
///
/// # Safety
/// `op` came from a submit and was not released.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nabi_io_op_done(op: usize) -> i32 {
    // SAFETY: caller contract.
    let s = unsafe { &(*(op as *const Op)).state }.load(Ordering::Acquire);
    i32::from(s & DONE != 0)
}

/// The finished `op`'s result: the count or `-error`. A read's bytes go
/// to `buf[off..]` (at most `len`). On Windows a disk file's position
/// moves past them. The op stays held: release it after.
///
/// # Safety
/// `op` is done and not released; `buf` a live `GcBuf<u8>` with at least
/// `off + len` bytes (any for a write); the op's fd still open.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nabi_io_op_take(op: usize, buf: *mut u8, off: usize, len: usize) -> i64 {
    let op = op as *mut Op;
    // SAFETY: caller contract; `DONE` was read with acquire, so `res` and
    // the bytes are visible.
    unsafe {
        let res = (*op).res;
        if res > 0 && !buf.is_null() {
            let n = (res as usize).min(len).min((*op).len);
            ptr::copy_nonoverlapping((*op).buf, buf.add(HEADER_SIZE + off), n);
        }
        #[cfg(windows)]
        if res > 0 && (*op).disk {
            win::SetFilePointerEx((*op).hd, res, ptr::null_mut(), win::FILE_CURRENT);
        }
        res
    }
}

/// The library lets go of `op`: freed now if its completion arrived,
/// else by the driver when it does. A cancelled task's op lives on
/// until then, so the kernel never writes freed memory.
///
/// # Safety
/// `op` came from a submit and is released once.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nabi_io_op_release(op: usize) {
    let op = op as *mut Op;
    // SAFETY: caller contract; the swap decides who frees.
    unsafe {
        if (*op).state.fetch_or(RELEASED, Ordering::AcqRel) & DONE != 0 {
            free_op(op);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn release_before_completion_frees_at_completion() {
        let op = new_op(16);
        // SAFETY: a fresh op, then the two parties in turn.
        unsafe {
            nabi_io_op_release(op as usize);
            // The kernel still owns the buffer: writing it is fine.
            (*op).buf.write_bytes(7, 16);
            assert_eq!(complete(op, 16), 0, "a released op wakes nobody");
        }
    }

    #[test]
    fn completion_before_release() {
        let op = new_op(4);
        // SAFETY: as above.
        unsafe {
            (*op).buf.copy_from(b"abcd".as_ptr(), 4);
            assert_eq!(complete(op, 3), op as usize);
            assert_eq!(nabi_io_op_done(op as usize), 1);
            let mut dst = [0u8; HEADER_SIZE + 4];
            assert_eq!(nabi_io_op_take(op as usize, dst.as_mut_ptr(), 0, 4), 3);
            assert_eq!(&dst[HEADER_SIZE..], b"abc\0");
            nabi_io_op_release(op as usize);
        }
    }

    #[test]
    fn keys_never_collide() {
        let op = new_op(1);
        assert_eq!(op as usize % 8, 0);
        for pid in [1, 2, 4096, i32::MAX] {
            assert_eq!(child_key(pid) % 8, 4);
        }
        // SAFETY: never submitted.
        unsafe { free_op(op) };
    }
}
