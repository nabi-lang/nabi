//! Line coverage (`nabic test --coverage`).
//!
//! A counter per source line of the package's own functions, bumped
//! where the line's code starts in each block. The counters are one
//! `u64` array static; the entry point hands it to the runtime
//! (`nabi_cov_register`), which writes it out when the process exits.
//! Plain MIR, so every backend gets it; the volatile load and store keep
//! optimization from dropping or merging a bump.

use crate::{LocalDecl, MirFunction, MirModule, MirStaticDef, MirTy, Operand, RValue, Statement};
use nabic_core::HashMap;
use nabic_ir_common::{
    Abi, ConstVal, FnFacts, FnRole, FunctionId, Linkage, LocalId, PrimOp, PrimTy,
};

/// The counter array.
pub const COUNTERS: &str = "__nabi_cov";
/// The runtime function the entry point calls: `(counters, len)`.
pub const REGISTER: &str = "nabi_cov_register";

/// Count the lines of `m` in the files `own` accepts (by `Span::file`).
///
/// The `(file, line)` of each counter, by index. Nothing changes when no
/// line is counted or there is no entry point to register the counters.
pub fn instrument(m: &mut MirModule, own: impl Fn(u32) -> bool) -> Vec<(u32, u32)> {
    let Some(main) = m
        .functions
        .iter()
        .position(|f| f.facts.role == FnRole::Main && f.facts.linkage == Linkage::Defined)
    else {
        return Vec::new();
    };
    let mut lines: Vec<(u32, u32)> = Vec::new();
    let mut index: HashMap<(u32, u32), u32> = HashMap::default();
    for f in &mut m.functions {
        let counted = f.facts.linkage == Linkage::Defined
            && f.facts.role != FnRole::C
            && !f.blocks.is_empty()
            && own(f.span.file);
        if counted {
            count(f, &own, &mut lines, &mut index);
        }
    }
    if lines.is_empty() {
        return lines;
    }
    let n = u32::try_from(lines.len()).expect("counter count");
    m.statics.push(MirStaticDef {
        name: COUNTERS.to_owned(),
        ty: MirTy::Array(Box::new(u64_()), n),
        init: ConstVal::Bytes(vec![0; lines.len() * 8]),
        is_mut: true,
        is_extern: false,
        dll_import: false,
        init_fn: None,
        c: None,
        span: nabic_diagnostic::Span::DUMMY,
    });
    let next = m.functions.iter().map(|f| f.id.0 + 1).max().unwrap_or(0);
    let register = FunctionId(next);
    m.functions.push(register_decl(register));
    let f = &mut m.functions[main];
    let (at, unit) = (local(f, usize_()), local(f, MirTy::Unit));
    let call = [
        Statement::Assign {
            target: at,
            rvalue: RValue::StaticAddr(COUNTERS.to_owned()),
        },
        Statement::Assign {
            target: unit,
            rvalue: RValue::Call {
                callee: register,
                args: vec![
                    Operand::Copy(at),
                    Operand::Const(ConstVal::UInt {
                        value: u128::from(n),
                        ty: PrimTy::Usize,
                    }),
                ],
                ret_ty: MirTy::Unit,
            },
        },
    ];
    f.blocks[0].stmts.splice(0..0, call);
    lines
}

/// Bump a line's counter after each `Loc` that starts it in a block.
fn count(
    f: &mut MirFunction,
    own: &impl Fn(u32) -> bool,
    lines: &mut Vec<(u32, u32)>,
    index: &mut HashMap<(u32, u32), u32>,
) {
    for b in 0..f.blocks.len() {
        let stmts = std::mem::take(&mut f.blocks[b].stmts);
        let mut out = Vec::with_capacity(stmts.len());
        let mut last = None;
        for s in stmts {
            let at = match &s {
                Statement::Loc(span, _) if span.line != 0 && own(span.file) => {
                    Some((span.file, span.line))
                }
                _ => None,
            };
            out.push(s);
            let Some(key) = at.filter(|k| last != Some(*k)) else {
                continue;
            };
            last = Some(key);
            let i = *index.entry(key).or_insert_with(|| {
                lines.push(key);
                u32::try_from(lines.len() - 1).expect("counter index")
            });
            bump(f, &mut out, i);
        }
        f.blocks[b].stmts = out;
    }
}

/// `counters[i] += 1`, wrapping, through volatile accesses.
fn bump(f: &mut MirFunction, out: &mut Vec<Statement>, i: u32) {
    let (base, at, old, new) = (
        local(f, usize_()),
        local(f, usize_()),
        local(f, u64_()),
        local(f, u64_()),
    );
    out.extend([
        Statement::Assign {
            target: base,
            rvalue: RValue::StaticAddr(COUNTERS.to_owned()),
        },
        Statement::Assign {
            target: at,
            rvalue: RValue::BinOp {
                op: PrimOp::WrappingAdd,
                op_ty: usize_(),
                lhs: Operand::Copy(base),
                rhs: Operand::Const(ConstVal::UInt {
                    value: u128::from(i) * 8,
                    ty: PrimTy::Usize,
                }),
            },
        },
        Statement::Assign {
            target: old,
            rvalue: RValue::RawLoad {
                addr: Operand::Copy(at),
                ty: u64_(),
                volatile: true,
            },
        },
        Statement::Assign {
            target: new,
            rvalue: RValue::BinOp {
                op: PrimOp::WrappingAdd,
                op_ty: u64_(),
                lhs: Operand::Copy(old),
                rhs: Operand::Const(ConstVal::UInt {
                    value: 1,
                    ty: PrimTy::U64,
                }),
            },
        },
        Statement::RawStore {
            addr: Operand::Copy(at),
            value: Operand::Copy(new),
            ty: u64_(),
            volatile: true,
        },
    ]);
}

fn local(f: &mut MirFunction, ty: MirTy) -> LocalId {
    let id = LocalId(u32::try_from(f.locals.len()).expect("LocalId overflow"));
    f.locals.push(LocalDecl { id, name: None, ty });
    id
}

const fn u64_() -> MirTy {
    MirTy::Prim(PrimTy::U64)
}

const fn usize_() -> MirTy {
    MirTy::Prim(PrimTy::Usize)
}

/// `extern "C" fn nabi_cov_register(counters: usize, len: usize)`.
fn register_decl(id: FunctionId) -> MirFunction {
    let param = |i| LocalDecl {
        id: LocalId(i),
        name: None,
        ty: usize_(),
    };
    MirFunction {
        id,
        def_id: None,
        name: REGISTER.to_owned(),
        params: vec![LocalId(0), LocalId(1)],
        locals: vec![param(0), param(1)],
        blocks: Vec::new(),
        param_tys: vec![usize_(), usize_()],
        ret_ty: MirTy::Unit,
        span: nabic_diagnostic::Span::DUMMY,
        facts: FnFacts {
            linkage: Linkage::Extern,
            abi: Abi::C {
                variadic: false,
                system: false,
            },
            ..FnFacts::default()
        },
        strips: Vec::new(),
        handed: Vec::new(),
        pins: Vec::new(),
        dbg: crate::FnDbg::default(),
    }
}

#[cfg(test)]
mod tests {
    use super::{COUNTERS, instrument};
    use crate::{BasicBlock, MirFunction, MirModule, MirTy, Scope, Statement, Terminator};
    use nabic_diagnostic::Span;
    use nabic_ir_common::{BlockId, FnFacts, FnRole, FunctionId};

    fn at(file: u32, line: u32) -> Statement {
        Statement::Loc(
            Span {
                file,
                line,
                ..Span::DUMMY
            },
            Scope::default(),
        )
    }

    fn func(id: u32, file: u32, role: FnRole, stmts: Vec<Statement>) -> MirFunction {
        MirFunction {
            id: FunctionId(id),
            def_id: None,
            name: format!("f{id}"),
            params: Vec::new(),
            locals: Vec::new(),
            blocks: vec![BasicBlock {
                id: BlockId(0),
                params: Vec::new(),
                stmts,
                terminator: Terminator::Return(None),
            }],
            param_tys: Vec::new(),
            ret_ty: MirTy::Unit,
            span: Span {
                file,
                line: 1,
                ..Span::DUMMY
            },
            facts: FnFacts {
                role,
                ..FnFacts::default()
            },
            strips: Vec::new(),
            handed: Vec::new(),
            pins: Vec::new(),
            dbg: crate::FnDbg::default(),
        }
    }

    /// A line counts once per block; other files' lines and functions
    /// are left alone; the entry point registers the array.
    #[test]
    fn counts_own_lines() {
        let mut m = MirModule {
            functions: vec![
                func(0, 9, FnRole::Main, vec![at(9, 1)]),
                func(
                    1,
                    1,
                    FnRole::Plain,
                    vec![at(1, 3), at(1, 3), at(1, 4), at(2, 7)],
                ),
                func(2, 2, FnRole::Plain, vec![at(2, 8)]),
            ],
            ..MirModule::default()
        };
        let lines = instrument(&mut m, |f| f == 1);
        assert_eq!(lines, [(1, 3), (1, 4)]);
        let s = m.statics.iter().find(|s| s.name == COUNTERS).unwrap();
        assert_eq!(s.ty, MirTy::Array(Box::new(super::u64_()), 2));
        let stores = |f: &MirFunction| {
            f.blocks[0]
                .stmts
                .iter()
                .filter(|s| matches!(s, Statement::RawStore { volatile: true, .. }))
                .count()
        };
        assert_eq!(stores(&m.functions[1]), 2);
        assert_eq!(stores(&m.functions[2]), 0);
        assert!(matches!(
            m.functions[0].blocks[0].stmts[1],
            Statement::Assign {
                rvalue: crate::RValue::Call { .. },
                ..
            }
        ));
        assert_eq!(m.functions.last().unwrap().name, super::REGISTER);
    }

    /// No entry point: nothing is counted.
    #[test]
    fn needs_main() {
        let mut m = MirModule {
            functions: vec![func(0, 1, FnRole::Plain, vec![at(1, 3)])],
            ..MirModule::default()
        };
        assert_eq!(instrument(&mut m, |_| true), [] as [(u32, u32); 0]);
        assert!(m.statics.is_empty());
    }
}
