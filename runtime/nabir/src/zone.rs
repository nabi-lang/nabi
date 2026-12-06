//! The local time zone where neither `TZ` nor `/etc/localtime` names
//! it, and Android's packed tz database (`std::time::TimeZone`).
//!
//! `nabi_time_zone_local` reports the platform's zone as text: a tz
//! database name, then a newline and a POSIX `TZ` rule for when no
//! database has that name (Windows, the browser). Windows maps its zone
//! key to the name through CLDR's table (`names`) and writes the rule
//! from the zone's current bias and transition dates; the browser's
//! host (`nabi.mjs`) does the same from `Intl` and `Date`; Android
//! gives the name alone, from `persist.sys.timezone`.

#[cfg(any(windows, test))]
mod names;
#[cfg(any(target_os = "android", test))]
mod tzdata;
#[cfg(any(windows, test))]
mod windows;

use core::ptr;
use nabir_common::header::HEADER_SIZE;

/// A short text built on the stack.
pub(crate) struct Text {
    b: [u8; 256],
    n: usize,
}

impl Text {
    pub(crate) const fn new() -> Self {
        Self { b: [0; 256], n: 0 }
    }

    pub(crate) fn bytes(&self) -> &[u8] {
        &self.b[..self.n]
    }

    /// Append `s`; what does not fit is dropped.
    pub(crate) fn push(&mut self, s: &[u8]) {
        let k = s.len().min(self.b.len() - self.n);
        self.b[self.n..self.n + k].copy_from_slice(&s[..k]);
        self.n += k;
    }
}

impl core::fmt::Write for Text {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        self.push(s.as_bytes());
        Ok(())
    }
}

/// Copy up to `len` bytes of `src` to the `GcBuf<u8>` `buf` at `off`;
/// `src`'s full length.
pub(crate) fn put(buf: *mut u8, off: usize, len: usize, src: &[u8]) -> isize {
    // SAFETY: the library passes a live region of `len` bytes.
    let dst = unsafe { buf.add(HEADER_SIZE + off) };
    // SAFETY: as above; `src` is not in the buffer.
    unsafe { ptr::copy_nonoverlapping(src.as_ptr(), dst, src.len().min(len)) };
    src.len() as isize
}

/// The platform's local zone (`name`, or `name\nrule`) into
/// `buf[off..off + len]`: its full length, 0 when it reports none.
#[unsafe(no_mangle)]
pub extern "C" fn nabi_time_zone_local(buf: *mut u8, off: usize, len: usize) -> isize {
    let mut t = Text::new();
    local(&mut t);
    put(buf, off, len, t.bytes())
}

#[cfg(windows)]
fn local(t: &mut Text) {
    windows::local(t);
}

/// `persist.sys.timezone`, the zone the system settings chose.
#[cfg(target_os = "android")]
fn local(t: &mut Text) {
    let mut v = [0u8; 92];
    // SAFETY: `v` holds PROP_VALUE_MAX bytes, as the call needs.
    let n = unsafe {
        libc::__system_property_get(c"persist.sys.timezone".as_ptr(), v.as_mut_ptr().cast())
    };
    if n > 0 {
        t.push(&v[..(n as usize).min(v.len())]);
    }
}

/// Nothing here: the unit tests on other hosts.
#[cfg(not(any(windows, target_os = "android", target_os = "wasi")))]
const fn local(_t: &mut Text) {}

/// The browser's (or node's) zone, from the JS host.
#[cfg(all(target_os = "wasi", nabi_solo, target_env = "p1"))]
fn local(t: &mut Text) {
    #[link(wasm_import_module = "nabi")]
    unsafe extern "C" {
        fn time_zone(buf: *mut u8, len: usize) -> usize;
    }
    let mut b = [0u8; 256];
    // SAFETY: `b` is writable for its length; the host writes at most
    // that and returns the full length.
    let n = unsafe { time_zone(b.as_mut_ptr(), b.len()) };
    if n <= b.len() {
        t.push(&b[..n]);
    }
}
