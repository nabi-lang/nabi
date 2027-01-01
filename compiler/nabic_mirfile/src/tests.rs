//! A unit's file reads back to what it was written from, and a broken
//! file is an error, never a panic. The corpus round trips (every object
//! format, objects compared) are in `nabic`'s `tests/main/mirfile.rs`.

use crate::{Error, Input, MAJOR, MINOR, Options, read, write};
use nabic_codegen::units::{Plan, PlanOptions, plan};
use nabic_diagnostic::{SourceMap, Span};
use nabic_ir_common::{
    Abi, BlockId, ConstVal, FnFacts, FunctionId, Linkage, LocalId, PrimOp, PrimTy,
};
use nabic_mir::{
    BasicBlock, LocalDecl, MirFunction, MirModule, MirStaticDef, MirTy, Operand, RValue, Statement,
    Target, Terminator, UnionKind,
};

fn func(id: u32, name: &str, blocks: Vec<BasicBlock>, linkage: Linkage) -> MirFunction {
    MirFunction {
        id: FunctionId(id),
        def_id: None,
        name: name.to_owned(),
        params: vec![LocalId(0)],
        locals: vec![
            LocalDecl {
                id: LocalId(0),
                name: Some("x".to_owned()),
                ty: MirTy::Prim(PrimTy::I64),
            },
            LocalDecl {
                id: LocalId(1),
                name: None,
                ty: MirTy::Tuple(vec![MirTy::Prim(PrimTy::Str), MirTy::GcRef]),
            },
        ],
        blocks,
        param_tys: vec![MirTy::Prim(PrimTy::I64)],
        ret_ty: MirTy::Prim(PrimTy::I64),
        span: Span {
            start: 3,
            end: 9,
            line: 2,
            col: 4,
            file: 1,
        },
        facts: FnFacts {
            linkage,
            abi: if linkage == Linkage::Extern {
                Abi::C {
                    variadic: false,
                    system: false,
                }
            } else {
                Abi::Nabi
            },
            ..FnFacts::default()
        },
        strips: vec![1],
        handed: Vec::new(),
        pins: vec![LocalId(1)],
        dbg: nabic_mir::FnDbg::default(),
    }
}

/// A module of `f` (calling `labs`, writing a static) and `other::g`.
fn module() -> (MirModule, SourceMap) {
    let x = Operand::Copy(LocalId(0));
    let sum = MirTy::Tuple(vec![
        MirTy::Prim(PrimTy::I32),
        MirTy::Union(vec![(1, MirTy::GcRef)], 1, UnionKind::Sum),
    ]);
    let body = vec![
        BasicBlock {
            id: BlockId(0),
            params: Vec::new(),
            stmts: vec![
                Statement::Loc(
                    Span {
                        start: 10,
                        end: 20,
                        line: 3,
                        col: 5,
                        file: 1,
                    },
                    nabic_mir::Scope { id: 1, parent: 0 },
                ),
                Statement::Assign {
                    target: LocalId(0),
                    rvalue: RValue::Call {
                        callee: FunctionId(2),
                        args: vec![x.clone()],
                        ret_ty: MirTy::Prim(PrimTy::I64),
                    },
                },
                Statement::Assign {
                    target: LocalId(0),
                    rvalue: RValue::BinOp {
                        op: PrimOp::RotateLeft,
                        op_ty: MirTy::Prim(PrimTy::U64),
                        lhs: x.clone(),
                        rhs: Operand::Const(ConstVal::Int {
                            value: -(1 << 100),
                            ty: PrimTy::I64,
                        }),
                    },
                },
                Statement::Assign {
                    target: LocalId(0),
                    rvalue: RValue::SizeOf {
                        ty: sum,
                        align: true,
                    },
                },
                Statement::Assign {
                    target: LocalId(0),
                    rvalue: RValue::Select {
                        cond: Operand::Const(ConstVal::Bool(true)),
                        ty: MirTy::Prim(PrimTy::I64),
                        then: x.clone(),
                        other: Operand::Const(ConstVal::Int {
                            value: -7,
                            ty: PrimTy::I64,
                        }),
                    },
                },
                Statement::StaticStore {
                    name: "COUNT".to_owned(),
                    value: Operand::Const(ConstVal::Str("é".to_owned())),
                    ty: MirTy::Prim(PrimTy::I64),
                },
            ],
            terminator: Terminator::Goto {
                target: BlockId(1),
                args: vec![x.clone()],
            },
        },
        BasicBlock {
            id: BlockId(1),
            params: vec![LocalId(0)],
            stmts: Vec::new(),
            terminator: Terminator::Return(Some(x)),
        },
    ];
    let mut m = MirModule {
        target: Target::builtin("x86_64-unknown-linux-gnu"),
        ..MirModule::default()
    };
    m.functions = vec![
        func(0, "f", body, Linkage::Defined),
        func(1, "other::g", Vec::new(), Linkage::Defined),
        func(2, "labs", Vec::new(), Linkage::Extern),
    ];
    m.functions[1].blocks = vec![BasicBlock {
        id: BlockId(0),
        params: Vec::new(),
        stmts: Vec::new(),
        terminator: Terminator::Unreachable,
    }];
    m.statics = vec![MirStaticDef {
        name: "COUNT".to_owned(),
        ty: MirTy::Prim(PrimTy::I64),
        init: ConstVal::UInt {
            value: u128::MAX,
            ty: PrimTy::U64,
        },
        is_mut: true,
        is_extern: false,
        dll_import: false,
        init_fn: None,
        c: None,
        span: Span::DUMMY,
    }];
    m.link.packages = vec![(String::new(), "1234abcd".to_owned())];
    m.struct_keys.insert(7, "S".to_owned());
    let mut sources = SourceMap::new();
    sources.add("src/main.nabi".to_owned(), "text".to_owned());
    sources.set_remap(vec![("src".into(), "/x".to_owned())]);
    let pair = MirTy::Tuple(vec![MirTy::GcRef, MirTy::Unit]);
    m.heap_names = Some(vec![(pair, "captures of f".to_owned())]);
    (m, sources)
}

fn options() -> Options {
    Options {
        opt_level: "2".to_owned(),
        overflow_checks: true,
        load_barrier: false,
        debug: true,
    }
}

fn unit_of(p: &Plan, name: &str) -> usize {
    p.units.iter().position(|u| u.name == name).unwrap()
}

fn file() -> Vec<u8> {
    let (m, sources) = module();
    let p = plan(
        &m,
        &PlanOptions {
            salt: "t",
            debug: true,
            sources: &sources,
        },
    );
    write(&Input {
        module: &m,
        plan: &p,
        unit: unit_of(&p, "<root>"),
        options: &options(),
        sources: &sources,
        producer: "nabic test",
    })
    .unwrap()
}

#[test]
fn a_unit_reads_back() {
    let (m, sources) = module();
    let bytes = file();
    assert_eq!(&bytes[..4], b"NABM");
    let u = read(&bytes).unwrap();
    assert_eq!(u.producer, "nabic test");
    assert_eq!(u.name, "<root>");
    assert_eq!(u.options, options());
    // The unit's own function, then what it calls; not `g`.
    let names: Vec<&str> = u.module.functions.iter().map(|f| f.name.as_str()).collect();
    assert_eq!(names, ["f", "labs"]);
    assert_eq!(u.plan.core.own, [vec![FunctionId(0)]]);
    assert_eq!(u.plan.core.refs, [vec![FunctionId(2)]]);
    let f = &u.module.functions[0];
    assert_eq!(format!("{f:?}"), format!("{:?}", m.functions[0]));
    assert!(u.module.functions[1].blocks.is_empty());
    assert_eq!(
        format!("{:?}", u.module.statics),
        format!("{:?}", m.statics)
    );
    assert_eq!(u.module.target, m.target);
    assert_eq!(u.module.struct_keys, m.struct_keys);
    assert_eq!(u.module.heap_names, m.heap_names);
    assert_eq!(u.sources.path(1), Some("src/main.nabi"));
    assert_eq!(u.sources.remap_rules(), sources.remap_rules());
    // And writes the same bytes again.
    let again = write(&Input {
        module: &u.module,
        plan: &u.plan,
        unit: 0,
        options: &u.options,
        sources: &u.sources,
        producer: &u.producer,
    })
    .unwrap();
    assert_eq!(again, bytes);
}

#[test]
fn the_glue_is_never_written() {
    let (m, sources) = module();
    let p = plan(
        &m,
        &PlanOptions {
            salt: "t",
            debug: false,
            sources: &sources,
        },
    );
    let e = write(&Input {
        module: &m,
        plan: &p,
        unit: unit_of(&p, "<glue>"),
        options: &options(),
        sources: &sources,
        producer: "",
    })
    .err()
    .unwrap();
    assert!(e.contains("glue"), "{e}");
}

#[test]
fn other_versions_and_broken_files_are_errors() {
    let bytes = file();
    assert_eq!(read(b"ELF").err(), Some(Error::Magic));
    let mut v = bytes.clone();
    v[4..6].copy_from_slice(&(MAJOR + 1).to_le_bytes());
    assert_eq!(read(&v).err(), Some(Error::Version(MAJOR + 1, MINOR)));
    assert!(
        Error::Version(1, 0)
            .to_string()
            .contains(&format!("reads {MAJOR}.{MINOR}"))
    );
    // Cut anywhere, or a byte changed: an error or a unit, never a panic.
    for n in 0..bytes.len() {
        assert!(read(&bytes[..n]).is_err(), "cut at {n}");
        let mut b = bytes.clone();
        b[n] ^= 0x5a;
        let _ = read(&b);
    }
}
