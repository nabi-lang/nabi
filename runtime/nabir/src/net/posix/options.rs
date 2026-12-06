//! Socket options and multicast.

#[allow(clippy::wildcard_imports)]
use crate::net::posix::*;

#[cfg(any(unix, target_env = "p2"))]
pub(crate) fn setopt(fd: i32, level: libc::c_int, name: libc::c_int, v: libc::c_int) -> i32 {
    // SAFETY: valid option pointer.
    let r = unsafe {
        libc::setsockopt(
            fd,
            level,
            name,
            (&raw const v).cast(),
            size_of::<libc::c_int>() as libc::socklen_t,
        )
    };
    ret(r as isize) as i32
}

#[cfg(any(unix, target_env = "p2"))]
pub(crate) fn getopt(fd: i32, level: libc::c_int, name: libc::c_int) -> Result<libc::c_int, i32> {
    let mut v: libc::c_int = 0;
    let mut n = size_of::<libc::c_int>() as libc::socklen_t;
    // SAFETY: valid out-pointers.
    let r = unsafe { libc::getsockopt(fd, level, name, (&raw mut v).cast(), &raw mut n) };
    if r < 0 { Err(-errno()) } else { Ok(v) }
}

/// Whether `fd` is an IPv6 socket.
#[cfg(unix)]
fn is_v6(fd: i32) -> bool {
    // SAFETY: zeroed is a valid sockaddr_storage.
    let mut ss: libc::sockaddr_storage = unsafe { zeroed() };
    let mut n = size_of::<libc::sockaddr_storage>() as libc::socklen_t;
    // SAFETY: valid out-pointers.
    let r = unsafe { libc::getsockname(fd, (&raw mut ss).cast(), &raw mut n) };
    r == 0 && libc::c_int::from(ss.ss_family) == libc::AF_INET6
}

/// The hop-limit option of `fd`: `IPV6_UNICAST_HOPS` on an IPv6
/// socket, `IP_TTL` otherwise.
#[cfg(unix)]
fn ttl_opt(fd: i32) -> (libc::c_int, libc::c_int) {
    if is_v6(fd) {
        (libc::IPPROTO_IPV6, libc::IPV6_UNICAST_HOPS)
    } else {
        (libc::IPPROTO_IP, libc::IP_TTL)
    }
}

/// The traffic-class option of `fd`: `IPV6_TCLASS` on an IPv6 socket,
/// `IP_TOS` otherwise.
#[cfg(unix)]
fn tos_opt(fd: i32) -> (libc::c_int, libc::c_int) {
    if is_v6(fd) {
        (libc::IPPROTO_IPV6, libc::IPV6_TCLASS)
    } else {
        (libc::IPPROTO_IP, libc::IP_TOS)
    }
}

/// The keepalive idle option (`TCP_KEEPALIVE` on Apple).
#[cfg(target_vendor = "apple")]
const KEEPIDLE: libc::c_int = libc::TCP_KEEPALIVE;

#[cfg(not(target_vendor = "apple"))]
const KEEPIDLE: libc::c_int = libc::TCP_KEEPIDLE;

/// `SO_LINGER` in seconds (plain `SO_LINGER` counts ticks on Apple).
#[cfg(target_vendor = "apple")]
pub(crate) const LINGER: libc::c_int = libc::SO_LINGER_SEC;

#[cfg(all(unix, not(target_vendor = "apple")))]
pub(crate) const LINGER: libc::c_int = libc::SO_LINGER;

#[cfg(unix)]
pub(crate) fn set_linger(fd: i32, secs: libc::c_int) -> i32 {
    let l = libc::linger {
        l_onoff: libc::c_int::from(secs >= 0),
        l_linger: secs.max(0),
    };
    // SAFETY: a valid option.
    let r = unsafe {
        libc::setsockopt(
            fd,
            libc::SOL_SOCKET,
            LINGER,
            (&raw const l).cast(),
            size_of::<libc::linger>() as libc::socklen_t,
        )
    };
    ret(r as isize) as i32
}

/// Set a one-byte option (the BSD `u_char` IPv4 multicast options).
#[cfg(target_vendor = "apple")]
fn setopt_u8(fd: i32, level: libc::c_int, name: libc::c_int, v: libc::c_int) -> i32 {
    let b = v.clamp(0, 255) as u8;
    // SAFETY: a valid one-byte option.
    let r = unsafe { libc::setsockopt(fd, level, name, (&raw const b).cast(), 1) };
    ret(r as isize) as i32
}

#[cfg(any(unix, target_env = "p2"))]
/// Socket options by library code: 1 `TCP_NODELAY`, 2 keepalive (`val`
/// idle seconds, < 0 off), 3 `SO_BROADCAST`, 4 `IP_MULTICAST_LOOP`, 5
/// `IP_MULTICAST_TTL`, 6 `UDP_SEGMENT` (Linux only), 7 `SO_REUSEADDR`, 8
/// `SO_REUSEPORT`, 9 `SO_RCVBUF`, 10 `SO_SNDBUF`, 11 `IP_TTL`
/// (`IPV6_UNICAST_HOPS` on IPv6), 12 `IPV6_V6ONLY`, 13 `SO_LINGER` (`val`
/// seconds, < 0 off), 14 `IPV6_MULTICAST_LOOP`, 15 `IPV6_MULTICAST_HOPS`,
/// 16 `IPV6_MULTICAST_IF` (an interface index), 17 `IP_MULTICAST_IF`
/// (`val` the address as a big-endian `u32`), 18 `IP_TOS` (`IPV6_TCLASS`
/// on IPv6), 19 `TCP_KEEPINTVL` (seconds), 20 `TCP_KEEPCNT`.
#[unsafe(no_mangle)]
pub extern "C" fn nabi_net_setopt(fd: i32, opt: i32, val: i64) -> i32 {
    let v = val as libc::c_int;
    match opt {
        1 => setopt(fd, libc::IPPROTO_TCP, libc::TCP_NODELAY, v),
        2 => {
            let r = setopt(fd, libc::SOL_SOCKET, libc::SO_KEEPALIVE, i32::from(v >= 0));
            if r < 0 || v < 0 {
                return r;
            }
            setopt(fd, libc::IPPROTO_TCP, KEEPIDLE, v.max(1))
        }
        3 => setopt(fd, libc::SOL_SOCKET, libc::SO_BROADCAST, v),
        #[cfg(target_vendor = "apple")]
        4 => setopt_u8(
            fd,
            libc::IPPROTO_IP,
            libc::IP_MULTICAST_LOOP,
            i32::from(v != 0),
        ),
        #[cfg(not(target_vendor = "apple"))]
        4 => setopt(fd, libc::IPPROTO_IP, libc::IP_MULTICAST_LOOP, v),
        5 => setopt(fd, libc::IPPROTO_IP, libc::IP_MULTICAST_TTL, v),
        #[cfg(any(target_os = "linux", target_os = "android"))]
        6 => setopt(fd, libc::SOL_UDP, libc::UDP_SEGMENT, v),
        7 => setopt(fd, libc::SOL_SOCKET, libc::SO_REUSEADDR, v),
        #[cfg(unix)]
        8 => setopt(fd, libc::SOL_SOCKET, libc::SO_REUSEPORT, v),
        #[cfg(unix)]
        9 => setopt(fd, libc::SOL_SOCKET, libc::SO_RCVBUF, v),
        #[cfg(unix)]
        10 => setopt(fd, libc::SOL_SOCKET, libc::SO_SNDBUF, v),
        #[cfg(unix)]
        11 => {
            let (level, name) = ttl_opt(fd);
            setopt(fd, level, name, v)
        }
        #[cfg(unix)]
        12 => setopt(fd, libc::IPPROTO_IPV6, libc::IPV6_V6ONLY, v),
        #[cfg(unix)]
        13 => set_linger(fd, v),
        #[cfg(unix)]
        14 => setopt(fd, libc::IPPROTO_IPV6, libc::IPV6_MULTICAST_LOOP, v),
        #[cfg(unix)]
        15 => setopt(fd, libc::IPPROTO_IPV6, libc::IPV6_MULTICAST_HOPS, v),
        #[cfg(unix)]
        16 => setopt(fd, libc::IPPROTO_IPV6, libc::IPV6_MULTICAST_IF, v),
        #[cfg(unix)]
        17 => {
            let a = (val as u32).to_be() as libc::c_int;
            setopt(fd, libc::IPPROTO_IP, libc::IP_MULTICAST_IF, a)
        }
        #[cfg(unix)]
        18 => {
            let (level, name) = tos_opt(fd);
            setopt(fd, level, name, v)
        }
        #[cfg(unix)]
        19 => setopt(fd, libc::IPPROTO_TCP, libc::TCP_KEEPINTVL, v.max(1)),
        #[cfg(unix)]
        20 => setopt(fd, libc::IPPROTO_TCP, libc::TCP_KEEPCNT, v.max(1)),
        _ => -libc::ENOTSUP,
    }
}

#[cfg(any(unix, target_env = "p2"))]
/// The value of option `opt` (as in [`nabi_net_setopt`]) into word 0 of
/// the `GcBuf<i64>` `out`: 0 / 1 for a flag, a size, a TTL, an interface,
/// or the keepalive idle / linger seconds (-1: off). 0 or `-errno`.
#[unsafe(no_mangle)]
pub extern "C" fn nabi_net_getopt(fd: i32, opt: i32, out: *mut u8) -> i32 {
    let v = match opt {
        1 => getopt(fd, libc::IPPROTO_TCP, libc::TCP_NODELAY),
        2 => match getopt(fd, libc::SOL_SOCKET, libc::SO_KEEPALIVE) {
            Ok(0) => Ok(-1),
            Ok(_) => getopt(fd, libc::IPPROTO_TCP, KEEPIDLE),
            Err(e) => Err(e),
        },
        3 => getopt(fd, libc::SOL_SOCKET, libc::SO_BROADCAST),
        4 => getopt(fd, libc::IPPROTO_IP, libc::IP_MULTICAST_LOOP),
        5 => getopt(fd, libc::IPPROTO_IP, libc::IP_MULTICAST_TTL),
        7 => getopt(fd, libc::SOL_SOCKET, libc::SO_REUSEADDR),
        #[cfg(unix)]
        8 => getopt(fd, libc::SOL_SOCKET, libc::SO_REUSEPORT),
        #[cfg(unix)]
        9 => getopt(fd, libc::SOL_SOCKET, libc::SO_RCVBUF),
        #[cfg(unix)]
        10 => getopt(fd, libc::SOL_SOCKET, libc::SO_SNDBUF),
        #[cfg(unix)]
        11 => {
            let (level, name) = ttl_opt(fd);
            getopt(fd, level, name)
        }
        #[cfg(unix)]
        12 => getopt(fd, libc::IPPROTO_IPV6, libc::IPV6_V6ONLY),
        #[cfg(unix)]
        13 => {
            // SAFETY: zeroed is a valid linger.
            let mut l: libc::linger = unsafe { zeroed() };
            let mut n = size_of::<libc::linger>() as libc::socklen_t;
            // SAFETY: valid out-pointers.
            let r = unsafe {
                libc::getsockopt(
                    fd,
                    libc::SOL_SOCKET,
                    LINGER,
                    (&raw mut l).cast(),
                    &raw mut n,
                )
            };
            if r < 0 {
                Err(-errno())
            } else if l.l_onoff == 0 {
                Ok(-1)
            } else {
                Ok(l.l_linger)
            }
        }
        #[cfg(unix)]
        14 => getopt(fd, libc::IPPROTO_IPV6, libc::IPV6_MULTICAST_LOOP),
        #[cfg(unix)]
        15 => getopt(fd, libc::IPPROTO_IPV6, libc::IPV6_MULTICAST_HOPS),
        #[cfg(unix)]
        16 => getopt(fd, libc::IPPROTO_IPV6, libc::IPV6_MULTICAST_IF),
        #[cfg(unix)]
        17 => getopt(fd, libc::IPPROTO_IP, libc::IP_MULTICAST_IF)
            .map(|a| u32::from_be(a as u32) as libc::c_int),
        #[cfg(unix)]
        18 => {
            let (level, name) = tos_opt(fd);
            getopt(fd, level, name)
        }
        #[cfg(unix)]
        19 => getopt(fd, libc::IPPROTO_TCP, libc::TCP_KEEPINTVL),
        #[cfg(unix)]
        20 => getopt(fd, libc::IPPROTO_TCP, libc::TCP_KEEPCNT),
        _ => Err(-libc::ENOTSUP),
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

#[cfg(any(unix, target_env = "p2"))]
/// Join (`join != 0`) or leave IPv4 multicast `group` on `iface` (both
/// as `a.b.c.d` octets in a big-endian `u32`).
#[unsafe(no_mangle)]
pub extern "C" fn nabi_net_multicast_v4(fd: i32, group: u32, iface: u32, join: i32) -> i32 {
    let m = libc::ip_mreq {
        imr_multiaddr: libc::in_addr {
            s_addr: group.to_be(),
        },
        imr_interface: libc::in_addr {
            s_addr: iface.to_be(),
        },
    };
    let name = if join != 0 {
        libc::IP_ADD_MEMBERSHIP
    } else {
        libc::IP_DROP_MEMBERSHIP
    };
    // SAFETY: valid option pointer.
    let r = unsafe {
        libc::setsockopt(
            fd,
            libc::IPPROTO_IP,
            name,
            (&raw const m).cast(),
            size_of::<libc::ip_mreq>() as libc::socklen_t,
        )
    };
    ret(r as isize) as i32
}

/// IPv6 group membership: `IPV6_JOIN_GROUP` / `IPV6_LEAVE_GROUP` on BSD.
#[cfg(any(target_vendor = "apple", target_os = "freebsd"))]
const V6_JOIN: (libc::c_int, libc::c_int) = (libc::IPV6_JOIN_GROUP, libc::IPV6_LEAVE_GROUP);

#[cfg(not(any(target_vendor = "apple", target_os = "freebsd")))]
const V6_JOIN: (libc::c_int, libc::c_int) = (libc::IPV6_ADD_MEMBERSHIP, libc::IPV6_DROP_MEMBERSHIP);

#[cfg(any(unix, target_env = "p2"))]
/// Join (`join != 0`) or leave the IPv6 multicast group in the address
/// words `addr` on the interface its scope id names (0: the default).
#[unsafe(no_mangle)]
pub extern "C" fn nabi_net_multicast_v6(fd: i32, addr: *mut u8, join: i32) -> i32 {
    let (ss, _) = read_addr(addr);
    // SAFETY: `read_addr` fills a `sockaddr_in6` for an IPv6 address.
    let a = unsafe { &*(&raw const ss).cast::<libc::sockaddr_in6>() };
    if libc::c_int::from(a.sin6_family) != libc::AF_INET6 {
        return -libc::EINVAL;
    }
    let m = libc::ipv6_mreq {
        ipv6mr_multiaddr: a.sin6_addr,
        ipv6mr_interface: a.sin6_scope_id as _,
    };
    let name = if join != 0 { V6_JOIN.0 } else { V6_JOIN.1 };
    // SAFETY: valid option pointer.
    let r = unsafe {
        libc::setsockopt(
            fd,
            libc::IPPROTO_IPV6,
            name,
            (&raw const m).cast(),
            size_of::<libc::ipv6_mreq>() as libc::socklen_t,
        )
    };
    ret(r as isize) as i32
}
