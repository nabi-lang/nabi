//! A codegen unit lowered for another code generator (`nabic-codegen-llvm`).
//!
//! Its functions as LIR and its data as sections with relocations, over
//! one symbol table. Everything the code generator contract leaves to
//! nabic (spec 8.11) is decided in the LIR: layouts, conventions, GC
//! frames, barriers, polls, checks, the C entries and thunks. The code
//! generator selects instructions, allocates registers, lays out frames
//! and writes the object.
//!
//! The LIR is the one nabic's own emitters take, with three differences
//! (`Ctx::foreign`): a frame lists its root words (no stack maps, which
//! need nabic's frame layout), no vector code (the code generator
//! vectorizes), and each call and function records the signature its
//! parts were placed from (`lir::SigShape`), so the code generator can
//! place them again where its own calling convention lowering does.

pub use crate::cc::{Leaf, Shape, SigLocs};
pub use crate::lines::Lines;
pub use crate::obj::objc::Part as ObjcPart;
pub use crate::obj::{RelKind, Reloc, Sect, Sym};

use crate::lir::{Func, SigShape, SymId};
use crate::{Options, cc, module};
use nabic_core::{HashMap, HashSet};
use nabic_diagnostic::{Code, NabiDiagnostic};
use nabic_mir::{MirModule, Target};

/// A lowered unit.
pub struct Unit {
    /// Each function, global or not, weak or not, in object order.
    pub funcs: Vec<(Func, bool, bool)>,
    /// Every symbol the functions and the data name (`Func::sym`,
    /// `lir::Callee::Sym`, `Reloc::sym`): defined by a piece or by a
    /// function here, else undefined.
    pub syms: Vec<Sym>,
    /// The data, split at its symbol definitions as nabic's own objects
    /// split it (no code).
    pub pieces: Vec<Piece>,
    /// Symbols that name code; the others name data.
    pub code: HashSet<SymId>,
    /// wasm32: undefined functions imported as `(module, name)`, and the
    /// symbols exported under their names.
    pub imports: HashMap<SymId, (String, String)>,
    pub exports: HashSet<SymId>,
}

/// Bytes of one data section from a symbol definition to the next.
pub struct Piece {
    pub sect: Sect,
    pub bytes: Vec<u8>,
    /// log2 of the alignment.
    pub align: u32,
    /// The symbols defined at its start, the first one names it.
    pub syms: Vec<SymId>,
    /// Pointer-sized words (`RelKind::Abs64`), the addend in place.
    pub relocs: Vec<Reloc>,
}

/// Where `s` puts each part on target `t`, as the LIR placed it.
#[must_use]
pub fn place(t: &Target, s: &SigShape) -> Option<SigLocs> {
    let conv = cc::Conv::of(t)?;
    Some(cc::assign(
        conv,
        &s.params,
        s.ret.as_ref(),
        s.sret,
        s.variadic_from,
    ))
}

/// `f`'s slots in one block, as the native frame lays them out (slots
/// never live at once share memory): each slot's offset and the size.
#[must_use]
pub fn frame(f: &Func, ptr: u32) -> (Vec<u32>, u32) {
    let l = crate::frame::layout(f, &|_| false, (0, u32::MAX, 0), ptr);
    (l.off, l.end)
}

/// Lower unit `u` of `plan` (the module must be one `unsupported`
/// accepts, the unit not the glue).
pub fn lower_unit(
    module: &MirModule,
    opts: &Options,
    sources: &nabic_diagnostic::SourceMap,
    plan: &nabic_codegen::units::Plan,
    u: usize,
) -> Result<Unit, NabiDiagnostic> {
    let internal =
        |why: String| NabiDiagnostic::error(Code::INTERNAL, nabic_diagnostic::Span::DUMMY, why);
    if plan.units[u].glue {
        return Err(internal("the glue unit is always nabic's own".to_owned()));
    }
    let unit = module::UnitArgs {
        core: &plan.core,
        u,
        glue: false,
        tables: &plan.gc_tables,
    };
    let mut funcs = Vec::new();
    let mut c = module::compile(
        module,
        opts,
        sources,
        Some(&unit),
        &mut |_, f| funcs.push(f.clone()),
        false,
        true,
    );
    if let Some(d) = nabic_codegen::codegen_error(std::mem::take(&mut c.errors)) {
        return Err(d);
    }
    let name = &plan.units[u].name;
    if c.gc_types.len() != plan.gc_tables.len() {
        return Err(internal(format!(
            "unit `{name}` made a GC type its plan lacks"
        )));
    }
    if c.obj
        .sects
        .get(&Sect::Text)
        .is_some_and(|s| !s.data.is_empty())
    {
        return Err(internal(format!(
            "unit `{name}` defined code outside a function"
        )));
    }
    crate::obj::objc::define(&mut c.obj);
    let obj = c.obj;
    let (split, _) = obj.pieces();
    let pieces = split
        .into_iter()
        .map(|p| Piece {
            sect: p.sect,
            bytes: obj.sects[&p.sect].data[p.start as usize..p.end as usize].to_vec(),
            align: p.align,
            syms: p.syms,
            relocs: p.relocs,
        })
        .collect();
    let funcs = funcs
        .into_iter()
        .map(|f| {
            let s = &obj.syms[f.sym as usize];
            let (global, weak) = (s.global, s.weak);
            (f, global, weak)
        })
        .collect();
    let (imports, exports) = obj.wasm.map_or_default(|w| (w.imports, w.exports));
    Ok(Unit {
        funcs,
        syms: obj.syms,
        pieces,
        code: c.code,
        imports,
        exports,
    })
}
