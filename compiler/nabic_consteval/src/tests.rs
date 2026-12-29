use crate::{Bodies, Callee, Interp, Stop, Value};
use nabic_core::HashMap;
use nabic_diagnostic::Span;
use nabic_hir::{HirBlock, HirExpr, HirExprKind, HirFunction, HirStmt, HirTy};
use nabic_ir_common::{ConstVal, FunctionId, LocalId, PrimOp, PrimTy};
use std::rc::Rc;

/// Functions by id; `std` ones are the standard library's.
struct Fns(
    HashMap<FunctionId, (Rc<HirFunction>, bool)>,
    Vec<(u32, String)>,
);

impl Bodies for Fns {
    fn callee(&mut self, id: FunctionId) -> Callee {
        if let Some((_, name)) = self.1.iter().find(|(i, _)| *i == id.0) {
            return Callee::Extern(name.clone());
        }
        match self.0.get(&id) {
            Some((f, std)) => Callee::Body(Rc::clone(f), *std),
            None => Callee::Refused("calls a function".to_owned()),
        }
    }
}

fn at(line: u32) -> Span {
    Span {
        line,
        col: 1,
        ..Span::default()
    }
}

fn e(kind: HirExprKind, ty: HirTy, line: u32) -> HirExpr {
    HirExpr {
        kind,
        ty,
        span: at(line),
    }
}

fn int(v: i128) -> HirExpr {
    e(
        HirExprKind::Const(ConstVal::Int {
            value: v,
            ty: PrimTy::I64,
        }),
        HirTy::Prim(PrimTy::I64),
        0,
    )
}

fn call(id: u32, line: u32) -> HirExpr {
    e(
        HirExprKind::Call {
            callee: FunctionId(id),
            args: Vec::new(),
        },
        HirTy::Prim(PrimTy::I64),
        line,
    )
}

fn func(id: u32, name: &str, body: HirExpr) -> Rc<HirFunction> {
    Rc::new(HirFunction {
        id: FunctionId(id),
        def_id: None,
        name: name.to_owned(),
        params: Vec::new(),
        locals: Vec::new(),
        ret_ty: HirTy::Prim(PrimTy::I64),
        body: Some(HirBlock {
            stmts: Vec::new(),
            trailing: Some(body),
            label: None,
        }),
        is_async: false,
        is_generator: false,
        span: at(0),
        facts: nabic_ir_common::FnFacts::default(),
    })
}

fn fns(list: Vec<(Rc<HirFunction>, bool)>, externs: &[(u32, &str)]) -> Fns {
    Fns(
        list.into_iter().map(|(f, std)| (f.id, (f, std))).collect(),
        externs.iter().map(|(i, n)| (*i, (*n).to_owned())).collect(),
    )
}

#[test]
fn chain_names_the_program_calls() {
    // `outer` -> `inner` -> `write` (I/O), through a library helper.
    let mut b = fns(
        vec![
            (func(1, "app::outer", call(2, 10)), false),
            (func(2, "app::inner", call(3, 20)), false),
            (func(3, "core::io::helper", call(4, 30)), true),
        ],
        &[(4, "nabi_write")],
    );
    let mut i = Interp::new(&mut b);
    let r = i.eval(&call(1, 1));
    let Err(Stop::Fail(span, why)) = r else {
        panic!("expected a failure");
    };
    assert_eq!(why, "calls the extern function `nabi_write`");
    // Shown at the program's call into the library.
    assert_eq!(span.line, 20);
    assert_eq!(i.chain(), "`outer` -> `inner`");
    assert!(i.needs_runtime());
}

#[test]
fn chain_folds_recursion() {
    let mut b = fns(vec![(func(1, "app::deep", call(1, 5)), false)], &[]);
    let mut i = Interp::new(&mut b);
    let r = i.eval(&call(1, 1));
    let Err(Stop::Limit(_, why)) = r else {
        panic!("expected the depth limit");
    };
    assert!(why.contains("call depth limit (128)"), "{why}");
    assert_eq!(i.chain(), "`deep` x128");
    assert!(!i.needs_runtime());
}

#[test]
fn panic_is_no_runtime_need() {
    let mut b = fns(
        vec![(func(1, "app::boom", call(2, 3)), false)],
        &[(2, "nabi_panic")],
    );
    let mut i = Interp::new(&mut b);
    let r = i.eval(&call(1, 1));
    assert!(matches!(r, Err(Stop::Fail(_, ref m)) if m.starts_with("panicked")));
    assert_eq!(i.chain(), "`boom`");
    assert!(!i.needs_runtime());
}

#[test]
fn strings_pay_for_their_bytes() {
    // `let s = "ab"; loop { s = s + s; }`: stops at the step limit
    // after a few dozen doublings, not at the memory's end.
    let s = LocalId(0);
    let str_ty = HirTy::Prim(PrimTy::Str);
    let local = || e(HirExprKind::Local(s), str_ty.clone(), 2);
    let concat = e(
        HirExprKind::Call {
            callee: FunctionId(9),
            args: vec![local(), local()],
        },
        str_ty.clone(),
        2,
    );
    let body = HirBlock {
        stmts: vec![HirStmt::Assign {
            local: s,
            value: concat,
        }],
        trailing: None,
        label: None,
    };
    let block = HirBlock {
        stmts: vec![
            HirStmt::Let {
                local: s,
                init: e(
                    HirExprKind::Const(ConstVal::Str("ab".to_owned())),
                    str_ty,
                    1,
                ),
            },
            HirStmt::Expr(e(
                HirExprKind::Loop {
                    label: None,
                    body: Box::new(body),
                    result_ty: HirTy::Unit,
                },
                HirTy::Unit,
                2,
            )),
        ],
        trailing: None,
        label: None,
    };
    let mut b = fns(Vec::new(), &[(9, "nabi_str_concat")]);
    let mut i = Interp::new(&mut b);
    let r = i.eval(&e(HirExprKind::Block(Box::new(block)), HirTy::Unit, 1));
    let Err(Stop::Limit(span, why)) = r else {
        panic!("expected the step limit");
    };
    assert!(why.contains("step limit"), "{why}");
    assert_eq!(span.line, 2);
}

#[test]
fn plain_arithmetic_still_folds() {
    let mut b = fns(Vec::new(), &[]);
    let sum = e(
        HirExprKind::PrimBinOp {
            op: PrimOp::Add,
            lhs: Box::new(int(40)),
            rhs: Box::new(int(2)),
        },
        HirTy::Prim(PrimTy::I64),
        1,
    );
    let mut i = Interp::new(&mut b);
    assert!(matches!(i.eval(&sum), Ok(Value::Int(42, PrimTy::I64))));
    assert_eq!(i.chain(), "");
}

fn buffer(limbs: &[u32]) -> Value {
    let items = limbs
        .iter()
        .map(|&x| Value::Int(i128::from(x), PrimTy::U32))
        .collect();
    Value::Buf(Rc::new(std::cell::RefCell::new(items)))
}

fn limbs(v: &Value) -> Vec<i128> {
    let Value::Buf(b) = v else { panic!("a buffer") };
    let items = b.borrow();
    items
        .iter()
        .map(|x| match x {
            Value::Int(i, PrimTy::U32) => *i,
            _ => panic!("a limb"),
        })
        .collect()
}

/// The `int` kernels read and write the interpreter's buffers in place.
#[test]
fn int_kernels() {
    let n = |v: usize| crate::usize_value(v);
    let run = |name: &str, args: &[Value]| {
        assert!(crate::evaluable_extern(name));
        crate::run_extern(name, args).unwrap_or_else(|_| panic!("{name} runs"))
    };
    let max = i128::from(u32::MAX);
    let (a, r) = (buffer(&[u32::MAX, u32::MAX]), buffer(&[7; 5]));
    run("nabi_nat_shl", &[r.clone(), n(1), a.clone(), n(2), n(4)]);
    assert_eq!(limbs(&r), [7, max - 15, max, 15, 7]);
    let r = buffer(&[7; 4]);
    run(
        "nabi_nat_mul",
        &[r.clone(), a.clone(), n(2), a.clone(), n(2), n(0)],
    );
    assert_eq!(limbs(&r), [1, 0, max - 1, max]);
    let (q, m) = (buffer(&[7; 3]), buffer(&[7; 2]));
    run(
        "nabi_nat_divmod",
        &[q.clone(), m.clone(), r, n(4), a.clone(), n(2), n(0)],
    );
    assert_eq!(limbs(&q), [max, max, 0]);
    assert_eq!(limbs(&m), [0, 0]);
    // A buffer too short for the result is refused, not written past.
    assert!(crate::run_extern("nabi_nat_shl", &[m, n(1), a, n(2), n(4)]).is_err());
}

/// A kernel's work counts, so a long product cannot run for free.
#[test]
fn int_kernels_cost_their_work() {
    let n = |v: usize| crate::usize_value(v);
    let none = || buffer(&[]);
    let product = |k: usize| {
        crate::nat::steps(
            "nabi_nat_mul",
            &[none(), none(), n(k), none(), n(k), none()],
        )
    };
    assert_eq!(product(1), 0);
    assert!(product(100) > 100 && product(100) < 1000);
    assert!(product(1_000_000) > crate::STEP_LIMIT);
}
