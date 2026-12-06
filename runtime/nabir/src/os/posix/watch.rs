//! File system watchers behind `fs::Watcher`: inotify on Linux and
//! Android, kqueue vnode events on macOS, iOS and FreeBSD. Either way
//! the watcher has one fd the I/O driver can wait on (an epoll set of
//! the inotify fd and a wake eventfd; the kqueue itself), so a waiting
//! task holds no thread. WASI has no watch API: `-ENOSYS`.
//!
//! kqueue reports a change to a directory, not which entry changed: the
//! directory is listed again and compared by name and inode. Every
//! watched file and directory holds an fd.

#[cfg(any(target_os = "linux", target_os = "android"))]
use crate::os::events::OVERFLOW;
#[cfg(unix)]
use crate::os::events::{CREATED, Events, MODIFIED, REMOVED};
#[allow(clippy::wildcard_imports)]
use crate::os::posix::*;
#[cfg(unix)]
use nabir_common::wtf8::MBuf;

/// A watcher in `malloc`ed memory: its address is the library's handle.
#[cfg(unix)]
fn boxed<T>(v: T) -> i64 {
    // SAFETY: a fresh block of the right size, written before use.
    unsafe {
        let p = libc::malloc(size_of::<T>()).cast::<T>();
        if p.is_null() {
            nabir_common::oom();
        }
        p.write(v);
        p as usize as i64
    }
}

/// `a/b` (`b` alone when `a` is empty) into a fresh buffer.
#[cfg(unix)]
fn joined(a: &[u8], b: &[u8]) -> MBuf<u8> {
    let mut out = MBuf::new();
    out.extend(a);
    if !a.is_empty() && !b.is_empty() {
        out.push(b'/');
    }
    out.extend(b);
    out
}

/// `p` with a NUL after it.
#[cfg(unix)]
fn c_path(p: &[u8]) -> MBuf<u8> {
    let mut out = MBuf::new();
    out.extend(if p.is_empty() { b"." } else { p });
    out.push(0);
    out
}

/// The names in directory `path` (NUL-terminated), each with whether it
/// is a directory and its inode; `Err(errno)`.
#[cfg(unix)]
fn list(path: &[u8], mut each: impl FnMut(&[u8], bool, u64)) -> Result<(), i32> {
    // SAFETY: a NUL-terminated path; the stream is closed below.
    let d = unsafe { libc::opendir(path.as_ptr().cast()) };
    if d.is_null() {
        return Err(errno());
    }
    loop {
        // SAFETY: a live stream.
        let ent = unsafe { libc::readdir(d) };
        if ent.is_null() {
            break;
        }
        // SAFETY: `d_name` is NUL-terminated.
        let name = unsafe { core::ffi::CStr::from_ptr((*ent).d_name.as_ptr()) };
        let b = name.to_bytes();
        if b == b"." || b == b".." {
            continue;
        }
        // SAFETY: zeroed `stat` is a valid out-buffer; a live stream's fd.
        let mut st: libc::stat = unsafe { core::mem::zeroed() };
        // SAFETY: as above.
        let ok = unsafe {
            libc::fstatat(
                libc::dirfd(d),
                name.as_ptr(),
                &raw mut st,
                libc::AT_SYMLINK_NOFOLLOW,
            )
        } == 0;
        if ok {
            #[allow(clippy::unnecessary_cast)]
            let dir = st.st_mode & libc::S_IFMT == libc::S_IFDIR;
            #[allow(clippy::unnecessary_cast)]
            each(b, dir, st.st_ino as u64);
        }
    }
    // SAFETY: ours.
    unsafe { libc::closedir(d) };
    Ok(())
}

#[cfg(any(target_os = "linux", target_os = "android"))]
const MASK: u32 = libc::IN_CREATE
    | libc::IN_DELETE
    | libc::IN_MODIFY
    | libc::IN_ATTRIB
    | libc::IN_MOVED_FROM
    | libc::IN_MOVED_TO
    | libc::IN_DELETE_SELF
    | libc::IN_MOVE_SELF;

/// An inotify watcher: one watch per directory when recursive.
#[cfg(any(target_os = "linux", target_os = "android"))]
pub struct Watch {
    ino: i32,
    ep: i32,
    ev: i32,
    root: MBuf<u8>,
    root_file: bool,
    recursive: bool,
    /// `(wd, start, len)`: a watch and its directory's path relative to
    /// the root, in `names`.
    wds: MBuf<(i32, usize, usize)>,
    names: MBuf<u8>,
    events: Events,
}

#[cfg(any(target_os = "linux", target_os = "android"))]
impl Watch {
    fn new(root: &[u8], recursive: bool) -> Result<Self, i32> {
        // SAFETY: plain libc calls; every fd is closed on failure.
        unsafe {
            let ino = libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC);
            if ino < 0 {
                return Err(errno());
            }
            let ev = libc::eventfd(0, libc::EFD_NONBLOCK | libc::EFD_CLOEXEC);
            let ep = libc::epoll_create1(libc::EPOLL_CLOEXEC);
            let mut ok = ev >= 0 && ep >= 0;
            for fd in [ino, ev] {
                let mut e = libc::epoll_event {
                    events: libc::EPOLLIN as u32,
                    u64: fd as u64,
                };
                ok = ok && libc::epoll_ctl(ep, libc::EPOLL_CTL_ADD, fd, &raw mut e) == 0;
            }
            let mut w = Self {
                ino,
                ep,
                ev,
                root: MBuf::new(),
                root_file: false,
                recursive,
                wds: MBuf::new(),
                names: MBuf::new(),
                events: Events::default(),
            };
            w.root.extend(root);
            if !ok {
                let e = errno();
                w.close();
                return Err(e);
            }
            if let Err(e) = w.add(b"") {
                w.close();
                return Err(e);
            }
            let mut st: libc::stat = core::mem::zeroed();
            let p = c_path(root);
            if libc::stat(p.as_slice().as_ptr().cast(), &raw mut st) == 0
                && st.st_mode & libc::S_IFMT != libc::S_IFDIR
            {
                w.root_file = true;
            } else if recursive {
                w.scan(b"", false);
            }
            Ok(w)
        }
    }

    /// Watch the directory `rel` under the root.
    fn add(&mut self, rel: &[u8]) -> Result<(), i32> {
        let p = c_path(joined(self.root.as_slice(), rel).as_slice());
        let flags = if rel.is_empty() {
            MASK
        } else {
            MASK | libc::IN_ONLYDIR | libc::IN_DONT_FOLLOW
        };
        // SAFETY: a NUL-terminated path.
        let wd = unsafe { libc::inotify_add_watch(self.ino, p.as_slice().as_ptr().cast(), flags) };
        if wd < 0 {
            return Err(errno());
        }
        let start = self.names.len();
        self.names.extend(rel);
        if let Some(e) = self.wds.as_mut_slice().iter_mut().find(|e| e.0 == wd) {
            *e = (wd, start, rel.len());
        } else {
            self.wds.push((wd, start, rel.len()));
        }
        Ok(())
    }

    /// Watch the directories under `rel`; `report`: each entry as created
    /// (a directory that appeared with entries already in it).
    fn scan(&mut self, rel: &[u8], report: bool) {
        let mut found: MBuf<u8> = MBuf::new();
        let mut dirs: MBuf<(usize, usize)> = MBuf::new();
        let p = c_path(joined(self.root.as_slice(), rel).as_slice());
        let _ = list(p.as_slice(), |name, dir, _| {
            let at = found.len();
            found.extend(name);
            if dir {
                dirs.push((at, name.len()));
            }
            if report {
                self.events.push_in(CREATED, rel, name, b'/');
            }
        });
        for &(at, n) in dirs.as_slice() {
            let child = joined(rel, &found.as_slice()[at..at + n]);
            if self.recursive && self.add(child.as_slice()).is_ok() {
                self.scan(child.as_slice(), report);
            }
        }
    }

    /// The directory `wd` watches, relative to the root.
    fn dir_of(&self, wd: i32) -> Option<MBuf<u8>> {
        let &(_, at, n) = self.wds.as_slice().iter().find(|e| e.0 == wd)?;
        let mut out = MBuf::new();
        out.extend(&self.names.as_slice()[at..at + n]);
        Some(out)
    }

    /// Stop watching `rel` and every directory under it (moved away).
    fn forget(&mut self, rel: &[u8]) {
        let names = self.names.as_slice();
        for &(wd, at, n) in self.wds.as_slice() {
            let d = &names[at..at + n];
            if d == rel || (d.starts_with(rel) && d.get(rel.len()) == Some(&b'/')) {
                // SAFETY: plain libc call; IN_IGNORED drops the entry.
                unsafe { libc::inotify_rm_watch(self.ino, wd as _) };
            }
        }
    }

    /// Read what inotify has into `events`.
    fn pump(&mut self) -> Result<(), i32> {
        let mut buf = [0u64; 2048];
        loop {
            // SAFETY: `buf` is writable for its size.
            let n = unsafe { libc::read(self.ino, buf.as_mut_ptr().cast(), size_of_val(&buf)) };
            if n < 0 {
                let e = errno();
                return if e == libc::EAGAIN || e == libc::EINTR {
                    Ok(())
                } else {
                    Err(e)
                };
            }
            let bytes = buf.as_ptr().cast::<u8>();
            let head = size_of::<libc::inotify_event>();
            let mut i = 0;
            while i + head <= n as usize {
                // SAFETY: the kernel wrote a whole event at `i`.
                let ev = unsafe { bytes.add(i).cast::<libc::inotify_event>().read_unaligned() };
                // SAFETY: its name follows, `ev.len` bytes NUL-padded.
                let raw =
                    unsafe { core::slice::from_raw_parts(bytes.add(i + head), ev.len as usize) };
                let name = until_nul(raw);
                i += head + ev.len as usize;
                self.one(ev.wd, ev.mask, name);
            }
        }
    }

    fn one(&mut self, wd: i32, mask: u32, name: &[u8]) {
        if mask & libc::IN_Q_OVERFLOW != 0 {
            self.events.push(OVERFLOW, b"");
            return;
        }
        if mask & libc::IN_IGNORED != 0 {
            let mut keep: MBuf<(i32, usize, usize)> = MBuf::new();
            for e in self.wds.as_slice() {
                if e.0 != wd {
                    keep.push(*e);
                }
            }
            self.wds = keep;
            return;
        }
        let Some(dir) = self.dir_of(wd) else {
            return;
        };
        let dir = dir.as_slice();
        if name.is_empty() {
            if !dir.is_empty() {
                return;
            }
            if mask & (libc::IN_DELETE_SELF | libc::IN_MOVE_SELF) != 0 {
                self.events.push(REMOVED, b"");
            } else if self.root_file && mask & (libc::IN_MODIFY | libc::IN_ATTRIB) != 0 {
                self.events.push(MODIFIED, b"");
            }
            return;
        }
        let is_dir = mask & libc::IN_ISDIR != 0;
        if mask & (libc::IN_CREATE | libc::IN_MOVED_TO) != 0 {
            self.events.push_in(CREATED, dir, name, b'/');
            if is_dir && self.recursive {
                let child = joined(dir, name);
                if self.add(child.as_slice()).is_ok() {
                    self.scan(child.as_slice(), true);
                }
            }
        } else if mask & (libc::IN_DELETE | libc::IN_MOVED_FROM) != 0 {
            self.events.push_in(REMOVED, dir, name, b'/');
            if is_dir && mask & libc::IN_MOVED_FROM != 0 {
                self.forget(joined(dir, name).as_slice());
            }
        } else if mask & (libc::IN_MODIFY | libc::IN_ATTRIB) != 0 {
            self.events.push_in(MODIFIED, dir, name, b'/');
        }
    }

    fn read(&mut self, buf: *mut u8, off: usize, len: usize, timeout_ms: i32) -> isize {
        if self.events.is_empty() {
            if let Err(e) = self.pump() {
                return -(e as isize);
            }
        }
        if self.events.is_empty() && timeout_ms != 0 {
            let mut p = libc::pollfd {
                fd: self.ep,
                events: libc::POLLIN,
                revents: 0,
            };
            // SAFETY: one valid pollfd.
            native(|| unsafe { libc::poll(&raw mut p, 1, timeout_ms) });
            if let Err(e) = self.pump() {
                return -(e as isize);
            }
        }
        self.events.drain(buf, off, len)
    }

    const fn fd(&self) -> i32 {
        self.ep
    }

    fn wake(&self) {
        let one = 1u64;
        // SAFETY: an 8-byte write to our eventfd.
        unsafe { libc::write(self.ev, (&raw const one).cast(), 8) };
    }

    fn close(&self) {
        for fd in [self.ino, self.ep, self.ev] {
            if fd >= 0 {
                // SAFETY: ours.
                unsafe { libc::close(fd) };
            }
        }
    }
}

/// A watched file or directory (kqueue).
#[cfg(any(target_vendor = "apple", target_os = "freebsd"))]
#[derive(Clone, Copy)]
struct Node {
    /// Its vnode fd, -1 when not watched.
    fd: i32,
    /// Index of its directory; `usize::MAX` for the root.
    parent: usize,
    /// Its name in `names`.
    at: usize,
    n: usize,
    ino: u64,
    dir: bool,
    alive: bool,
    seen: bool,
}

#[cfg(any(target_vendor = "apple", target_os = "freebsd"))]
const VNODE: u32 = libc::NOTE_WRITE
    | libc::NOTE_EXTEND
    | libc::NOTE_ATTRIB
    | libc::NOTE_DELETE
    | libc::NOTE_RENAME
    | libc::NOTE_REVOKE;

/// The `EVFILT_USER` ident `wake` triggers.
#[cfg(any(target_vendor = "apple", target_os = "freebsd"))]
const WAKE: usize = 1;

/// A kqueue watcher: a vnode watch per file and directory.
#[cfg(any(target_vendor = "apple", target_os = "freebsd"))]
pub struct Watch {
    kq: i32,
    root: MBuf<u8>,
    recursive: bool,
    nodes: MBuf<Node>,
    names: MBuf<u8>,
    events: Events,
}

#[cfg(any(target_vendor = "apple", target_os = "freebsd"))]
impl Watch {
    fn new(root: &[u8], recursive: bool) -> Result<Self, i32> {
        // SAFETY: plain libc calls; a valid change.
        let kq = unsafe {
            let kq = libc::kqueue();
            if kq < 0 {
                return Err(errno());
            }
            libc::fcntl(kq, libc::F_SETFD, libc::FD_CLOEXEC);
            let mut k: libc::kevent = core::mem::zeroed();
            k.ident = WAKE;
            k.filter = libc::EVFILT_USER;
            k.flags = libc::EV_ADD | libc::EV_CLEAR;
            libc::kevent(kq, &raw const k, 1, ptr::null_mut(), 0, ptr::null());
            kq
        };
        let mut w = Self {
            kq,
            root: MBuf::new(),
            recursive,
            nodes: MBuf::new(),
            names: MBuf::new(),
            events: Events::default(),
        };
        w.root.extend(root);
        let p = c_path(root);
        // SAFETY: zeroed `stat` is a valid out-buffer; a NUL-terminated path.
        let mut st: libc::stat = unsafe { core::mem::zeroed() };
        // SAFETY: as above.
        if unsafe { libc::stat(p.as_slice().as_ptr().cast(), &raw mut st) } < 0 {
            let e = errno();
            w.close();
            return Err(e);
        }
        #[allow(clippy::unnecessary_cast)]
        let dir = st.st_mode & libc::S_IFMT == libc::S_IFDIR;
        #[allow(clippy::unnecessary_cast)]
        w.nodes.push(Node {
            fd: -1,
            parent: usize::MAX,
            at: 0,
            n: 0,
            ino: st.st_ino as u64,
            dir,
            alive: true,
            seen: false,
        });
        if let Err(e) = w.watch(0) {
            w.close();
            return Err(e);
        }
        if dir {
            w.scan(0, false);
        }
        Ok(w)
    }

    /// Node `i`'s path relative to the root.
    fn rel(&self, i: usize) -> MBuf<u8> {
        let nodes = self.nodes.as_slice();
        let names = self.names.as_slice();
        let mut chain: MBuf<usize> = MBuf::new();
        let mut j = i;
        while nodes[j].parent != usize::MAX {
            chain.push(j);
            j = nodes[j].parent;
        }
        let mut out = MBuf::new();
        for &k in chain.as_slice().iter().rev() {
            if !out.is_empty() {
                out.push(b'/');
            }
            out.extend(&names[nodes[k].at..nodes[k].at + nodes[k].n]);
        }
        out
    }

    /// Open node `i` and watch its vnode.
    fn watch(&mut self, i: usize) -> Result<(), i32> {
        let p = c_path(joined(self.root.as_slice(), self.rel(i).as_slice()).as_slice());
        #[cfg(target_vendor = "apple")]
        let how = libc::O_EVTONLY | libc::O_CLOEXEC | libc::O_NONBLOCK;
        #[cfg(not(target_vendor = "apple"))]
        let how = libc::O_RDONLY | libc::O_CLOEXEC | libc::O_NONBLOCK;
        // SAFETY: a NUL-terminated path; the fd is ours.
        let fd = unsafe { libc::open(p.as_slice().as_ptr().cast(), how) };
        if fd < 0 {
            return Err(errno());
        }
        // SAFETY: zeroed kevent, filled below; one valid change.
        let r = unsafe {
            let mut k: libc::kevent = core::mem::zeroed();
            k.ident = fd as usize;
            k.filter = libc::EVFILT_VNODE;
            k.flags = libc::EV_ADD | libc::EV_CLEAR;
            k.fflags = VNODE;
            k.udata = i as _;
            libc::kevent(self.kq, &raw const k, 1, ptr::null_mut(), 0, ptr::null())
        };
        if r < 0 {
            let e = errno();
            // SAFETY: ours.
            unsafe { libc::close(fd) };
            return Err(e);
        }
        self.nodes.as_mut_slice()[i].fd = fd;
        Ok(())
    }

    /// Close node `i`'s fd and those under it; `alive`: whether they
    /// stay listed.
    fn drop_tree(&mut self, i: usize) {
        let n = self.nodes.len();
        for j in 0..n {
            let mut k = j;
            let under = loop {
                if k == i {
                    break true;
                }
                k = self.nodes.as_slice()[k].parent;
                if k == usize::MAX {
                    break false;
                }
            };
            if under {
                let node = &mut self.nodes.as_mut_slice()[j];
                if node.fd >= 0 {
                    // SAFETY: ours; closing removes its kevents.
                    unsafe { libc::close(node.fd) };
                    node.fd = -1;
                }
                node.alive = false;
            }
        }
    }

    /// List directory node `d` again: entries that appeared are created,
    /// those gone removed, a name now on another inode modified
    /// (replaced). `report`: push those events.
    fn scan(&mut self, d: usize, report: bool) {
        let rel = self.rel(d);
        let p = c_path(joined(self.root.as_slice(), rel.as_slice()).as_slice());
        for node in self.nodes.as_mut_slice() {
            if node.parent == d {
                node.seen = false;
            }
        }
        let mut found: MBuf<u8> = MBuf::new();
        let mut entries: MBuf<(usize, usize, bool, u64)> = MBuf::new();
        if list(p.as_slice(), |name, dir, ino| {
            entries.push((found.len(), name.len(), dir, ino));
            found.extend(name);
        })
        .is_err()
        {
            return;
        }
        for &(at, n, dir, ino) in entries.as_slice() {
            let name = &found.as_slice()[at..at + n];
            let names = self.names.as_slice();
            let old = self
                .nodes
                .as_slice()
                .iter()
                .position(|c| c.alive && c.parent == d && &names[c.at..c.at + c.n] == name);
            let i = match old {
                Some(i) if self.nodes.as_slice()[i].ino == ino => {
                    self.nodes.as_mut_slice()[i].seen = true;
                    continue;
                }
                Some(i) => {
                    self.drop_tree(i);
                    if report {
                        self.events.push_in(MODIFIED, rel.as_slice(), name, b'/');
                    }
                    let c = &mut self.nodes.as_mut_slice()[i];
                    c.alive = true;
                    c.ino = ino;
                    c.dir = dir;
                    i
                }
                None => {
                    if report {
                        self.events.push_in(CREATED, rel.as_slice(), name, b'/');
                    }
                    let start = self.names.len();
                    self.names.extend(name);
                    self.nodes.push(Node {
                        fd: -1,
                        parent: d,
                        at: start,
                        n,
                        ino,
                        dir,
                        alive: true,
                        seen: false,
                    });
                    self.nodes.len() - 1
                }
            };
            self.nodes.as_mut_slice()[i].seen = true;
            if !dir || self.recursive {
                // Out of fds or gone already: listed, not watched.
                let _ = self.watch(i);
            }
            if dir && self.recursive {
                self.scan(i, report);
            }
        }
        for c in 0..self.nodes.len() {
            let node = self.nodes.as_slice()[c];
            if node.alive && node.parent == d && !node.seen {
                if report {
                    let at = node.at;
                    let name = &self.names.as_slice()[at..at + node.n];
                    let mut gone = MBuf::new();
                    gone.extend(name);
                    self.events
                        .push_in(REMOVED, rel.as_slice(), gone.as_slice(), b'/');
                }
                self.drop_tree(c);
            }
        }
    }

    fn one(&mut self, i: usize, fflags: u32) {
        let Some(&node) = self.nodes.as_slice().get(i) else {
            return;
        };
        if !node.alive {
            return;
        }
        if fflags & (libc::NOTE_DELETE | libc::NOTE_RENAME | libc::NOTE_REVOKE) != 0 {
            if i == 0 {
                self.events.push(REMOVED, b"");
                self.drop_tree(0);
                return;
            }
            // The directory's listing tells removed from replaced.
            let p = node.parent;
            self.scan(p, true);
            return;
        }
        if node.dir {
            if fflags & libc::NOTE_WRITE != 0 {
                self.scan(i, true);
            }
        } else if fflags & (libc::NOTE_WRITE | libc::NOTE_EXTEND | libc::NOTE_ATTRIB) != 0 {
            let rel = self.rel(i);
            self.events.push(MODIFIED, rel.as_slice());
        }
    }

    fn read(&mut self, buf: *mut u8, off: usize, len: usize, timeout_ms: i32) -> isize {
        const N: usize = 64;
        let mut wait = timeout_ms;
        while self.events.is_empty() {
            // SAFETY: zeroed kevents are a valid out-buffer.
            let mut evs: [libc::kevent; N] = unsafe { core::mem::zeroed() };
            let ts = libc::timespec {
                tv_sec: (wait.max(0) / 1000) as libc::time_t,
                tv_nsec: ((wait.max(0) % 1000) * 1_000_000) as libc::c_long,
            };
            let tp = if wait < 0 { ptr::null() } else { &raw const ts };
            // SAFETY: a valid buffer; no changes.
            let (r, e) = native(|| unsafe {
                libc::kevent(
                    self.kq,
                    ptr::null(),
                    0,
                    evs.as_mut_ptr(),
                    N as libc::c_int,
                    tp,
                )
            });
            if r < 0 {
                return if e == libc::EINTR { 0 } else { -(e as isize) };
            }
            for ev in &evs[..r as usize] {
                if ev.filter == libc::EVFILT_VNODE {
                    self.one(ev.udata as usize, ev.fflags);
                }
            }
            if (r as usize) < N {
                if wait == 0 || r == 0 {
                    break;
                }
                // Something came: take what is there, then return.
                wait = 0;
            }
        }
        self.events.drain(buf, off, len)
    }

    const fn fd(&self) -> i32 {
        self.kq
    }

    fn wake(&self) {
        // SAFETY: zeroed kevent, filled below; one valid change.
        unsafe {
            let mut k: libc::kevent = core::mem::zeroed();
            k.ident = WAKE;
            k.filter = libc::EVFILT_USER;
            k.fflags = libc::NOTE_TRIGGER;
            libc::kevent(self.kq, &raw const k, 1, ptr::null_mut(), 0, ptr::null());
        }
    }

    fn close(&self) {
        for node in self.nodes.as_slice() {
            if node.fd >= 0 {
                // SAFETY: ours.
                unsafe { libc::close(node.fd) };
            }
        }
        // SAFETY: ours.
        unsafe { libc::close(self.kq) };
    }
}

/// Watch `path` (a directory: its entries, and with `recursive` those of
/// every directory under it; a file: the file). The watcher's handle
/// or `-errno`.
#[cfg(unix)]
#[unsafe(no_mangle)]
pub extern "C" fn nabi_os_watch_open(path: NabiStr, recursive: i32) -> i64 {
    let (w, _) = native(|| Watch::new(path.bytes(), recursive != 0));
    match w {
        Ok(w) => boxed(w),
        Err(e) => -i64::from(e),
    }
}

/// The fd that turns readable when watcher `w` has events (or was woken).
#[cfg(unix)]
#[unsafe(no_mangle)]
pub const extern "C" fn nabi_os_watch_fd(w: isize) -> i32 {
    // SAFETY: a live watcher from `nabi_os_watch_open`.
    unsafe { (*(w as *const Watch)).fd() }
}

/// Watcher `w`'s events as records (`os::events`) into `buf[off..off +
/// len]`, waiting up to `timeout_ms` (< 0: no limit) for the first: the
/// bytes written (0: none yet, or woken), or `-errno`.
#[cfg(unix)]
#[unsafe(no_mangle)]
pub extern "C" fn nabi_os_watch_read(
    w: isize,
    buf: *mut u8,
    off: usize,
    len: usize,
    timeout_ms: i32,
) -> isize {
    // SAFETY: a live watcher, used by one call at a time.
    unsafe { (*(w as *mut Watch)).read(buf, off, len, timeout_ms) }
}

/// Make a `nabi_os_watch_read` in progress return, and the fd readable.
#[cfg(unix)]
#[unsafe(no_mangle)]
pub extern "C" fn nabi_os_watch_wake(w: isize) {
    // SAFETY: a live watcher.
    unsafe { (*(w as *const Watch)).wake() };
}

/// Release watcher `w`.
#[cfg(unix)]
#[unsafe(no_mangle)]
pub extern "C" fn nabi_os_watch_close(w: isize) {
    let p = w as *mut Watch;
    // SAFETY: a live watcher, released once.
    unsafe {
        (*p).close();
        ptr::drop_in_place(p);
        libc::free(p.cast());
    }
}

#[cfg(target_os = "wasi")]
#[unsafe(no_mangle)]
pub const extern "C" fn nabi_os_watch_open(_path: NabiStr, _recursive: i32) -> i64 {
    UNSUPPORTED as i64
}

#[cfg(target_os = "wasi")]
#[unsafe(no_mangle)]
pub const extern "C" fn nabi_os_watch_fd(_w: isize) -> i32 {
    UNSUPPORTED
}

#[cfg(target_os = "wasi")]
#[unsafe(no_mangle)]
pub const extern "C" fn nabi_os_watch_read(
    _w: isize,
    _buf: *mut u8,
    _off: usize,
    _len: usize,
    _timeout_ms: i32,
) -> isize {
    UNSUPPORTED as isize
}

#[cfg(target_os = "wasi")]
#[unsafe(no_mangle)]
pub const extern "C" fn nabi_os_watch_wake(_w: isize) {}

#[cfg(target_os = "wasi")]
#[unsafe(no_mangle)]
pub const extern "C" fn nabi_os_watch_close(_w: isize) {}
