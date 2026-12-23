//! The backtrace line table (`.nabi_lines`, as nabic's own objects
//! carry it) of code LLVM placed.
//!
//! The module is built with line-table debug info whose line numbers
//! are row ids (`Gen::rows`): a function's entry, then each
//! `Inst::Line`. A copy is compiled, and its DWARF line program read
//! back gives each row's code addresses. No function is inlined into
//! another (`noinline`), so a row's code is in its own function, whose
//! entry row sits at its first byte (LLVM puts the scope line there):
//! a row's offset is its address less that one's. The debug info is
//! then stripped and the module compiled again with the table, the code
//! the same.

use crate::emit::Gen;
use crate::sys;
use nabic_codegen_native::foreign::{Lines, Unit};
use nabic_core::HashMap;
use nabic_core::leb::{read_sleb, read_uleb};
use nabic_diagnostic::SourceMap;
use std::ffi::CStr;

/// The section bytes for `g`'s rows, read from `obj` (the module with
/// its debug info, compiled); `None` without a row.
pub fn table(g: &Gen<'_>, obj: &[u8], sources: &SourceMap) -> Option<Vec<u8>> {
    let prog = section(obj, &["__debug_line", ".debug_line"])?;
    let addrs = read(&prog, g.big);
    // Per function: its entry's address, and each row's.
    let mut entry: HashMap<usize, u64> = HashMap::default();
    let mut at: Vec<(usize, u64, (u32, u32, u32))> = Vec::new();
    for (addr, id) in addrs {
        let Some(&(f, pos)) = (id as usize).checked_sub(1).and_then(|i| g.rows.get(i)) else {
            continue;
        };
        match pos {
            None => {
                let e = entry.entry(f).or_insert(addr);
                *e = (*e).min(addr);
            }
            Some(p) => at.push((f, addr, p)),
        }
    }
    let mut by_fn: Vec<Vec<(u32, u32, u32, u32)>> = vec![Vec::new(); g.u.funcs.len()];
    for (f, addr, (line, col, scope)) in at {
        let Some(&base) = entry.get(&f) else {
            continue;
        };
        let Some(off) = addr.checked_sub(base).and_then(|o| u32::try_from(o).ok()) else {
            continue;
        };
        by_fn[f].push((off, line, col, scope));
    }
    let mut lines = Lines::default();
    for (rows, (f, ..)) in by_fn.iter_mut().zip(&g.u.funcs) {
        rows.sort_by_key(|r| r.0);
        lines.add(&name(g.u, f.sym), rows, &f.files, sources);
    }
    lines.finish()
}

fn name(u: &Unit, sym: u32) -> String {
    u.syms[sym as usize].name.clone()
}

/// The contents of `obj`'s first section named one of `names`.
fn section(obj: &[u8], names: &[&str]) -> Option<Vec<u8>> {
    let mut out = None;
    // SAFETY: the buffer views `obj`, which outlives the binary; each
    // section's contents are copied before the iterator moves on.
    unsafe {
        let buf = sys::LLVMCreateMemoryBufferWithMemoryRange(
            obj.as_ptr().cast(),
            obj.len(),
            c"".as_ptr(),
            0,
        );
        let cx = sys::LLVMContextCreate();
        let mut err = std::ptr::null_mut();
        let bin = sys::LLVMCreateBinary(buf, cx, &raw mut err);
        if bin.is_null() {
            sys::LLVMDisposeMessage(err);
        } else {
            let it = sys::LLVMObjectFileCopySectionIterator(bin);
            while sys::LLVMObjectFileIsSectionIteratorAtEnd(bin, it) == 0 {
                let n = sys::LLVMGetSectionName(it);
                if !n.is_null()
                    && names
                        .iter()
                        .any(|w| CStr::from_ptr(n).to_bytes() == w.as_bytes())
                {
                    let len = sys::LLVMGetSectionSize(it) as usize;
                    let p = sys::LLVMGetSectionContents(it).cast::<u8>();
                    out = Some(std::slice::from_raw_parts(p, len).to_vec());
                    break;
                }
                sys::LLVMMoveToNextSection(it);
            }
            sys::LLVMDisposeSectionIterator(it);
            sys::LLVMDisposeBinary(bin);
        }
        sys::LLVMDisposeMemoryBuffer(buf);
        sys::LLVMContextDispose(cx);
    }
    out
}

/// A cursor over DWARF bytes.
struct Cur<'a> {
    b: &'a [u8],
    at: usize,
    big: bool,
}

impl Cur<'_> {
    fn bytes(&mut self, n: usize) -> Option<&[u8]> {
        let s = self.b.get(self.at..self.at.checked_add(n)?)?;
        self.at += n;
        Some(s)
    }

    fn uint(&mut self, n: usize) -> Option<u64> {
        let big = self.big;
        let s = self.bytes(n)?;
        let mut v = 0u64;
        for i in 0..n {
            let b = if big { s[i] } else { s[n - 1 - i] };
            v = (v << 8) | u64::from(b);
        }
        Some(v)
    }

    fn u8(&mut self) -> Option<u8> {
        self.bytes(1).map(|s| s[0])
    }

    fn uleb(&mut self) -> Option<u64> {
        read_uleb(self.b, &mut self.at)
    }

    fn sleb(&mut self) -> Option<i64> {
        read_sleb(self.b, &mut self.at)
    }
}

/// Every row of the line programs in `b` (`.debug_line`): its address
/// and line. Addresses are as written (an ELF or COFF object's start at
/// its section's 0), comparable within a sequence.
fn read(b: &[u8], big: bool) -> Vec<(u64, u32)> {
    let mut out = Vec::new();
    let mut c = Cur { b, at: 0, big };
    while c.at < b.len() {
        if unit(&mut c, &mut out).is_none() {
            break;
        }
    }
    out
}

fn unit(c: &mut Cur<'_>, out: &mut Vec<(u64, u32)>) -> Option<()> {
    let (len, word) = match c.uint(4)? {
        0xffff_ffff => (c.uint(8)?, 8),
        n => (n, 4),
    };
    let end = c.at.checked_add(usize::try_from(len).ok()?)?;
    let version = c.uint(2)?;
    if version >= 5 {
        c.bytes(2)?;
    }
    let header = usize::try_from(c.uint(word)?).ok()?;
    let prog = c.at.checked_add(header)?;
    let min_inst = u64::from(c.u8()?);
    if version >= 4 {
        c.u8()?;
    }
    c.u8()?;
    let line_base = i64::from(c.u8()?.cast_signed());
    let line_range = u64::from(c.u8()?);
    let opcode_base = c.u8()?;
    let lengths = c
        .bytes(usize::from(opcode_base.saturating_sub(1)))?
        .to_vec();
    if line_range == 0 {
        return None;
    }
    c.at = prog;
    let (mut addr, mut line) = (0u64, 1i64);
    let mut row = |addr: u64, line: i64| {
        if let Ok(l) = u32::try_from(line) {
            out.push((addr, l));
        }
    };
    while c.at < end {
        let op = c.u8()?;
        if op >= opcode_base {
            let adj = u64::from(op - opcode_base);
            addr += adj / line_range * min_inst;
            line += line_base + (adj % line_range) as i64;
            row(addr, line);
            continue;
        }
        match op {
            0 => {
                let n = usize::try_from(c.uleb()?).ok()?;
                let next = c.at.checked_add(n)?;
                match c.u8()? {
                    1 => (addr, line) = (0, 1),
                    2 => addr = c.uint(n.checked_sub(1)?)?,
                    _ => {}
                }
                c.at = next;
            }
            1 => row(addr, line),
            2 => addr += c.uleb()? * min_inst,
            3 => line += c.sleb()?,
            8 => addr += (255 - u64::from(opcode_base)) / line_range * min_inst,
            9 => addr += c.uint(2)?,
            _ => {
                for _ in 0..lengths.get(usize::from(op) - 1).copied().unwrap_or(0) {
                    c.uleb()?;
                }
            }
        }
    }
    c.at = end;
    Some(())
}
