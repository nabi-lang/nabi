//! The queue of a file system watcher's events, shared by the POSIX and
//! Windows halves. An event crosses to the library as a record: its kind
//! (one byte), the length of its path (four bytes, little-endian), then
//! the path relative to the watched root (empty: the root itself).

use crate::os::region;
use core::ptr;
use nabir_common::wtf8::MBuf;

pub const CREATED: u8 = 1;
pub const MODIFIED: u8 = 2;
pub const REMOVED: u8 = 3;
/// Events were lost (the OS queue overflowed): rescan. kqueue has
/// no queue to overflow.
#[cfg_attr(any(target_vendor = "apple", target_os = "freebsd"), allow(dead_code))]
pub const OVERFLOW: u8 = 4;

/// Records not yet handed out, from `at` on.
#[derive(Default)]
pub struct Events {
    q: MBuf<u8>,
    at: usize,
}

impl Events {
    pub fn push(&mut self, kind: u8, rel: &[u8]) {
        self.q.push(kind);
        self.q.extend(&(rel.len() as u32).to_le_bytes());
        self.q.extend(rel);
    }

    /// `dir/name` (`name` alone when `dir` is the root).
    #[cfg_attr(windows, allow(dead_code))]
    pub fn push_in(&mut self, kind: u8, dir: &[u8], name: &[u8], sep: u8) {
        let n = if dir.is_empty() {
            name.len()
        } else {
            dir.len() + 1 + name.len()
        };
        self.q.push(kind);
        self.q.extend(&(n as u32).to_le_bytes());
        if !dir.is_empty() {
            self.q.extend(dir);
            self.q.push(sep);
        }
        self.q.extend(name);
    }

    pub const fn is_empty(&self) -> bool {
        self.at >= self.q.len()
    }

    /// Move whole records into `buf[off..off + len]`: the bytes moved.
    pub fn drain(&mut self, buf: *mut u8, off: usize, len: usize) -> isize {
        let q = self.q.as_slice();
        let mut end = self.at;
        while end + 5 <= q.len() {
            let mut n = [0u8; 4];
            n.copy_from_slice(&q[end + 1..end + 5]);
            let next = end + 5 + u32::from_le_bytes(n) as usize;
            if next - self.at > len {
                break;
            }
            end = next;
        }
        let n = end - self.at;
        // SAFETY: the library passes a live region of `len >= n` bytes.
        unsafe { ptr::copy_nonoverlapping(q[self.at..].as_ptr(), region(buf, off), n) };
        self.at = end;
        if self.at >= self.q.len() {
            self.q.truncate(0);
            self.at = 0;
        }
        n as isize
    }
}
