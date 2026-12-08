//! The unit DIEs of an input `.debug_info`, as far as relocating it
//! needs them.

use crate::bytes::Endian;

const DW_AT_LOW_PC: u64 = 0x11;
const DW_FORM_ADDR: u64 = 0x01;
const DW_FORM_INDIRECT: u64 = 0x16;
const DW_FORM_IMPLICIT_CONST: u64 = 0x21;
const DW_UT_COMPILE: u8 = 1;
const DW_UT_PARTIAL: u8 = 3;
const DW_UT_SKELETON: u8 = 4;

/// A cursor over DWARF bytes; reads past the end yield `None`.
struct Cur<'a> {
    b: &'a [u8],
    at: usize,
    en: Endian,
}

impl Cur<'_> {
    fn skip(&mut self, n: usize) -> Option<()> {
        self.at = self.at.checked_add(n).filter(|&e| e <= self.b.len())?;
        Some(())
    }
    fn u8(&mut self) -> Option<u8> {
        let v = *self.b.get(self.at)?;
        self.at += 1;
        Some(v)
    }
    fn uint(&mut self, n: usize) -> Option<u64> {
        let at = self.at;
        self.skip(n)?;
        Some(match n {
            1 => u64::from(self.b[at]),
            2 => u64::from(self.en.u16(self.b, at)),
            4 => u64::from(self.en.u32(self.b, at)),
            _ => self.en.u64(self.b, at),
        })
    }
    fn uleb(&mut self) -> Option<u64> {
        let (mut v, mut shift) = (0u64, 0u32);
        loop {
            let c = self.u8()?;
            if shift < 64 {
                v |= u64::from(c & 0x7f) << shift;
            }
            shift += 7;
            if c & 0x80 == 0 {
                return Some(v);
            }
        }
    }
    fn cstr(&mut self) -> Option<()> {
        let n = self.b.get(self.at..)?.iter().position(|&c| c == 0)?;
        self.skip(n + 1)
    }
    /// Past a value of `form`; `aw` the address size, `ow` the offset
    /// size, `v` the unit version.
    fn skip_form(&mut self, form: u64, aw: usize, ow: usize, v: u16) -> Option<()> {
        let n = match form {
            0x19 | DW_FORM_IMPLICIT_CONST => 0,
            0x0b | 0x0c | 0x11 | 0x25 | 0x29 => 1,
            0x05 | 0x12 | 0x26 | 0x2a => 2,
            0x27 | 0x2b => 3,
            0x06 | 0x13 | 0x1c | 0x28 | 0x2c => 4,
            0x07 | 0x14 | 0x20 | 0x24 => 8,
            0x1e => 16,
            DW_FORM_ADDR => aw,
            0x10 if v <= 2 => aw,
            0x0e | 0x10 | 0x17 | 0x1d | 0x1f | 0x1f20 | 0x1f21 => ow,
            0x0d | 0x0f | 0x15 | 0x1a | 0x1b | 0x22 | 0x23 | 0x1f01 | 0x1f02 => {
                return self.uleb().map(drop);
            }
            0x08 => return self.cstr(),
            0x0a => self.uint(1)? as usize,
            0x03 => self.uint(2)? as usize,
            0x04 => self.uint(4)? as usize,
            0x09 | 0x18 => self.uleb()? as usize,
            DW_FORM_INDIRECT => {
                let f = self.uleb()?;
                return self.skip_form(f, aw, ow, v);
            }
            _ => return None,
        };
        self.skip(n)
    }
}

/// The attribute specs (name, form) of abbreviation `code` in the table
/// `abbrev` holds.
fn specs(abbrev: &[u8], en: Endian, code: u64) -> Option<Vec<(u64, u64)>> {
    let mut c = Cur {
        b: abbrev,
        at: 0,
        en,
    };
    loop {
        let k = c.uleb()?;
        if k == 0 {
            return None;
        }
        c.uleb()?;
        c.u8()?;
        let mut v = Vec::new();
        loop {
            let (name, form) = (c.uleb()?, c.uleb()?);
            if name == 0 && form == 0 {
                break;
            }
            if form == DW_FORM_IMPLICIT_CONST {
                c.uleb()?;
            }
            v.push((name, form));
        }
        if k == code {
            return Some(v);
        }
    }
}

/// Offsets in `info` of the units' `DW_AT_low_pc`s of form
/// `DW_FORM_addr`: the base addresses their range and location list
/// entries count from. `abbrev(at)` is the abbreviation table the unit
/// header field at offset `at` names, from its offset there.
pub(crate) fn unit_bases<'a>(
    info: &[u8],
    en: Endian,
    abbrev: impl Fn(usize) -> Option<&'a [u8]>,
) -> Vec<usize> {
    let mut out = Vec::new();
    let mut at = 0;
    while at + 4 <= info.len() {
        let mut c = Cur { b: info, at, en };
        let Some((len, ow)) = c.uint(4).and_then(|l| match l {
            0xffff_ffff => c.uint(8).map(|l| (l, 8)),
            0xffff_fff0.. => None,
            l => Some((l, 4)),
        }) else {
            break;
        };
        let Some(end) = usize::try_from(len)
            .ok()
            .and_then(|l| c.at.checked_add(l))
            .filter(|&e| e <= info.len())
        else {
            break;
        };
        let unit = Cur {
            b: &info[..end],
            ..c
        };
        if let Some(o) = unit_base(unit, ow, &abbrev) {
            out.push(o);
        }
        at = end;
    }
    out
}

/// The unit at `c` (past its length)'s base address offset.
fn unit_base<'a>(
    mut c: Cur<'_>,
    ow: usize,
    abbrev: &impl Fn(usize) -> Option<&'a [u8]>,
) -> Option<usize> {
    let v = c.uint(2)? as u16;
    let (table, aw) = match v {
        2..=4 => {
            let t = abbrev(c.at)?;
            c.skip(ow)?;
            (t, usize::from(c.u8()?))
        }
        5 => {
            let ut = c.u8()?;
            let aw = usize::from(c.u8()?);
            let t = abbrev(c.at)?;
            c.skip(ow)?;
            match ut {
                DW_UT_COMPILE | DW_UT_PARTIAL => {}
                DW_UT_SKELETON => c.skip(8)?,
                _ => return None,
            }
            (t, aw)
        }
        _ => return None,
    };
    let code = c.uleb()?;
    for (name, form) in specs(table, c.en, code)? {
        if name == DW_AT_LOW_PC {
            return (form == DW_FORM_ADDR).then_some(c.at);
        }
        c.skip_form(form, aw, ow, v)?;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    /// DWARF 4 and 5 compile units, each a producer string, a
    /// `DW_AT_stmt_list` and the base address; a DWARF 5 type unit.
    #[test]
    fn finds_each_units_base_address() {
        // 1: compile unit: producer string, stmt_list sec_offset,
        // low_pc addr, ranges sec_offset. 2: type unit DIE, low_pc addr.
        let abbrev = [
            1, 0x11, 1, 0x25, 0x08, 0x10, 0x17, 0x11, 0x01, 0x55, 0x17, 0, 0, //
            2, 0x41, 0, 0x11, 0x01, 0, 0, 0,
        ];
        let en = Endian::LITTLE;
        let mut info = Vec::new();
        let unit = |info: &mut Vec<u8>, head: &[u8], die: &[u8]| {
            let len = (head.len() + die.len()) as u32;
            info.extend_from_slice(&len.to_le_bytes());
            info.extend_from_slice(head);
            let at = info.len();
            info.extend_from_slice(die);
            at
        };
        let cu = [&[1u8, b'p', 0][..], &[0; 4], &[0; 8], &[0; 4]].concat();
        // v4: version, abbrev offset, address size.
        let a = unit(&mut info, &[4, 0, 0, 0, 0, 0, 8], &cu);
        // v5: version, unit type, address size, abbrev offset.
        let b = unit(&mut info, &[5, 0, 1, 8, 0, 0, 0, 0], &cu);
        // A type unit: signature and type offset after the header.
        let tu = [&[5u8, 0, 2, 8, 0, 0, 0, 0], &[0; 12][..]].concat();
        unit(&mut info, &tu, &[&[2u8][..], &[0; 8]].concat());
        let bases = unit_bases(&info, en, |_| Some(&abbrev[..]));
        // Past the code, the string and the stmt_list.
        assert_eq!(bases, [a + 1 + 2 + 4, b + 1 + 2 + 4]);
    }

    /// A unit cut short or naming an abbreviation the table lacks has
    /// no base; the units after it still do.
    #[test]
    fn skips_what_it_cannot_read() {
        let abbrev = [1, 0x11, 0, 0x11, 0x01, 0, 0, 0];
        let mut info = Vec::new();
        for code in [9u8, 1] {
            info.extend_from_slice(&16u32.to_le_bytes());
            info.extend_from_slice(&[4, 0, 0, 0, 0, 0, 8, code]);
            info.extend_from_slice(&[0; 8]);
        }
        info.extend_from_slice(&[0xff; 3]);
        let bases = unit_bases(&info, Endian::LITTLE, |_| Some(&abbrev[..]));
        assert_eq!(bases, [20 + 12]);
    }
}
