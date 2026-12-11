//! Android's tz database: one file of `TZif` zones (bionic's
//! `ZoneCompactor` format). A 24-byte header (`tzdata2024a\0`, then the
//! big-endian offsets of the index, the data and zone.tab), then the
//! index: 52-byte entries of a NUL-padded 40-byte name and the zone's
//! big-endian start (from the data offset), length and raw offset.

#[cfg(target_os = "android")]
use crate::NabiStr;
#[cfg(target_os = "android")]
use nabir_common::header::HEADER_SIZE;

/// Header size.
pub(crate) const HEADER: usize = 24;
const ENTRY: usize = 52;
const NAME: usize = 40;
/// Largest index read: the real one holds about 600 zones (31 KiB).
#[cfg(target_os = "android")]
const MAX_INDEX: usize = 1 << 20;

/// The current file (updated through the tzdata APEX), then the one the
/// system image shipped with.
#[cfg(target_os = "android")]
const PATHS: [&core::ffi::CStr; 2] = [
    c"/apex/com.android.tzdata/etc/tz/tzdata",
    c"/system/usr/share/zoneinfo/tzdata",
];

const fn be(b: &[u8]) -> usize {
    u32::from_be_bytes([b[0], b[1], b[2], b[3]]) as usize
}

/// The index and data offsets of header `h`; `None` when it is not a
/// tzdata header.
pub(crate) fn header(h: &[u8]) -> Option<(usize, usize)> {
    if h.len() < HEADER || !h.starts_with(b"tzdata") || h[11] != 0 {
        return None;
    }
    let (index, data) = (be(&h[12..16]), be(&h[16..20]));
    (index >= HEADER && data >= index && (data - index) % ENTRY == 0).then_some((index, data))
}

/// Zone `name`'s start (from the data offset) and length in `index`.
pub(crate) fn find(index: &[u8], name: &[u8]) -> Option<(usize, usize)> {
    if name.is_empty() || name.len() > NAME {
        return None;
    }
    index.as_chunks::<ENTRY>().0.iter().find_map(|e| {
        let n = &e[..NAME];
        let end = n.iter().position(|&b| b == 0).unwrap_or(NAME);
        (&n[..end] == name).then(|| (be(&e[NAME..NAME + 4]), be(&e[NAME + 4..NAME + 8])))
    })
}

/// Read all `n` bytes at `at` of `fd` into `dst`.
#[cfg(target_os = "android")]
fn pread_all(fd: i32, dst: *mut u8, n: usize, at: usize) -> bool {
    let mut done = 0;
    while done < n {
        // SAFETY: `dst` is writable for `n` bytes.
        let r = unsafe {
            libc::pread(
                fd,
                dst.add(done).cast(),
                n - done,
                (at + done) as libc::off_t,
            )
        };
        if r <= 0 {
            if r < 0 && nabir_common::errno() == libc::EINTR {
                continue;
            }
            return false;
        }
        done += r as usize;
    }
    true
}

/// Zone `name` of the open tzdata `fd` into `buf[off..off + len]`.
#[cfg(target_os = "android")]
fn lookup(fd: i32, name: &[u8], buf: *mut u8, off: usize, len: usize) -> Option<isize> {
    let mut h = [0u8; HEADER];
    if !pread_all(fd, h.as_mut_ptr(), HEADER, 0) {
        return None;
    }
    let (index, data) = header(&h)?;
    let n = data - index;
    if n > MAX_INDEX {
        return None;
    }
    // SAFETY: a fresh block of `n` bytes, freed below.
    let p = unsafe { libc::malloc(n.max(1)) }.cast::<u8>();
    if p.is_null() {
        nabir_common::oom();
    }
    let at = if pread_all(fd, p, n, index) {
        // SAFETY: `n` bytes just read.
        find(unsafe { core::slice::from_raw_parts(p, n) }, name)
    } else {
        None
    };
    // SAFETY: our own block.
    unsafe { libc::free(p.cast()) };
    let (start, size) = at?;
    if size <= len {
        // SAFETY: the library passes a live region of `len` bytes.
        let dst = unsafe { buf.add(HEADER_SIZE + off) };
        if !pread_all(fd, dst, size, data.checked_add(start)?) {
            return None;
        }
        return Some(size as isize);
    }
    Some(size as isize)
}

/// Zone `name`'s `TZif` from the tz database into `buf[off..off + len]`:
/// its full length, `-ENOENT` when no tzdata file has it, `-ENOSYS`
/// when there is no tzdata file.
#[unsafe(no_mangle)]
#[cfg(target_os = "android")]
pub extern "C" fn nabi_time_tzdata(name: NabiStr, buf: *mut u8, off: usize, len: usize) -> isize {
    let name = name.bytes();
    let (r, _) = crate::os::native(|| {
        let mut seen = false;
        for path in PATHS {
            // SAFETY: a NUL-terminated path.
            let fd = unsafe { libc::open(path.as_ptr(), libc::O_RDONLY | libc::O_CLOEXEC) };
            if fd < 0 {
                continue;
            }
            seen = true;
            let r = lookup(fd, name, buf, off, len);
            // SAFETY: our own descriptor.
            unsafe { libc::close(fd) };
            if let Some(n) = r {
                return n;
            }
        }
        -(if seen { libc::ENOENT } else { libc::ENOSYS }) as isize
    });
    r
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A file of `zones` (name, `TZif` bytes) the way `ZoneCompactor`
    /// writes it.
    fn file(zones: &[(&str, &[u8])]) -> Vec<u8> {
        let index = HEADER;
        let data = index + ENTRY * zones.len();
        let mut f = b"tzdata2099z\0".to_vec();
        f.extend_from_slice(&(index as u32).to_be_bytes());
        f.extend_from_slice(&(data as u32).to_be_bytes());
        f.extend_from_slice(&0u32.to_be_bytes());
        let mut start = 0u32;
        for (name, tzif) in zones {
            let mut n = [0u8; NAME];
            n[..name.len()].copy_from_slice(name.as_bytes());
            f.extend_from_slice(&n);
            f.extend_from_slice(&start.to_be_bytes());
            f.extend_from_slice(&(tzif.len() as u32).to_be_bytes());
            f.extend_from_slice(&0u32.to_be_bytes());
            start += tzif.len() as u32;
        }
        for (_, tzif) in zones {
            f.extend_from_slice(tzif);
        }
        f
    }

    #[test]
    fn finds_each_zone() {
        let long = "America/Argentina/ComodRivadavia_x_abcd";
        let zones: [(&str, &[u8]); 4] = [
            ("Africa/Abidjan", b"TZif-a"),
            ("Asia/Seoul", b"TZif-seoul"),
            ("UTC", b"TZif-u"),
            (long, b"TZif-long"),
        ];
        let f = file(&zones);
        let (index, data) = header(&f).unwrap();
        for (name, tzif) in zones {
            let (start, len) = find(&f[index..data], name.as_bytes()).unwrap();
            assert_eq!(&f[data + start..data + start + len], tzif, "{name}");
        }
        assert_eq!(find(&f[index..data], b"Asia/Seou"), None);
        assert_eq!(find(&f[index..data], b"Asia/Seoul/x"), None);
        assert_eq!(find(&f[index..data], b""), None);
    }

    #[test]
    fn rejects_bad_headers() {
        let f = file(&[("UTC", b"TZif")]);
        assert!(header(&f[..HEADER - 1]).is_none());
        let mut bad = f.clone();
        bad[0] = b'x';
        assert!(header(&bad).is_none());
        let mut bad = f.clone();
        bad[19] += 1;
        assert!(header(&bad).is_none());
        let mut bad = f;
        bad[15] = 4;
        assert!(header(&bad).is_none());
    }
}
