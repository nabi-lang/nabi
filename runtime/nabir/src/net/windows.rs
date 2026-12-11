//! Winsock sockets behind `std::net` and the I/O
//! driver's poller on Windows. Same `nabi_net_*` / `nabi_io_*`
//! symbols and conventions as the POSIX `net`; error codes are Winsock
//! codes. A socket's fd is its handle with bit 0 set (`os::fd_of`).
//!
//! The driver is readiness on a completion port: each
//! watched socket has at most one `IOCTL_AFD_POLL` request in flight on
//! a shared `\Device\Afd` handle bound to the port. The request
//! completes (on the port) once any of the socket's armed directions is
//! ready. `nabi_io_poll` reports those directions and disarms them, then
//! re-arms the rest; `nabi_io_watch` re-arms both. That gives the epoll
//! `EPOLLET` contract the library relies on: one event per readiness
//! after each watch, spurious events allowed.

use crate::os::{fd_of, native, region, sock_of};
use crate::str::NabiStr;
use core::cell::UnsafeCell;
use core::ffi::c_void;
use core::mem::{size_of, zeroed};
use core::ptr;
use core::sync::atomic::{AtomicBool, AtomicI64, AtomicIsize, Ordering};
use nabir_common::header::HEADER_SIZE;
use nabir_common::sys;
use nabir_common::win::{self, HANDLE, SOCKET};

const ADDR_WORDS: usize = 20;

const AF_UNIX: i32 = 1;
const AF_INET: i32 = 2;
const AF_INET6: i32 = 23;
const SOCK_STREAM: i32 = 1;
const SOCK_DGRAM: i32 = 2;
const SOCK_RAW: i32 = 3;
const SOL_SOCKET: i32 = 0xFFFF;
const SO_REUSEADDR: i32 = 0x4;
const SO_KEEPALIVE: i32 = 0x8;
const SO_BROADCAST: i32 = 0x20;
const SO_LINGER: i32 = 0x80;
const SO_SNDBUF: i32 = 0x1001;
const SO_RCVBUF: i32 = 0x1002;
const SO_ERROR: i32 = 0x1007;
const IPPROTO_IP: i32 = 0;
const IPPROTO_TCP: i32 = 6;
const IPPROTO_IPV6: i32 = 41;
const IP_TOS: i32 = 3;
const IP_TTL: i32 = 4;
const IP_MULTICAST_IF: i32 = 9;
const IP_MULTICAST_TTL: i32 = 10;
const IP_MULTICAST_LOOP: i32 = 11;
const IP_ADD_MEMBERSHIP: i32 = 12;
const IP_DROP_MEMBERSHIP: i32 = 13;
const IPV6_UNICAST_HOPS: i32 = 4;
const IPV6_MULTICAST_IF: i32 = 9;
const IPV6_MULTICAST_HOPS: i32 = 10;
const IPV6_MULTICAST_LOOP: i32 = 11;
const IPV6_ADD_MEMBERSHIP: i32 = 12;
const IPV6_DROP_MEMBERSHIP: i32 = 13;
const IPV6_V6ONLY: i32 = 27;
const IPV6_TCLASS: i32 = 39;
const TCP_NODELAY: i32 = 1;
const TCP_KEEPIDLE: i32 = 3;
const TCP_KEEPCNT: i32 = 16;
const TCP_KEEPINTVL: i32 = 17;
const MSG_PEEK: i32 = 0x2;
const FIONBIO: i32 = 0x8004_667E_u32 as i32;
const SIO_BASE_HANDLE: u32 = 0x4800_0022;
const WSA_FLAG_OVERLAPPED: u32 = 0x1;
const WSA_FLAG_NO_HANDLE_INHERIT: u32 = 0x80;
const POLLERR: i16 = 0x1;
const POLLHUP: i16 = 0x2;
const POLLWRNORM: i16 = 0x10;
const POLLRDNORM: i16 = 0x100;
const SOCKET_ERROR: i32 = -1;
const WSAEMSGSIZE: i32 = 10040;

#[repr(C)]
struct SockaddrIn {
    family: u16,
    port: u16,
    addr: [u8; 4],
    zero: [u8; 8],
}

#[repr(C)]
struct SockaddrIn6 {
    family: u16,
    port: u16,
    flowinfo: u32,
    addr: [u8; 16],
    scope_id: u32,
}

#[repr(C, align(8))]
struct SockaddrStorage([u8; 128]);

/// `sockaddr_un` (afunix.h).
#[repr(C)]
struct SockaddrUn {
    family: u16,
    path: [u8; 108],
}

/// `ADDRINFOEXW`.
#[repr(C)]
struct AddrInfoExW {
    flags: i32,
    family: i32,
    socktype: i32,
    protocol: i32,
    addrlen: usize,
    canonname: *mut u16,
    addr: *mut SockaddrStorage,
    blob: *mut c_void,
    bloblen: usize,
    provider: *mut c_void,
    next: *mut Self,
}

#[repr(C)]
struct WsaPollFd {
    fd: SOCKET,
    events: i16,
    revents: i16,
}

/// `WSAPROTOCOL_INFOW`, passed through opaquely.
#[repr(C)]
struct ProtocolInfo([u32; 157]);

#[repr(C)]
struct Linger {
    onoff: u16,
    secs: u16,
}

#[repr(C)]
struct IpMreq {
    multiaddr: u32,
    interface: u32,
}

#[repr(C)]
struct Ipv6Mreq {
    multiaddr: [u8; 16],
    interface: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct WsaBuf {
    len: u32,
    buf: *mut u8,
}

unsafe extern "system" {
    fn WSAStartup(version: u16, data: *mut u8) -> i32;
    fn WSAGetLastError() -> i32;
    fn WSASocketW(
        af: i32,
        ty: i32,
        proto: i32,
        info: *mut ProtocolInfo,
        g: u32,
        flags: u32,
    ) -> SOCKET;
    fn WSADuplicateSocketW(s: SOCKET, pid: u32, info: *mut ProtocolInfo) -> i32;
    fn WSAIoctl(
        s: SOCKET,
        code: u32,
        input: *const c_void,
        in_len: u32,
        output: *mut c_void,
        out_len: u32,
        returned: *mut u32,
        ov: *mut c_void,
        routine: *mut c_void,
    ) -> i32;
    fn WSAPoll(fds: *mut WsaPollFd, n: u32, ms: i32) -> i32;
    fn closesocket(s: SOCKET) -> i32;
    fn ioctlsocket(s: SOCKET, cmd: i32, arg: *mut u32) -> i32;
    fn bind(s: SOCKET, addr: *const SockaddrStorage, len: i32) -> i32;
    fn listen(s: SOCKET, backlog: i32) -> i32;
    fn connect(s: SOCKET, addr: *const SockaddrStorage, len: i32) -> i32;
    fn accept(s: SOCKET, addr: *mut SockaddrStorage, len: *mut i32) -> SOCKET;
    fn getsockopt(s: SOCKET, level: i32, name: i32, v: *mut c_void, len: *mut i32) -> i32;
    fn setsockopt(s: SOCKET, level: i32, name: i32, v: *const c_void, len: i32) -> i32;
    fn getsockname(s: SOCKET, addr: *mut SockaddrStorage, len: *mut i32) -> i32;
    fn getpeername(s: SOCKET, addr: *mut SockaddrStorage, len: *mut i32) -> i32;
    #[link_name = "send"]
    fn wsa_send(s: SOCKET, buf: *const u8, len: i32, flags: i32) -> i32;
    fn sendto(
        s: SOCKET,
        buf: *const u8,
        len: i32,
        flags: i32,
        to: *const SockaddrStorage,
        tolen: i32,
    ) -> i32;
    #[link_name = "recv"]
    fn wsa_recv(s: SOCKET, buf: *mut u8, len: i32, flags: i32) -> i32;
    fn recvfrom(
        s: SOCKET,
        buf: *mut u8,
        len: i32,
        flags: i32,
        from: *mut SockaddrStorage,
        fromlen: *mut i32,
    ) -> i32;
    fn shutdown(s: SOCKET, how: i32) -> i32;
    fn WSARecv(
        s: SOCKET,
        bufs: *mut WsaBuf,
        n: u32,
        got: *mut u32,
        flags: *mut u32,
        ov: *mut c_void,
        routine: *mut c_void,
    ) -> i32;
    fn WSASend(
        s: SOCKET,
        bufs: *mut WsaBuf,
        n: u32,
        sent: *mut u32,
        flags: u32,
        ov: *mut c_void,
        routine: *mut c_void,
    ) -> i32;
    fn GetAddrInfoExW(
        node: *const u16,
        service: *const u16,
        namespace: u32,
        nspid: *mut c_void,
        hints: *const AddrInfoExW,
        res: *mut *mut AddrInfoExW,
        timeout: *mut c_void,
        ov: *mut win::OVERLAPPED,
        routine: *mut c_void,
        handle: *mut HANDLE,
    ) -> i32;
    fn GetAddrInfoExOverlappedResult(ov: *mut win::OVERLAPPED) -> i32;
    fn GetAddrInfoExCancel(handle: *mut HANDLE) -> i32;
    fn FreeAddrInfoExW(res: *mut AddrInfoExW);
}

/// `-WSAGetLastError()`.
fn wsa_fail() -> i32 {
    // SAFETY: no preconditions.
    -unsafe { WSAGetLastError() }
}

/// Winsock 2.2, once per process.
fn startup() {
    static UP: AtomicBool = AtomicBool::new(false);
    if !UP.swap(true, Ordering::AcqRel) {
        let mut data = [0u8; 512];
        // SAFETY: `data` is larger than `WSADATA`.
        unsafe { WSAStartup(0x0202, data.as_mut_ptr()) };
    }
}

/// Word `i` of the `GcBuf<i64>` `buf`.
///
/// # Safety
/// `buf` must be a live `GcBuf<i64>` with more than `i` elements.
#[allow(clippy::cast_ptr_alignment)] // GC payloads are 8-aligned
const unsafe fn word(buf: *mut u8, i: usize) -> *mut i64 {
    // SAFETY: caller contract.
    unsafe { buf.add(HEADER_SIZE).cast::<i64>().add(i) }
}

/// The address in `buf` as a sockaddr and its length.
fn read_addr(buf: *mut u8) -> (SockaddrStorage, i32) {
    // SAFETY: the library passes a live `ADDR_WORDS` buffer; the storage
    // is large enough for either family.
    unsafe {
        let w = |i| *word(buf, i);
        let mut ss: SockaddrStorage = zeroed();
        let port = (w(1) as u16).to_be();
        if w(0) == 6 {
            let a = (&raw mut ss).cast::<SockaddrIn6>();
            (*a).family = AF_INET6 as u16;
            (*a).port = port;
            (*a).flowinfo = w(2) as u32;
            (*a).scope_id = w(3) as u32;
            for i in 0..16 {
                (*a).addr[i] = w(4 + i) as u8;
            }
            (ss, size_of::<SockaddrIn6>() as i32)
        } else {
            let a = (&raw mut ss).cast::<SockaddrIn>();
            (*a).family = AF_INET as u16;
            (*a).port = port;
            for i in 0..4 {
                (*a).addr[i] = w(4 + i) as u8;
            }
            (ss, size_of::<SockaddrIn>() as i32)
        }
    }
}

/// Store the address at `sa` into `buf` (no-op for a null `buf`).
#[allow(clippy::cast_ptr_alignment)] // a sockaddr of its own family
fn write_addr(buf: *mut u8, sa: *const SockaddrStorage) {
    if buf.is_null() {
        return;
    }
    // SAFETY: `sa` points at a sockaddr of its own family; `buf` is a
    // live `ADDR_WORDS` buffer.
    unsafe {
        let put = |i, v: i64| *word(buf, i) = v;
        for i in 0..ADDR_WORDS {
            put(i, 0);
        }
        if i32::from(*sa.cast::<u16>()) == AF_INET6 {
            let a = sa.cast::<SockaddrIn6>();
            put(0, 6);
            put(1, i64::from(u16::from_be((*a).port)));
            put(2, i64::from((*a).flowinfo));
            put(3, i64::from((*a).scope_id));
            for i in 0..16 {
                put(4 + i, i64::from((*a).addr[i]));
            }
        } else {
            let a = sa.cast::<SockaddrIn>();
            put(0, 4);
            put(1, i64::from(u16::from_be((*a).port)));
            for i in 0..4 {
                put(4 + i, i64::from((*a).addr[i]));
            }
        }
    }
}

/// Non-blocking, not inherited by children.
fn prepare(s: SOCKET) -> i32 {
    let mut on = 1u32;
    // SAFETY: plain calls on a socket we own.
    unsafe {
        if ioctlsocket(s, FIONBIO, &raw mut on) != 0 {
            return wsa_fail();
        }
        win::SetHandleInformation(s as HANDLE, win::HANDLE_FLAG_INHERIT, 0);
    }
    0
}

/// `s`, prepared, as an fd (or the error, `s` closed).
fn adopt(s: SOCKET) -> i32 {
    if s == win::INVALID_SOCKET {
        return wsa_fail();
    }
    let r = prepare(s);
    if r < 0 {
        // SAFETY: ours.
        unsafe { closesocket(s) };
        return r;
    }
    fd_of(s)
}

/// A new non-blocking socket: `family` 4 / 6, `kind` 1 stream / 2
/// datagram / 3 raw, `proto` an IP protocol number (0: the default for
/// `kind`). The fd or `-error`.
#[unsafe(no_mangle)]
pub extern "C" fn nabi_net_socket(family: i32, kind: i32, proto: i32) -> i32 {
    startup();
    let af = if family == 6 { AF_INET6 } else { AF_INET };
    let ty = match kind {
        2 => SOCK_DGRAM,
        3 => SOCK_RAW,
        _ => SOCK_STREAM,
    };
    // SAFETY: plain call.
    adopt(unsafe {
        WSASocketW(
            af,
            ty,
            proto,
            ptr::null_mut(),
            0,
            WSA_FLAG_OVERLAPPED | WSA_FLAG_NO_HANDLE_INHERIT,
        )
    })
}

/// The socket of `fd` (`fd` comes from this module).
fn sock(fd: i32) -> SOCKET {
    sock_of(fd).unwrap_or(win::INVALID_SOCKET)
}

/// 0, or `-error` for a Winsock `SOCKET_ERROR` result.
fn ok(r: i32) -> i32 {
    if r == SOCKET_ERROR { wsa_fail() } else { 0 }
}

/// `bind`. Windows lets a listener rebind over `TIME_WAIT` without
/// `SO_REUSEADDR` (which there would let another socket steal the port),
/// so a listener does not set it here.
#[unsafe(no_mangle)]
pub extern "C" fn nabi_net_bind(fd: i32, addr: *mut u8) -> i32 {
    let (ss, len) = read_addr(addr);
    // SAFETY: a valid sockaddr.
    ok(unsafe { bind(sock(fd), &raw const ss, len) })
}

#[unsafe(no_mangle)]
pub extern "C" fn nabi_net_listen(fd: i32, backlog: i32) -> i32 {
    // SAFETY: plain call.
    ok(unsafe { listen(sock(fd), backlog) })
}

/// Start a connect: 0 when connected, 1 while pending (wait for
/// writability, then [`nabi_net_sock_error`]), or `-error`.
#[unsafe(no_mangle)]
pub extern "C" fn nabi_net_connect(fd: i32, addr: *mut u8) -> i32 {
    let (ss, len) = read_addr(addr);
    // SAFETY: a valid sockaddr.
    if unsafe { connect(sock(fd), &raw const ss, len) } == 0 {
        return 0;
    }
    match wsa_fail() {
        e if e == -win::WSAEWOULDBLOCK || e == -win::WSAEINPROGRESS => 1,
        e => e,
    }
}

/// The pending error of `fd` (`SO_ERROR`): 0 or `-error`.
#[unsafe(no_mangle)]
pub extern "C" fn nabi_net_sock_error(fd: i32) -> i32 {
    let mut e = 0i32;
    let mut n = 4;
    // SAFETY: valid out-pointers.
    let r = unsafe {
        getsockopt(
            sock(fd),
            SOL_SOCKET,
            SO_ERROR,
            (&raw mut e).cast(),
            &raw mut n,
        )
    };
    if r != 0 { wsa_fail() } else { -e }
}

/// Accept one connection (non-blocking: `-WSAEWOULDBLOCK` if none is
/// queued); its peer goes to `out`.
#[unsafe(no_mangle)]
pub extern "C" fn nabi_net_accept(fd: i32, out: *mut u8) -> i32 {
    // SAFETY: zeroed storage is a valid out-buffer.
    let mut ss: SockaddrStorage = unsafe { zeroed() };
    let mut len = size_of::<SockaddrStorage>() as i32;
    // SAFETY: valid out-pointers.
    let c = adopt(unsafe { accept(sock(fd), &raw mut ss, &raw mut len) });
    if c >= 0 {
        write_addr(out, &raw const ss);
    }
    c
}

/// The local (`peer == 0`) or peer address of `fd` into `out`.
#[unsafe(no_mangle)]
pub extern "C" fn nabi_net_addr(fd: i32, out: *mut u8, peer: i32) -> i32 {
    // SAFETY: zeroed storage is a valid out-buffer.
    let mut ss: SockaddrStorage = unsafe { zeroed() };
    let mut len = size_of::<SockaddrStorage>() as i32;
    // SAFETY: valid out-pointers.
    let r = unsafe {
        if peer == 0 {
            getsockname(sock(fd), &raw mut ss, &raw mut len)
        } else {
            getpeername(sock(fd), &raw mut ss, &raw mut len)
        }
    };
    if r != 0 {
        return wsa_fail();
    }
    write_addr(out, &raw const ss);
    0
}

/// A Winsock byte count as `>= 0` or `-error`.
fn count(n: i32) -> isize {
    if n == SOCKET_ERROR {
        wsa_fail() as isize
    } else {
        n as isize
    }
}

/// One `recv` into `dst` (`len` bytes): the count or `-error`. After
/// `shutdown(Read)` it is the end of stream, as on Unix (Winsock fails
/// with `WSAESHUTDOWN`).
pub fn recv(s: SOCKET, dst: *mut u8, len: usize) -> isize {
    // SAFETY: the caller passes a writable region of `len` bytes.
    match count(unsafe { wsa_recv(s, dst, len.min(i32::MAX as usize) as i32, 0) }) {
        n if n == -(win::WSAESHUTDOWN as isize) => 0,
        n => n,
    }
}

/// One `send` of `src` (`len` bytes): the count or `-error`.
pub fn send(s: SOCKET, src: *const u8, len: usize) -> isize {
    // SAFETY: the caller passes a readable region of `len` bytes.
    count(unsafe { wsa_send(s, src, len.min(i32::MAX as usize) as i32, 0) })
}

/// One `send` of `buf[off..off + len]`: the count or `-error`.
///
/// # Safety
/// `buf` must be a live `GcBuf<u8>` with at least `off + len` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nabi_net_send(fd: i32, buf: *mut u8, off: usize, len: usize) -> isize {
    // SAFETY: caller contract.
    send(sock(fd), unsafe { region(buf, off) }, len)
}

/// Listening sockets the host handed in: none on Windows.
#[unsafe(no_mangle)]
pub const extern "C" fn nabi_net_listeners(_out: *mut u8, _max: usize) -> i32 {
    0
}

/// One `recv` into `buf[off..off + len]`: the count (0 at the end) or
/// `-error`.
///
/// # Safety
/// `buf` must be a live `GcBuf<u8>` with at least `off + len` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nabi_net_recv(fd: i32, buf: *mut u8, off: usize, len: usize) -> isize {
    // SAFETY: caller contract.
    recv(sock(fd), unsafe { region(buf, off) }, len)
}

/// One datagram `buf[off..off + len]` to `addr`: the count or `-error`.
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
    // SAFETY: caller contract; a valid sockaddr.
    count(unsafe {
        sendto(
            sock(fd),
            region(buf, off),
            len.min(i32::MAX as usize) as i32,
            0,
            &raw const ss,
            sl,
        )
    })
}

/// One datagram into `buf[off..off + len]` (truncated to fit); the
/// sender goes to `out` (may be null). The count or `-error`.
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
    unsafe { recv_from(fd, buf, off, len, out, MSG_PEEK) }
}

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
    flags: i32,
) -> isize {
    // SAFETY: zeroed storage is a valid out-buffer.
    let mut ss: SockaddrStorage = unsafe { zeroed() };
    let mut sl = size_of::<SockaddrStorage>() as i32;
    // SAFETY: caller contract; valid out-pointers.
    let n = count(unsafe {
        recvfrom(
            sock(fd),
            region(buf, off),
            len.min(i32::MAX as usize) as i32,
            flags,
            &raw mut ss,
            &raw mut sl,
        )
    });
    // Windows reports a datagram larger than the buffer as WSAEMSGSIZE
    // after filling it: that is the POSIX truncation.
    let n = if n == -(WSAEMSGSIZE as isize) {
        len as isize
    } else {
        n
    };
    // A stream socket leaves the sender unset.
    if n >= 0 && sl > 0 && u16::from_ne_bytes([ss.0[0], ss.0[1]]) != 0 {
        write_addr(out, &raw const ss);
    }
    n
}

/// The most buffers one vectored call hands Winsock; a call with more
/// reads or writes the first ones.
const MAX_BUFS: usize = 64;

/// `n` (at most [`MAX_BUFS`]) buffers of a vectored call as `WSABUF`s:
/// `bufs` a `GcBuf<GcBuf<u8>>`, `spans` its `(offset, length)` pairs.
///
/// # Safety
/// `bufs` must be a live `GcBuf<GcBuf<u8>>` of `n` buffers and `spans` a
/// live `GcBuf<i64>` of `2 * n` words, each region in its buffer.
#[allow(clippy::cast_ptr_alignment)] // GC payloads are 8-aligned
unsafe fn wsa_bufs(bufs: *mut u8, spans: *mut u8, n: usize) -> ([WsaBuf; MAX_BUFS], u32) {
    let mut v = [WsaBuf {
        len: 0,
        buf: ptr::null_mut(),
    }; MAX_BUFS];
    let n = n.min(MAX_BUFS);
    for (i, w) in v.iter_mut().take(n).enumerate() {
        // SAFETY: caller contract.
        unsafe {
            let at = bufs.add(HEADER_SIZE).cast::<usize>().add(i);
            let b = nabir_gc::load_ref(at, *at) as *mut u8;
            w.buf = region(b, *word(spans, 2 * i) as usize);
            w.len = (*word(spans, 2 * i + 1) as usize).min(u32::MAX as usize) as u32;
        }
    }
    (v, n as u32)
}

/// One scatter read into `n` buffers (`bufs[i][off..off + len]`, the
/// pairs in `spans`): the count (0 at the end) or `-error`.
///
/// # Safety
/// As [`wsa_bufs`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nabi_net_recv_vec(
    fd: i32,
    bufs: *mut u8,
    spans: *mut u8,
    n: usize,
) -> isize {
    // SAFETY: caller contract.
    let (mut table, count) = unsafe { wsa_bufs(bufs, spans, n) };
    let mut got = 0u32;
    let mut flags = 0u32;
    // SAFETY: `table` holds `count` writable regions; no overlapped I/O.
    let res = unsafe {
        WSARecv(
            sock(fd),
            table.as_mut_ptr(),
            count,
            &raw mut got,
            &raw mut flags,
            ptr::null_mut(),
            ptr::null_mut(),
        )
    };
    if res == 0 {
        return got as isize;
    }
    match wsa_fail() {
        err if err == -win::WSAESHUTDOWN => 0,
        err => err as isize,
    }
}

/// One gather write of `n` buffers (as in [`nabi_net_recv_vec`]): the
/// count or `-error`.
///
/// # Safety
/// As [`wsa_bufs`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nabi_net_send_vec(
    fd: i32,
    bufs: *mut u8,
    spans: *mut u8,
    n: usize,
) -> isize {
    // SAFETY: caller contract.
    let (mut table, count) = unsafe { wsa_bufs(bufs, spans, n) };
    let mut sent = 0u32;
    // SAFETY: `table` holds `count` readable regions; no overlapped I/O.
    let res = unsafe {
        WSASend(
            sock(fd),
            table.as_mut_ptr(),
            count,
            &raw mut sent,
            0,
            ptr::null_mut(),
            ptr::null_mut(),
        )
    };
    if res == 0 {
        sent as isize
    } else {
        wsa_fail() as isize
    }
}

/// `shutdown`: `how` 0 read, 1 write, 2 both (the Winsock numbering).
#[unsafe(no_mangle)]
pub extern "C" fn nabi_net_shutdown(fd: i32, how: i32) -> i32 {
    // SAFETY: plain call.
    ok(unsafe { shutdown(sock(fd), how.clamp(0, 2)) })
}

/// Whether `fd` is an IPv6 socket.
fn is_v6(fd: i32) -> bool {
    // SAFETY: zeroed storage is a valid out-buffer.
    let mut ss: SockaddrStorage = unsafe { zeroed() };
    let mut len = size_of::<SockaddrStorage>() as i32;
    // SAFETY: valid out-pointers.
    let r = unsafe { getsockname(sock(fd), &raw mut ss, &raw mut len) };
    r == 0 && i32::from(u16::from_ne_bytes([ss.0[0], ss.0[1]])) == AF_INET6
}

/// The hop-limit option of `fd`: `IPV6_UNICAST_HOPS` on an IPv6
/// socket, `IP_TTL` otherwise.
fn ttl_opt(fd: i32) -> (i32, i32) {
    if is_v6(fd) {
        (IPPROTO_IPV6, IPV6_UNICAST_HOPS)
    } else {
        (IPPROTO_IP, IP_TTL)
    }
}

/// The traffic-class option of `fd`: `IPV6_TCLASS` on an IPv6 socket,
/// `IP_TOS` otherwise.
fn tos_opt(fd: i32) -> (i32, i32) {
    if is_v6(fd) {
        (IPPROTO_IPV6, IPV6_TCLASS)
    } else {
        (IPPROTO_IP, IP_TOS)
    }
}

fn setopt(fd: i32, level: i32, name: i32, v: i32) -> i32 {
    // SAFETY: a valid 4-byte option.
    ok(unsafe { setsockopt(sock(fd), level, name, (&raw const v).cast(), 4) })
}

fn getopt(fd: i32, level: i32, name: i32) -> Result<i32, i32> {
    let mut v = 0i32;
    let mut n = 4;
    // SAFETY: valid out-pointers.
    let r = unsafe { getsockopt(sock(fd), level, name, (&raw mut v).cast(), &raw mut n) };
    if r != 0 { Err(wsa_fail()) } else { Ok(v) }
}

/// Socket options by library code, as on POSIX: 1 `TCP_NODELAY`, 2
/// keepalive (`val` idle seconds, < 0 off), 3 `SO_BROADCAST`, 4
/// `IP_MULTICAST_LOOP`, 5 `IP_MULTICAST_TTL`, 7 `SO_REUSEADDR`, 9
/// `SO_RCVBUF`, 10 `SO_SNDBUF`, 11 `IP_TTL` (`IPV6_UNICAST_HOPS` on
/// IPv6), 12 `IPV6_V6ONLY`, 13 `SO_LINGER` (`val` seconds, < 0 off), 14
/// `IPV6_MULTICAST_LOOP`, 15 `IPV6_MULTICAST_HOPS`, 16 `IPV6_MULTICAST_IF`,
/// 17 `IP_MULTICAST_IF`, 18 `IP_TOS` (`IPV6_TCLASS` on IPv6), 19
/// `TCP_KEEPINTVL`, 20 `TCP_KEEPCNT`; 6 `UDP_SEGMENT` is Linux only, 8
/// `SO_REUSEPORT` Unix only.
#[unsafe(no_mangle)]
pub extern "C" fn nabi_net_setopt(fd: i32, opt: i32, val: i64) -> i32 {
    let v = val as i32;
    match opt {
        1 => setopt(fd, IPPROTO_TCP, TCP_NODELAY, v),
        2 => {
            let r = setopt(fd, SOL_SOCKET, SO_KEEPALIVE, i32::from(v >= 0));
            if r < 0 || v < 0 {
                return r;
            }
            setopt(fd, IPPROTO_TCP, TCP_KEEPIDLE, v.max(1))
        }
        3 => setopt(fd, SOL_SOCKET, SO_BROADCAST, v),
        4 => setopt(fd, IPPROTO_IP, IP_MULTICAST_LOOP, v),
        5 => setopt(fd, IPPROTO_IP, IP_MULTICAST_TTL, v),
        7 => setopt(fd, SOL_SOCKET, SO_REUSEADDR, v),
        9 => setopt(fd, SOL_SOCKET, SO_RCVBUF, v),
        10 => setopt(fd, SOL_SOCKET, SO_SNDBUF, v),
        11 => {
            let (level, name) = ttl_opt(fd);
            setopt(fd, level, name, v)
        }
        12 => setopt(fd, IPPROTO_IPV6, IPV6_V6ONLY, v),
        14 => setopt(fd, IPPROTO_IPV6, IPV6_MULTICAST_LOOP, v),
        15 => setopt(fd, IPPROTO_IPV6, IPV6_MULTICAST_HOPS, v),
        16 => setopt(fd, IPPROTO_IPV6, IPV6_MULTICAST_IF, v),
        17 => setopt(fd, IPPROTO_IP, IP_MULTICAST_IF, (val as u32).to_be() as i32),
        18 => {
            let (level, name) = tos_opt(fd);
            setopt(fd, level, name, v)
        }
        19 => setopt(fd, IPPROTO_TCP, TCP_KEEPINTVL, v.max(1)),
        20 => setopt(fd, IPPROTO_TCP, TCP_KEEPCNT, v.max(1)),
        13 => {
            let l = Linger {
                onoff: u16::from(v >= 0),
                secs: v.clamp(0, i32::from(u16::MAX)) as u16,
            };
            // SAFETY: a valid option.
            ok(unsafe {
                setsockopt(
                    sock(fd),
                    SOL_SOCKET,
                    SO_LINGER,
                    (&raw const l).cast(),
                    size_of::<Linger>() as i32,
                )
            })
        }
        _ => -win::WSAEOPNOTSUPP,
    }
}

/// The value of option `opt` (as in [`nabi_net_setopt`]) into word 0 of
/// the `GcBuf<i64>` `out`: 0 / 1 for a flag, a size, a TTL, an interface,
/// or the keepalive idle / linger seconds (-1: off). 0 or `-error`.
#[unsafe(no_mangle)]
pub extern "C" fn nabi_net_getopt(fd: i32, opt: i32, out: *mut u8) -> i32 {
    let v = match opt {
        1 => getopt(fd, IPPROTO_TCP, TCP_NODELAY),
        2 => match getopt(fd, SOL_SOCKET, SO_KEEPALIVE) {
            Ok(0) => Ok(-1),
            Ok(_) => getopt(fd, IPPROTO_TCP, TCP_KEEPIDLE),
            Err(e) => Err(e),
        },
        3 => getopt(fd, SOL_SOCKET, SO_BROADCAST),
        4 => getopt(fd, IPPROTO_IP, IP_MULTICAST_LOOP),
        5 => getopt(fd, IPPROTO_IP, IP_MULTICAST_TTL),
        7 => getopt(fd, SOL_SOCKET, SO_REUSEADDR),
        9 => getopt(fd, SOL_SOCKET, SO_RCVBUF),
        10 => getopt(fd, SOL_SOCKET, SO_SNDBUF),
        11 => {
            let (level, name) = ttl_opt(fd);
            getopt(fd, level, name)
        }
        12 => getopt(fd, IPPROTO_IPV6, IPV6_V6ONLY),
        14 => getopt(fd, IPPROTO_IPV6, IPV6_MULTICAST_LOOP),
        15 => getopt(fd, IPPROTO_IPV6, IPV6_MULTICAST_HOPS),
        16 => getopt(fd, IPPROTO_IPV6, IPV6_MULTICAST_IF),
        17 => getopt(fd, IPPROTO_IP, IP_MULTICAST_IF).map(|a| u32::from_be(a as u32) as i32),
        18 => {
            let (level, name) = tos_opt(fd);
            getopt(fd, level, name)
        }
        19 => getopt(fd, IPPROTO_TCP, TCP_KEEPINTVL),
        20 => getopt(fd, IPPROTO_TCP, TCP_KEEPCNT),
        13 => {
            let mut l = Linger { onoff: 0, secs: 0 };
            let mut n = size_of::<Linger>() as i32;
            // SAFETY: valid out-pointers.
            let r = unsafe {
                getsockopt(
                    sock(fd),
                    SOL_SOCKET,
                    SO_LINGER,
                    (&raw mut l).cast(),
                    &raw mut n,
                )
            };
            if r != 0 {
                Err(wsa_fail())
            } else if l.onoff == 0 {
                Ok(-1)
            } else {
                Ok(i32::from(l.secs))
            }
        }
        _ => Err(-win::WSAEOPNOTSUPP),
    };
    match v {
        Ok(v) => {
            // SAFETY: the library passes a live `GcBuf<i64>` of one word.
            unsafe { *word(out, 0) = i64::from(v) };
            0
        }
        Err(e) => e,
    }
}

/// Join (`join != 0`) or leave IPv4 multicast `group` on `iface` (both
/// as `a.b.c.d` octets in a big-endian `u32`).
#[unsafe(no_mangle)]
pub extern "C" fn nabi_net_multicast_v4(fd: i32, group: u32, iface: u32, join: i32) -> i32 {
    let m = IpMreq {
        multiaddr: group.to_be(),
        interface: iface.to_be(),
    };
    let name = if join != 0 {
        IP_ADD_MEMBERSHIP
    } else {
        IP_DROP_MEMBERSHIP
    };
    // SAFETY: a valid option.
    ok(unsafe {
        setsockopt(
            sock(fd),
            IPPROTO_IP,
            name,
            (&raw const m).cast(),
            size_of::<IpMreq>() as i32,
        )
    })
}

/// Join (`join != 0`) or leave the IPv6 multicast group in the address
/// words `addr` on the interface its scope id names (0: the default).
#[unsafe(no_mangle)]
pub extern "C" fn nabi_net_multicast_v6(fd: i32, addr: *mut u8, join: i32) -> i32 {
    let (ss, _) = read_addr(addr);
    // SAFETY: `read_addr` fills a `sockaddr_in6` for an IPv6 address.
    let a = unsafe { &*(&raw const ss).cast::<SockaddrIn6>() };
    if i32::from(a.family) != AF_INET6 {
        return -win::WSAEINVAL;
    }
    let m = Ipv6Mreq {
        multiaddr: a.addr,
        interface: a.scope_id,
    };
    let name = if join != 0 {
        IPV6_ADD_MEMBERSHIP
    } else {
        IPV6_DROP_MEMBERSHIP
    };
    // SAFETY: a valid option.
    ok(unsafe {
        setsockopt(
            sock(fd),
            IPPROTO_IPV6,
            name,
            (&raw const m).cast(),
            size_of::<Ipv6Mreq>() as i32,
        )
    })
}

/// Block (parked for the GC) until `fd` is readable (`write == 0`) or
/// writable, at most `timeout_ns` (< 0: no limit). 1 ready, 0 timed out,
/// or `-error`. Hang-ups and errors count as ready.
#[unsafe(no_mangle)]
pub extern "C" fn nabi_net_wait(fd: i32, write: i32, timeout_ns: i64) -> i32 {
    let mut p = WsaPollFd {
        fd: sock(fd),
        events: if write != 0 { POLLWRNORM } else { POLLRDNORM },
        revents: 0,
    };
    let ms = if timeout_ns < 0 {
        -1
    } else {
        timeout_ns.saturating_add(999_999) / 1_000_000
    }
    .min(i64::from(i32::MAX)) as i32;
    // SAFETY: one valid entry.
    let poll = |p: &mut WsaPollFd| unsafe { WSAPoll(p, 1, ms) };
    let r = if ms == 0 {
        poll(&mut p)
    } else {
        native(|| poll(&mut p)).0
    };
    if r < 0 {
        return wsa_fail();
    }
    i32::from(r > 0 && p.revents & (p.events | POLLERR | POLLHUP) != 0)
}

/// `ctl` word 0: the lookup's state. Word 1 holds its
/// `GetAddrInfoExW` handle while it is `RUNNING`.
const IDLE: i64 = 0;
const RUNNING: i64 = 1;
const CANCELLED: i64 = 2;
const DONE: i64 = 3;
/// A canceller is inside `GetAddrInfoExCancel`: the handle stays live.
const CANCELLING: i64 = 4;
const WSA_E_CANCELLED: i32 = 10111;

/// Word 0 of `ctl` as an atomic.
///
/// # Safety
/// `ctl` must be a live, pinned `GcBuf<i64>` of two words.
#[allow(clippy::cast_ptr_alignment)] // GC payloads are 8-aligned
const unsafe fn ctl_state<'a>(ctl: *mut u8) -> &'a AtomicI64 {
    // SAFETY: caller contract; an i64 word is an `AtomicI64`.
    unsafe { &*word(ctl, 0).cast::<AtomicI64>() }
}

/// Resolve `host` (a name or numeric address) with `port`: up to `max`
/// addresses of `family` (0: either, 4, 6) into `out` (`max * ADDR_WORDS`
/// words), stream sockets only. The lookup is an overlapped
/// `GetAddrInfoExW`: [`nabi_net_resolve_cancel`] on `ctl` (two words)
/// stops it. The count or `-error` (a Winsock code; a cancelled lookup
/// `-WSA_E_CANCELLED`).
#[unsafe(no_mangle)]
pub extern "C" fn nabi_net_resolve(
    host: NabiStr,
    port: u16,
    family: i32,
    out: *mut u8,
    max: usize,
    ctl: *mut u8,
) -> i32 {
    startup();
    // SAFETY: the library passes a two-word `ctl` its frame keeps alive.
    let state = unsafe { ctl_state(ctl) };
    if state.load(Ordering::SeqCst) == CANCELLED {
        return -WSA_E_CANCELLED;
    }
    // SAFETY: zeroed hints are valid.
    let mut hints: AddrInfoExW = unsafe { zeroed() };
    hints.socktype = SOCK_STREAM;
    hints.family = match family {
        4 => AF_INET,
        6 => AF_INET6,
        _ => 0,
    };
    // SAFETY: as above.
    let mut ov: win::OVERLAPPED = unsafe { zeroed() };
    // SAFETY: a manual-reset event, unnamed.
    ov.hEvent = unsafe { win::CreateEventW(ptr::null_mut(), 1, 0, ptr::null()) };
    if ov.hEvent == 0 {
        // SAFETY: no preconditions.
        return -(unsafe { win::GetLastError() } as i32);
    }
    let mut res: *mut AddrInfoExW = ptr::null_mut();
    let mut handle: HANDLE = 0;
    let mut name = sys::wide(host.bytes());
    // SAFETY: a NUL-terminated name; `hints`, `res`, `ov` and `handle`
    // outlive the lookup, which ends before this frame does.
    let mut r = unsafe {
        GetAddrInfoExW(
            name.ptr(),
            ptr::null(),
            0,
            ptr::null_mut(),
            &raw const hints,
            &raw mut res,
            ptr::null_mut(),
            &raw mut ov,
            ptr::null_mut(),
            &raw mut handle,
        )
    };
    if r == win::ERROR_IO_PENDING {
        // SAFETY: word 1 of the live `ctl`.
        unsafe { *word(ctl, 1) = handle as i64 };
        if state
            .compare_exchange(IDLE, RUNNING, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            // Cancelled before the handle was there to cancel.
            // SAFETY: the handle of the lookup still running.
            unsafe { GetAddrInfoExCancel(&raw mut handle) };
        }
        // SAFETY: the event signals once the lookup ended.
        native(|| unsafe { win::WaitForSingleObject(ov.hEvent, win::INFINITE) });
        // SAFETY: the ended lookup's OVERLAPPED.
        r = unsafe { GetAddrInfoExOverlappedResult(&raw mut ov) };
        // A canceller still holding the handle finishes first.
        while state
            .compare_exchange(RUNNING, DONE, Ordering::SeqCst, Ordering::SeqCst)
            .is_err_and(|s| s == CANCELLING)
        {
            core::hint::spin_loop();
        }
    }
    // SAFETY: our own event.
    unsafe { win::CloseHandle(ov.hEvent) };
    if r != 0 {
        if !res.is_null() {
            // SAFETY: from GetAddrInfoExW.
            unsafe { FreeAddrInfoExW(res) };
        }
        return -r;
    }
    let mut n = 0;
    let mut p = res;
    while !p.is_null() && n < max {
        // SAFETY: a list from GetAddrInfoExW; `out` has room for `max`.
        unsafe {
            let fam = (*p).family;
            if fam == AF_INET || fam == AF_INET6 {
                let slot = out.add(n * ADDR_WORDS * 8);
                write_addr(slot, (*p).addr);
                *word(slot, 1) = i64::from(port);
                n += 1;
            }
            p = (*p).next;
        }
    }
    if !res.is_null() {
        // SAFETY: from GetAddrInfoExW.
        unsafe { FreeAddrInfoExW(res) };
    }
    n as i32
}

/// Stop the lookup `ctl` belongs to (any thread): one not started yet
/// never starts, one running ends with `WSA_E_CANCELLED`.
#[unsafe(no_mangle)]
pub extern "C" fn nabi_net_resolve_cancel(ctl: *mut u8) {
    // SAFETY: the library passes the lookup's live `ctl`.
    let state = unsafe { ctl_state(ctl) };
    loop {
        match state.load(Ordering::SeqCst) {
            IDLE => {
                if state
                    .compare_exchange(IDLE, CANCELLED, Ordering::SeqCst, Ordering::SeqCst)
                    .is_ok()
                {
                    return;
                }
            }
            RUNNING => {
                if state
                    .compare_exchange(RUNNING, CANCELLING, Ordering::SeqCst, Ordering::SeqCst)
                    .is_ok()
                {
                    // SAFETY: the lookup waits for `CANCELLING` to end
                    // before its handle goes.
                    unsafe {
                        let mut h = *word(ctl, 1) as HANDLE;
                        GetAddrInfoExCancel(&raw mut h);
                    }
                    state.store(CANCELLED, Ordering::SeqCst);
                    return;
                }
            }
            _ => return,
        }
    }
}

// Unix domain sockets (`AF_UNIX`, Windows 10 1803+): streams only.

/// `path` as a `sockaddr_un` and its length; `None` when it does not fit
/// (with its NUL).
fn unix_addr(path: &[u8]) -> Option<(SockaddrUn, i32)> {
    let mut sa = SockaddrUn {
        family: AF_UNIX as u16,
        path: [0; 108],
    };
    if path.len() >= sa.path.len() {
        return None;
    }
    sa.path[..path.len()].copy_from_slice(path);
    Some((sa, (2 + path.len() + 1) as i32))
}

/// A blocking `AF_UNIX` stream socket.
fn unix_socket() -> SOCKET {
    startup();
    // SAFETY: plain call.
    unsafe {
        WSASocketW(
            AF_UNIX,
            SOCK_STREAM,
            0,
            ptr::null_mut(),
            0,
            WSA_FLAG_OVERLAPPED | WSA_FLAG_NO_HANDLE_INHERIT,
        )
    }
}

/// Bind `s` to `sa` and listen.
fn unix_listen(s: SOCKET, sa: &SockaddrUn, len: i32, backlog: i32) -> i32 {
    // SAFETY: a valid sockaddr of `len` bytes.
    unsafe {
        if bind(s, (&raw const *sa).cast(), len) != 0 || listen(s, backlog) != 0 {
            return wsa_fail();
        }
    }
    0
}

/// Connect `s` to `sa`, blocking.
fn unix_connect(s: SOCKET, sa: &SockaddrUn, len: i32) -> i32 {
    let (r, e) = native(|| {
        // SAFETY: a valid sockaddr of `len` bytes.
        unsafe { connect(s, (&raw const *sa).cast(), len) }
    });
    if r != 0 { -e } else { 0 }
}

/// A Unix socket at `path`, as the POSIX `nabi_net_unix`: `kind` 1
/// stream (2, datagram: `-ERROR_NOT_SUPPORTED`), `op` 0 unbound, 1 bind
/// and listen (backlog 128), 2 connect. The fd or `-error`.
#[unsafe(no_mangle)]
pub extern "C" fn nabi_net_unix(kind: i32, path: NabiStr, op: i32) -> i32 {
    if kind != 1 {
        return -win::ERROR_NOT_SUPPORTED;
    }
    let Some((sa, len)) = unix_addr(path.bytes()) else {
        return -win::ERROR_FILENAME_EXCED_RANGE;
    };
    let s = unix_socket();
    if s == win::INVALID_SOCKET {
        return wsa_fail();
    }
    let r = match op {
        1 => unix_listen(s, &sa, len, 128),
        2 => unix_connect(s, &sa, len),
        _ => 0,
    };
    if r < 0 {
        // SAFETY: ours.
        unsafe { closesocket(s) };
        return r;
    }
    adopt(s)
}

/// Two connected stream sockets, as `socketpair` (`kind` 2:
/// `-ERROR_NOT_SUPPORTED`): through a listener on a fresh path in the
/// temporary directory, removed before returning. 0 or `-error`.
#[unsafe(no_mangle)]
#[allow(clippy::cast_ptr_alignment)] // GC payloads are 8-aligned
pub extern "C" fn nabi_net_unix_pair(kind: i32, out: *mut u8) -> i32 {
    static N: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
    if kind != 1 {
        return -win::ERROR_NOT_SUPPORTED;
    }
    let mut dir = [0u16; 128];
    // SAFETY: `dir` is writable for its length.
    let n = unsafe { win::GetTempPathW(dir.len() as u32, dir.as_mut_ptr()) } as usize;
    if n == 0 || n >= dir.len() {
        return -win::ERROR_FILENAME_EXCED_RANGE;
    }
    let mut path = sys::narrow(&dir[..n]);
    // SAFETY: plain call.
    let pid = unsafe { win::GetCurrentProcessId() };
    for (i, v) in [pid, N.fetch_add(1, Ordering::Relaxed)]
        .into_iter()
        .enumerate()
    {
        path.extend(if i == 0 { &b"nabi-"[..] } else { b"-" });
        let mut digits = [0u8; 10];
        let mut k = digits.len();
        let mut v = v;
        loop {
            k -= 1;
            digits[k] = b'0' + (v % 10) as u8;
            v /= 10;
            if v == 0 {
                break;
            }
        }
        path.extend(&digits[k..]);
    }
    path.extend(b".sock");
    let Some((sa, len)) = unix_addr(path.as_slice()) else {
        return -win::ERROR_FILENAME_EXCED_RANGE;
    };
    let l = unix_socket();
    if l == win::INVALID_SOCKET {
        return wsa_fail();
    }
    let mut ends = [win::INVALID_SOCKET; 2];
    let mut r = unix_listen(l, &sa, len, 1);
    if r == 0 {
        ends[0] = unix_socket();
        r = if ends[0] == win::INVALID_SOCKET {
            wsa_fail()
        } else {
            unix_connect(ends[0], &sa, len)
        };
    }
    if r == 0 {
        // SAFETY: the connection is queued; no address wanted.
        ends[1] = unsafe { accept(l, ptr::null_mut(), ptr::null_mut()) };
        if ends[1] == win::INVALID_SOCKET {
            r = wsa_fail();
        }
    }
    let mut name = sys::wide(path.as_slice());
    // SAFETY: ours; a NUL-terminated name.
    unsafe {
        closesocket(l);
        win::DeleteFileW(name.ptr());
    }
    let mut fds = [-1i32; 2];
    for (i, s) in ends.into_iter().enumerate() {
        if s == win::INVALID_SOCKET {
            continue;
        }
        if r == 0 {
            fds[i] = adopt(s);
            if fds[i] < 0 {
                r = fds[i];
            }
        } else {
            // SAFETY: ours.
            unsafe { closesocket(s) };
        }
    }
    if r < 0 {
        for fd in fds {
            if fd >= 0 {
                close_socket(sock(fd));
            }
        }
        return r;
    }
    // SAFETY: `out` is a live two-element `GcBuf<i32>`.
    unsafe {
        let o = out.add(HEADER_SIZE).cast::<i32>();
        *o = fds[0];
        *o.add(1) = fds[1];
    }
    0
}

/// The local (`peer == 0`) or peer path of Unix socket `fd` into
/// `buf[off..off + len]`: its length (0: unnamed) or `-error`.
///
/// # Safety
/// `buf` must be a live `GcBuf<u8>` with at least `off + len` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nabi_net_unix_path(
    fd: i32,
    peer: i32,
    buf: *mut u8,
    off: usize,
    len: usize,
) -> isize {
    // SAFETY: zeroed storage is a valid out-buffer; caller contract on
    // `buf`.
    unsafe {
        let mut ss: SockaddrStorage = zeroed();
        let mut n = size_of::<SockaddrStorage>() as i32;
        let r = if peer != 0 {
            getpeername(sock(fd), &raw mut ss, &raw mut n)
        } else {
            getsockname(sock(fd), &raw mut ss, &raw mut n)
        };
        if r != 0 {
            let e = wsa_fail();
            // A peer that already hung up has no name to report.
            if peer != 0 && (e == -win::WSAENOTCONN || e == -win::WSAEINVAL) {
                return 0;
            }
            return e as isize;
        }
        let sa = (&raw const ss).cast::<SockaddrUn>();
        let room = (n as usize).saturating_sub(2).min(108);
        let path = &(&(*sa).path)[..room];
        let k = path.iter().position(|c| *c == 0).unwrap_or(room).min(len);
        ptr::copy_nonoverlapping(path.as_ptr(), region(buf, off), k);
        k as isize
    }
}

/// A second socket for the same connection (`os::nabi_os_dup`).
pub fn dup_socket(s: SOCKET) -> i32 {
    // SAFETY: zeroed info is a valid out-buffer.
    let mut info: ProtocolInfo = unsafe { zeroed() };
    // SAFETY: valid out-pointer; duplicates into this process.
    if unsafe { WSADuplicateSocketW(s, win::GetCurrentProcessId(), &raw mut info) } != 0 {
        return wsa_fail();
    }
    // SAFETY: `info` describes the socket; -1 = take it from `info`.
    adopt(unsafe {
        WSASocketW(
            -1,
            -1,
            -1,
            &raw mut info,
            0,
            WSA_FLAG_OVERLAPPED | WSA_FLAG_NO_HANDLE_INHERIT,
        )
    })
}

/// Close socket `s` (`os::nabi_os_close`), forgetting its watch first.
pub fn close_socket(s: SOCKET) -> i32 {
    forget(fd_of(s));
    // SAFETY: the library's own socket, closed once.
    ok(unsafe { closesocket(s) })
}

// The I/O driver's poller: AFD polls on a completion port.

const IOCTL_AFD_POLL: u32 = 0x0001_2024;
const AFD_POLL_RECEIVE: u32 = 0x1;
const AFD_POLL_RECEIVE_EXPEDITED: u32 = 0x2;
const AFD_POLL_SEND: u32 = 0x4;
const AFD_POLL_DISCONNECT: u32 = 0x8;
const AFD_POLL_ABORT: u32 = 0x10;
const AFD_POLL_LOCAL_CLOSE: u32 = 0x20;
const AFD_POLL_ACCEPT: u32 = 0x80;
const AFD_POLL_CONNECT_FAIL: u32 = 0x100;
/// Events that make a socket readable / writable (errors wake both).
const READ_EVENTS: u32 = AFD_POLL_RECEIVE
    | AFD_POLL_RECEIVE_EXPEDITED
    | AFD_POLL_DISCONNECT
    | AFD_POLL_ACCEPT
    | AFD_POLL_ABORT
    | AFD_POLL_CONNECT_FAIL;
const WRITE_EVENTS: u32 = AFD_POLL_SEND | AFD_POLL_ABORT | AFD_POLL_CONNECT_FAIL;
const READ: u8 = 1;
const WRITE: u8 = 2;

#[repr(C)]
struct AfdPollInfo {
    timeout: i64,
    count: u32,
    exclusive: u32,
    handle: HANDLE,
    events: u32,
    status: i32,
}

/// One poll request in flight: freed when its completion is dequeued.
#[repr(C)]
struct Op {
    iosb: win::IO_STATUS_BLOCK,
    info: AfdPollInfo,
    /// The watched fd.
    fd: i32,
    /// The directions it waits for.
    dirs: u8,
}

/// A watched socket.
struct Rec {
    next: *mut Self,
    fd: i32,
    /// `SIO_BASE_HANDLE` of the socket: what AFD polls.
    base: SOCKET,
    /// Directions to report (cleared once reported, set by a watch).
    armed: u8,
    /// The request in flight for exactly this record, or null.
    op: *mut Op,
}

const BUCKETS: usize = 1024;

/// The driver's state: the record table (chained by fd), under `lock`.
struct Driver {
    lock: sys::Lock,
    table: UnsafeCell<[*mut Rec; BUCKETS]>,
}

// SAFETY: `table` and everything it reaches is only touched with `lock`
// held.
unsafe impl Sync for Driver {}

static DRIVER: Driver = Driver {
    lock: sys::Lock::new(),
    table: UnsafeCell::new([ptr::null_mut(); BUCKETS]),
};

/// The completion port and the `\Device\Afd` handle bound to it.
static PORT: AtomicIsize = AtomicIsize::new(0);
static AFD: AtomicIsize = AtomicIsize::new(0);

/// With the driver lock held: the link holding `fd`'s record (or the
/// null link at its chain's end).
fn link(fd: i32) -> *mut *mut Rec {
    // SAFETY: the caller holds the lock.
    unsafe {
        let mut l = (*DRIVER.table.get())
            .as_mut_ptr()
            .add(fd as u32 as usize / 4 % BUCKETS);
        while !(*l).is_null() && (**l).fd != fd {
            l = &raw mut (**l).next;
        }
        l
    }
}

/// The process's completion port, created (with the AFD handle) on
/// first use.
#[unsafe(no_mangle)]
pub extern "C" fn nabi_io_poller() -> i32 {
    let p = PORT.load(Ordering::Acquire);
    if p != 0 {
        return p as i32;
    }
    DRIVER.lock.lock();
    if PORT.load(Ordering::Relaxed) == 0 {
        startup();
        let name = crate::os::ascii_w(br"\Device\Afd\Nabi");
        let us = win::UNICODE_STRING {
            Length: (name.len() * 2) as u16,
            MaximumLength: (name.len() * 2) as u16,
            Buffer: name.as_ptr(),
        };
        let oa = win::OBJECT_ATTRIBUTES {
            Length: size_of::<win::OBJECT_ATTRIBUTES>() as u32,
            RootDirectory: 0,
            ObjectName: &raw const us,
            Attributes: 0,
            SecurityDescriptor: ptr::null_mut(),
            SecurityQualityOfService: ptr::null_mut(),
        };
        let mut afd = 0;
        // SAFETY: zeroed status block; valid attributes and out-pointers.
        unsafe {
            let mut iosb: win::IO_STATUS_BLOCK = zeroed();
            let port = win::CreateIoCompletionPort(win::INVALID_HANDLE_VALUE, 0, 0, 1);
            let s = win::NtCreateFile(
                &raw mut afd,
                win::SYNCHRONIZE,
                &raw const oa,
                &raw mut iosb,
                ptr::null(),
                0,
                win::FILE_SHARE_READ | win::FILE_SHARE_WRITE,
                win::FILE_OPEN,
                0,
                ptr::null_mut(),
                0,
            );
            if port == 0 || s < 0 || win::CreateIoCompletionPort(afd, port, KEY_AFD, 0) == 0 {
                nabir_common::fatal(b"nabi: cannot create the I/O poller");
            }
            AFD.store(afd, Ordering::Relaxed);
            PORT.store(port, Ordering::Release);
        }
    }
    DRIVER.lock.unlock();
    PORT.load(Ordering::Acquire) as i32
}

/// With the driver lock held: make sure a request in flight covers every
/// armed direction of `r` (a narrower one is cancelled and replaced). 0
/// or `-error`.
fn arm(r: *mut Rec) -> i32 {
    // SAFETY: the caller holds the lock; `r` is a live record.
    unsafe {
        let want = (*r).armed;
        let op = (*r).op;
        if want == 0 || (!op.is_null() && (*op).dirs & want == want) {
            return 0;
        }
        if !op.is_null() {
            // Its completion (cancelled or not) finds `r.op` changed and
            // is dropped.
            win::CancelIoEx(AFD.load(Ordering::Relaxed), (&raw mut (*op).iosb).cast());
        }
        let new = libc::malloc(size_of::<Op>()).cast::<Op>();
        if new.is_null() {
            nabir_common::oom();
        }
        let mut events = AFD_POLL_LOCAL_CLOSE;
        if want & READ != 0 {
            events |= READ_EVENTS;
        }
        if want & WRITE != 0 {
            events |= WRITE_EVENTS;
        }
        new.write(Op {
            iosb: zeroed(),
            info: AfdPollInfo {
                timeout: i64::MAX,
                count: 1,
                exclusive: 0,
                handle: (*r).base as HANDLE,
                events,
                status: 0,
            },
            fd: (*r).fd,
            dirs: want,
        });
        let info = (&raw mut (*new).info).cast::<c_void>();
        let n = size_of::<AfdPollInfo>() as u32;
        let s = win::NtDeviceIoControlFile(
            AFD.load(Ordering::Relaxed),
            0,
            ptr::null_mut(),
            new.cast(),
            &raw mut (*new).iosb,
            IOCTL_AFD_POLL,
            info,
            n,
            info,
            n,
        );
        if s < 0 {
            libc::free(new.cast());
            (*r).op = ptr::null_mut();
            return -(win::RtlNtStatusToDosError(s) as i32);
        }
        // Pending or done at once: either way the port gets the completion.
        (*r).op = new;
    }
    0
}

/// Watch `fd` for readability and writability, edge-triggered (one event
/// per readiness after each watch, so a waiter re-checks after it
/// parks). Watching again re-arms. 0 or `-error`.
#[unsafe(no_mangle)]
pub extern "C" fn nabi_io_watch(fd: i32, _interest: u32) -> i32 {
    nabi_io_poller();
    let Some(s) = sock_of(fd) else {
        return -win::WSAENOTSOCK;
    };
    DRIVER.lock.lock();
    let l = link(fd);
    // SAFETY: the lock is held; records are ours.
    let r = unsafe {
        if (*l).is_null() {
            let mut base: SOCKET = 0;
            let mut got = 0;
            let rc = WSAIoctl(
                s,
                SIO_BASE_HANDLE,
                ptr::null(),
                0,
                (&raw mut base).cast(),
                size_of::<SOCKET>() as u32,
                &raw mut got,
                ptr::null_mut(),
                ptr::null_mut(),
            );
            if rc != 0 {
                let e = wsa_fail();
                DRIVER.lock.unlock();
                return e;
            }
            let r = libc::malloc(size_of::<Rec>()).cast::<Rec>();
            if r.is_null() {
                nabir_common::oom();
            }
            r.write(Rec {
                next: ptr::null_mut(),
                fd,
                base,
                armed: 0,
                op: ptr::null_mut(),
            });
            *l = r;
        }
        (**l).armed = READ | WRITE;
        arm(*l)
    };
    DRIVER.lock.unlock();
    r
}

/// For a REPL host about to put back the memory of before a failed cell,
/// every other thread suspended: cancel the requests in flight and take
/// their completions, which would otherwise land in memory the restored
/// session does not own. No lock: a suspended thread may hold it.
pub fn quiesce() {
    let (port, afd) = (PORT.load(Ordering::Acquire), AFD.load(Ordering::Acquire));
    if port == 0 {
        return;
    }
    // SAFETY: our handles; a cancel of nothing is harmless.
    unsafe { win::CancelIoEx(afd, ptr::null_mut()) };
    // SAFETY: zeroed entries are a valid out-buffer.
    let mut evs: [win::OVERLAPPED_ENTRY; 64] = unsafe { zeroed() };
    let mut got = 0u32;
    // A cancelled request completes promptly: drain until the port stays
    // empty for a while.
    // SAFETY: valid buffer and out-pointer.
    while unsafe {
        win::GetQueuedCompletionStatusEx(port, evs.as_mut_ptr(), 64, &raw mut got, 50, 0)
    } != 0
        && got > 0
    {}
}

/// After [`quiesce`] and the restore: the records' requests are gone
/// (waiters watch their sockets again when woken).
pub fn reset_poller() {
    if PORT.load(Ordering::Acquire) == 0 {
        return;
    }
    DRIVER.lock.lock();
    // SAFETY: the lock is held; records are ours.
    unsafe {
        for head in &*DRIVER.table.get() {
            let mut r = *head;
            while !r.is_null() {
                (*r).op = ptr::null_mut();
                (*r).armed = 0;
                r = (*r).next;
            }
        }
    }
    DRIVER.lock.unlock();
}

/// Drop `fd`'s record (its socket is closing). A request in flight
/// completes later and is dropped.
fn forget(fd: i32) {
    if PORT.load(Ordering::Acquire) == 0 {
        return;
    }
    DRIVER.lock.lock();
    let l = link(fd);
    // SAFETY: the lock is held; the record is ours.
    unsafe {
        let r = *l;
        if !r.is_null() {
            *l = (*r).next;
            if !(*r).op.is_null() {
                win::CancelIoEx(
                    AFD.load(Ordering::Relaxed),
                    (&raw mut (*(*r).op).iosb).cast(),
                );
            }
            libc::free(r.cast());
        }
    }
    DRIVER.lock.unlock();
}

/// The completion key of the AFD handle.
const KEY_AFD: usize = 0;
/// The completion key of a bare wake: `lpOverlapped` is a parking key.
const KEY_WAKE: usize = 1;

/// Wake parking key `key` from any thread (a thread-pool wait's
/// callback): the driver dequeues it and unparks the key.
pub fn post_wake(key: usize) {
    // SAFETY: plain call; the port lives as long as the process.
    unsafe {
        win::PostQueuedCompletionStatus(
            nabi_io_poller() as HANDLE,
            0,
            KEY_WAKE,
            key as *mut win::OVERLAPPED,
        )
    };
}

/// Block (parked for the GC) until watched sockets change; up to `max`
/// events go to the `GcBuf<i64>` `out` as `fd * 2 + (0 read | 1 write)`,
/// or as `-key` for a parking key to wake (a file op's completion, a
/// child's end). The count, or `-error`.
#[unsafe(no_mangle)]
pub extern "C" fn nabi_io_poll(out: *mut u8, max: usize) -> i32 {
    const N: usize = 64;
    let port = nabi_io_poller() as HANDLE;
    // SAFETY: zeroed entries are a valid out-buffer.
    let mut evs: [win::OVERLAPPED_ENTRY; N] = unsafe { zeroed() };
    let mut got = 0u32;
    // SAFETY: valid buffer; no timeout.
    let (ok, e) = native(|| unsafe {
        win::GetQueuedCompletionStatusEx(
            port,
            evs.as_mut_ptr(),
            N as u32,
            &raw mut got,
            win::INFINITE,
            0,
        )
    });
    if ok == 0 {
        return -e;
    }
    let mut keys = [0i64; 2 * N];
    let mut n = 0;
    // Not AFD polls: file ops (`aio::iocp`) and wakes (`post_wake`), each
    // one key at most, so they fit beside the polls' two.
    for ev in &evs[..got as usize] {
        let key = match ev.lpCompletionKey {
            crate::aio::iocp::KEY_FILE => {
                crate::aio::iocp::finish(ev.lpOverlapped, ev.dwNumberOfBytesTransferred)
            }
            KEY_WAKE => ev.lpOverlapped as usize,
            _ => continue,
        };
        if key != 0 {
            keys[n] = -(key as i64);
            n += 1;
        }
    }
    DRIVER.lock.lock();
    for ev in &evs[..got as usize] {
        if ev.lpCompletionKey != KEY_AFD {
            continue;
        }
        // An `Op` from `malloc`, aligned for it.
        #[allow(clippy::cast_ptr_alignment)]
        let op = ev.lpOverlapped.cast::<Op>();
        // SAFETY: every completion on the port is an `Op` of ours; the
        // lock is held.
        unsafe {
            let l = link((*op).fd);
            let r = *l;
            if !r.is_null() && (*r).op == op {
                (*r).op = ptr::null_mut();
                let status = (*op).iosb.Status;
                let events = if status < 0 || (*op).info.count == 0 {
                    0
                } else {
                    (*op).info.events
                };
                // A failed request (not a cancel) wakes what it waited for.
                let mut dirs = if status < 0 && status != win::STATUS_CANCELLED {
                    (*op).dirs
                } else {
                    0
                };
                if events & READ_EVENTS != 0 {
                    dirs |= READ;
                }
                if events & WRITE_EVENTS != 0 {
                    dirs |= WRITE;
                }
                dirs &= (*r).armed;
                for (bit, d) in [(READ, 0), (WRITE, 1)] {
                    if dirs & bit != 0 {
                        keys[n] = i64::from((*r).fd) * 2 + d;
                        n += 1;
                    }
                }
                (*r).armed &= !dirs;
                if events & AFD_POLL_LOCAL_CLOSE != 0 {
                    *l = (*r).next;
                    libc::free(r.cast());
                } else {
                    arm(r);
                }
            }
            libc::free(op.cast());
        }
    }
    DRIVER.lock.unlock();
    let n = n.min(max);
    for (i, k) in keys[..n].iter().enumerate() {
        // SAFETY: the library passes `max` words.
        unsafe { *word(out, i) = *k };
    }
    n as i32
}
