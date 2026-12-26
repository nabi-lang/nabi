//! A lowered unit as one LLVM module: its symbols, its data pieces and
//! its functions, named and placed as nabic's own objects would.

use crate::abi::{self, Sig};
use crate::body::Body;
use crate::ir::{Di, Ir, Ty, Val};
use crate::sys;
use nabic_codegen_native::foreign::{self, ObjcPart, Piece, RelKind, Sect, Unit};
use nabic_codegen_native::lir::{Func, Inst, SymId};
use nabic_core::HashSet;
use nabic_diagnostic::{Code, NabiDiagnostic, Span};
use nabic_mir::{ObjectFormat, StackProbes, Target};

pub fn internal(why: &str) -> NabiDiagnostic {
    NabiDiagnostic::error(
        Code::INTERNAL,
        Span::DUMMY,
        format!("nabic-codegen-llvm: {why}"),
    )
}

/// E0129: what the component does not compile.
pub fn unsupported(what: &str) -> NabiDiagnostic {
    NabiDiagnostic::error(
        Code::UNSUPPORTED,
        Span::DUMMY,
        format!("the llvm code generator does not support {what}"),
    )
}

/// An `Inst::Line`: line, column and scope.
pub type Pos = (u32, u32, u32);

#[allow(clippy::struct_excessive_bools)]
pub struct Gen<'a> {
    pub ir: Ir,
    pub t: &'a Target,
    pub u: &'a Unit,
    pub macho: bool,
    /// Big-endian.
    pub big: bool,
    /// Unaligned loads and stores are allowed and cheap.
    pub unaligned: bool,
    elf: bool,
    coff: bool,
    /// Each symbol's LLVM global, once made.
    vals: Vec<Option<Val>>,
    /// Symbols that `Inst::Tls` reaches.
    tls: HashSet<SymId>,
    /// Symbols called directly.
    called: HashSet<SymId>,
    /// Line-table debug info whose line numbers are row ids
    /// (`crate::lines`).
    pub di: Option<Di>,
    /// Row `n + 1`: the function (index in `Unit::funcs`) and its
    /// `Inst::Line` position, `None` for the function's entry.
    pub rows: Vec<(usize, Option<Pos>)>,
    /// The function being translated.
    pub at: usize,
}

impl<'a> Gen<'a> {
    pub fn new(ir: Ir, t: &'a Target, u: &'a Unit) -> Self {
        let mut tls = HashSet::default();
        let mut called = HashSet::default();
        for (f, ..) in &u.funcs {
            for i in &f.insts {
                match i {
                    Inst::Tls { sym, .. } => {
                        tls.insert(*sym);
                    }
                    Inst::Call {
                        callee: nabic_codegen_native::lir::Callee::Sym(s),
                        ..
                    } => {
                        called.insert(*s);
                    }
                    _ => {}
                }
            }
        }
        Self {
            ir,
            t,
            u,
            macho: t.object_format == ObjectFormat::MachO,
            big: t.endian == "big",
            unaligned: matches!(t.arch.as_str(), "x86_64" | "x86" | "aarch64" | "wasm32"),
            elf: t.object_format == ObjectFormat::Elf,
            coff: t.object_format == ObjectFormat::Coff,
            vals: vec![None; u.syms.len()],
            di: None,
            rows: Vec::new(),
            at: 0,
            tls,
            called,
        }
    }

    /// The name of `sym` in the object: the C prefix the format takes,
    /// `\x01` keeping LLVM from adding its own.
    fn name(&self, sym: SymId) -> String {
        let n = &self.u.syms[sym as usize].name;
        let i386_coff = self.coff && self.t.arch == "x86";
        let obj = match n.strip_prefix("__imp_") {
            Some(rest) if i386_coff => format!("__imp__{rest}"),
            _ => format!("{}{n}", self.t.c_symbol_prefix),
        };
        format!("\x01{obj}")
    }

    /// The global of `sym`, declared on first use when not defined here.
    pub fn sym(&mut self, sym: SymId) -> Val {
        if let Some(v) = self.vals[sym as usize] {
            return v;
        }
        let name = self.name(sym);
        let s = &self.u.syms[sym as usize];
        let code = self.u.code.contains(&sym) || self.called.contains(&sym);
        let ir = &self.ir;
        let v = if code {
            ir.function(&name, ir.func(ir.void(), &[], false))
        } else {
            let g = ir.global(ir.int(8), &name);
            if self.tls.contains(&sym) && !self.macho {
                ir.set_tls(g);
            }
            g
        };
        if s.weak {
            ir.set_linkage(v, sys::EXTERNAL_WEAK);
        }
        self.vals[sym as usize] = Some(v);
        v
    }

    /// Linkage and visibility of a definition of `sym`.
    fn link(&self, v: Val, sym: SymId, global: bool, weak: bool) {
        let ir = &self.ir;
        let s = &self.u.syms[sym as usize];
        let linkage = match (global, weak) {
            (_, true) => sys::WEAK_ANY,
            (true, false) => sys::EXTERNAL,
            (false, false) => sys::INTERNAL,
        };
        ir.set_linkage(v, linkage);
        if s.hidden && global {
            ir.set_hidden(v);
        }
    }

    /// A section of its own (ELF) or a COMDAT (COFF), so the linker
    /// drops what nothing uses as it does nabic's own pieces.
    fn own_section(&self, v: Val, sym: SymId, prefix: &str, weak: bool) {
        let name = self.name(sym);
        if self.elf {
            self.ir.set_section(v, &format!("{prefix}.{}", &name[1..]));
        } else if self.coff {
            let kind = if weak {
                sys::COMDAT_ANY
            } else {
                sys::COMDAT_NODUPLICATES
            };
            self.ir.set_comdat(v, &name, kind);
        }
    }

    pub fn sig_of(&self, f: &Func) -> Result<Sig, NabiDiagnostic> {
        let Some(shape) = &f.shape else {
            let bare = f.insts.iter().all(|i| {
                !matches!(i, Inst::Param { .. })
                    && !matches!(i, Inst::Ret { vals } if !vals.is_empty())
            });
            if !bare {
                return Err(internal("a function without its signature"));
            }
            return Ok(Sig {
                fty: self.ir.func(self.ir.void(), &[], false),
                args: Vec::new(),
                ret: None,
                cc: 0,
            });
        };
        let Some(locs) = foreign::place(self.t, shape) else {
            return Err(unsupported("this target's calling convention"));
        };
        Ok(abi::sig(&self.ir, self.t, shape, &locs, f.pop))
    }

    /// Declare each function defined here.
    fn functions(&mut self, opt: &str) -> Result<Vec<(Val, Sig)>, NabiDiagnostic> {
        let mut out = Vec::new();
        for (f, global, weak) in &self.u.funcs {
            let sig = self.sig_of(f)?;
            let name = self.name(f.sym);
            let ir = &self.ir;
            let v = ir.function(&name, sig.fty);
            if sig.cc != 0 {
                ir.set_call_conv(v, sig.cc);
            }
            abi::attrs(&sig, |at, n, t, x| match t {
                Some(t) => ir.type_attr_at(v, at, n, t),
                None => ir.attr(v, at, n, x),
            });
            let fi = sys::FUNCTION_INDEX;
            ir.attr(v, fi, "nounwind", 0);
            // Asynchronous unwind tables: backtraces and debuggers walk
            // every frame.
            ir.attr(v, fi, "uwtable", 2);
            ir.str_attr_at(v, "frame-pointer", "all");
            if !self.t.cpu.is_empty() {
                ir.str_attr_at(v, "target-cpu", &self.t.cpu);
            }
            if !self.t.features.is_empty() {
                ir.str_attr_at(v, "target-features", &self.t.features);
            }
            if self.t.stack_probes == StackProbes::Inline {
                ir.str_attr_at(v, "probe-stack", "inline-asm");
            }
            // nabic inlined what it would; a frame of its is a frame here,
            // never inlined nor left by a tail call (backtraces, and the
            // line table: `crate::lines`).
            ir.attr(v, fi, "noinline", 0);
            ir.str_attr_at(v, "disable-tail-calls", "true");
            match opt {
                "s" => ir.attr(v, fi, "optsize", 0),
                "z" => {
                    ir.attr(v, fi, "optsize", 0);
                    ir.attr(v, fi, "minsize", 0);
                }
                _ => {}
            }
            self.link(v, f.sym, *global, *weak);
            self.own_section(v, f.sym, ".text", *weak);
            if let Some(old) = self.vals[f.sym as usize] {
                return Err(internal(&format!("{old:?}: a function defined twice")));
            }
            self.vals[f.sym as usize] = Some(v);
            out.push((v, sig));
        }
        Ok(out)
    }

    /// The chunks of `p`: bytes, or a relocated pointer word.
    fn chunks(&self, p: &Piece) -> Result<Vec<Chunk>, NabiDiagnostic> {
        let word = (self.t.pointer_width / 8) as usize;
        let mut relocs = p.relocs.clone();
        relocs.sort_by_key(|r| r.off);
        let mut out = Vec::new();
        let mut at = 0usize;
        for r in &relocs {
            if r.kind != RelKind::Abs64 {
                return Err(internal(&format!("a {:?} relocation in data", r.kind)));
            }
            let off = r.off as usize;
            if off > at {
                out.push(Chunk::Bytes(at, off));
            }
            let w = &p.bytes[off..off + word];
            let mut buf = [0u8; 8];
            let shift = 64 - 8 * word as u32;
            let addend = if self.big {
                buf[8 - word..].copy_from_slice(w);
                i64::from_be_bytes(buf) << shift >> shift
            } else {
                buf[..word].copy_from_slice(w);
                i64::from_le_bytes(buf) << shift >> shift
            };
            out.push(Chunk::Ptr(r.sym, addend));
            at = off + word;
        }
        if at < p.bytes.len() {
            out.push(Chunk::Bytes(at, p.bytes.len()));
        }
        Ok(out)
    }

    /// Define each data piece: every global first, so a piece may point
    /// at any other.
    fn data(&mut self) -> Result<(), NabiDiagnostic> {
        let mut made = Vec::new();
        // Objective-C metadata stays as the runtime and linker read it.
        let mut objc = Vec::new();
        for p in &self.u.pieces {
            let chunks = self.chunks(p)?;
            let ir = &self.ir;
            let tys: Vec<Ty> = chunks
                .iter()
                .map(|c| match c {
                    Chunk::Bytes(a, b) => ir.array(ir.int(8), (b - a) as u64),
                    Chunk::Ptr(..) => ir.ptr(),
                })
                .collect();
            let ty = ir.tuple(&tys, true);
            let first = p.syms[0];
            let s0 = &self.u.syms[first as usize];
            if self.vals[first as usize].is_some() {
                return Err(internal(&format!("data `{}` defined twice", s0.name)));
            }
            let g = ir.global(ty, &self.name(first));
            ir.set_align(g, 1 << p.align);
            self.link(g, first, s0.global, s0.weak);
            match p.sect {
                Sect::Const => {
                    ir.set_constant(g);
                    self.own_section(g, first, ".rodata", s0.weak);
                }
                Sect::DataConst => {
                    ir.set_constant(g);
                    self.own_section(g, first, ".data.rel.ro", s0.weak);
                }
                Sect::Data => self.own_section(g, first, ".data", s0.weak),
                Sect::Tls if self.macho => {
                    ir.set_section(g, "__DATA,__thread_data,thread_local_regular");
                }
                Sect::TlsVars => {
                    ir.set_section(g, "__DATA,__thread_vars,thread_local_variables");
                }
                Sect::Tls => {
                    ir.set_tls(g);
                    self.own_section(g, first, ".tdata", s0.weak);
                }
                Sect::Objc(part) => {
                    ir.set_section(g, objc_section(part));
                    if matches!(part, ObjcPart::Selrefs | ObjcPart::Classrefs) {
                        ir.set_external_init(g);
                    }
                    objc.push(g);
                }
                Sect::Text => return Err(internal("code in a data piece")),
            }
            self.vals[first as usize] = Some(g);
            for &s in &p.syms[1..] {
                if p.sect == Sect::Tls && !self.macho {
                    return Err(unsupported("two thread-locals at one address"));
                }
                let sy = &self.u.syms[s as usize];
                let a = self.ir.alias(ty, g, &self.name(s));
                self.link(a, s, sy.global, sy.weak);
                self.vals[s as usize] = Some(a);
            }
            made.push((g, chunks));
        }
        for ((g, chunks), p) in made.into_iter().zip(&self.u.pieces) {
            let mut vals = Vec::with_capacity(chunks.len());
            for c in chunks {
                vals.push(match c {
                    Chunk::Bytes(a, b) => self.ir.const_bytes(&p.bytes[a..b]),
                    Chunk::Ptr(s, addend) => {
                        let t = self.sym(s);
                        self.ir.const_offset(t, addend)
                    }
                });
            }
            let init = self.ir.const_tuple(&vals, true);
            self.ir.set_init(g, init);
        }
        self.ir.keep(&objc);
        Ok(())
    }

    /// Build the module: data, then each function.
    pub fn unit(&mut self, opt: &str) -> Result<(), NabiDiagnostic> {
        if self.t.object_format == ObjectFormat::Wasm {
            return Err(unsupported("wasm32 yet"));
        }
        let fns = self.functions(opt)?;
        self.data()?;
        self.di = Some(self.ir.di());
        let u = self.u;
        for (i, ((f, ..), (v, sig))) in u.funcs.iter().zip(&fns).enumerate() {
            self.at = i;
            Body::new(self, f, *v, sig).run()?;
        }
        if let Some(di) = self.di.take() {
            self.ir.di_finish(di);
        }
        Ok(())
    }

    /// The backtrace line table `t` (`crate::lines`), in the section
    /// nabic's own objects carry it in: the linker reads it, the image
    /// leaves it out.
    pub fn lines(&self, t: &[u8]) {
        let ir = &self.ir;
        let v = ir.const_bytes(t);
        let g = ir.global(ir.array(ir.int(8), t.len() as u64), "nabi.lines");
        ir.set_init(g, v);
        ir.set_constant(g);
        ir.set_linkage(g, sys::PRIVATE);
        ir.set_align(g, 1);
        if self.macho {
            ir.set_section(g, "__DWARF,__nabi_lines,regular,debug");
        } else {
            ir.set_section(g, if self.coff { ".nabilin" } else { ".nabi_lines" });
            ir.exclude(g);
        }
    }

    /// A new row of the current function; its id is its line number.
    pub fn row(&mut self, pos: Option<Pos>) -> u32 {
        self.rows.push((self.at, pos));
        self.rows.len() as u32
    }
}

/// A run of a piece: bytes `a..b`, or a pointer word to a symbol plus
/// an addend.
enum Chunk {
    Bytes(usize, usize),
    Ptr(SymId, i64),
}

const fn objc_section(p: ObjcPart) -> &'static str {
    match p {
        ObjcPart::Methname => "__TEXT,__objc_methname,cstring_literals",
        ObjcPart::Selrefs => "__DATA,__objc_selrefs,literal_pointers,no_dead_strip",
        ObjcPart::Classrefs => "__DATA,__objc_classrefs,regular,no_dead_strip",
        ObjcPart::Imageinfo => "__DATA,__objc_imageinfo,regular,no_dead_strip",
    }
}
