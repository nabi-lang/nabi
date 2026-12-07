//! Linux: file reads and writes on one `io_uring` per process, by raw
//! syscalls (no liburing).
//!
//! The ring is set up on first use. Any failure there turns it off for
//! good and the library takes the lane: a kernel before 5.6 (no
//! `IORING_FEAT_RW_CUR_POS`), seccomp's `EPERM` / `ENOSYS`,
//! `kernel.io_uring_disabled`, no memory for the rings.
//!
//! - Submitters hold `SUBMIT` and enter each SQE at once, so the SQ never
//!   holds more than the one being entered. No SQPOLL: the kernel reads
//!   the SQ only inside `io_uring_enter`, so an SQE it did not take can
//!   be withdrawn under the lock.
//! - Only the I/O driver reaps, when epoll reports the ring fd readable
//!   (level-triggered: CQEs left over are reported again).
//! - At most `cq_entries` ops are in flight (`IN_FLIGHT`), so the CQ can
//!   never overflow; past that the library takes the lane.
//! - Reads and writes use offset -1: the file's position, advanced as
//!   read(2) / write(2) would (`O_APPEND` included).

use crate::aio::{Op, complete, free_op, new_op};
use core::cell::UnsafeCell;
use core::ptr;
use core::sync::atomic::{AtomicU8, AtomicU32, Ordering};
use nabir_common::sys::Lock;

#[repr(C)]
#[derive(Default)]
struct SqOffsets {
    head: u32,
    tail: u32,
    ring_mask: u32,
    ring_entries: u32,
    flags: u32,
    dropped: u32,
    array: u32,
    resv1: u32,
    user_addr: u64,
}

#[repr(C)]
#[derive(Default)]
struct CqOffsets {
    head: u32,
    tail: u32,
    ring_mask: u32,
    ring_entries: u32,
    overflow: u32,
    cqes: u32,
    flags: u32,
    resv1: u32,
    user_addr: u64,
}

/// `struct io_uring_params`.
#[repr(C)]
#[derive(Default)]
struct Params {
    sq_entries: u32,
    cq_entries: u32,
    flags: u32,
    sq_thread_cpu: u32,
    sq_thread_idle: u32,
    features: u32,
    wq_fd: u32,
    resv: [u32; 3],
    sq_off: SqOffsets,
    cq_off: CqOffsets,
}

/// `struct io_uring_sqe` (64 bytes).
#[repr(C)]
#[derive(Default)]
struct Sqe {
    opcode: u8,
    flags: u8,
    ioprio: u16,
    fd: i32,
    off: u64,
    addr: u64,
    len: u32,
    rw_flags: u32,
    user_data: u64,
    buf_index: u16,
    personality: u16,
    splice_fd_in: i32,
    addr3: u64,
    pad: u64,
}

/// `struct io_uring_cqe` (16 bytes).
#[repr(C)]
struct Cqe {
    user_data: u64,
    res: i32,
    flags: u32,
}

const OP_READ: u8 = 22;
const OP_WRITE: u8 = 23;
const FEAT_SINGLE_MMAP: u32 = 1 << 0;
const FEAT_NODROP: u32 = 1 << 1;
const FEAT_SUBMIT_STABLE: u32 = 1 << 2;
const FEAT_RW_CUR_POS: u32 = 1 << 3;
const NEEDED: u32 = FEAT_SINGLE_MMAP | FEAT_NODROP | FEAT_SUBMIT_STABLE | FEAT_RW_CUR_POS;
const OFF_SQ_RING: libc::off_t = 0;
const OFF_SQES: libc::off_t = 0x1000_0000;
const ENTRIES: u32 = 256;
/// One request's most bytes (as Linux caps read(2) itself).
const MAX_LEN: usize = 0x7fff_f000;

/// The mapped ring. Pointers into the shared mapping, which lives as
/// long as the process.
struct Ring {
    fd: i32,
    sq_head: *const AtomicU32,
    sq_tail: *const AtomicU32,
    sq_mask: u32,
    sq_entries: u32,
    sq_array: *mut u32,
    sqes: *mut Sqe,
    cq_head: *const AtomicU32,
    cq_tail: *const AtomicU32,
    cq_mask: u32,
    cq_entries: u32,
    cqes: *const Cqe,
}

struct Slot(UnsafeCell<Option<Ring>>);

// SAFETY: written once under `SETUP` before `STATE` says on, then only
// read; the SQ under `SUBMIT`, the CQ by the driver alone.
unsafe impl Sync for Slot {}

static RING: Slot = Slot(UnsafeCell::new(None));
/// 0 not tried, 1 on, 2 off.
static STATE: AtomicU8 = AtomicU8::new(0);
static SETUP: Lock = Lock::new();
static SUBMIT: Lock = Lock::new();
static IN_FLIGHT: AtomicU32 = AtomicU32::new(0);

/// The ring, set up on first use; `None` when the kernel refuses.
fn ring() -> Option<&'static Ring> {
    match STATE.load(Ordering::Acquire) {
        1 => {}
        2 => return None,
        _ => {
            SETUP.lock();
            if STATE.load(Ordering::Acquire) == 0 {
                let r = setup();
                let on = r.is_some();
                // SAFETY: under `SETUP`, before `STATE` publishes it.
                unsafe { *RING.0.get() = r };
                STATE.store(if on { 1 } else { 2 }, Ordering::Release);
                if on {
                    // SAFETY: just published.
                    let fd = unsafe { (*RING.0.get()).as_ref() }.map_or(-1, |r| r.fd);
                    crate::net::watch_ring(fd);
                }
            }
            SETUP.unlock();
            if STATE.load(Ordering::Acquire) != 1 {
                return None;
            }
        }
    }
    // SAFETY: on: written once, read-only from here.
    unsafe { (*RING.0.get()).as_ref() }
}

/// `io_uring_setup` and the two mappings, or `None`.
fn setup() -> Option<Ring> {
    let mut p = Params::default();
    // SAFETY: a valid params block.
    let fd = unsafe { libc::syscall(libc::SYS_io_uring_setup, ENTRIES, &raw mut p) } as i32;
    if fd < 0 {
        return None;
    }
    let close = || {
        // SAFETY: our own fd.
        unsafe { libc::close(fd) };
        None
    };
    if p.features & NEEDED != NEEDED {
        return close();
    }
    let sq_size = p.sq_off.array as usize + p.sq_entries as usize * 4;
    let cq_size = p.cq_off.cqes as usize + p.cq_entries as usize * size_of::<Cqe>();
    let size = sq_size.max(cq_size);
    // SAFETY: mapping the ring fd as the kernel describes it.
    let (rings, sqes) = unsafe {
        let prot = libc::PROT_READ | libc::PROT_WRITE;
        let flags = libc::MAP_SHARED | libc::MAP_POPULATE;
        let rings = libc::mmap(ptr::null_mut(), size, prot, flags, fd, OFF_SQ_RING);
        if rings == libc::MAP_FAILED {
            return close();
        }
        let n = p.sq_entries as usize * size_of::<Sqe>();
        let sqes = libc::mmap(ptr::null_mut(), n, prot, flags, fd, OFF_SQES);
        if sqes == libc::MAP_FAILED {
            libc::munmap(rings, size);
            return close();
        }
        (rings.cast::<u8>(), sqes.cast::<Sqe>())
    };
    // Offsets into the ring mapping (u32 fields, 4-aligned).
    #[allow(clippy::cast_ptr_alignment)]
    let at = |off: u32| -> *mut u32 { rings.wrapping_add(off as usize).cast::<u32>() };
    // SAFETY: the masks and entry counts are plain u32s in the mapping.
    let (sq_mask, cq_mask) = unsafe { (*at(p.sq_off.ring_mask), *at(p.cq_off.ring_mask)) };
    Some(Ring {
        fd,
        sq_head: at(p.sq_off.head).cast(),
        sq_tail: at(p.sq_off.tail).cast(),
        sq_mask,
        sq_entries: p.sq_entries,
        sq_array: at(p.sq_off.array),
        sqes,
        cq_head: at(p.cq_off.head).cast(),
        cq_tail: at(p.cq_off.tail).cast(),
        cq_mask,
        cq_entries: p.cq_entries,
        cqes: at(p.cq_off.cqes).cast(),
    })
}

/// Start a read of `len` bytes (`src` none) or a write of `src` on `fd`:
/// the op, or null for the lane (ring off, full, or not taken).
pub fn submit(fd: i32, len: usize, src: Option<&[u8]>) -> *mut Op {
    let Some(r) = ring() else {
        return ptr::null_mut();
    };
    if IN_FLIGHT.fetch_add(1, Ordering::AcqRel) >= r.cq_entries {
        IN_FLIGHT.fetch_sub(1, Ordering::AcqRel);
        return ptr::null_mut();
    }
    let len = len.min(MAX_LEN);
    let op = new_op(len);
    // SAFETY: a fresh op whose buffer has `len` bytes.
    let buf = unsafe {
        if let Some(s) = src {
            ptr::copy_nonoverlapping(s.as_ptr(), (*op).buf, len);
        }
        (*op).buf
    };
    let sqe = Sqe {
        opcode: if src.is_some() { OP_WRITE } else { OP_READ },
        fd,
        off: u64::MAX,
        addr: buf as u64,
        len: len as u32,
        user_data: op as u64,
        ..Sqe::default()
    };
    SUBMIT.lock();
    // SAFETY: the ring's shared words; the SQ slots under `SUBMIT`.
    let taken = unsafe {
        let tail = (*r.sq_tail).load(Ordering::Relaxed);
        let head = (*r.sq_head).load(Ordering::Acquire);
        if tail.wrapping_sub(head) < r.sq_entries {
            let i = tail & r.sq_mask;
            r.sqes.add(i as usize).write(sqe);
            r.sq_array.add(i as usize).write(i);
            (*r.sq_tail).store(tail.wrapping_add(1), Ordering::Release);
            enter(r.fd);
            if (*r.sq_head).load(Ordering::Acquire) == tail {
                // Not taken (EAGAIN, EBUSY): withdraw it. No other
                // thread enters, so the kernel cannot take it later.
                (*r.sq_tail).store(tail, Ordering::Release);
                false
            } else {
                true
            }
        } else {
            false
        }
    };
    SUBMIT.unlock();
    if !taken {
        IN_FLIGHT.fetch_sub(1, Ordering::AcqRel);
        // SAFETY: the kernel never saw it.
        unsafe { free_op(op) };
        return ptr::null_mut();
    }
    op
}

/// `io_uring_enter` for one SQE, retried on `EINTR`. A read the page
/// cache holds runs inline here, so it counts as a blocking call.
fn enter(fd: i32) {
    crate::os::native(|| {
        loop {
            // SAFETY: plain syscall; no signal mask.
            let r = unsafe {
                libc::syscall(
                    libc::SYS_io_uring_enter,
                    fd,
                    1u32,
                    0u32,
                    0u32,
                    ptr::null::<libc::sigset_t>(),
                    0usize,
                )
            };
            if r >= 0 || crate::os::errno() != libc::EINTR {
                break;
            }
        }
    });
}

/// The driver (epoll said the ring fd is readable): finish the CQEs
/// there, up to `out.len()`, each woken op's key into `out` as `-key`.
/// The count written.
pub fn reap(out: &mut [i64]) -> usize {
    // SAFETY: on once the ring fd was watched.
    let Some(r) = (unsafe { (*RING.0.get()).as_ref() }) else {
        return 0;
    };
    let mut n = 0;
    // SAFETY: the CQ words; only this thread moves the head.
    unsafe {
        let mut head = (*r.cq_head).load(Ordering::Relaxed);
        let tail = (*r.cq_tail).load(Ordering::Acquire);
        while head != tail && n < out.len() {
            let c = &*r.cqes.add((head & r.cq_mask) as usize);
            let key = complete(c.user_data as *mut Op, i64::from(c.res));
            IN_FLIGHT.fetch_sub(1, Ordering::AcqRel);
            if key != 0 {
                out[n] = -(key as i64);
                n += 1;
            }
            head = head.wrapping_add(1);
        }
        (*r.cq_head).store(head, Ordering::Release);
    }
    n
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::aio::{nabi_io_op_done, nabi_io_op_release};

    /// Block until a CQE is there, then reap: the keys woken.
    fn wait_one() -> Vec<i64> {
        let r = ring().unwrap();
        // SAFETY: plain syscall; GETEVENTS (1) with min_complete 1.
        unsafe {
            libc::syscall(
                libc::SYS_io_uring_enter,
                r.fd,
                0u32,
                1u32,
                1u32,
                ptr::null::<libc::sigset_t>(),
                0usize,
            )
        };
        let mut out = [0i64; 8];
        let n = reap(&mut out);
        out[..n].to_vec()
    }

    #[test]
    fn read_and_cancel_mid_read() {
        let _serial = crate::aio::TEST_LOCK.lock();
        if ring().is_none() {
            // An old kernel or a sandbox: the lane covers it.
            return;
        }
        let mut fds = [0; 2];
        // SAFETY: a fresh pipe.
        assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);
        // SAFETY: a few bytes into our pipe.
        unsafe { libc::write(fds[1], b"hi".as_ptr().cast(), 2) };
        let op = submit(fds[0], 16, None);
        assert!(!op.is_null());
        assert_eq!(wait_one(), [-(op as i64)]);
        // SAFETY: done, then released once.
        unsafe {
            assert_eq!(nabi_io_op_done(op as usize), 1);
            assert_eq!(&*core::ptr::slice_from_raw_parts((*op).buf, 2), b"hi");
            nabi_io_op_release(op as usize);
        }

        // The cancel: the reader lets go while the read waits for data;
        // the CQE still lands in the op's own buffer, then frees it.
        let op = submit(fds[0], 16, None);
        assert!(!op.is_null());
        // SAFETY: released once, before its completion.
        unsafe { nabi_io_op_release(op as usize) };
        // SAFETY: as above.
        unsafe { libc::write(fds[1], b"late".as_ptr().cast(), 4) };
        assert_eq!(wait_one(), Vec::<i64>::new(), "a released op wakes nobody");
        assert_eq!(IN_FLIGHT.load(Ordering::Acquire), 0);
        // SAFETY: our own fds.
        unsafe {
            libc::close(fds[0]);
            libc::close(fds[1]);
        }
    }
}
