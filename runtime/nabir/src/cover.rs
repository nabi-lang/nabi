//! Line coverage: a `nabic test --coverage` program hands its counters
//! over on entry, and they are written to `NABI_COVERAGE_FILE` when the
//! process exits (a return from `main`, `exit`, a panic): `NABICOV1`,
//! the count as a little-endian `u64`, then each counter as one. Without
//! the variable nothing is written.

use core::sync::atomic::{AtomicPtr, AtomicUsize, Ordering};
#[cfg(windows)]
use nabir_common::{sys::fill_wide, win};

static COUNTERS: AtomicPtr<u64> = AtomicPtr::new(core::ptr::null_mut());
static LEN: AtomicUsize = AtomicUsize::new(0);

/// Keep `counters` (`len` of them) to write at exit; the first call wins.
#[unsafe(no_mangle)]
pub extern "C" fn nabi_cov_register(counters: *mut u64, len: usize) {
    if counters.is_null()
        || COUNTERS
            .compare_exchange(
                core::ptr::null_mut(),
                counters,
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .is_err()
    {
        return;
    }
    LEN.store(len, Ordering::Release);
    #[cfg(not(target_os = "none"))]
    nabir_common::sys::atexit(dump);
}

/// The record `dump` writes, a piece at a time into `put`.
#[cfg_attr(target_os = "none", allow(dead_code))]
fn record(counters: *const u64, len: usize, put: &mut dyn FnMut(&[u8]) -> bool) -> bool {
    let mut buf = [0u8; 4096];
    buf[..8].copy_from_slice(b"NABICOV1");
    buf[8..16].copy_from_slice(&(len as u64).to_le_bytes());
    let mut n = 16;
    for i in 0..len {
        if n == buf.len() {
            if !put(&buf) {
                return false;
            }
            n = 0;
        }
        // SAFETY: `nabi_cov_register`'s caller hands `len` live counters.
        let v = unsafe { core::ptr::read_volatile(counters.add(i)) };
        buf[n..n + 8].copy_from_slice(&v.to_le_bytes());
        n += 8;
    }
    put(&buf[..n])
}

#[cfg(not(target_os = "none"))]
extern "C" fn dump() {
    let counters = COUNTERS.load(Ordering::Acquire);
    let len = LEN.load(Ordering::Acquire);
    if !counters.is_null() {
        write(counters, len);
    }
}

#[cfg(any(unix, target_os = "wasi"))]
fn write(counters: *const u64, len: usize) {
    // SAFETY: a NUL-terminated name.
    let path = unsafe { libc::getenv(c"NABI_COVERAGE_FILE".as_ptr()) };
    // SAFETY: `getenv`'s result is NUL-terminated when not null.
    if path.is_null() || unsafe { *path } == 0 {
        return;
    }
    let flags = libc::O_WRONLY | libc::O_CREAT | libc::O_TRUNC | libc::O_CLOEXEC;
    // SAFETY: a C string path.
    let fd = unsafe { libc::open(path, flags, 0o644 as libc::c_uint) };
    if fd < 0 {
        return;
    }
    let mut put = |mut b: &[u8]| {
        while !b.is_empty() {
            // SAFETY: `b` is readable for its length.
            let r = unsafe { libc::write(fd, b.as_ptr().cast(), b.len()) };
            if r <= 0 {
                return false;
            }
            b = &b[r as usize..];
        }
        true
    };
    record(counters, len, &mut put);
    // SAFETY: ours.
    unsafe { libc::close(fd) };
}

#[cfg(windows)]
fn write(counters: *const u64, len: usize) {
    let name: [u16; 19] = {
        let mut w = [0u16; 19];
        for (d, s) in w.iter_mut().zip(b"NABI_COVERAGE_FILE\0") {
            *d = u16::from(*s);
        }
        w
    };
    // SAFETY: `b` is writable for `n` units; `name` is NUL-terminated.
    let Ok(mut path) =
        fill_wide(|b, n| unsafe { win::GetEnvironmentVariableW(name.as_ptr(), b, n) })
    else {
        return;
    };
    if path.as_slice().is_empty() {
        return;
    }
    // SAFETY: a NUL-terminated path; no security attributes or template.
    let h = unsafe {
        win::CreateFileW(
            path.ptr(),
            win::GENERIC_WRITE,
            0,
            core::ptr::null_mut(),
            win::CREATE_ALWAYS,
            win::FILE_ATTRIBUTE_NORMAL,
            0,
        )
    };
    if h == win::INVALID_HANDLE_VALUE {
        return;
    }
    let mut put = |mut b: &[u8]| {
        while !b.is_empty() {
            let mut n: win::DWORD = 0;
            let len = b.len().min(1 << 30) as win::DWORD;
            // SAFETY: `b` is readable for `len` bytes; `n` is an out-value.
            let ok = unsafe {
                win::WriteFile(h, b.as_ptr().cast(), len, &raw mut n, core::ptr::null_mut())
            };
            if ok == 0 || n == 0 {
                return false;
            }
            b = &b[n as usize..];
        }
        true
    };
    record(counters, len, &mut put);
    // SAFETY: ours.
    unsafe { win::CloseHandle(h) };
}

#[cfg(test)]
mod tests {
    use super::record;

    #[test]
    fn record_layout() {
        let counters = [3u64, 0, 1 << 40];
        let mut out = Vec::new();
        assert!(record(counters.as_ptr(), counters.len(), &mut |b| {
            out.extend_from_slice(b);
            true
        }));
        assert_eq!(&out[..8], b"NABICOV1");
        assert_eq!(out[8..16], 3u64.to_le_bytes());
        assert_eq!(out[16..24], 3u64.to_le_bytes());
        assert_eq!(out[32..40], (1u64 << 40).to_le_bytes());
        assert_eq!(out.len(), 40);
    }

    /// Past one buffer: every counter still comes out, in order.
    #[test]
    fn record_chunks() {
        let counters: Vec<u64> = (0..2000).collect();
        let mut out = Vec::new();
        record(counters.as_ptr(), counters.len(), &mut |b| {
            out.extend_from_slice(b);
            true
        });
        assert_eq!(out.len(), 16 + 2000 * 8);
        let last = &out[out.len() - 8..];
        assert_eq!(last, 1999u64.to_le_bytes());
    }
}
