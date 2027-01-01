//! `<unit>.nabimir`: the optimized MIR of one codegen unit, as nabic
//! hands it to a separately installed code generator
//! (`nabic-codegen-<name>`, spec 8.11.13 and 9.11).
//!
//! `write` makes the file of unit `u` of a plan; `read` gives back the
//! module, plan, options and source map the native backend compiles that
//! unit from, so an object made from the file is the one nabic makes in
//! process. Besides what the native backend reads, the file carries what
//! a backend of its own would otherwise derive: each type's layout, each
//! function's and static's symbol.

// One letter per encoding, as the spec writes them (`u`, `b`, `w`, ..).
#![allow(clippy::many_single_char_names)]

mod read;
#[cfg(test)]
mod tests;
mod write;

pub use read::read;
pub use write::write;

use nabic_codegen::units::Plan;
use nabic_diagnostic::SourceMap;
use nabic_mir::MirModule;

/// The file's first bytes.
pub const MAGIC: &[u8; 4] = b"NABM";

/// The format version this nabic writes and reads. While the major is 0
/// a reader takes only this exact version.
pub const MAJOR: u16 = 0;
pub const MINOR: u16 = 2;

/// `<major>.<minor>`, as `nabic-codegen-<name> --version` names it.
#[must_use]
pub fn version() -> String {
    format!("{MAJOR}.{MINOR}")
}

/// Section kinds (the section table's `kind`).
mod kind {
    pub const STRINGS: u32 = 1;
    pub const FILES: u32 = 2;
    pub const UNIT: u32 = 3;
    pub const TARGET: u32 = 4;
    pub const STRUCTS: u32 = 5;
    pub const TYPES: u32 = 6;
    pub const GC_TYPES: u32 = 7;
    pub const STATICS: u32 = 8;
    pub const FUNCTIONS: u32 = 9;
    pub const DEBUG: u32 = 10;
}

/// The byte each value of a fieldless enum is written as: its index here.
mod tags {
    use nabic_hir::CKind;
    use nabic_ir_common::{FnRole, Inline, Linkage, PrimOp, PrimTy};

    pub const PRIMS: [PrimTy; 16] = [
        PrimTy::I8,
        PrimTy::I16,
        PrimTy::I32,
        PrimTy::I64,
        PrimTy::Isize,
        PrimTy::U8,
        PrimTy::U16,
        PrimTy::U32,
        PrimTy::U64,
        PrimTy::Usize,
        PrimTy::F32,
        PrimTy::F64,
        PrimTy::Bool,
        PrimTy::CChar,
        PrimTy::Char,
        PrimTy::Str,
    ];

    pub const OPS: [PrimOp; 32] = [
        PrimOp::Add,
        PrimOp::Sub,
        PrimOp::Mul,
        PrimOp::Div,
        PrimOp::Rem,
        PrimOp::Mod,
        PrimOp::Neg,
        PrimOp::Not,
        PrimOp::BitAnd,
        PrimOp::BitOr,
        PrimOp::BitXor,
        PrimOp::Shl,
        PrimOp::Shr,
        PrimOp::Eq,
        PrimOp::Ne,
        PrimOp::Lt,
        PrimOp::Le,
        PrimOp::Gt,
        PrimOp::Ge,
        PrimOp::LogicalAnd,
        PrimOp::LogicalOr,
        PrimOp::LogicalNot,
        PrimOp::Sqrt,
        PrimOp::WrappingAdd,
        PrimOp::WrappingSub,
        PrimOp::WrappingMul,
        PrimOp::CountOnes,
        PrimOp::LeadingZeros,
        PrimOp::TrailingZeros,
        PrimOp::SwapBytes,
        PrimOp::RotateLeft,
        PrimOp::Index,
    ];

    pub const LINKAGES: [Linkage; 3] = [Linkage::Defined, Linkage::Extern, Linkage::Prebuilt];

    pub const ROLES: [FnRole; 4] = [
        FnRole::Plain,
        FnRole::Main,
        FnRole::AnyDispatcher,
        FnRole::C,
    ];

    pub const INLINES: [Inline; 5] = [
        Inline::Auto,
        Inline::Hint,
        Inline::Always,
        Inline::Never,
        Inline::Cold,
    ];

    pub const CKINDS: [CKind; 6] = [
        CKind::Plain,
        CKind::F16,
        CKind::BF16,
        CKind::Simd,
        CKind::Mask,
        CKind::Int128,
    ];

    pub const OPT_LEVELS: [&str; 6] = ["0", "1", "2", "3", "s", "z"];

    pub const ATOMICS: [&str; 9] = [
        "load", "store", "cas", "xchg", "add", "sub", "and", "or", "xor",
    ];

    pub const ORDERS: [&str; 5] = ["relaxed", "acquire", "release", "acq_rel", "seq_cst"];

    /// `v`'s byte. Every value is listed: a new variant fails the
    /// round-trip tests until it is.
    pub fn index<T: PartialEq + std::fmt::Debug>(all: &[T], v: &T) -> u8 {
        let i = all
            .iter()
            .position(|x| x == v)
            .unwrap_or_else(|| panic!("{v:?} has no nabi-mir tag"));
        u8::try_from(i).expect("a byte")
    }
}

/// The build options a unit's code depends on.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Options {
    /// `0`..`3`, `s` or `z`.
    pub opt_level: String,
    pub overflow_checks: bool,
    /// `-C gc-load-barrier`.
    pub load_barrier: bool,
    /// `-g`.
    pub debug: bool,
}

/// What `write` writes a unit from.
pub struct Input<'a> {
    /// The optimized module the plan was made of.
    pub module: &'a MirModule,
    pub plan: &'a Plan,
    /// The unit, an index into `plan.units`; never the glue unit.
    pub unit: usize,
    pub options: &'a Options,
    pub sources: &'a SourceMap,
    /// `nabic <version> (<compiler id>)`.
    pub producer: &'a str,
}

/// A unit read back: compile unit 0 of `plan` of `module`.
pub struct Unit {
    pub producer: String,
    /// The unit's home module (`Unit::name` of the plan).
    pub name: String,
    pub options: Options,
    /// The unit's functions (bodies of its own, declarations of the rest),
    /// every static, and the module-wide tables its code reads.
    pub module: MirModule,
    /// A plan of this one unit.
    pub plan: Plan,
    /// The source files positions name (paths only), with the build's
    /// path remapping.
    pub sources: SourceMap,
}

/// Why a file could not be read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    /// Not a nabi-mir file.
    Magic,
    /// A version this reader does not read: the file's.
    Version(u16, u16),
    /// Malformed: what was being read.
    Malformed(String),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Magic => write!(f, "not a nabi-mir file (no `NABM` header)"),
            Self::Version(a, b) => write!(
                f,
                "nabi-mir format {a}.{b}; this code generator reads {}",
                version()
            ),
            Self::Malformed(what) => write!(f, "malformed nabi-mir file: {what}"),
        }
    }
}

impl std::error::Error for Error {}
