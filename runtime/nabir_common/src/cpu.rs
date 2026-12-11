//! CPUs this process may run on.
//!
//! At least 1: the online CPUs, cut down to the affinity mask (Linux,
//! Android, FreeBSD, Windows) and to the cgroup CPU quota (Linux,
//! Android). The executor's width and the GC's marker count both come
//! from here.

#[cfg(windows)]
use crate::win;
use core::sync::atomic::{AtomicUsize, Ordering};

/// The count once found (0: not yet).
static COUNT: AtomicUsize = AtomicUsize::new(0);

/// CPUs this process may use, at least 1; found once.
pub fn available() -> usize {
    let n = COUNT.load(Ordering::Relaxed);
    if n != 0 {
        return n;
    }
    let n = query().max(1);
    COUNT.store(n, Ordering::Relaxed);
    n
}

#[cfg(any(target_os = "linux", target_os = "android"))]
fn query() -> usize {
    let mut n = affinity().unwrap_or_else(online);
    // Miri's isolation opens no files: no cgroup quota there.
    if cfg!(miri) {
        return n;
    }
    if let Some(q) = cgroup::quota() {
        n = n.min(q);
    }
    n
}

#[cfg(target_os = "freebsd")]
fn query() -> usize {
    affinity().unwrap_or_else(online)
}

#[cfg(all(
    unix,
    not(any(target_os = "linux", target_os = "android", target_os = "freebsd"))
))]
fn query() -> usize {
    online()
}

#[cfg(windows)]
fn query() -> usize {
    // SAFETY: plain query; 0xFFFF = every processor group.
    let all = unsafe { win::GetActiveProcessorCount(0xFFFF) } as usize;
    // The process mask covers one group only: trust it with one group.
    // SAFETY: plain query.
    if unsafe { win::GetActiveProcessorGroupCount() } != 1 {
        return all;
    }
    let (mut proc, mut sys) = (0usize, 0usize);
    // SAFETY: both out-pointers are valid; the pseudo handle needs no close.
    let ok = unsafe {
        win::GetProcessAffinityMask(win::GetCurrentProcess(), &raw mut proc, &raw mut sys)
    };
    if ok == 0 || proc == 0 {
        return all;
    }
    (proc.count_ones() as usize).min(all.max(1))
}

/// WASI cannot tell how many cores run its threads.
#[cfg(nabi_wasi_threads)]
const fn query() -> usize {
    4
}

#[cfg(not(any(unix, windows, nabi_wasi_threads)))]
const fn query() -> usize {
    1
}

#[cfg(unix)]
fn online() -> usize {
    // SAFETY: plain sysconf query.
    let n = unsafe { libc::sysconf(libc::_SC_NPROCESSORS_ONLN) };
    usize::try_from(n).unwrap_or(1)
}

/// Set bits in `v`'s bytes.
#[cfg(any(target_os = "linux", target_os = "android", target_os = "freebsd"))]
fn bits<T>(v: &T) -> usize {
    // SAFETY: `T` is a plain bit set; any byte pattern is valid.
    let b =
        unsafe { core::slice::from_raw_parts(core::ptr::from_ref(v).cast::<u8>(), size_of::<T>()) };
    b.iter().map(|x| x.count_ones() as usize).sum()
}

#[cfg(any(target_os = "linux", target_os = "android"))]
fn affinity() -> Option<usize> {
    // SAFETY: zeroed is an empty set.
    let mut set: libc::cpu_set_t = unsafe { core::mem::zeroed() };
    // SAFETY: `set` is valid for writes of its size.
    let rc = unsafe { libc::sched_getaffinity(0, size_of::<libc::cpu_set_t>(), &raw mut set) };
    let n = bits(&set);
    (rc == 0 && n > 0).then_some(n)
}

#[cfg(target_os = "freebsd")]
fn affinity() -> Option<usize> {
    // SAFETY: zeroed is an empty set.
    let mut set: libc::cpuset_t = unsafe { core::mem::zeroed() };
    // SAFETY: `set` is valid for writes of its size; -1 = this process.
    let rc = unsafe {
        libc::cpuset_getaffinity(
            libc::CPU_LEVEL_WHICH,
            libc::CPU_WHICH_PID,
            -1,
            size_of::<libc::cpuset_t>(),
            &raw mut set,
        )
    };
    let n = bits(&set);
    (rc == 0 && n > 0).then_some(n)
}

/// `ceil(quota / period)`, at least 1, from `cpu.max` (`"max 100000"`:
/// no quota).
#[cfg_attr(not(any(target_os = "linux", target_os = "android")), allow(dead_code))]
fn quota_v2(s: &[u8]) -> Option<usize> {
    let mut it = s
        .split(|&c| c == b' ' || c == b'\n')
        .filter(|w| !w.is_empty());
    let quota = it.next()?;
    let period = num(it.next()?)?;
    if quota == b"max" {
        return None;
    }
    ratio(num(quota)?, period)
}

/// The same from cgroup v1's `cpu.cfs_quota_us` (`-1`: no quota) and
/// `cpu.cfs_period_us`.
#[cfg_attr(not(any(target_os = "linux", target_os = "android")), allow(dead_code))]
fn quota_v1(quota: &[u8], period: &[u8]) -> Option<usize> {
    ratio(num(quota.trim_ascii())?, num(period.trim_ascii())?)
}

fn ratio(quota: u64, period: u64) -> Option<usize> {
    if quota == 0 || period == 0 {
        return None;
    }
    usize::try_from(quota.div_ceil(period)).ok()
}

/// A decimal number (no sign).
fn num(s: &[u8]) -> Option<u64> {
    if s.is_empty() {
        return None;
    }
    let mut n = 0u64;
    for &d in s {
        if !d.is_ascii_digit() {
            return None;
        }
        n = n.checked_mul(10)?.checked_add(u64::from(d - b'0'))?;
    }
    Some(n)
}

/// This process's cgroup from `/proc/self/cgroup`: the v2 line
/// (`0::/path`), or with `v1` the line whose controllers include `cpu`.
#[cfg_attr(not(any(target_os = "linux", target_os = "android")), allow(dead_code))]
fn cgroup_path(s: &[u8], v1: bool) -> Option<&[u8]> {
    s.split(|&c| c == b'\n').find_map(|line| {
        let mut f = line.splitn(3, |&c| c == b':');
        let (id, ctl, path) = (f.next()?, f.next()?, f.next()?);
        let hit = if v1 {
            ctl.split(|&c| c == b',').any(|c| c == b"cpu")
        } else {
            id == b"0" && ctl.is_empty()
        };
        (hit && path.first() == Some(&b'/')).then_some(path)
    })
}

#[cfg(any(target_os = "linux", target_os = "android"))]
mod cgroup {
    use super::{cgroup_path, quota_v1, quota_v2};

    /// A path assembled on the stack, NUL-terminated on use.
    struct Path {
        buf: [u8; 512],
        len: usize,
    }

    impl Path {
        fn new(parts: &[&[u8]]) -> Option<Self> {
            let mut p = Self {
                buf: [0; 512],
                len: 0,
            };
            for s in parts {
                p.push(s)?;
            }
            Some(p)
        }

        fn push(&mut self, s: &[u8]) -> Option<()> {
            let end = self.len + s.len();
            // One byte stays free for the NUL.
            if end >= self.buf.len() {
                return None;
            }
            self.buf[self.len..end].copy_from_slice(s);
            self.len = end;
            Some(())
        }

        /// Drop the last component; false at `base`.
        fn up(&mut self, base: usize) -> bool {
            match self.buf[base..self.len].iter().rposition(|&c| c == b'/') {
                Some(i) => {
                    self.len = base + i;
                    true
                }
                None => false,
            }
        }

        /// `self` + `/` + `file`, read into `out`.
        fn read<'a>(&self, file: &[u8], out: &'a mut [u8]) -> Option<&'a [u8]> {
            let mut p = Self {
                buf: self.buf,
                len: self.len,
            };
            p.push(b"/")?;
            p.push(file)?;
            p.buf[p.len] = 0;
            read(&p.buf, out)
        }
    }

    /// The file at NUL-terminated `path` into `out`; `None` if it cannot
    /// be read or does not fit.
    fn read<'a>(path: &[u8], out: &'a mut [u8]) -> Option<&'a [u8]> {
        // SAFETY: `path` is NUL-terminated.
        let fd = unsafe { libc::open(path.as_ptr().cast(), libc::O_RDONLY | libc::O_CLOEXEC) };
        if fd < 0 {
            return None;
        }
        let mut len = 0;
        let ok = loop {
            if len == out.len() {
                break false;
            }
            // SAFETY: `out[len..]` is valid for writes.
            let n = unsafe { libc::read(fd, out[len..].as_mut_ptr().cast(), out.len() - len) };
            match n {
                0 => break true,
                n if n > 0 => len += n as usize,
                _ if crate::errno() == libc::EINTR => {}
                _ => break false,
            }
        };
        // SAFETY: `fd` is ours.
        unsafe { libc::close(fd) };
        ok.then_some(&out[..len])
    }

    /// The lowest quota on the cgroup's path up to the mount root:
    /// a parent's limit binds the children, and inside a cgroup
    /// namespace the recorded path may not exist under the mount.
    fn walk(root: &[u8], path: &[u8], v1: bool) -> Option<usize> {
        let mut dir = Path::new(&[root, path.strip_suffix(b"/").unwrap_or(path)])?;
        let mut best: Option<usize> = None;
        let mut quota = [0u8; 64];
        let mut period = [0u8; 64];
        loop {
            let found = if v1 {
                match (
                    dir.read(b"cpu.cfs_quota_us", &mut quota),
                    dir.read(b"cpu.cfs_period_us", &mut period),
                ) {
                    (Some(q), Some(t)) => quota_v1(q, t),
                    _ => None,
                }
            } else {
                dir.read(b"cpu.max", &mut quota).and_then(quota_v2)
            };
            if let Some(n) = found {
                best = Some(best.map_or(n, |m| m.min(n)));
            }
            if !dir.up(root.len()) {
                return best;
            }
        }
    }

    /// The cgroup CPU quota in whole CPUs (rounded up), if any: cgroup
    /// v2, else v1.
    pub(super) fn quota() -> Option<usize> {
        let mut buf = [0u8; 4096];
        let s = read(b"/proc/self/cgroup\0", &mut buf)?;
        if let Some(path) = cgroup_path(s, false) {
            return walk(b"/sys/fs/cgroup", path, false);
        }
        let path = cgroup_path(s, true)?;
        walk(b"/sys/fs/cgroup/cpu,cpuacct", path, true)
            .or_else(|| walk(b"/sys/fs/cgroup/cpu", path, true))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cpu_max() {
        assert_eq!(quota_v2(b"max 100000"), None);
        assert_eq!(quota_v2(b"max 100000\n"), None);
        assert_eq!(quota_v2(b"150000 100000"), Some(2));
        assert_eq!(quota_v2(b"150000 100000\n"), Some(2));
        assert_eq!(quota_v2(b"50000 100000"), Some(1));
        assert_eq!(quota_v2(b"200000 100000"), Some(2));
        assert_eq!(quota_v2(b"100000 0"), None);
        assert_eq!(quota_v2(b""), None);
        assert_eq!(quota_v2(b"junk"), None);
    }

    #[test]
    fn cfs_quota() {
        assert_eq!(quota_v1(b"-1\n", b"100000\n"), None);
        assert_eq!(quota_v1(b"150000\n", b"100000\n"), Some(2));
        assert_eq!(quota_v1(b"50000", b"100000"), Some(1));
        assert_eq!(quota_v1(b"400000\n", b"100000\n"), Some(4));
        assert_eq!(quota_v1(b"100000", b"0"), None);
    }

    #[test]
    fn proc_cgroup() {
        let v2 = b"0::/user.slice/user-1000.slice/session-2.scope\n";
        assert_eq!(
            cgroup_path(v2, false),
            Some(&b"/user.slice/user-1000.slice/session-2.scope"[..])
        );
        assert_eq!(cgroup_path(v2, true), None);
        let v1 = b"12:pids:/docker/abc\n4:cpu,cpuacct:/docker/abc\n1:name=systemd:/docker/abc\n";
        assert_eq!(cgroup_path(v1, false), None);
        assert_eq!(cgroup_path(v1, true), Some(&b"/docker/abc"[..]));
        let cpuset = b"3:cpuset:/a\n";
        assert_eq!(cgroup_path(cpuset, true), None);
        assert_eq!(cgroup_path(b"0::/\n", false), Some(&b"/"[..]));
    }

    #[test]
    fn available_is_positive_and_cached() {
        let n = available();
        assert!(n >= 1);
        assert_eq!(available(), n);
    }
}
