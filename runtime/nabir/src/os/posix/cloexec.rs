//! Close-on-exec fd creation.
//!
//! A child must inherit only the fds it is given. An fd made without
//! `FD_CLOEXEC` set atomically leaks into a child that another thread
//! starts in between, and e.g. holds a pipe's write end open until that
//! unrelated child exits. Where the kernel sets the flag atomically
//! (`pipe2`, `SOCK_CLOEXEC`, `accept4`) these are plain calls. Apple has
//! none of those: there the create + `fcntl` runs under [`create`]'s
//! shared lock, and [`spawning`] holds it exclusively across `fork` /
//! `posix_spawn`.

#[cfg(not(target_vendor = "apple"))]
use crate::os::errno;

/// Run `f`, which starts a child, with no close-on-exec fd half made.
pub(crate) fn spawning<R>(f: impl FnOnce() -> R) -> R {
    #[cfg(target_vendor = "apple")]
    {
        lock::write();
        let r = f();
        lock::unlock();
        r
    }
    #[cfg(not(target_vendor = "apple"))]
    f()
}

/// Run `f`, which makes fds and marks them close-on-exec, out of any
/// [`spawning`] section.
#[cfg(target_vendor = "apple")]
pub(crate) fn create<R>(f: impl FnOnce() -> R) -> R {
    lock::read();
    let r = f();
    lock::unlock();
    r
}

/// Set close-on-exec on `fd`.
pub(crate) fn mark(fd: i32) {
    // SAFETY: plain fcntl on an fd the caller owns.
    unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) };
}

/// `pipe`, both ends close-on-exec: 0 or -1 with `errno` set.
pub(crate) fn pipe(p: &mut [i32; 2]) -> i32 {
    #[cfg(target_vendor = "apple")]
    {
        create(|| {
            // SAFETY: `p` holds two fds.
            let r = unsafe { libc::pipe(p.as_mut_ptr()) };
            if r == 0 {
                mark(p[0]);
                mark(p[1]);
            }
            r
        })
    }
    // SAFETY: `p` holds two fds.
    #[cfg(not(target_vendor = "apple"))]
    unsafe {
        libc::pipe2(p.as_mut_ptr(), libc::O_CLOEXEC)
    }
}

/// `socket`, close-on-exec: the fd or -1 with `errno` set.
pub(crate) fn socket(af: i32, ty: i32, proto: i32) -> i32 {
    #[cfg(target_vendor = "apple")]
    {
        create(|| {
            // SAFETY: plain libc call.
            let fd = unsafe { libc::socket(af, ty, proto) };
            if fd >= 0 {
                mark(fd);
            }
            fd
        })
    }
    // SAFETY: plain libc call.
    #[cfg(not(target_vendor = "apple"))]
    unsafe {
        libc::socket(af, ty | libc::SOCK_CLOEXEC, proto)
    }
}

/// `socketpair`, both ends close-on-exec: 0 or -1 with `errno` set.
pub(crate) fn socketpair(af: i32, ty: i32, fds: &mut [i32; 2]) -> i32 {
    #[cfg(target_vendor = "apple")]
    {
        create(|| {
            // SAFETY: `fds` holds two fds.
            let r = unsafe { libc::socketpair(af, ty, 0, fds.as_mut_ptr()) };
            if r == 0 {
                mark(fds[0]);
                mark(fds[1]);
            }
            r
        })
    }
    // SAFETY: `fds` holds two fds.
    #[cfg(not(target_vendor = "apple"))]
    unsafe {
        libc::socketpair(af, ty | libc::SOCK_CLOEXEC, 0, fds.as_mut_ptr())
    }
}

/// `accept`, the connection close-on-exec: its fd or -1 with `errno`
/// set.
///
/// # Safety
///
/// `addr` / `len` as for `accept`.
pub(crate) unsafe fn accept(fd: i32, addr: *mut libc::sockaddr, len: *mut libc::socklen_t) -> i32 {
    #[cfg(target_vendor = "apple")]
    {
        create(|| {
            // SAFETY: the caller's out-pointers.
            let c = unsafe { libc::accept(fd, addr, len) };
            if c >= 0 {
                mark(c);
            }
            c
        })
    }
    // SAFETY: the caller's out-pointers.
    #[cfg(not(target_vendor = "apple"))]
    unsafe {
        libc::accept4(fd, addr, len, libc::SOCK_CLOEXEC)
    }
}

/// `posix_openpt(O_RDWR | O_NOCTTY)`, close-on-exec: the master or -1
/// with `errno` set.
pub(crate) fn openpt() -> i32 {
    let fl = libc::O_RDWR | libc::O_NOCTTY;
    #[cfg(target_vendor = "apple")]
    {
        create(|| {
            // SAFETY: plain libc call.
            let m = unsafe { libc::posix_openpt(fl) };
            if m >= 0 {
                mark(m);
            }
            m
        })
    }
    #[cfg(not(target_vendor = "apple"))]
    {
        // SAFETY: plain libc call.
        let m = unsafe { libc::posix_openpt(fl | libc::O_CLOEXEC) };
        if m >= 0 || errno() != libc::EINVAL {
            return m;
        }
        // A libc that rejects the flag: mark it after.
        // SAFETY: plain libc call.
        let m = unsafe { libc::posix_openpt(fl) };
        if m >= 0 {
            mark(m);
        }
        m
    }
}

#[cfg(target_vendor = "apple")]
mod lock {
    use core::cell::UnsafeCell;

    struct RwLock(UnsafeCell<libc::pthread_rwlock_t>);

    // SAFETY: a pthread rwlock is made for sharing between threads.
    unsafe impl Sync for RwLock {}

    static LOCK: RwLock = RwLock(UnsafeCell::new(libc::PTHREAD_RWLOCK_INITIALIZER));

    pub(super) fn read() {
        // SAFETY: a static, initialized rwlock.
        unsafe { libc::pthread_rwlock_rdlock(LOCK.0.get()) };
    }

    pub(super) fn write() {
        // SAFETY: as above.
        unsafe { libc::pthread_rwlock_wrlock(LOCK.0.get()) };
    }

    pub(super) fn unlock() {
        // SAFETY: held by this thread.
        unsafe { libc::pthread_rwlock_unlock(LOCK.0.get()) };
    }
}
