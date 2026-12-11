//! Processes and signals.

#[cfg(unix)]
use crate::os::launch::{GID, Launch, PTY, SETSID, UID, UMASK, put_pty};
#[cfg(unix)]
use crate::os::posix::env::{environ, split_blob};
#[cfg(unix)]
use crate::os::posix::fs::set_errno;
#[allow(clippy::wildcard_imports)]
use crate::os::posix::*;
#[cfg(all(unix, not(target_os = "android")))]
use libc::{
    posix_spawn_file_actions_adddup2, posix_spawn_file_actions_addopen,
    posix_spawn_file_actions_destroy, posix_spawn_file_actions_init, posix_spawnattr_destroy,
    posix_spawnattr_init, posix_spawnattr_setflags, posix_spawnattr_setpgroup, posix_spawnp,
};

#[cfg(any(target_vendor = "apple", target_os = "freebsd"))]
unsafe extern "C" {
    // libSystem since macOS 10.15, FreeBSD's libc since 13.1; not in the
    // `libc` crate for either.
    fn posix_spawn_file_actions_addchdir_np(
        actions: *mut libc::posix_spawn_file_actions_t,
        path: CStrPtr,
    ) -> libc::c_int;
}

// bionic's, from API 28; not in the `libc` crate for Android.
#[cfg(target_os = "android")]
unsafe extern "C" {
    fn posix_spawn_file_actions_init(fa: *mut libc::posix_spawn_file_actions_t) -> libc::c_int;
    fn posix_spawn_file_actions_destroy(fa: *mut libc::posix_spawn_file_actions_t) -> libc::c_int;
    fn posix_spawn_file_actions_addopen(
        fa: *mut libc::posix_spawn_file_actions_t,
        fd: libc::c_int,
        path: CStrPtr,
        flags: libc::c_int,
        mode: libc::mode_t,
    ) -> libc::c_int;
    fn posix_spawn_file_actions_adddup2(
        fa: *mut libc::posix_spawn_file_actions_t,
        fd: libc::c_int,
        to: libc::c_int,
    ) -> libc::c_int;
    fn posix_spawnattr_init(at: *mut libc::posix_spawnattr_t) -> libc::c_int;
    fn posix_spawnattr_destroy(at: *mut libc::posix_spawnattr_t) -> libc::c_int;
    fn posix_spawnattr_setflags(at: *mut libc::posix_spawnattr_t, f: libc::c_short) -> libc::c_int;
    fn posix_spawnattr_setpgroup(at: *mut libc::posix_spawnattr_t, g: libc::pid_t) -> libc::c_int;
    fn posix_spawnp(
        pid: *mut libc::pid_t,
        file: CStrPtr,
        fa: *const libc::posix_spawn_file_actions_t,
        at: *const libc::posix_spawnattr_t,
        argv: *const *mut libc::c_char,
        envp: *const *mut libc::c_char,
    ) -> libc::c_int;
}

/// `posix_spawn_file_actions_addchdir_np`: bionic has it from API 34,
/// so it is looked up; `ENOSYS` without it.
#[cfg(target_os = "android")]
unsafe fn posix_spawn_file_actions_addchdir_np(
    fa: *mut libc::posix_spawn_file_actions_t,
    path: CStrPtr,
) -> libc::c_int {
    type F = unsafe extern "C" fn(*mut libc::posix_spawn_file_actions_t, CStrPtr) -> libc::c_int;
    // SAFETY: a symbol lookup; the symbol has this type where it exists.
    unsafe {
        let p = libc::dlsym(
            libc::RTLD_DEFAULT,
            c"posix_spawn_file_actions_addchdir_np".as_ptr(),
        );
        if p.is_null() {
            return libc::ENOSYS;
        }
        core::mem::transmute::<*mut libc::c_void, F>(p)(fa, path)
    }
}

/// `PATH` when the environment has none.
#[cfg(target_os = "android")]
const DEFAULT_PATH: &[u8] = b"/system/bin:/system/xbin";
#[cfg(all(unix, not(target_os = "android")))]
const DEFAULT_PATH: &[u8] = b"/usr/bin:/bin";

/// The program `prog` as `execvp` finds it, NUL-terminated into `buf`:
/// `prog` itself when it holds a `/`, else the first executable
/// `<dir>/prog` (not a directory) along this process's `PATH`. 0 or the
/// errno an exec would fail with.
#[cfg(unix)]
unsafe fn find_program(prog: CStrPtr, buf: &mut [u8; PATH_MAX]) -> i32 {
    // SAFETY: C strings from the caller and the environment; `buf` holds
    // each candidate with its NUL.
    unsafe {
        let name = core::ffi::CStr::from_ptr(prog).to_bytes();
        if name.is_empty() {
            return libc::ENOENT;
        }
        if name.contains(&b'/') {
            if name.len() >= buf.len() {
                return libc::ENAMETOOLONG;
            }
            buf[..name.len()].copy_from_slice(name);
            buf[name.len()] = 0;
            return if libc::access(prog, libc::X_OK) == 0 {
                0
            } else {
                errno()
            };
        }
        let path = libc::getenv(c"PATH".as_ptr());
        let path: &[u8] = if path.is_null() {
            DEFAULT_PATH
        } else {
            core::ffi::CStr::from_ptr(path).to_bytes()
        };
        let mut denied = false;
        for dir in path.split(|&c| c == b':') {
            let dir: &[u8] = if dir.is_empty() { b"." } else { dir };
            if dir.len() + 1 + name.len() + 1 > buf.len() {
                continue;
            }
            buf[..dir.len()].copy_from_slice(dir);
            buf[dir.len()] = b'/';
            buf[dir.len() + 1..dir.len() + 1 + name.len()].copy_from_slice(name);
            buf[dir.len() + 1 + name.len()] = 0;
            let p = buf.as_ptr().cast::<libc::c_char>();
            if libc::access(p, libc::X_OK) == 0 {
                let mut st: libc::stat = core::mem::zeroed();
                if libc::stat(p, &raw mut st) == 0 && st.st_mode & libc::S_IFMT == libc::S_IFDIR {
                    continue;
                }
                return 0;
            }
            denied |= errno() == libc::EACCES;
        }
        if denied { libc::EACCES } else { libc::ENOENT }
    }
}

/// A new pseudo-terminal of `cols` x `rows`: `[master, slave]`, both
/// close-on-exec, or the errno.
#[cfg(unix)]
fn open_pty(cols: u16, rows: u16) -> Result<[i32; 2], i32> {
    // `ptsname` returns a static buffer.
    static PTSNAME: nabir_common::sys::Lock = nabir_common::sys::Lock::new();
    // SAFETY: plain libc calls on our own fds; the name is copied by
    // `open` before the lock is released.
    unsafe {
        let m = libc::posix_openpt(libc::O_RDWR | libc::O_NOCTTY);
        if m < 0 {
            return Err(errno());
        }
        libc::fcntl(m, libc::F_SETFD, libc::FD_CLOEXEC);
        if libc::grantpt(m) < 0 || libc::unlockpt(m) < 0 {
            let e = errno();
            libc::close(m);
            return Err(e);
        }
        PTSNAME.lock();
        let name = libc::ptsname(m);
        let s = if name.is_null() {
            -1
        } else {
            libc::open(name, libc::O_RDWR | libc::O_NOCTTY | libc::O_CLOEXEC)
        };
        let e = errno();
        PTSNAME.unlock();
        if s < 0 {
            libc::close(m);
            return Err(if e == 0 { libc::ENOTTY } else { e });
        }
        let r = pty_resize(m, cols, rows);
        if r < 0 {
            libc::close(m);
            libc::close(s);
            return Err(-r);
        }
        Ok([m, s])
    }
}

/// `TIOCSWINSZ` on pty `fd`: 0 or `-errno`.
#[cfg(unix)]
fn pty_resize(fd: i32, cols: u16, rows: u16) -> i32 {
    let ws = libc::winsize {
        ws_row: rows,
        ws_col: cols,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    // SAFETY: a valid `winsize`.
    ret(unsafe { libc::ioctl(fd, libc::TIOCSWINSZ, &raw const ws) } as isize) as i32
}

/// Resource `i` of `os::unix::process::Resource` as its `RLIMIT_*`.
#[cfg(unix)]
#[allow(clippy::unnecessary_cast)] // `RLIMIT_*` is `u32` on glibc
const fn resource(i: i32) -> Option<i32> {
    Some(match i {
        0 => libc::RLIMIT_CPU as i32,
        1 => libc::RLIMIT_FSIZE as i32,
        2 => libc::RLIMIT_DATA as i32,
        3 => libc::RLIMIT_STACK as i32,
        4 => libc::RLIMIT_CORE as i32,
        5 => libc::RLIMIT_NOFILE as i32,
        6 => libc::RLIMIT_AS as i32,
        7 => libc::RLIMIT_NPROC as i32,
        8 => libc::RLIMIT_MEMLOCK as i32,
        _ => return None,
    })
}

/// A limit word as `rlim_t` (-1: unlimited).
#[cfg(unix)]
const fn rlim(v: i64) -> libc::rlim_t {
    if v < 0 {
        libc::RLIM_INFINITY
    } else {
        v as libc::rlim_t
    }
}

/// `setrlimit` of resource `res` (the library's numbering): 0 or the
/// errno. Async-signal-safe.
#[cfg(unix)]
fn set_limit(res: i32, soft: i64, hard: i64) -> i32 {
    let Some(r) = resource(res) else {
        return libc::EINVAL;
    };
    let l = libc::rlimit {
        rlim_cur: rlim(soft),
        rlim_max: rlim(hard),
    };
    // SAFETY: a valid `rlimit`.
    if unsafe { libc::setrlimit(r as _, &raw const l) } < 0 {
        errno()
    } else {
        0
    }
}

/// What a child does between `fork` and `exec`, and what `nabi_os_exec`
/// does in place: a new session (`setsid`, always with a terminal) or
/// process group, the controlling terminal `tty` on 0 / 1 / 2 (-1: the
/// stdio `modes` instead, as in [`nabi_os_spawn`]), the limits, umask,
/// directory, group and user ids, then `execve(path)`. Only
/// async-signal-safe calls. The errno once something fails.
#[cfg(unix)]
#[allow(clippy::too_many_arguments, clippy::unnecessary_cast)] // `TIOCSCTTY` is `u32` on macOS
unsafe fn child_setup(
    path: CStrPtr,
    av: *mut CStrPtr,
    env: *const CStrPtr,
    cwd: CStrPtr,
    modes: [i32; 3],
    ends: &[[i32; 2]; 3],
    pgid: i32,
    l: &Launch,
    tty: i32,
) -> i32 {
    // SAFETY: plain libc calls on fds and C strings the caller keeps
    // alive.
    unsafe {
        if l.has(SETSID) || tty >= 0 {
            if libc::setsid() < 0 {
                return errno();
            }
        } else if pgid >= 0 && libc::setpgid(0, pgid) < 0 {
            return errno();
        }
        if tty >= 0 {
            let zero: libc::c_int = 0;
            if libc::ioctl(tty, libc::TIOCSCTTY as _, zero) < 0 {
                return errno();
            }
            for fd in 0..3 {
                if libc::dup2(tty, fd) < 0 {
                    return errno();
                }
            }
        } else {
            for (i, m) in modes.iter().enumerate() {
                let fd = i as i32;
                let src = match *m {
                    -1 => continue,
                    -2 => {
                        let fl = if i == 0 {
                            libc::O_RDONLY
                        } else {
                            libc::O_WRONLY
                        };
                        libc::open(c"/dev/null".as_ptr(), fl | libc::O_CLOEXEC)
                    }
                    -3 => ends[i][0],
                    src => src,
                };
                if src < 0 {
                    return errno();
                }
                // `dup2` onto itself keeps close-on-exec: clear it.
                let r = if src == fd {
                    libc::fcntl(fd, libc::F_SETFD, 0)
                } else {
                    libc::dup2(src, fd)
                };
                if r < 0 {
                    return errno();
                }
            }
        }
        for &(res, soft, hard) in &l.limits[..l.nlimits] {
            let e = set_limit(res, soft, hard);
            if e != 0 {
                return e;
            }
        }
        if l.has(UMASK) {
            libc::umask(l.umask as libc::mode_t);
        }
        if *cwd != 0 && libc::chdir(cwd) < 0 {
            return errno();
        }
        if l.has(GID) && libc::setgid(l.gid as libc::gid_t) < 0 {
            return errno();
        }
        if l.has(UID) {
            // Leaving root: drop its supplementary groups too.
            if libc::getuid() == 0 {
                libc::setgroups(0, ptr::null());
            }
            if libc::setuid(l.uid as libc::uid_t) < 0 {
                return errno();
            }
        }
        libc::execve(path, av.cast_const().cast(), env.cast());
        errno()
    }
}

/// Fork and run [`child_setup`] in the child; its errno comes back
/// through a close-on-exec pipe. Every signal is blocked across the
/// fork, and the child puts back the default action of each one this
/// program catches before unblocking, so no handler of ours runs there.
/// The pid, or the errno.
#[cfg(unix)]
#[allow(clippy::too_many_arguments)]
unsafe fn fork_exec(
    path: CStrPtr,
    av: *mut CStrPtr,
    env: *const CStrPtr,
    cwd: CStrPtr,
    modes: [i32; 3],
    ends: &[[i32; 2]; 3],
    pgid: i32,
    l: &Launch,
    tty: i32,
) -> Result<libc::pid_t, i32> {
    let mut ep = [0i32; 2];
    // SAFETY: plain calls; the child makes only async-signal-safe ones
    // before exec or `_exit`.
    unsafe {
        if libc::pipe(ep.as_mut_ptr()) < 0 {
            return Err(errno());
        }
        for fd in ep {
            libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC);
        }
        let mut all: libc::sigset_t = core::mem::zeroed();
        let mut old: libc::sigset_t = core::mem::zeroed();
        libc::sigfillset(&raw mut all);
        libc::pthread_sigmask(libc::SIG_SETMASK, &raw const all, &raw mut old);
        let pid = libc::fork();
        if pid == 0 {
            for sig in 1..65 {
                let mut sa: libc::sigaction = core::mem::zeroed();
                if libc::sigaction(sig, ptr::null(), &raw mut sa) == 0
                    && sa.sa_sigaction != libc::SIG_DFL
                    && sa.sa_sigaction != libc::SIG_IGN
                {
                    sa.sa_sigaction = libc::SIG_DFL;
                    sa.sa_flags = 0;
                    libc::sigaction(sig, &raw const sa, ptr::null_mut());
                }
            }
            libc::pthread_sigmask(libc::SIG_SETMASK, &raw const old, ptr::null_mut());
            let e = child_setup(path, av, env, cwd, modes, ends, pgid, l, tty);
            libc::write(ep[1], (&raw const e).cast(), 4);
            libc::_exit(127);
        }
        let fe = errno();
        libc::pthread_sigmask(libc::SIG_SETMASK, &raw const old, ptr::null_mut());
        libc::close(ep[1]);
        if pid < 0 {
            libc::close(ep[0]);
            return Err(fe);
        }
        let mut e = 0i32;
        let n = loop {
            let n = libc::read(ep[0], (&raw mut e).cast(), 4);
            if n >= 0 || errno() != libc::EINTR {
                break n;
            }
        };
        libc::close(ep[0]);
        if n == 4 {
            let mut st = 0;
            libc::waitpid(pid, &raw mut st, 0);
            return Err(e);
        }
        Ok(pid)
    }
}

/// Start a child. `argv` / `envs` hold `argc` / `envc` NUL-terminated
/// pieces (`envc < 0`: inherit the environment; the program is looked up
/// on this process's `PATH` either way); `cwd` empty = inherit; `pgid >=
/// 0` joins that process group (0: a new one led by the child). Stdio
/// modes: `-1` inherit, `-2` null, `-3` piped, `>= 0` that fd. `ext` is
/// the `launch` settings: with none, `posix_spawnp`; with any (a session,
/// ids, umask, limits, a pty), `fork` and `execve`. A pty replaces the
/// stdio modes; its master and a second fd of it go back in `ext`. The
/// pipe ends (or -1) go to `out[0..3]` (stdin write end, stdout / stderr
/// read ends). Returns the pid or `-errno` (exec failures included).
#[cfg(unix)]
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub extern "C" fn nabi_os_spawn(
    argv: NabiStr,
    argc: usize,
    envs: NabiStr,
    envc: isize,
    cwd: NabiStr,
    stdio_in: i32,
    stdio_out: i32,
    stdio_err: i32,
    pgid: i32,
    ext: *mut u8,
    out: *mut u8,
) -> i32 {
    // SAFETY: the library passes a live settings buffer.
    let l = unsafe { Launch::read(ext) };
    let av = split_blob(argv, argc);
    let ev = if envc >= 0 {
        split_blob(envs, envc as usize)
    } else {
        ptr::null_mut()
    };
    let cwd_c = cs(cwd);
    let modes = [stdio_in, stdio_out, stdio_err];
    // [child end, parent end] per stream.
    let mut ends = [[-1i32; 2]; 3];
    // [master, slave, second master].
    let mut pty = [-1i32; 3];
    let r = native(|| {
        // SAFETY: pipe / fcntl / posix_spawn on locals; the actions and
        // attributes are initialized before use and destroyed after.
        unsafe {
            if l.has(PTY) {
                match open_pty(l.cols, l.rows) {
                    Ok([m, s]) => pty = [m, s, libc::fcntl(m, libc::F_DUPFD_CLOEXEC, 3)],
                    Err(e) => return -e,
                }
                if pty[2] < 0 {
                    return -errno();
                }
            } else {
                for (i, m) in modes.iter().enumerate() {
                    if *m == -3 {
                        let mut p = [0i32; 2];
                        if libc::pipe(p.as_mut_ptr()) < 0 {
                            return -errno();
                        }
                        // `dup2` onto 0..3 clears it on the child's copy.
                        libc::fcntl(p[0], libc::F_SETFD, libc::FD_CLOEXEC);
                        libc::fcntl(p[1], libc::F_SETFD, libc::FD_CLOEXEC);
                        ends[i] = if i == 0 { [p[0], p[1]] } else { [p[1], p[0]] };
                    }
                }
            }
            let env = if ev.is_null() {
                *environ()
            } else {
                ev.cast_const()
            };
            let forked = |ends: &[[i32; 2]; 3]| {
                let mut path = [0u8; PATH_MAX];
                let rc = find_program(*av, &mut path);
                if rc != 0 {
                    return -rc;
                }
                let p = path.as_ptr().cast();
                match fork_exec(p, av, env, cwd_c.p(), modes, ends, pgid, &l, pty[1]) {
                    Ok(pid) => pid,
                    Err(e) => -e,
                }
            };
            let r = if l.any() {
                forked(&ends)
            } else {
                spawn(av, env, cwd, cwd_c.p(), modes, &ends, pgid, forked)
            };
            for e in &ends {
                if e[0] >= 0 {
                    libc::close(e[0]);
                }
            }
            r
        }
    })
    .0;
    // SAFETY: malloc blocks from `split_blob`; our own pty fds.
    unsafe {
        libc::free(av.cast());
        libc::free(ev.cast());
        if pty[1] >= 0 {
            libc::close(pty[1]);
        }
        if r < 0 {
            for fd in [pty[0], pty[2]] {
                if fd >= 0 {
                    libc::close(fd);
                }
            }
        } else if pty[0] >= 0 {
            put_pty(ext, i64::from(pty[0]), i64::from(pty[2]), -1);
        }
    }
    for (i, e) in ends.iter().enumerate() {
        if r < 0 && e[1] >= 0 {
            // SAFETY: our own pipe end.
            unsafe { libc::close(e[1]) };
        }
        // SAFETY: the library passes a live `GcBuf<i32>` of 3 elements.
        unsafe { *cell(out, i) = if r < 0 { -1 } else { e[1] } };
    }
    r
}

/// `posix_spawnp` with the stdio `modes`, directory and process group of
/// [`nabi_os_spawn`]; `fork_exec` (`forked`) where the spawn cannot
/// change directory (bionic before API 34). The pid or `-errno`.
#[cfg(unix)]
#[allow(clippy::too_many_arguments)]
unsafe fn spawn(
    av: *mut CStrPtr,
    env: *const CStrPtr,
    cwd: NabiStr,
    cwd_c: CStrPtr,
    modes: [i32; 3],
    ends: &[[i32; 2]; 3],
    pgid: i32,
    forked: impl FnOnce(&[[i32; 2]; 3]) -> i32,
) -> i32 {
    // SAFETY: the actions and attributes are initialized before use and
    // destroyed after; the caller's pointers outlive the call.
    unsafe {
        let mut fa: libc::posix_spawn_file_actions_t = core::mem::zeroed();
        let mut at: libc::posix_spawnattr_t = core::mem::zeroed();
        posix_spawn_file_actions_init(&raw mut fa);
        posix_spawnattr_init(&raw mut at);
        let mut rc = 0;
        for (i, m) in modes.iter().enumerate() {
            let fd = i as i32;
            rc = match *m {
                -1 => 0,
                -2 => {
                    let fl = if i == 0 {
                        libc::O_RDONLY
                    } else {
                        libc::O_WRONLY
                    };
                    posix_spawn_file_actions_addopen(&raw mut fa, fd, c"/dev/null".as_ptr(), fl, 0)
                }
                -3 => posix_spawn_file_actions_adddup2(&raw mut fa, ends[i][0], fd),
                src => posix_spawn_file_actions_adddup2(&raw mut fa, src, fd),
            };
            if rc != 0 {
                break;
            }
        }
        // bionic before API 34 cannot change directory in posix_spawn:
        // fork and exec there.
        let mut fork = false;
        if rc == 0 && cwd.len > 0 {
            rc = posix_spawn_file_actions_addchdir_np(&raw mut fa, cwd_c);
            if rc == libc::ENOSYS && cfg!(target_os = "android") {
                (rc, fork) = (0, true);
            }
        }
        if rc == 0 && pgid >= 0 {
            rc = posix_spawnattr_setflags(&raw mut at, libc::POSIX_SPAWN_SETPGROUP as _);
            if rc == 0 {
                rc = posix_spawnattr_setpgroup(&raw mut at, pgid);
            }
        }
        // bionic's posix_spawnp reports a program it cannot exec only as
        // the child's exit (127): look it up first.
        if rc == 0 && cfg!(target_os = "android") {
            let mut path = [0u8; PATH_MAX];
            rc = find_program(*av, &mut path);
        }
        let mut pid: libc::pid_t = 0;
        let r = if rc != 0 {
            -rc
        } else if fork {
            forked(ends)
        } else {
            rc = posix_spawnp(
                &raw mut pid,
                *av,
                &raw const fa,
                &raw const at,
                av.cast(),
                env.cast(),
            );
            if rc != 0 { -rc } else { pid }
        };
        posix_spawn_file_actions_destroy(&raw mut fa);
        posix_spawnattr_destroy(&raw mut at);
        r
    }
}

/// Become the program: [`nabi_os_spawn`]'s settings applied to this
/// process (no pipes, no pty), then `execve`. Returns only on failure:
/// `-errno`; what was applied before the failure stays.
#[cfg(unix)]
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub extern "C" fn nabi_os_exec(
    argv: NabiStr,
    argc: usize,
    envs: NabiStr,
    envc: isize,
    cwd: NabiStr,
    stdio_in: i32,
    stdio_out: i32,
    stdio_err: i32,
    pgid: i32,
    ext: *mut u8,
) -> i32 {
    // SAFETY: the library passes a live settings buffer.
    let l = unsafe { Launch::read(ext) };
    let modes = [stdio_in, stdio_out, stdio_err];
    if l.has(PTY) || modes.contains(&-3) {
        return -libc::EINVAL;
    }
    let av = split_blob(argv, argc);
    let ev = if envc >= 0 {
        split_blob(envs, envc as usize)
    } else {
        ptr::null_mut()
    };
    let cwd_c = cs(cwd);
    let mut path = [0u8; PATH_MAX];
    // SAFETY: the pieces and the directory outlive the calls.
    let e = unsafe {
        let env = if ev.is_null() {
            *environ()
        } else {
            ev.cast_const()
        };
        match find_program(*av, &mut path) {
            0 => child_setup(
                path.as_ptr().cast(),
                av,
                env,
                cwd_c.p(),
                modes,
                &[[-1; 2]; 3],
                pgid,
                &l,
                -1,
            ),
            e => e,
        }
    };
    // SAFETY: malloc blocks from `split_blob`.
    unsafe {
        libc::free(av.cast());
        libc::free(ev.cast());
    }
    -e
}

#[cfg(target_os = "wasi")]
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub extern "C" fn nabi_os_spawn(
    _argv: NabiStr,
    _argc: usize,
    _envs: NabiStr,
    _envc: isize,
    _cwd: NabiStr,
    _stdio_in: i32,
    _stdio_out: i32,
    _stdio_err: i32,
    _pgid: i32,
    _ext: *mut u8,
    out: *mut u8,
) -> i32 {
    for i in 0..3 {
        // SAFETY: the library passes a live `GcBuf<i32>` of 3 elements.
        unsafe { *cell(out, i) = -1 };
    }
    UNSUPPORTED
}

/// `kill(-pgid, sig)`: `sig` to every process in group `pgid`. 0 or
/// `-errno`.
#[cfg(unix)]
#[unsafe(no_mangle)]
pub extern "C" fn nabi_os_killpg(pgid: i32, sig: i32) -> i32 {
    if pgid <= 0 {
        return -libc::EINVAL;
    }
    // SAFETY: plain libc call.
    ret(unsafe { libc::kill(-pgid, sig) } as isize) as i32
}

#[cfg(target_os = "wasi")]
#[unsafe(no_mangle)]
pub const extern "C" fn nabi_os_killpg(_pgid: i32, _sig: i32) -> i32 {
    UNSUPPORTED
}

/// Resize the pty whose master is `fd` (`console` is Windows'): 0 or
/// `-errno`.
#[cfg(unix)]
#[unsafe(no_mangle)]
pub extern "C" fn nabi_os_pty_resize(fd: i32, _console: i64, cols: u16, rows: u16) -> i32 {
    pty_resize(fd, cols, rows)
}

#[cfg(target_os = "wasi")]
#[unsafe(no_mangle)]
pub const extern "C" fn nabi_os_pty_resize(_fd: i32, _console: i64, _cols: u16, _rows: u16) -> i32 {
    UNSUPPORTED
}

/// Release a pty's console: nothing to do outside Windows (its fds close
/// as files).
#[unsafe(no_mangle)]
pub const extern "C" fn nabi_os_pty_close(_console: i64) -> i32 {
    0
}

/// Limit `res` (`os::unix::process::Resource`) of this process into
/// `out[0]` (soft) and `out[1]` (hard), -1 for unlimited: 0 or `-errno`.
#[cfg(unix)]
#[unsafe(no_mangle)]
#[allow(clippy::cast_ptr_alignment, clippy::unnecessary_cast)] // 8-aligned; `rlim_t` is `i64` on FreeBSD
pub extern "C" fn nabi_os_rlimit(res: i32, out: *mut u8) -> i32 {
    let Some(r) = resource(res) else {
        return -libc::EINVAL;
    };
    let mut l = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: a valid out-pointer.
    if unsafe { libc::getrlimit(r as _, &raw mut l) } < 0 {
        return -errno();
    }
    let word = |v: libc::rlim_t| {
        if v == libc::RLIM_INFINITY {
            -1
        } else {
            v as i64
        }
    };
    // SAFETY: the library passes a live two-element `GcBuf<i64>`.
    unsafe {
        let o = out.add(HEADER_SIZE).cast::<i64>();
        *o = word(l.rlim_cur);
        *o.add(1) = word(l.rlim_max);
    }
    0
}

/// Set limit `res` of this process (-1: unlimited): 0 or `-errno`.
#[cfg(unix)]
#[unsafe(no_mangle)]
pub extern "C" fn nabi_os_set_rlimit(res: i32, soft: i64, hard: i64) -> i32 {
    -set_limit(res, soft, hard)
}

/// This process's real (`which` 0) or effective (1) user id, real (2)
/// or effective (3) group id.
#[cfg(unix)]
#[unsafe(no_mangle)]
pub extern "C" fn nabi_os_ids(which: i32) -> u32 {
    // SAFETY: plain libc calls; they cannot fail.
    unsafe {
        match which {
            0 => libc::getuid(),
            1 => libc::geteuid(),
            2 => libc::getgid(),
            _ => libc::getegid(),
        }
    }
}

/// `waitpid`: the pid (status in `out[0]`), 0 if `nohang` and still
/// running, or `-errno`. `nohang` bit 0: do not block; bit 1: only wait
/// for the end, leave the child to reap (`out` untouched).
#[cfg(unix)]
#[unsafe(no_mangle)]
pub extern "C" fn nabi_os_waitpid(pid: i32, nohang: i32, out: *mut u8) -> i32 {
    if nohang & 2 != 0 {
        return wait_ended(pid, nohang & 1 != 0);
    }
    let mut st = 0;
    let flags = if nohang != 0 { libc::WNOHANG } else { 0 };
    let (r, e) = native(|| {
        loop {
            // SAFETY: plain libc call.
            let r = unsafe { libc::waitpid(pid, &raw mut st, flags) };
            if r >= 0 || errno() != libc::EINTR {
                break r;
            }
        }
    });
    if r < 0 {
        return -e;
    }
    // SAFETY: a live one-element `GcBuf<i32>`.
    unsafe { *cell(out, 0) = st };
    r
}

/// `waitid(WNOWAIT)`: the pid once it has ended, still a zombie, 0 if
/// `nohang` and running, or `-errno`.
#[cfg(unix)]
pub(crate) fn wait_ended(pid: i32, nohang: bool) -> i32 {
    let flags = libc::WEXITED | libc::WNOWAIT | if nohang { libc::WNOHANG } else { 0 };
    let (r, e) = native(|| {
        loop {
            // SAFETY: a zeroed `siginfo_t` is valid; `waitid` fills it.
            let mut info: libc::siginfo_t = unsafe { core::mem::zeroed() };
            // SAFETY: plain libc call into `info`.
            let r = unsafe { libc::waitid(libc::P_PID, pid as libc::id_t, &raw mut info, flags) };
            if r >= 0 {
                // SAFETY: filled by `waitid`, or still zeroed (WNOHANG).
                break unsafe { info.si_pid() };
            }
            if errno() != libc::EINTR {
                break r;
            }
        }
    });
    if r < 0 { -e } else { r }
}

#[cfg(target_os = "wasi")]
#[unsafe(no_mangle)]
pub const extern "C" fn nabi_os_waitpid(_pid: i32, _nohang: i32, _out: *mut u8) -> i32 {
    UNSUPPORTED
}

/// Write end of the signal pipe (`nabi_os_signal_install`), or -1.
#[cfg(unix)]
pub(crate) static SIGNAL_PIPE: core::sync::atomic::AtomicI32 =
    core::sync::atomic::AtomicI32::new(-1);

/// The C handler: the signal number as one byte down the pipe. Only
/// async-signal-safe calls; a full pipe drops the signal.
#[cfg(unix)]
pub(crate) extern "C" fn on_signal(sig: libc::c_int) {
    let fd = SIGNAL_PIPE.load(core::sync::atomic::Ordering::Relaxed);
    if fd >= 0 {
        let saved = errno();
        let b = sig as u8;
        // SAFETY: one byte from a local; `write` is async-signal-safe.
        unsafe {
            libc::write(fd, (&raw const b).cast(), 1);
            set_errno(saved);
        }
    }
}

/// Held across each look-then-set of a termination signal's action, so
/// [`flush_on_kill`] never replaces a handler the program installs.
#[cfg(unix)]
static ACTION: nabir_common::sys::Lock = nabir_common::sys::Lock::new();

/// The signals whose default action ends the process quietly.
#[cfg(unix)]
const ENDS: [libc::c_int; 3] = [libc::SIGHUP, libc::SIGINT, libc::SIGTERM];

/// Flush stdout, then die of `sig` as if it had never been caught, so
/// the exit status still says which signal it was.
#[cfg(unix)]
extern "C" fn on_end(sig: libc::c_int) {
    crate::stdio::flush_in_signal();
    crate::term::restore_in_signal();
    // SAFETY: async-signal-safe calls on locals.
    unsafe {
        let mut sa: libc::sigaction = core::mem::zeroed();
        sa.sa_sigaction = libc::SIG_DFL;
        libc::sigemptyset(&raw mut sa.sa_mask);
        libc::sigaction(sig, &raw const sa, ptr::null_mut());
        let mut set: libc::sigset_t = core::mem::zeroed();
        libc::sigemptyset(&raw mut set);
        libc::sigaddset(&raw mut set, sig);
        libc::pthread_sigmask(libc::SIG_UNBLOCK, &raw const set, ptr::null_mut());
        libc::raise(sig);
        libc::_exit(128 + sig);
    }
}

/// Flush stdout when `SIGHUP`, `SIGINT` or `SIGTERM` ends the process.
/// Only a signal still at its default action gets the handler: one the
/// program ignores or handles is left alone, and a later
/// `nabi_os_signal_install` replaces it.
#[cfg(unix)]
pub(crate) fn flush_on_kill() {
    ACTION.lock();
    for sig in ENDS {
        // SAFETY: zeroed `sigaction`s with the fields set below are valid.
        unsafe {
            let mut old: libc::sigaction = core::mem::zeroed();
            if libc::sigaction(sig, ptr::null(), &raw mut old) < 0
                || old.sa_sigaction != libc::SIG_DFL
            {
                continue;
            }
            let mut sa: libc::sigaction = core::mem::zeroed();
            sa.sa_sigaction = on_end as *const () as libc::sighandler_t;
            libc::sigemptyset(&raw mut sa.sa_mask);
            for s in ENDS {
                libc::sigaddset(&raw mut sa.sa_mask, s);
            }
            libc::sigaction(sig, &raw const sa, ptr::null_mut());
        }
    }
    ACTION.unlock();
}

#[cfg(target_os = "wasi")]
pub(crate) const fn flush_on_kill() {}

/// Route signal `sig` to the signal pipe (`process::on_signal`). The first
/// call creates the pipe; `*read_end` gets its read end (blocking,
/// close-on-exec) on that call, -1 after. 0 or `-errno` (`EINVAL` for
/// `SIGKILL` / `SIGSTOP` / a bad number).
#[cfg(unix)]
#[unsafe(no_mangle)]
pub extern "C" fn nabi_os_signal_install(sig: i32, read_end: *mut u8) -> i32 {
    // SAFETY: the library passes a live `GcBuf<i32>` of 1 element.
    unsafe { *cell(read_end, 0) = -1 };
    if !(1..64).contains(&sig) || sig == libc::SIGKILL || sig == libc::SIGSTOP {
        return -libc::EINVAL;
    }
    if SIGNAL_PIPE.load(core::sync::atomic::Ordering::Acquire) < 0 {
        let mut p = [0i32; 2];
        // SAFETY: `p` is writable; fcntl on our own fds.
        unsafe {
            if libc::pipe(p.as_mut_ptr()) < 0 {
                return -errno();
            }
            for fd in p {
                libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC);
            }
            let fl = libc::fcntl(p[1], libc::F_GETFL);
            libc::fcntl(p[1], libc::F_SETFL, fl | libc::O_NONBLOCK);
            *cell(read_end, 0) = p[0];
        }
        SIGNAL_PIPE.store(p[1], core::sync::atomic::Ordering::Release);
    }
    // SAFETY: a zeroed `sigaction` with the fields set below is valid.
    unsafe {
        let mut sa: libc::sigaction = core::mem::zeroed();
        sa.sa_sigaction = on_signal as *const () as libc::sighandler_t;
        sa.sa_flags = libc::SA_RESTART;
        libc::sigemptyset(&raw mut sa.sa_mask);
        ACTION.lock();
        let r = libc::sigaction(sig, &raw const sa, ptr::null_mut());
        let e = errno();
        ACTION.unlock();
        if r < 0 {
            return -e;
        }
    }
    0
}

#[cfg(target_os = "wasi")]
#[unsafe(no_mangle)]
pub extern "C" fn nabi_os_signal_install(_sig: i32, read_end: *mut u8) -> i32 {
    // SAFETY: the library passes a live `GcBuf<i32>` of 1 element.
    unsafe { *cell(read_end, 0) = -1 };
    UNSUPPORTED
}

#[cfg(unix)]
#[unsafe(no_mangle)]
pub extern "C" fn nabi_os_raise(sig: i32) -> i32 {
    // SAFETY: plain libc call.
    if unsafe { libc::raise(sig) } != 0 {
        -libc::EINVAL
    } else {
        0
    }
}

#[cfg(target_os = "wasi")]
#[unsafe(no_mangle)]
pub const extern "C" fn nabi_os_raise(_sig: i32) -> i32 {
    UNSUPPORTED
}

#[cfg(unix)]
#[unsafe(no_mangle)]
pub extern "C" fn nabi_os_kill(pid: i32, sig: i32) -> i32 {
    // SAFETY: plain libc call.
    ret(unsafe { libc::kill(pid, sig) } as isize) as i32
}

#[cfg(target_os = "wasi")]
#[unsafe(no_mangle)]
pub const extern "C" fn nabi_os_kill(_pid: i32, _sig: i32) -> i32 {
    UNSUPPORTED
}

/// `pidfd_open(pid)` (Linux 5.3+): a close-on-exec fd tracking the
/// process, or `-errno`; `-ENOSYS` on other systems.
#[unsafe(no_mangle)]
#[cfg_attr(not(target_os = "linux"), allow(clippy::missing_const_for_fn))]
pub extern "C" fn nabi_os_pidfd_open(pid: i32) -> i32 {
    #[cfg(target_os = "linux")]
    {
        // SAFETY: plain syscall.
        ret(unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0) } as isize) as i32
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = pid;
        -libc::ENOSYS
    }
}

/// `pidfd_send_signal(fd, sig)`: 0 or `-errno` (`-ENOSYS` off Linux).
#[unsafe(no_mangle)]
#[cfg_attr(not(target_os = "linux"), allow(clippy::missing_const_for_fn))]
pub extern "C" fn nabi_os_pidfd_signal(fd: i32, sig: i32) -> i32 {
    #[cfg(target_os = "linux")]
    {
        // SAFETY: plain syscall; no siginfo.
        let r =
            unsafe { libc::syscall(libc::SYS_pidfd_send_signal, fd, sig, ptr::null::<u8>(), 0) };
        ret(r as isize) as i32
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (fd, sig);
        -libc::ENOSYS
    }
}

#[cfg(unix)]
#[unsafe(no_mangle)]
pub extern "C" fn nabi_os_getpid() -> u32 {
    // SAFETY: plain libc call.
    unsafe { libc::getpid() as u32 }
}

#[cfg(target_os = "wasi")]
#[unsafe(no_mangle)]
pub const extern "C" fn nabi_os_getpid() -> u32 {
    0
}

#[cfg(unix)]
#[unsafe(no_mangle)]
pub extern "C" fn nabi_os_getppid() -> u32 {
    // SAFETY: plain libc call.
    unsafe { libc::getppid() as u32 }
}

#[cfg(target_os = "wasi")]
#[unsafe(no_mangle)]
pub const extern "C" fn nabi_os_getppid() -> u32 {
    0
}

/// Abnormal termination (`SIGABRT`), no cleanup.
#[unsafe(no_mangle)]
pub extern "C" fn nabi_os_abort() -> ! {
    // SAFETY: never returns.
    unsafe { libc::abort() }
}
