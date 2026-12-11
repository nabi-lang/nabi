//! File system watchers behind `fs::Watcher`: `ReadDirectoryChangesW`
//! on the directory (for a file, on its directory, keeping the file's
//! events only), overlapped, so a read waits on its request and on a
//! wake event at once. A request stays in flight between reads, so
//! nothing that happens meanwhile is lost. The library reads on its
//! blocking lane (the I/O driver waits on sockets only).

use crate::os::events::{CREATED, Events, MODIFIED, OVERFLOW, REMOVED};
#[allow(clippy::wildcard_imports)]
use crate::os::windows::*;

const FILTER: DWORD = win::FILE_NOTIFY_CHANGE_FILE_NAME
    | win::FILE_NOTIFY_CHANGE_DIR_NAME
    | win::FILE_NOTIFY_CHANGE_ATTRIBUTES
    | win::FILE_NOTIFY_CHANGE_SIZE
    | win::FILE_NOTIFY_CHANGE_LAST_WRITE
    | win::FILE_NOTIFY_CHANGE_CREATION;

/// Bytes of one request's results.
const BUF: usize = 64 * 1024;

pub struct Watch {
    dir: HANDLE,
    ov: win::OVERLAPPED,
    stop: HANDLE,
    /// The request's results (`FILE_NOTIFY_INFORMATION`s, DWORD-aligned).
    buf: [u64; BUF / 8],
    subtree: bool,
    /// Watching one file: its name; other entries' events are dropped.
    only: MBuf<u16>,
    /// A request is in flight.
    armed: bool,
    events: Events,
}

impl Watch {
    /// Start the next request.
    fn arm(&mut self) -> Result<(), i32> {
        // SAFETY: `self` is pinned in its malloc block until the request
        // is done (`close` waits for it).
        let ok = unsafe {
            win::ReadDirectoryChangesW(
                self.dir,
                self.buf.as_mut_ptr().cast(),
                BUF as DWORD,
                i32::from(self.subtree),
                FILTER,
                ptr::null_mut(),
                &raw mut self.ov,
                ptr::null(),
            )
        };
        if ok == 0 {
            return Err(fail());
        }
        self.armed = true;
        Ok(())
    }

    /// The finished request's results into `events`.
    fn take(&mut self, n: usize) {
        if n == 0 {
            self.events.push(OVERFLOW, b"");
            return;
        }
        // SAFETY: the kernel wrote `n` bytes of records.
        let b: &[u8] = unsafe { core::slice::from_raw_parts(self.buf.as_ptr().cast(), n) };
        let mut i = 0;
        loop {
            if i + 12 > n {
                break;
            }
            let word = |k: usize| u32::from_le_bytes([b[k], b[k + 1], b[k + 2], b[k + 3]]);
            let (next, action, len) = (word(i), word(i + 4), word(i + 8) as usize);
            let name: MBuf<u16> = {
                let mut w = MBuf::new();
                for k in (i + 12..(i + 12 + len).min(n)).step_by(2) {
                    w.push(u16::from_le_bytes([b[k], b[k + 1]]));
                }
                w
            };
            let kind = match action {
                win::FILE_ACTION_ADDED | win::FILE_ACTION_RENAMED_NEW_NAME => CREATED,
                win::FILE_ACTION_REMOVED | win::FILE_ACTION_RENAMED_OLD_NAME => REMOVED,
                win::FILE_ACTION_MODIFIED => MODIFIED,
                _ => 0,
            };
            if kind != 0 {
                if self.only.is_empty() {
                    self.events.push(kind, narrow(name.as_slice()).as_slice());
                } else if same_name(name.as_slice(), self.only.as_slice()) {
                    self.events.push(kind, b"");
                }
            }
            if next == 0 {
                break;
            }
            i += next as usize;
        }
    }

    fn read(&mut self, buf: *mut u8, off: usize, len: usize, timeout_ms: i32) -> isize {
        if self.events.is_empty() {
            if !self.armed
                && let Err(e) = self.arm()
            {
                return e as isize;
            }
            let hs = [self.ov.hEvent, self.stop];
            let ms = if timeout_ms < 0 {
                win::INFINITE
            } else {
                timeout_ms as DWORD
            };
            // SAFETY: two live events.
            let (r, _) = native(|| unsafe { win::WaitForMultipleObjects(2, hs.as_ptr(), 0, ms) });
            if r == win::WAIT_OBJECT_0 {
                let mut n = 0;
                // SAFETY: our finished request.
                let ok =
                    unsafe { win::GetOverlappedResult(self.dir, &raw mut self.ov, &raw mut n, 0) };
                self.armed = false;
                if ok == 0 {
                    let e = errno();
                    if e != win::ERROR_NOTIFY_ENUM_DIR {
                        return -(e as isize);
                    }
                    n = 0;
                }
                self.take(n as usize);
                // Re-armed at once: changes until the next read are kept.
                if let Err(e) = self.arm() {
                    return e as isize;
                }
            }
        }
        self.events.drain(buf, off, len)
    }

    fn close(&mut self) {
        // SAFETY: our handles; the cancelled request is waited for, so the
        // kernel no longer writes to `buf`.
        unsafe {
            if self.armed {
                win::CancelIoEx(self.dir, &raw mut self.ov);
                let mut n = 0;
                win::GetOverlappedResult(self.dir, &raw mut self.ov, &raw mut n, 1);
            }
            win::CloseHandle(self.dir);
            win::CloseHandle(self.ov.hEvent);
            win::CloseHandle(self.stop);
        }
    }
}

/// Whether two file names are the same, ASCII letters in either case
/// (as NTFS compares the names most often seen).
fn same_name(a: &[u16], b: &[u16]) -> bool {
    let low = |u: u16| {
        if (u16::from(b'A')..=u16::from(b'Z')).contains(&u) {
            u + 32
        } else {
            u
        }
    };
    a.len() == b.len() && a.iter().zip(b).all(|(x, y)| low(*x) == low(*y))
}

/// Watch `path` (a directory: its entries, and with `recursive` those
/// under them; a file: the file). The watcher's handle or `-error`.
#[unsafe(no_mangle)]
pub extern "C" fn nabi_os_watch_open(path: NabiStr, recursive: i32) -> i64 {
    let mut p = match path_w(-1, path) {
        Ok(p) => p,
        Err(e) => return i64::from(e),
    };
    // SAFETY: a NUL-terminated path.
    let attrs = unsafe { win::GetFileAttributesW(p.ptr()) };
    if attrs == win::INVALID_FILE_ATTRIBUTES {
        return i64::from(fail());
    }
    let mut only = MBuf::new();
    if attrs & win::FILE_ATTRIBUTE_DIRECTORY == 0 {
        // A file: its directory, keeping the file's events.
        let w = p.as_slice();
        let cut = w
            .iter()
            .rposition(|&u| u == u16::from(b'\\') || u == u16::from(b'/'));
        let mut parent = MBuf::new();
        if let Some(i) = cut {
            only.extend(&w[i + 1..]);
            parent.extend(&w[..=i]);
        } else {
            only.extend(w);
            parent.push(u16::from(b'.'));
        }
        p = parent;
    }
    // SAFETY: a NUL-terminated path; fresh events.
    let (dir, stop, event) = unsafe {
        (
            win::CreateFileW(
                p.ptr(),
                win::FILE_LIST_DIRECTORY,
                win::FILE_SHARE_READ | win::FILE_SHARE_WRITE | win::FILE_SHARE_DELETE,
                ptr::null_mut(),
                win::OPEN_EXISTING,
                win::FILE_FLAG_BACKUP_SEMANTICS | win::FILE_FLAG_OVERLAPPED,
                0,
            ),
            win::CreateEventW(ptr::null_mut(), 1, 0, ptr::null()),
            win::CreateEventW(ptr::null_mut(), 1, 0, ptr::null()),
        )
    };
    if dir == win::INVALID_HANDLE_VALUE || stop == 0 || event == 0 {
        let e = fail();
        // SAFETY: ours (closing an invalid handle just fails).
        unsafe {
            win::CloseHandle(dir);
            win::CloseHandle(stop);
            win::CloseHandle(event);
        }
        return i64::from(e);
    }
    // SAFETY: a fresh block for the watcher, zeroed (a valid empty
    // `MBuf`, `Events` and `OVERLAPPED`) and filled before use; it does
    // not move while a request is in flight.
    unsafe {
        let w = libc::calloc(1, size_of::<Watch>()).cast::<Watch>();
        if w.is_null() {
            nabir_common::oom();
        }
        (*w).dir = dir;
        (*w).ov.hEvent = event;
        (*w).stop = stop;
        (*w).subtree = recursive != 0 && only.is_empty();
        (&raw mut (*w).only).write(only);
        if let Err(e) = (*w).arm() {
            nabi_os_watch_close(w as isize);
            return i64::from(e);
        }
        w as usize as i64
    }
}

/// Watcher `w`'s events as records (`os::events`) into `buf[off..off +
/// len]`, waiting up to `timeout_ms` (< 0: no limit) for the first: the
/// bytes written (0: none yet, or woken), or `-error`.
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

/// Make a `nabi_os_watch_read` in progress (and every later one) return.
#[unsafe(no_mangle)]
pub extern "C" fn nabi_os_watch_wake(w: isize) {
    // SAFETY: a live watcher.
    unsafe { win::SetEvent((*(w as *const Watch)).stop) };
}

/// Release watcher `w`.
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
