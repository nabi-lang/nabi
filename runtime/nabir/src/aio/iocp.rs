//! Windows: file reads and writes on the I/O driver's completion port,
//! for a handle opened overlapped (`FILE_FLAG_OVERLAPPED`, say through
//! `OsOpenFlags::custom_flags`, or a child's output pipe). A synchronous
//! handle cannot complete on a port: it takes the lane, as before.
//!
//! - A handle joins the port (key [`KEY_FILE`]) on its first op and
//!   stays. A second association fails, and one with a foreign port
//!   would take our completions, so `joined` remembers ours; a handle on
//!   another port takes the lane. [`forget`] (at close) drops it.
//! - Once joined, any overlapped request on the handle may post to the
//!   port, the runtime's own synchronous ones included, so the driver
//!   trusts an `lpOverlapped` only if it is in `live`, the ops in flight.
//! - The position: an overlapped handle keeps none, so a disk file's
//!   file pointer stands in: read at submit, moved past the bytes at
//!   `nabi_io_op_take`. A pipe ignores offsets.
//! - A request that fails at once posts nothing: the op is dropped and
//!   the lane repeats the call, which fails (or reads EOF) the same way.

use crate::aio::{Op, complete, free_op, new_op};
use core::cell::UnsafeCell;
use core::ptr;
use nabir_common::sys;
use nabir_common::win::{self, HANDLE};

/// The completion key of handles joined for file ops.
pub const KEY_FILE: usize = 2;

const BUCKETS: usize = 256;

/// The live ops (chained through `Op::next`) and the joined handles,
/// under `lock`.
struct Table {
    lock: sys::Lock,
    live: UnsafeCell<[*mut Op; BUCKETS]>,
    /// A malloc'd array of `cap` handles, `len` in use.
    joined: UnsafeCell<(*mut HANDLE, usize, usize)>,
}

// SAFETY: everything behind the cells is only touched with `lock` held.
unsafe impl Sync for Table {}

static TABLE: Table = Table {
    lock: sys::Lock::new(),
    live: UnsafeCell::new([ptr::null_mut(); BUCKETS]),
    joined: UnsafeCell::new((ptr::null_mut(), 0, 0)),
};

/// With the lock held: the link holding `op` (or the null link at the
/// end of its chain).
fn link(op: *mut Op) -> *mut *mut Op {
    // SAFETY: the caller holds the lock; ops in the table are live.
    unsafe {
        let mut l = (*TABLE.live.get())
            .as_mut_ptr()
            .add((op as usize >> 4) % BUCKETS);
        while !(*l).is_null() && *l != op {
            l = &raw mut (**l).next;
        }
        l
    }
}

/// Whether `hd` is (now) on our port.
fn join(hd: HANDLE, port: HANDLE) -> bool {
    TABLE.lock.lock();
    // SAFETY: under the lock; the array is ours.
    let ok = unsafe {
        let (arr, len, cap) = &mut *TABLE.joined.get();
        if (0..*len).any(|i| *arr.add(i) == hd) {
            true
        } else if win::CreateIoCompletionPort(hd, port, KEY_FILE, 0) == 0 {
            // Another port's (or not a handle that can join one).
            false
        } else {
            if *len == *cap {
                let n = (*cap * 2).max(16);
                let new = libc::realloc((*arr).cast(), n * size_of::<HANDLE>()).cast::<HANDLE>();
                if new.is_null() {
                    nabir_common::oom();
                }
                *arr = new;
                *cap = n;
            }
            *arr.add(*len) = hd;
            *len += 1;
            true
        }
    };
    TABLE.lock.unlock();
    ok
}

/// `hd` is closing: a handle value reused later is a new handle.
pub fn forget(hd: HANDLE) {
    TABLE.lock.lock();
    // SAFETY: under the lock.
    unsafe {
        let (arr, len, _) = &mut *TABLE.joined.get();
        if let Some(i) = (0..*len).find(|&i| *arr.add(i) == hd) {
            *len -= 1;
            *arr.add(i) = *arr.add(*len);
        }
    }
    TABLE.lock.unlock();
}

/// Start a read of `len` bytes (`src` none) or a write of `src` on `fd`:
/// the op, or null for the lane.
pub fn submit(fd: i32, len: usize, src: Option<&[u8]>) -> *mut Op {
    // The standard handles and sockets have their own paths.
    if fd <= 2 || crate::os::sock_of(fd).is_some() {
        return ptr::null_mut();
    }
    let hd = sys::handle(fd);
    if !crate::os::overlapped(hd) {
        return ptr::null_mut();
    }
    let port = crate::net::nabi_io_poller() as HANDLE;
    if !join(hd, port) {
        return ptr::null_mut();
    }
    let len = len.min(1 << 30);
    let op = new_op(len);
    // SAFETY: a fresh op, ours alone until it is in `live`.
    unsafe {
        if let Some(s) = src {
            ptr::copy_nonoverlapping(s.as_ptr(), (*op).buf, len);
        }
        (*op).hd = hd;
        // SAFETY: plain call.
        (*op).disk = win::GetFileType(hd) == win::FILE_TYPE_DISK;
        if (*op).disk {
            let mut pos = 0i64;
            if win::SetFilePointerEx(hd, 0, &raw mut pos, win::FILE_CURRENT) == 0 {
                free_op(op);
                return ptr::null_mut();
            }
            (*op).ov.Offset = pos as u32;
            (*op).ov.OffsetHigh = (pos >> 32) as u32;
        }
        // In `live` before the call: the completion may come at once.
        TABLE.lock.lock();
        *link(op) = op;
        TABLE.lock.unlock();
        let ov = &raw mut (*op).ov;
        let ok = match src {
            Some(_) => win::WriteFile(hd, (*op).buf.cast(), len as u32, ptr::null_mut(), ov),
            None => win::ReadFile(hd, (*op).buf.cast(), len as u32, ptr::null_mut(), ov),
        };
        if ok == 0 && win::GetLastError() as i32 != win::ERROR_IO_PENDING {
            // Failed at once: nothing posts. Out of `live`, dropped.
            TABLE.lock.lock();
            let l = link(op);
            *l = (*op).next;
            TABLE.lock.unlock();
            free_op(op);
            return ptr::null_mut();
        }
    }
    // Done at once or pending: either way the port gets the completion.
    op
}

/// The driver dequeued `ov` with key [`KEY_FILE`] and `n` bytes: the
/// parking key to wake, or 0 (a request that is no op of ours, or an op
/// the library let go of).
pub fn finish(ov: *mut win::OVERLAPPED, n: u32) -> usize {
    // Ops are malloc blocks, aligned for `Op`.
    #[allow(clippy::cast_ptr_alignment)]
    let op = ov.cast::<Op>();
    TABLE.lock.lock();
    let l = link(op);
    // SAFETY: under the lock; a found op is ours and in flight.
    let ours = unsafe {
        if *l == op {
            *l = (*op).next;
            true
        } else {
            false
        }
    };
    TABLE.lock.unlock();
    if !ours {
        return 0;
    }
    // SAFETY: an op in flight, completed once (it just left `live`).
    unsafe {
        let status = (*op).ov.Internal as i32;
        let res = if status >= 0 {
            i64::from(n)
        } else if status == win::STATUS_END_OF_FILE || status == win::STATUS_PIPE_BROKEN {
            // EOF, as the synchronous read reports it.
            0
        } else {
            -i64::from(win::RtlNtStatusToDosError(status))
        };
        complete(op, res)
    }
}
