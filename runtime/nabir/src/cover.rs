//! Line coverage: a `nabic test --coverage` program hands its counters
//! over on entry, and they are written to `NABI_COVERAGE_FILE` when the
//! process exits (a return from `main`, `exit`, a panic): `NABICOV1`,
//! the count as a little-endian `u64`, then each counter as one. Without
//! the variable nothing is written.

use core::sync::atomic::{AtomicPtr, AtomicUsize, Ordering};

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

#[cfg(not(target_os = "none"))]
fn write(counters: *const u64, len: usize) {
    let _ = crate::file::save(c"NABI_COVERAGE_FILE", &mut |put| {
        record(counters, len, put);
    });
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
