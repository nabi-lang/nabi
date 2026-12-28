//! Heap profiles' other half ([`nabir_gc::profile`]): the stack, the
//! function table and the file, and `bare::gc::heap_profile`.

use crate::backtrace;
#[cfg(not(target_os = "none"))]
use core::sync::atomic::{AtomicBool, Ordering};
use nabir_common::header::HEADER_SIZE;
#[cfg(target_os = "none")]
use nabir_common::sys::libc;
use nabir_common::wtf8::MBuf;
use nabir_gc::profile::{Fill, Host};

/// The file could not be written: said once.
#[cfg(not(target_os = "none"))]
static WARNED: AtomicBool = AtomicBool::new(false);

const VAR: &core::ffi::CStr = c"NABIR_HEAP_PROFILE";

static HOST: Host = Host {
    calls: backtrace::calls,
    place: backtrace::place,
    save,
};

/// `NABIR_HEAP_PROFILE` is set, says the collector as it reads its knobs
/// (world lock held). Named by symbol: a program that never gets there
/// links none of this.
#[unsafe(no_mangle)]
pub extern "C" fn nabi_heap_profile_start() {
    nabir_gc::profile::start(&HOST);
    nabir_common::sys::atexit(finish);
}

extern "C" fn finish() {
    nabir_gc::profile::finish();
}

fn save(f: &mut Fill<'_>) {
    #[cfg(not(target_os = "none"))]
    if crate::file::save(VAR, &mut |put| {
        f(&mut |b| {
            put(b);
        });
    }) == Some(false)
        && !WARNED.swap(true, Ordering::Relaxed)
    {
        nabir_common::write_all(
            2,
            &[b"nabi: warning: cannot write the file NABIR_HEAP_PROFILE names\n"],
        );
    }
    #[cfg(target_os = "none")]
    let _ = f;
}

/// The heap as it is now, as `nabi inspect` reads it: a `malloc`ed
/// buffer ([`nabi_gc_heap_profile_free`]), its length into `len`.
///
/// # Safety
/// `len` must be a live `GcBuf<usize>` of an element.
#[unsafe(no_mangle)]
#[allow(clippy::cast_ptr_alignment)] // `GcBuf` elements start 8-aligned
pub unsafe extern "C" fn nabi_gc_heap_profile(len: *mut u8) -> usize {
    let mut buf: MBuf<u8> = MBuf::new();
    nabir_gc::profile::take(&HOST, &mut |b| {
        let n = buf.len();
        buf.reserve(n + b.len());
        // SAFETY: room for `b` after the first `n`.
        unsafe {
            core::ptr::copy_nonoverlapping(b.as_ptr(), buf.as_mut_ptr().add(n), b.len());
            buf.set_len(n + b.len());
        }
    });
    // SAFETY: caller contract.
    unsafe {
        len.add(HEADER_SIZE)
            .cast::<usize>()
            .write(buf.as_slice().len());
    }
    let at = buf.as_mut_ptr() as usize;
    core::mem::forget(buf);
    at
}

/// Free the buffer of a [`nabi_gc_heap_profile`] call.
///
/// # Safety
/// `at` must come from one, once.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nabi_gc_heap_profile_free(at: usize) {
    // SAFETY: caller contract.
    unsafe { libc::free((at as *mut u8).cast()) };
}

/// `nabir_gc::profile::name_roots`, from `--heap-profile` code at
/// startup.
#[unsafe(no_mangle)]
pub extern "C" fn nabi_gc_name_roots(list: *const [*const u8; 2], n: usize) {
    nabir_gc::profile::name_roots(list, n);
}
