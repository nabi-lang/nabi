//! The JS host's async calls (`std::js`): a call of a function the
//! page gave the host, or a `fetch`, runs as a JS promise; the host
//! numbers it, and the one-thread executor waits in [`nabi_web_wait`]
//! for its settlement, as other targets wait for an fd. Only a run the
//! host drives through the event loop (nabi.mjs's `run`, with JSPI) can
//! wait for a promise; elsewhere a start fails.
//!
//! The host keeps a settled call's two parts (text and bytes) until
//! [`nabi_web_drop`]; a call dropped before it settles is abandoned (a
//! fetch aborted).

use nabir_common::header::HEADER_SIZE;

#[link(wasm_import_module = "nabi")]
unsafe extern "C" {
    fn web_start(kind: i32, text: *const u8, text_len: usize, bytes: *const u8, len: usize) -> i32;
    fn web_state(id: i32) -> i32;
    fn web_part(id: i32, part: i32, buf: *mut u8, len: usize) -> usize;
    fn web_drop(id: i32);
    fn web_wait(timeout_ns: i64, out: *mut i32, max: usize) -> i32;
}

/// Start call `kind` (0: the host function named `text` on the text
/// `buf[off..off + len]`; 1: a fetch of the request head `text` with
/// that body): its id (> 0), -1 where nothing can wait for it (a
/// synchronous run, no JSPI), -2 when the host has no such function.
///
/// # Safety
/// `buf` is a live `GcBuf<u8>` with at least `off + len` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nabi_web_start(
    kind: i32,
    text: crate::NabiStr,
    buf: *const u8,
    off: usize,
    len: usize,
) -> i32 {
    // SAFETY: caller contract; the host copies both before it returns.
    unsafe { web_start(kind, text.ptr, text.len, buf.add(HEADER_SIZE + off), len) }
}

/// 0 while call `id` runs, 1 once it resolved, 2 once it failed.
#[unsafe(no_mangle)]
pub extern "C" fn nabi_web_state(id: i32) -> i32 {
    // SAFETY: a plain host call.
    unsafe { web_state(id) }
}

/// Part `part` of settled call `id` (0 its text, or the failure's
/// message; 1 its bytes) into `buf[off..off + len]`: its full length.
///
/// # Safety
/// `buf` is a live `GcBuf<u8>` with at least `off + len` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nabi_web_part(
    id: i32,
    part: i32,
    buf: *mut u8,
    off: usize,
    len: usize,
) -> isize {
    // SAFETY: caller contract.
    unsafe { web_part(id, part, buf.add(HEADER_SIZE + off), len) as isize }
}

/// Let go of call `id`: its parts, or, still running, the call.
#[unsafe(no_mangle)]
pub extern "C" fn nabi_web_drop(id: i32) {
    // SAFETY: a plain host call.
    unsafe { web_drop(id) }
}

/// The one-thread executor's wait: until a call settles or `timeout_ns`
/// passes (< 0: no limit), giving the page's event loop the thread
/// meanwhile. The ids settled since the last wait into the `i64` words
/// of `out` (at most `max`): their count. Nothing running and no limit
/// is a deadlock: nothing could ever wake the thread.
///
/// # Safety
/// `out` is a live `GcBuf<i64>` of at least `max` words.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nabi_web_wait(out: *mut u8, max: usize, timeout_ns: i64) -> i32 {
    let mut ids = [0i32; 64];
    // SAFETY: `ids` is writable for its length.
    let n = unsafe { web_wait(timeout_ns, ids.as_mut_ptr(), ids.len().min(max)) };
    if n < 0 {
        nabir_common::fatal(b"fatal error: deadlock: the only thread waits for another");
    }
    for (i, id) in ids[..n as usize].iter().enumerate() {
        let w = i64::from(*id).to_ne_bytes();
        // SAFETY: caller contract: `max` words, and `n <= max`.
        unsafe { core::ptr::copy_nonoverlapping(w.as_ptr(), out.add(HEADER_SIZE + 8 * i), 8) };
    }
    n
}
