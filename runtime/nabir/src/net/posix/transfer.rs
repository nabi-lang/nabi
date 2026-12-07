//! Sending and receiving, shutdown and the blocking wait.

#[allow(clippy::wildcard_imports)]
use crate::net::posix::*;

/// One `send` of `buf[off..off + len]` (no SIGPIPE): the count or `-errno`.
///
/// # Safety
/// `buf` must be a live `GcBuf<u8>` with at least `off + len` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nabi_net_send(fd: i32, buf: *mut u8, off: usize, len: usize) -> isize {
    // SAFETY: caller contract.
    let src = unsafe { region(buf, off) };
    // SAFETY: `src` is readable for `len` bytes.
    no_eintr(|| unsafe { libc::send(fd, src.cast(), len, SEND_FLAGS) })
}

/// One `recv` into `buf[off..off + len]`: the count (0 at the end) or
/// `-errno`. (WASI's preview 2 sockets are no files for `read`.)
///
/// # Safety
/// `buf` must be a live `GcBuf<u8>` with at least `off + len` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nabi_net_recv(fd: i32, buf: *mut u8, off: usize, len: usize) -> isize {
    // SAFETY: caller contract.
    let dst = unsafe { region(buf, off) };
    let (n, _) = native(|| {
        // SAFETY: `dst` is writable for `len` bytes.
        no_eintr(|| unsafe { libc::recv(fd, dst.cast(), len, 0) })
    });
    n
}

#[cfg(any(unix, target_env = "p2"))]
/// One datagram `buf[off..off + len]` to `addr`: the count or `-errno`.
///
/// # Safety
/// `buf` must be a live `GcBuf<u8>` with at least `off + len` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nabi_net_send_to(
    fd: i32,
    buf: *mut u8,
    off: usize,
    len: usize,
    addr: *mut u8,
) -> isize {
    let (ss, sl) = read_addr(addr);
    // SAFETY: caller contract.
    let src = unsafe { region(buf, off) };
    // SAFETY: valid buffer and sockaddr.
    no_eintr(|| unsafe {
        libc::sendto(fd, src.cast(), len, SEND_FLAGS, (&raw const ss).cast(), sl)
    })
}

#[cfg(any(unix, target_env = "p2"))]
/// One datagram into `buf[off..off + len]` (truncated to fit); the
/// sender goes to `out` (may be null). The count or `-errno`.
///
/// # Safety
/// `buf` must be a live `GcBuf<u8>` with at least `off + len` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nabi_net_recv_from(
    fd: i32,
    buf: *mut u8,
    off: usize,
    len: usize,
    out: *mut u8,
) -> isize {
    // SAFETY: caller contract.
    unsafe { recv_from(fd, buf, off, len, out, 0) }
}

#[cfg(any(unix, target_env = "p2"))]
/// [`nabi_net_recv_from`] that leaves the data queued (`MSG_PEEK`).
///
/// # Safety
/// `buf` must be a live `GcBuf<u8>` with at least `off + len` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nabi_net_peek(
    fd: i32,
    buf: *mut u8,
    off: usize,
    len: usize,
    out: *mut u8,
) -> isize {
    // SAFETY: caller contract.
    unsafe { recv_from(fd, buf, off, len, out, libc::MSG_PEEK) }
}

#[cfg(any(unix, target_env = "p2"))]
/// `recvfrom` with `flags` into `buf[off..off + len]`; the sender goes to
/// `out` (may be null).
///
/// # Safety
/// `buf` must be a live `GcBuf<u8>` with at least `off + len` bytes.
unsafe fn recv_from(
    fd: i32,
    buf: *mut u8,
    off: usize,
    len: usize,
    out: *mut u8,
    flags: libc::c_int,
) -> isize {
    // SAFETY: caller contract.
    let dst = unsafe { region(buf, off) };
    // SAFETY: zeroed storage is a valid out-buffer.
    let mut ss: libc::sockaddr_storage = unsafe { zeroed() };
    let mut sl = size_of::<libc::sockaddr_storage>() as libc::socklen_t;
    // SAFETY: `dst` is writable for `len` bytes.
    let n = no_eintr(|| unsafe {
        libc::recvfrom(
            fd,
            dst.cast(),
            len,
            flags,
            (&raw mut ss).cast(),
            &raw mut sl,
        )
    });
    if n >= 0 && sl > 0 {
        write_addr(out, (&raw const ss).cast());
    }
    n
}

/// The most buffers one vectored call hands the OS; a call with more
/// reads or writes the first ones.
#[cfg(unix)]
const MAX_IOV: usize = 64;

/// Buffer `i` of a vectored call: its `GcBuf<u8>`, offset and length.
///
/// # Safety
/// `bufs` must be a live `GcBuf<GcBuf<u8>>` and `spans` a live
/// `GcBuf<i64>` of `(offset, length)` pairs, both longer than `i`.
#[allow(clippy::cast_ptr_alignment)] // GC payloads are 8-aligned
unsafe fn span(bufs: *mut u8, spans: *mut u8, i: usize) -> (*mut u8, usize, usize) {
    // SAFETY: caller contract.
    unsafe {
        let at = bufs.add(HEADER_SIZE).cast::<usize>().add(i);
        let b = nabir_gc::load_ref(at, *at) as *mut u8;
        (
            b,
            *word(spans, 2 * i) as usize,
            *word(spans, 2 * i + 1) as usize,
        )
    }
}

/// `n` (at most [`MAX_IOV`]) buffers of a vectored call as `iovec`s.
///
/// # Safety
/// As [`span`], for each `i < n`.
#[cfg(unix)]
unsafe fn iovecs(bufs: *mut u8, spans: *mut u8, n: usize) -> ([libc::iovec; MAX_IOV], usize) {
    let mut iov = [libc::iovec {
        iov_base: core::ptr::null_mut(),
        iov_len: 0,
    }; MAX_IOV];
    let n = n.min(MAX_IOV);
    for (i, v) in iov.iter_mut().take(n).enumerate() {
        // SAFETY: caller contract.
        let (b, off, len) = unsafe { span(bufs, spans, i) };
        // SAFETY: as above.
        v.iov_base = unsafe { region(b, off) }.cast();
        v.iov_len = len;
    }
    (iov, n)
}

/// One scatter read into `n` buffers (`bufs[i][off..off + len]`, the
/// pairs in `spans`): the count (0 at the end) or `-errno`.
///
/// # Safety
/// `bufs` must be a live `GcBuf<GcBuf<u8>>` of `n` buffers and `spans` a
/// live `GcBuf<i64>` of `2 * n` words, each region in its buffer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nabi_net_recv_vec(
    fd: i32,
    bufs: *mut u8,
    spans: *mut u8,
    n: usize,
) -> isize {
    #[cfg(unix)]
    {
        // SAFETY: caller contract.
        let (mut iov, k) = unsafe { iovecs(bufs, spans, n) };
        // SAFETY: zeroed is a valid msghdr.
        let mut m: libc::msghdr = unsafe { zeroed() };
        m.msg_iov = iov.as_mut_ptr();
        m.msg_iovlen = k as _;
        // SAFETY: `m` points at `k` writable regions.
        no_eintr(|| unsafe { libc::recvmsg(fd, &raw mut m, 0) })
    }
    #[cfg(not(unix))]
    {
        for i in 0..n {
            // SAFETY: caller contract.
            let (b, off, len) = unsafe { span(bufs, spans, i) };
            if len > 0 {
                // SAFETY: as above.
                return unsafe { nabi_net_recv(fd, b, off, len) };
            }
        }
        0
    }
}

/// One gather write of `n` buffers (as in [`nabi_net_recv_vec`]), no
/// SIGPIPE: the count or `-errno`.
///
/// # Safety
/// As [`nabi_net_recv_vec`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nabi_net_send_vec(
    fd: i32,
    bufs: *mut u8,
    spans: *mut u8,
    n: usize,
) -> isize {
    #[cfg(unix)]
    {
        // SAFETY: caller contract.
        let (mut iov, k) = unsafe { iovecs(bufs, spans, n) };
        // SAFETY: zeroed is a valid msghdr.
        let mut m: libc::msghdr = unsafe { zeroed() };
        m.msg_iov = iov.as_mut_ptr();
        m.msg_iovlen = k as _;
        // SAFETY: `m` points at `k` readable regions.
        no_eintr(|| unsafe { libc::sendmsg(fd, &raw const m, SEND_FLAGS) })
    }
    #[cfg(not(unix))]
    {
        for i in 0..n {
            // SAFETY: caller contract.
            let (b, off, len) = unsafe { span(bufs, spans, i) };
            if len > 0 {
                // SAFETY: as above.
                return unsafe { nabi_net_send(fd, b, off, len) };
            }
        }
        0
    }
}

/// `shutdown`: `how` 0 read, 1 write, 2 both.
#[unsafe(no_mangle)]
pub extern "C" fn nabi_net_shutdown(fd: i32, how: i32) -> i32 {
    // wasi-libc's values; preview 1's are not in the `libc` crate.
    #[cfg(all(target_os = "wasi", not(target_env = "p2")))]
    let h = match how {
        0 => 1,
        1 => 2,
        _ => 3,
    };
    #[cfg(any(unix, target_env = "p2"))]
    let h = match how {
        0 => libc::SHUT_RD,
        1 => libc::SHUT_WR,
        _ => libc::SHUT_RDWR,
    };
    // SAFETY: plain libc call.
    ret(unsafe { libc::shutdown(fd, h) } as isize) as i32
}

/// Block (parked for the GC) until `fd` is readable (`write == 0`) or
/// writable, at most `timeout_ns` (< 0: no limit). 1 ready, 0 timed out,
/// or `-errno`. Hang-ups and errors count as ready (the next call
/// reports them).
#[unsafe(no_mangle)]
pub extern "C" fn nabi_net_wait(fd: i32, write: i32, timeout_ns: i64) -> i32 {
    let mut p = libc::pollfd {
        fd,
        events: if write != 0 {
            libc::POLLOUT
        } else {
            libc::POLLIN
        },
        revents: 0,
    };
    let ms = if timeout_ns < 0 {
        -1
    } else {
        // Round up: a 1 ns timeout still waits one tick.
        (timeout_ns.saturating_add(999_999) / 1_000_000).min(i64::from(i32::MAX)) as libc::c_int
    };
    let mut poll = |ms| {
        loop {
            // SAFETY: one valid pollfd.
            let r = unsafe { libc::poll(&raw mut p, 1, ms) };
            if r >= 0 || errno() != libc::EINTR {
                break r;
            }
        }
    };
    if ms == 0 {
        let r = poll(0);
        return if r < 0 { -errno() } else { i32::from(r > 0) };
    }
    let (r, e) = native(|| poll(ms));
    if r < 0 { -e } else { i32::from(r > 0) }
}
