//! ELF links as plugin linking sees them.

use crate::elf::arch::{a64, arm32, i386, ppc64, riscv, s390x, x64};
use crate::elf::{Arch, Link, object};
use crate::plugin::{Image, Use};
use crate::symtab::{Atom, AtomId, Fetch, SymbolTable};

impl Image for Link {
    fn syms(&mut self) -> &mut SymbolTable {
        &mut self.syms
    }

    fn atoms(&mut self) -> &mut Vec<Atom> {
        &mut self.atoms
    }

    fn prefix(&self) -> &'static str {
        ""
    }

    fn code(&self, a: AtomId) -> bool {
        let at = &self.atoms[a as usize];
        self.files
            .get(at.file as usize)
            .and_then(|f| f.sects.get(at.sect as usize))
            .is_some_and(|s| s.flags & object::SHF_EXECINSTR != 0)
    }

    fn fetch(&mut self, f: Fetch) -> Result<(), String> {
        self.drain(vec![f])
    }

    fn add(&mut self, name: &str, data: Vec<u8>) -> Result<(), String> {
        let fi = self.files.len() as u32;
        let f = object::parse(self, fi, name.to_owned(), data)?;
        self.drain(f)
    }

    fn classify(&self, kind: u16) -> Use {
        let tls = crate::elf::reloc::needs_symbol(self.arch, kind);
        match self.arch {
            Arch::X86_64 => match kind {
                x64::GOTPCREL | x64::GOTPCRELX | x64::REX_GOTPCRELX => Use::Got(x64::PC32),
                x64::GOT32 | x64::GOT64 | x64::GOTPCREL64 => Use::BadGot,
                _ if tls => Use::Tls,
                x64::TPOFF32 | x64::TPOFF64 | x64::DTPOFF32 | x64::DTPOFF64 | x64::TLSLD => {
                    Use::Tls
                }
                _ => Use::Plain,
            },
            Arch::Aarch64 => match kind {
                a64::ADR_GOT_PAGE => Use::Got(a64::ADR_PREL_PG_HI21),
                a64::LD64_GOT_LO12_NC => Use::Got(a64::LDST64_ABS_LO12_NC),
                a64::GOT_LD_PREL19 => Use::Got(a64::LD_PREL_LO19),
                310 | 313 => Use::BadGot,
                _ if tls => Use::Tls,
                512..=575 => Use::Tls,
                _ => Use::Plain,
            },
            Arch::I386 => match kind {
                i386::GOT32 | i386::GOT32X => Use::Got(i386::GOTOFF),
                _ if tls => Use::Tls,
                14..=19 | 32..=41 => Use::Tls,
                _ => Use::Plain,
            },
            Arch::Riscv64 | Arch::Riscv32 => match kind {
                riscv::GOT_HI20 => Use::Got(riscv::PCREL_HI20),
                _ if tls => Use::Tls,
                riscv::TPREL_HI20..=riscv::TPREL_ADD => Use::Tls,
                _ => Use::Plain,
            },
            Arch::Arm => match kind {
                // Linux's TARGET2 is GOT_PREL.
                arm32::GOT_PREL | arm32::TARGET2 => Use::Got(arm32::REL32),
                arm32::GOT_BREL => Use::Got(arm32::GOTOFF32),
                95 | 97 | 98 => Use::BadGot,
                _ if tls => Use::Tls,
                arm32::TLS_GD32..=arm32::TLS_LE32 => Use::Tls,
                _ => Use::Plain,
            },
            Arch::Ppc64 => match kind {
                ppc64::GOT16 => Use::Got(ppc64::TOC16),
                ppc64::GOT16_LO => Use::Got(ppc64::TOC16_LO),
                ppc64::GOT16_HI => Use::Got(ppc64::TOC16_HI),
                ppc64::GOT16_HA => Use::Got(ppc64::TOC16_HA),
                ppc64::GOT16_DS => Use::Got(ppc64::TOC16_DS),
                ppc64::GOT16_LO_DS => Use::Got(ppc64::TOC16_LO_DS),
                _ if tls => Use::Tls,
                67..=112 => Use::Tls,
                _ => Use::Plain,
            },
            Arch::S390x => match kind {
                s390x::GOTENT => Use::Got(s390x::PC32DBL),
                s390x::GOT16 => Use::Got(s390x::GOTOFF16),
                s390x::GOT32 => Use::Got(s390x::GOTOFF32),
                s390x::GOT64 => Use::Got(s390x::GOTOFF64),
                s390x::GOT12
                | s390x::GOT20
                | s390x::GOTPLT12..=s390x::GOTPLTENT
                | s390x::GOTPLT20 => Use::BadGot,
                _ if tls => Use::Tls,
                s390x::TLS_LOAD..=s390x::TLS_LDO64 | s390x::TLS_GOTIE20 => Use::Tls,
                _ => Use::Plain,
            },
        }
    }

    fn abs(&self) -> (u16, u8) {
        let k = match self.arch {
            Arch::X86_64 => x64::R_64,
            Arch::Aarch64 => a64::ABS64,
            Arch::I386 => i386::R_32,
            Arch::Riscv64 => riscv::R_64,
            Arch::Riscv32 => riscv::R_32,
            Arch::Arm => arm32::ABS32,
            Arch::Ppc64 => ppc64::ADDR64,
            Arch::S390x => s390x::R_64,
        };
        (k, 0)
    }

    fn ptr(&self) -> u32 {
        self.arch.ptr() as u32
    }
}
