//! The OS layer: one module per platform family, its items re-exported
//! here.

#[cfg(target_os = "none")]
mod none;
#[cfg(any(unix, target_os = "wasi"))]
mod unix;
#[cfg(windows)]
mod windows;

#[cfg(target_os = "none")]
pub use none::*;
#[cfg(any(unix, target_os = "wasi"))]
pub use unix::*;
#[cfg(windows)]
pub use windows::*;

/// Ask for large pages behind the `len` mapped bytes at `p`, when they
/// are many: fewer first touches, and fewer misses of a page's address
/// where reads go all over them. Nothing where the OS has no such call.
///
/// # Safety
/// `p..p + len` must be mapped and the caller's.
#[allow(clippy::missing_const_for_fn)] // but where it asks
pub unsafe fn large_pages(p: *mut u8, len: usize) {
    #[cfg(all(any(target_os = "linux", target_os = "android"), not(miri)))]
    if len >= unix::LARGE_FROM {
        let skip = p.addr().wrapping_neg() & (unix::LARGE_PAGE - 1);
        let whole = (len - skip) & !(unix::LARGE_PAGE - 1);
        // SAFETY: whole pages inside the range; advice changes no byte.
        unsafe { libc::madvise(p.add(skip).cast(), whole, libc::MADV_HUGEPAGE) };
    }
    #[cfg(not(all(any(target_os = "linux", target_os = "android"), not(miri))))]
    let _ = (p, len);
}
