//! `x86_64` Mach-O relocation types and instruction patching.
//!
//! An object's types are read into kinds of their own (`0x100` up), apart
//! from arm64's: every PC-relative one counts from the end of its 4-byte
//! field, its addend the place's value (`SIGNED_1` / `_2` / `_4` folded
//! in), so the field becomes `target + addend - (place + 4)`.
//! `UNSIGNED` keeps arm64's kind; `SUBTRACTOR` pairs become
//! [`crate::symtab::Reloc::sub`].

/// The object's `X86_64_RELOC_*` types.
pub const RELOC_UNSIGNED: u16 = 0;
pub const RELOC_SIGNED: u16 = 1;
pub const RELOC_BRANCH: u16 = 2;
pub const RELOC_GOT_LOAD: u16 = 3;
pub const RELOC_GOT: u16 = 4;
pub const RELOC_SUBTRACTOR: u16 = 5;
pub const RELOC_SIGNED_1: u16 = 6;
pub const RELOC_SIGNED_2: u16 = 7;
pub const RELOC_SIGNED_4: u16 = 8;
pub const RELOC_TLV: u16 = 9;

/// `call` / `jmp rel32`: through a stub to a dylib.
pub const BRANCH: u16 = 0x102;
/// A `[rip + rel32]` of the target.
pub const SIGNED: u16 = 0x101;
/// A `mov reg, [rip + rel32]` of the GOT slot: `lea` of the target when
/// the image defines it.
pub const GOT_LOAD: u16 = 0x103;
/// Any other use of the GOT slot.
pub const GOT: u16 = 0x104;
/// A `mov reg, [rip + rel32]` of a thread-local's descriptor: `lea`, the
/// image defines every one.
pub const TLV: u16 = 0x109;

/// `UNWIND_X86_64_MODE_DWARF`.
pub const UNWIND_DWARF: u32 = 0x0400_0000;
/// `jmp [rip + slot]`.
pub const STUB_SIZE: u64 = 6;
/// `CPU_SUBTYPE_X86_64_ALL`.
pub const CPU_SUBTYPE_ALL: u32 = 3;

/// The kind of PC-relative type `ty`, and the bytes between the field's
/// end and the instruction's (the `SIGNED_n` immediate).
#[must_use]
pub const fn pcrel_kind(ty: u16) -> Option<(u16, i64)> {
    Some(match ty {
        RELOC_SIGNED => (SIGNED, 0),
        RELOC_SIGNED_1 => (SIGNED, 1),
        RELOC_SIGNED_2 => (SIGNED, 2),
        RELOC_SIGNED_4 => (SIGNED, 4),
        RELOC_BRANCH => (BRANCH, 0),
        RELOC_GOT_LOAD => (GOT_LOAD, 0),
        RELOC_GOT => (GOT, 0),
        RELOC_TLV => (TLV, 0),
        _ => return None,
    })
}

/// The 32-bit field at `p` reaching `t`: `t - (p + 4)`.
pub fn rel32(p: u64, t: u64) -> Result<[u8; 4], String> {
    let d = (t as i64).wrapping_sub(p as i64 + 4);
    i32::try_from(d)
        .map(i32::to_le_bytes)
        .map_err(|_| format!("rip-relative reference from {p:#x} to {t:#x} is out of range"))
}

/// The `mov reg, [rip + rel32]` (REX.W `8B`) whose field starts at `at`
/// of `b` made a `lea` (`8D`): the address itself instead of a slot's
/// contents.
pub fn mov_to_lea(b: &mut [u8], at: usize) -> Result<(), String> {
    match at
        .checked_sub(2)
        .and_then(|k| b.get(k).copied().map(|op| (k, op)))
    {
        Some((k, 0x8b)) if b[k + 1] & 0xc7 == 0x05 => {
            b[k] = 0x8d;
            Ok(())
        }
        Some((_, 0x8d)) => Ok(()),
        _ => Err("expected a rip-relative mov to relax".to_owned()),
    }
}

/// A stub at `p` jumping through the pointer at `slot`.
pub fn stub(p: u64, slot: u64) -> Result<[u8; 6], String> {
    let mut b = [0xff, 0x25, 0, 0, 0, 0];
    b[2..].copy_from_slice(&rel32(p + 2, slot)?);
    Ok(b)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn patches_match_the_assembler() {
        // jmp [rip + 0x100] at 0x1000: the field at 0x1002.
        assert_eq!(stub(0x1000, 0x1106).unwrap(), [0xff, 0x25, 0, 1, 0, 0]);
        assert_eq!(rel32(0x2000, 0x1ffc).unwrap(), (-8i32).to_le_bytes());
        assert!(rel32(0, 1 << 33).is_err());
        // mov rax, [rip + x] -> lea rax, [rip + x]
        let mut b = [0x48, 0x8b, 0x05, 0, 0, 0, 0];
        mov_to_lea(&mut b, 3).unwrap();
        assert_eq!(b[1], 0x8d);
        // mov rax, [rcx]: no rip-relative operand.
        let mut b = [0x48, 0x8b, 0x01, 0, 0, 0, 0];
        assert!(mov_to_lea(&mut b, 3).is_err());
        assert_eq!(pcrel_kind(RELOC_SIGNED_4), Some((SIGNED, 4)));
        assert_eq!(pcrel_kind(RELOC_UNSIGNED), None);
    }
}
