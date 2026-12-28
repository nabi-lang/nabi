//! Files the runtime writes for the tools: where an environment
//! variable says (line counters, heap profiles).

#[cfg(windows)]
use nabir_common::{sys::fill_wide, win};

/// `.part<pid>` and a NUL.
fn suffix() -> [u8; 16] {
    #[cfg(unix)]
    // SAFETY: a plain query.
    let mut pid = unsafe { libc::getpid() } as u32;
    #[cfg(windows)]
    // SAFETY: as above.
    let mut pid = unsafe { win::GetCurrentProcessId() };
    #[cfg(target_os = "wasi")]
    let mut pid = 0u32;
    let mut s = *b".part0000000000\0";
    for d in s[5..15].iter_mut().rev() {
        *d = b'0' + (pid % 10) as u8;
        pid /= 10;
    }
    s
}

/// Takes the file's bytes in order; whether they were written.
pub(crate) type Put<'a> = dyn FnMut(&[u8]) -> bool + 'a;
/// Writes the file into what it is given.
pub(crate) type Fill<'a> = dyn FnMut(&mut Put<'_>) + 'a;

/// Whether `f` wrote the file that the variable `name` names. It is
/// written beside its place (`<file>.part<pid>`: a child process may have
/// the same variable) and moved there whole, so a reader never sees half
/// of one. `None`: the variable is unset or empty.
#[cfg(any(unix, target_os = "wasi"))]
pub(crate) fn save(name: &core::ffi::CStr, f: &mut Fill<'_>) -> Option<bool> {
    // SAFETY: a NUL-terminated name.
    let path = unsafe { libc::getenv(name.as_ptr()) };
    // SAFETY: `getenv`'s result is NUL-terminated when not null.
    if path.is_null() || unsafe { *path } == 0 {
        return None;
    }
    // SAFETY: as above.
    let len = unsafe { libc::strlen(path) };
    let end = suffix();
    let mut part = [0u8; 4096];
    if len + end.len() > part.len() {
        return Some(false);
    }
    // SAFETY: `len` readable bytes, room for them and the suffix.
    unsafe { core::ptr::copy_nonoverlapping(path.cast::<u8>(), part.as_mut_ptr(), len) };
    part[len..len + end.len()].copy_from_slice(&end);
    let part = part.as_ptr().cast::<libc::c_char>();
    let flags = libc::O_WRONLY | libc::O_CREAT | libc::O_TRUNC | libc::O_CLOEXEC;
    // SAFETY: a C string path.
    let fd = unsafe { libc::open(part, flags, 0o644 as libc::c_uint) };
    if fd < 0 {
        return Some(false);
    }
    let mut ok = true;
    f(&mut |mut b: &[u8]| {
        while ok && !b.is_empty() {
            // SAFETY: `b` is readable for its length.
            let r = unsafe { libc::write(fd, b.as_ptr().cast(), b.len()) };
            ok = r > 0;
            b = &b[r.max(0) as usize..];
        }
        ok
    });
    // SAFETY: ours; C string paths.
    unsafe {
        ok &= libc::close(fd) == 0;
        if ok {
            ok = libc::rename(part, path) == 0;
        } else {
            libc::unlink(part);
        }
    }
    Some(ok)
}

#[cfg(windows)]
pub(crate) fn save(name: &core::ffi::CStr, f: &mut Fill<'_>) -> Option<bool> {
    let mut wide = [0u16; 32];
    for (d, s) in wide.iter_mut().zip(name.to_bytes_with_nul()) {
        *d = u16::from(*s);
    }
    // SAFETY: `b` is writable for `n` units; `wide` is NUL-terminated
    // (the names are shorter).
    let mut path =
        fill_wide(|b, n| unsafe { win::GetEnvironmentVariableW(wide.as_ptr(), b, n) }).ok()?;
    let units = path.as_slice();
    if units.is_empty() {
        return None;
    }
    let mut part = [0u16; 2048];
    let len = units.len();
    let end = suffix();
    if len + end.len() > part.len() {
        return Some(false);
    }
    part[..len].copy_from_slice(units);
    for (d, s) in part[len..].iter_mut().zip(end) {
        *d = u16::from(s);
    }
    // SAFETY: a NUL-terminated path; no security attributes or template.
    let h = unsafe {
        win::CreateFileW(
            part.as_ptr(),
            win::GENERIC_WRITE,
            0,
            core::ptr::null_mut(),
            win::CREATE_ALWAYS,
            win::FILE_ATTRIBUTE_NORMAL,
            0,
        )
    };
    if h == win::INVALID_HANDLE_VALUE {
        return Some(false);
    }
    let mut ok = true;
    f(&mut |mut b: &[u8]| {
        while ok && !b.is_empty() {
            let mut n: win::DWORD = 0;
            let len = b.len().min(1 << 30) as win::DWORD;
            // SAFETY: `b` is readable for `len` bytes; `n` is an out-value.
            let r = unsafe {
                win::WriteFile(h, b.as_ptr().cast(), len, &raw mut n, core::ptr::null_mut())
            };
            ok = r != 0 && n != 0;
            b = &b[n as usize..];
        }
        ok
    });
    // SAFETY: ours; NUL-terminated paths.
    unsafe {
        win::CloseHandle(h);
        ok = ok && win::MoveFileExW(part.as_ptr(), path.ptr(), win::MOVEFILE_REPLACE_EXISTING) != 0;
    }
    Some(ok)
}
