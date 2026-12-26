//! The function table a backtrace reads: every live Nabi function's
//! address range, source name and line table, in a read-only section
//! of the image.
//!
//! The runtime defines `nabi_backtrace_symbols`, a pointer-sized word
//! initialized to 1 (no table). The linker writes there the table's
//! address less the word's own, so the image needs no relocation for it.
//!
//! Layout (target byte order): `u32` count, `u32` version (2), `u32`
//! offset and `u32` count of the files; per function, sorted by
//! address, `i32` start less the table's address, `u32` size, `u32` name
//! offset, `u32` name length, `u32` line table offset (0: none); per
//! file `u32` path offset and length; then the names and paths (UTF-8)
//! and the line tables. Offsets are from the table. A line table is
//! ULEB128 its row count, then per row ULEB128 the code offset less the
//! last one's, shifted left one with the low bit set when the file
//! changes, ULEB128 that file, and SLEB128 the line less the last one's
//! (both start at 0). A row holds from its offset to the next.
//!
//! The lines come from the objects' `.nabi_lines` (Mach-O
//! `__DWARF,__nabi_lines`, COFF `.nabilin`), which nabic writes.

use crate::symtab::{AtomId, Def, SymbolTable};
use nabic_core::HashMap;
use nabic_core::leb::{sleb, uleb};

/// The runtime's word that is told where the table is.
pub const ANCHOR: &str = "nabi_backtrace_symbols";

/// The line table section of an ELF object.
pub const ELF_LINES: &str = ".nabi_lines";
/// Of a Mach-O object (in `__DWARF`).
pub const MACHO_LINES: &str = "__nabi_lines";
/// Of a COFF object.
pub const COFF_LINES: &str = ".nabilin";

const HEADER: u64 = 16;
const ENTRY: u64 = 20;
const FILE: u64 = 8;

/// The functions of a table, before layout: canonical atom, offset in
/// it and shown name; the line tables by function, and their files.
#[derive(Debug, Default)]
pub struct Plan {
    fns: Vec<(AtomId, u64, String)>,
    lines: HashMap<(AtomId, u64), Vec<u8>>,
    files: Vec<String>,
    by_path: HashMap<String, u32>,
}

impl Plan {
    /// The Nabi functions among `names` (`(symbol, atom, offset)`, each
    /// with the platform prefix `prefix`). `live` gives a live atom's
    /// canonical atom (a folded copy's kept one) and its size, `None` for
    /// a dead one. Copies at one place keep one name.
    pub fn new<'a>(
        names: impl Iterator<Item = (&'a str, AtomId, u64)>,
        prefix: &str,
        live: impl Fn(AtomId) -> Option<(AtomId, u64)>,
    ) -> Self {
        let mut v: Vec<(AtomId, u64, String)> = names
            .filter_map(|(sym, atom, off)| {
                let (atom, size) = live(atom)?;
                if off >= size {
                    return None;
                }
                let sym = sym.strip_prefix(prefix)?;
                // The C entry nabic writes around the program's `main`
                // (which it may inline): `nabi_main` under Windows.
                let shown = demangle(sym)
                    .or_else(|| matches!(sym, "main" | "nabi_main").then(|| "main".to_owned()))?;
                Some((atom, off, shown))
            })
            .collect();
        v.sort();
        v.dedup_by(|b, a| (a.0, a.1) == (b.0, b.1));
        Self {
            fns: v,
            ..Self::default()
        }
    }

    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.fns.is_empty()
    }

    /// Add the line tables of an object's line table section `data`;
    /// `place` gives a function's canonical atom and offset by symbol
    /// name (without the platform prefix). A malformed section adds what
    /// came before the fault.
    pub fn lines(&mut self, data: &[u8], place: impl Fn(&str) -> Option<(AtomId, u64)>) {
        let mut r = Reader { b: data, at: 0 };
        if r.byte() != Some(1) {
            return;
        }
        let Some(nfiles) = r.uleb() else {
            return;
        };
        let mut paths = Vec::new();
        for _ in 0..nfiles {
            let Some(p) = r.str() else {
                return;
            };
            paths.push(p);
        }
        // An object's paths in the table, as its kept functions use them.
        let mut files: Vec<Option<u32>> = vec![None; paths.len()];
        let Some(nfns) = r.uleb() else {
            return;
        };
        let mut rows = Vec::new();
        for _ in 0..nfns {
            let (Some(name), Some(n)) = (r.str(), r.uleb()) else {
                return;
            };
            rows.clear();
            for _ in 0..n {
                let (Some(d), Some(f), Some(l)) = (r.uleb(), r.uleb(), r.sleb()) else {
                    return;
                };
                if f as usize >= paths.len() {
                    return;
                }
                rows.push((d, f as usize, l));
            }
            let Some(key) = place(name) else {
                continue;
            };
            if self.lines.contains_key(&key)
                || self.fns.binary_search_by(|f| (f.0, f.1).cmp(&key)).is_err()
            {
                continue;
            }
            let mut out = Vec::new();
            uleb(&mut out, n);
            let mut file = None;
            for &(d, f, l) in &rows {
                let f = *files[f].get_or_insert_with(|| {
                    let next = self.files.len() as u32;
                    let i = *self.by_path.entry(paths[f].to_owned()).or_insert(next);
                    if i == next {
                        self.files.push(paths[f].to_owned());
                    }
                    i
                });
                if file == Some(f) {
                    uleb(&mut out, d << 1);
                } else {
                    uleb(&mut out, (d << 1) | 1);
                    uleb(&mut out, u64::from(f));
                    file = Some(f);
                }
                sleb(&mut out, l);
            }
            self.lines.insert(key, out);
        }
    }

    /// The table's size in bytes.
    #[must_use]
    pub fn size(&self) -> u64 {
        HEADER
            + ENTRY * self.fns.len() as u64
            + FILE * self.files.len() as u64
            + self.fns.iter().map(|f| f.2.len() as u64).sum::<u64>()
            + self.files.iter().map(|f| f.len() as u64).sum::<u64>()
            + self.lines.values().map(|l| l.len() as u64).sum::<u64>()
    }

    /// The table at `at`, `big` endian or little; `addr` gives an atom's
    /// address and size. A function ends at the next one or at its
    /// atom's end.
    #[must_use]
    pub fn table(&self, at: u64, big: bool, addr: impl Fn(AtomId) -> (u64, u64)) -> Vec<u8> {
        let mut f: Vec<(u64, u64, &str, Option<&[u8]>)> = self
            .fns
            .iter()
            .map(|(a, off, name)| {
                let (base, size) = addr(*a);
                let lines = self.lines.get(&(*a, *off)).map(Vec::as_slice);
                (base + off, base + size, name.as_str(), lines)
            })
            .collect();
        f.sort_unstable_by_key(|f| f.0);
        for i in 1..f.len() {
            let next = f[i].0;
            f[i - 1].1 = f[i - 1].1.min(next);
        }
        let mut b = Vec::with_capacity(self.size() as usize);
        let put = |b: &mut Vec<u8>, v: u64| {
            let v = v as u32;
            b.extend_from_slice(&if big {
                v.to_be_bytes()
            } else {
                v.to_le_bytes()
            });
        };
        let files_at = HEADER + ENTRY * f.len() as u64;
        put(&mut b, f.len() as u64);
        put(&mut b, 2);
        put(&mut b, files_at);
        put(&mut b, self.files.len() as u64);
        let mut name = files_at + FILE * self.files.len() as u64;
        let mut line = name
            + f.iter().map(|f| f.2.len() as u64).sum::<u64>()
            + self.files.iter().map(|f| f.len() as u64).sum::<u64>();
        for &(start, end, n, lines) in &f {
            put(&mut b, start.wrapping_sub(at));
            put(&mut b, end - start);
            put(&mut b, name);
            put(&mut b, n.len() as u64);
            name += n.len() as u64;
            match lines {
                Some(l) => {
                    put(&mut b, line);
                    line += l.len() as u64;
                }
                None => put(&mut b, 0),
            }
        }
        for p in &self.files {
            put(&mut b, name);
            put(&mut b, p.len() as u64);
            name += p.len() as u64;
        }
        for &(_, _, n, _) in &f {
            b.extend_from_slice(n.as_bytes());
        }
        for p in &self.files {
            b.extend_from_slice(p.as_bytes());
        }
        for l in f.iter().filter_map(|f| f.3) {
            b.extend_from_slice(l);
        }
        b
    }
}

/// A cursor over a line table section.
struct Reader<'a> {
    b: &'a [u8],
    at: usize,
}

impl<'a> Reader<'a> {
    fn byte(&mut self) -> Option<u8> {
        let v = *self.b.get(self.at)?;
        self.at += 1;
        Some(v)
    }

    fn uleb(&mut self) -> Option<u64> {
        let mut v = 0u64;
        for shift in (0..64).step_by(7) {
            let b = self.byte()?;
            v |= u64::from(b & 0x7f) << shift;
            if b & 0x80 == 0 {
                return Some(v);
            }
        }
        None
    }

    fn sleb(&mut self) -> Option<i64> {
        let mut v = 0i64;
        let mut shift = 0;
        while shift < 64 {
            let b = self.byte()?;
            v |= i64::from(b & 0x7f) << shift;
            shift += 7;
            if b & 0x80 == 0 {
                if shift < 64 && b & 0x40 != 0 {
                    v |= -1 << shift;
                }
                return Some(v);
            }
        }
        None
    }

    fn str(&mut self) -> Option<&'a str> {
        let n = usize::try_from(self.uleb()?).ok()?;
        let s = self.b.get(self.at..self.at.checked_add(n)?)?;
        self.at += n;
        std::str::from_utf8(s).ok()
    }
}

/// The defined global symbols of `syms`, as [`Plan::new`] takes them.
pub fn globals(syms: &SymbolTable) -> impl Iterator<Item = (&str, AtomId, u64)> {
    syms.syms.iter().filter_map(|s| match s.def {
        Def::Defined { atom, off } => Some((s.name.as_str(), atom, off)),
        _ => None,
    })
}

/// What the anchor holds: the table's address `table` less its own
/// `anchor`, in `width` bytes.
#[must_use]
pub fn anchor(table: u64, anchor: u64, width: usize, big: bool) -> Vec<u8> {
    let d = table.wrapping_sub(anchor);
    let mut v = if big {
        d.to_be_bytes().to_vec()
    } else {
        d.to_le_bytes().to_vec()
    };
    if big {
        v.drain(..8 - width);
    } else {
        v.truncate(width);
    }
    v
}

/// The source name of Nabi symbol `sym` (`_Y<pkg>_<path>_<name>_<hash>`):
/// `core::list::List::push`, `main::{closure#0}`; `None` for
/// any other symbol.
#[must_use]
pub fn demangle(sym: &str) -> Option<String> {
    let rest = sym.strip_prefix("_Y")?;
    let pkg = rest.get(..8)?;
    if !pkg.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    // A unit's copy of another package's item: `<symbol>.copy_Y<hash>_`.
    let rest = rest.get(8..)?.strip_prefix('_')?;
    let rest = rest.split_once('.').map_or(rest, |(r, _)| r);
    let body = rest.strip_suffix('_').unwrap_or_else(|| {
        // A generic instance ends in its 16-digit type hash.
        match rest.len().checked_sub(17).map(|i| rest.split_at(i)) {
            Some((b, h)) if h.starts_with('_') && h[1..].bytes().all(|c| c.is_ascii_hexdigit()) => {
                b
            }
            _ => rest,
        }
    });
    let mut segs = vec![String::new()];
    let mut it = body.chars().peekable();
    while let Some(c) = it.next() {
        if c != '_' {
            segs.last_mut()?.push(c);
            continue;
        }
        match it.peek() {
            Some('0') => {
                it.next();
                segs.last_mut()?.push('_');
            }
            Some('1') => {
                it.next();
                let hex: String = it.by_ref().take_while(|&c| c != '_').collect();
                segs.last_mut()?
                    .push(char::from_u32(u32::from_str_radix(&hex, 16).ok()?)?);
            }
            _ => segs.push(String::new()),
        }
    }
    if segs.first().is_some_and(String::is_empty) {
        segs.remove(0);
    }
    if segs.is_empty() || segs.iter().any(String::is_empty) {
        return None;
    }
    let mut out: Vec<String> = Vec::new();
    let last = segs.pop()?;
    out.extend(segs);
    // Methods are `Type__name`, impl items `__impl<hash>_name`, items
    // declared in a fn `outer/name`.
    for part in last.split("__") {
        if part.is_empty() {
            continue;
        }
        match part.strip_prefix("impl") {
            Some(r)
                if r.len() > 9
                    && r.as_bytes()[8] == b'_'
                    && r[..8].bytes().all(|b| b.is_ascii_hexdigit()) =>
            {
                out.push("<impl>".to_owned());
                out.push(r[9..].to_owned());
            }
            _ => out.push(nabic_core::local::qualified(part)),
        }
    }
    Some(out.join("::"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_read_as_source() {
        let d = |s: &str| demangle(s).unwrap();
        assert_eq!(d("_Yc4742f17__main_"), "main");
        assert_eq!(d("_Yc4742f17__P_0_0get_"), "P::get");
        assert_eq!(d("_Yc4742f17__g_ff08cf2bed97673e"), "g");
        assert_eq!(d("_Yc4742f17__main_12f_inner_"), "main::inner");
        assert_eq!(
            d("_Yc4742f17_main__17b_closure_123_0_17d__"),
            "main::{closure#0}"
        );
        assert_eq!(
            d("_Y0b3cd907_core_collections_list_List_0_0push_5b938ee770da2991"),
            "core::collections::list::List::push"
        );
        assert_eq!(
            d("_Y0b3cd907_core_array__0_0impldb1d67aa_0len_311a6d8962675d4c.copy_Y74606dff_"),
            "core::array::<impl>::len"
        );
        assert_eq!(demangle("nabi_panic_at"), None);
        assert_eq!(demangle("_Yzz_main_"), None);
    }

    #[test]
    fn table_ranges_end_at_the_next_function() {
        let names = [
            ("_Yc4742f17__b_", 1, 0),
            ("_Yc4742f17__a_", 0, 0),
            ("_Yc4742f17__a2_", 3, 0),
            ("other", 0, 8),
            ("_Yc4742f17__dead_", 2, 0),
        ];
        let p = Plan::new(names.iter().copied(), "", |a| match a {
            0 | 3 => Some((0, 0x40)),
            1 => Some((1, 0x10)),
            _ => None,
        });
        let t = p.table(0x2000, false, |a| {
            if a == 0 {
                (0x1000, 0x40)
            } else {
                (0x1020, 0x10)
            }
        });
        assert_eq!(t.len() as u64, p.size());
        assert_eq!(&t[..4], &2u32.to_le_bytes());
        assert_eq!(&t[4..8], &2u32.to_le_bytes());
        assert_eq!(&t[16..20], &0x1000u32.wrapping_sub(0x2000).to_le_bytes());
        // `a` ends where `b` starts.
        assert_eq!(&t[20..24], &0x20u32.to_le_bytes());
        // No line tables.
        assert_eq!(&t[32..36], &0u32.to_le_bytes());
        assert_eq!(&t[t.len() - 2..], b"ab");
        assert_eq!(anchor(0x2000, 0x1ff8, 4, true), [0, 0, 0, 8]);
    }

    #[test]
    fn lines_join_by_symbol_and_share_files() {
        let names = [("_Yc4742f17__a_", 0, 0), ("_Yc4742f17__b_", 1, 0)];
        let mut p = Plan::new(names.iter().copied(), "", |a| Some((a, 0x40)));
        let place = |n: &str| match n {
            "_Yc4742f17__a_" => Some((0, 0)),
            "_Yc4742f17__b_" => Some((1, 0)),
            _ => None,
        };
        // Two files; `a`: rows at 0 (file 1, line 3) and 8 (file 1,
        // line 5); `gone`: dropped, and `x` with it.
        let obj = [
            1, 2, 1, b'x', 3, b'm', b'.', b'n', 2, 14, b'_', b'Y', b'c', b'4', b'7', b'4', b'2',
            b'f', b'1', b'7', b'_', b'_', b'a', b'_', 2, 0, 1, 3, 8, 1, 2, 4, b'g', b'o', b'n',
            b'e', 1, 0, 0, 1,
        ];
        p.lines(&obj, place);
        // Another object naming `m.n`: one path in the table.
        let obj2 = [
            1, 1, 3, b'm', b'.', b'n', 1, 14, b'_', b'Y', b'c', b'4', b'7', b'4', b'2', b'f', b'1',
            b'7', b'_', b'_', b'b', b'_', 1, 4, 0, 9,
        ];
        p.lines(&obj2, place);
        let t = p.table(0, false, |a| (0x100 * u64::from(a), 0x40));
        assert_eq!(t.len() as u64, p.size());
        let word = |at: usize| u32::from_le_bytes(t[at..at + 4].try_into().unwrap());
        assert_eq!((word(8), word(12)), (16 + 2 * 20, 1));
        let lines = word(16 + 16) as usize;
        // Two rows; offset 0 and a new file (index 0, `m.n`), line +3;
        // offset +8, same file, line +2.
        assert_eq!(&t[lines..lines + 6], &[2, 1, 0, 3, 16, 2]);
        let b = word(16 + 20 + 16) as usize;
        // Offset 4, file 0, line 9.
        assert_eq!(&t[b..b + 4], &[1, 9, 0, 9]);
        assert_eq!(&t[b + 4..], &[] as &[u8]);
    }
}
