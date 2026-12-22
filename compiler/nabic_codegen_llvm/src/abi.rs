//! A LIR signature as an LLVM function type whose lowering puts each
//! part where the LIR placed it.
//!
//! nabic's conventions place an aggregate leaf by leaf as LLVM lowers a
//! first-class aggregate (`cc`), so each parameter becomes the LLVM type
//! of its shape: a scalar, an array of one kind (consecutive registers),
//! a literal struct of its leaves, `i128`, a 16-byte vector, or a pointer
//! to a `byval` copy; a hidden result is an `sret` pointer.

use crate::ir::{Ir, Ty};
use crate::sys;
use nabic_codegen_native::foreign::{Shape, SigLocs};
use nabic_codegen_native::lir::{K, Loc, Part, SigShape};
use nabic_mir::{ObjectFormat, Target};

/// How one LLVM parameter or result carries its parts.
#[derive(Clone, Debug)]
pub enum Form {
    /// One scalar.
    Scalar,
    /// `[n x k]`.
    Array,
    /// `{k, ..}`.
    Struct,
    /// Two words as one `i128` (low word first in memory order).
    Wide,
    /// A 16-byte C vector, moved through memory.
    Vector,
    /// A pointer to a copy, its parts the copy's words.
    Byval { align: u32 },
    /// The hidden result pointer.
    Sret,
}

#[derive(Clone, Debug)]
pub struct Arg {
    pub form: Form,
    pub ty: Ty,
    pub parts: Vec<Part>,
    /// A narrow integer's extension (`signext` / `zeroext`).
    pub ext: Option<&'static str>,
    /// What a `byval` or `sret` pointer points to.
    pub pointee: Option<Ty>,
}

pub struct Sig {
    pub fty: Ty,
    pub args: Vec<Arg>,
    pub ret: Option<Arg>,
    pub cc: u32,
}

pub fn k_ty(ir: &Ir, k: K) -> Ty {
    match k {
        K::I8 => ir.int(8),
        K::I16 => ir.int(16),
        K::I32 => ir.int(32),
        K::I64 => ir.int(64),
        K::F32 => ir.f32(),
        K::F64 => ir.f64(),
    }
}

/// The extension a scalar part takes into its register, as clang marks
/// it. AAPCS64 and the Microsoft x64 ABI leave a narrow value's upper
/// bits unspecified; Apple's arm64 ABI extends it.
fn ext(t: &Target, p: Part) -> Option<&'static str> {
    let by = |signed: bool| Some(if signed { "signext" } else { "zeroext" });
    let apple = t.object_format == ObjectFormat::MachO;
    let coff = t.object_format == ObjectFormat::Coff;
    match (p.k, t.arch.as_str()) {
        (K::I8 | K::I16, "aarch64") if !apple => None,
        (K::I8 | K::I16, "x86_64") if coff => None,
        (K::I8 | K::I16, _) | (K::I32, "powerpc64" | "s390x") => by(p.signed),
        // RISC-V keeps 32-bit values sign-extended, unsigned ones too.
        (K::I32, "riscv64") => by(true),
        _ => None,
    }
}

fn arg(ir: &Ir, t: &Target, sh: &Shape, parts: &[Part]) -> Arg {
    let ks: Vec<Ty> = parts.iter().map(|p| k_ty(ir, p.k)).collect();
    let mut pointee = None;
    let (form, ty) = if sh.byval {
        let word = t.pointer_width / 8;
        let size = sh.leaves.last().map_or(0, |l| l.off + word);
        pointee = Some(ir.array(ir.int(8), u64::from(size)));
        let form = Form::Byval {
            align: sh.align.max(word),
        };
        (form, ir.ptr())
    } else if sh.vector {
        (Form::Vector, ir.vector(ir.int(32), 4))
    } else if parts.len() == 1 && !sh.aggregate && !sh.array {
        (Form::Scalar, ks[0])
    } else if sh.array && parts.windows(2).all(|w| w[0].k == w[1].k) && !parts.is_empty() {
        (Form::Array, ir.array(ks[0], parts.len() as u64))
    } else if !sh.aggregate && sh.align == 16 && parts.len() == 2 && parts[0].k == K::I64 {
        (Form::Wide, ir.int(128))
    } else {
        (Form::Struct, ir.tuple(&ks, false))
    };
    let ext = match form {
        Form::Scalar => ext(t, parts[0]),
        _ => None,
    };
    Arg {
        form,
        ty,
        parts: parts.to_vec(),
        ext,
        pointee,
    }
}

/// The LLVM signature of `s`, placed as `locs`; `pop` bytes of stack
/// arguments the callee pops.
pub fn sig(ir: &Ir, t: &Target, s: &SigShape, locs: &SigLocs, pop: u32) -> Sig {
    let mut args = Vec::new();
    if s.sret {
        let part = Part {
            loc: Loc::Sret,
            k: if t.pointer_width == 32 {
                K::I32
            } else {
                K::I64
            },
            signed: false,
        };
        let size = s
            .ret
            .as_ref()
            .and_then(|r| r.leaves.iter().map(|l| l.off + l.k.size()).max())
            .unwrap_or(0);
        args.push(Arg {
            form: Form::Sret,
            ty: ir.ptr(),
            parts: vec![part],
            ext: None,
            pointee: Some(ir.array(ir.int(8), u64::from(size))),
        });
    }
    for (sh, parts) in s.params.iter().zip(&locs.params) {
        args.push(arg(ir, t, sh, parts));
    }
    let ret = match (&locs.ret, &s.ret) {
        (Some(parts), Some(sh)) if !parts.is_empty() => Some(arg(ir, t, sh, parts)),
        _ => None,
    };
    let fixed: Vec<Ty> = args
        .iter()
        .take(
            s.variadic_from
                .map_or(usize::MAX, |n| n + usize::from(s.sret)),
        )
        .map(|a| a.ty)
        .collect();
    let rt = ret.as_ref().map_or_else(|| ir.void(), |r| r.ty);
    let fty = ir.func(rt, &fixed, s.variadic_from.is_some());
    // i386 Windows: a callee that pops its arguments is `stdcall`; the
    // System V callee popping only the hidden pointer is LLVM's `sret`.
    let cc = if pop > 0 && t.arch == "x86" && t.os == "windows" {
        sys::X86_STDCALL
    } else {
        0
    };
    Sig { fty, args, ret, cc }
}

/// The attributes of `s` on a function or call: `set(index, name, type)`
/// with index 0 the result, `i + 1` parameter `i`.
pub fn attrs(s: &Sig, mut set: impl FnMut(u32, &'static str, Option<Ty>, u64)) {
    for (i, a) in s.args.iter().enumerate() {
        let at = i as u32 + 1;
        match a.form {
            Form::Sret => set(at, "sret", a.pointee, 0),
            Form::Byval { align, .. } => {
                set(at, "byval", a.pointee, 0);
                set(at, "align", None, u64::from(align));
            }
            _ => {}
        }
        if let Some(e) = a.ext {
            set(at, e, None, 0);
        }
    }
    if let Some(e) = s.ret.as_ref().and_then(|r| r.ext) {
        set(0, e, None, 0);
    }
}
