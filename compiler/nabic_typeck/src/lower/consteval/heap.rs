//! A constant's heap values (`List`, `Dict`, `StrBuf`, ..) rebuilt at
//! each use from what the evaluation left in them: every buffer a fresh
//! allocation filled with constants, a long run of plain elements
//! copied from one read-only array. A use costs a copy, not the
//! computation, and is still a value of its own. Buffers the value
//! shares stay shared within it.

#[allow(clippy::wildcard_imports)]
use crate::lower::consteval::*;
use nabic_core::HashSet;
use std::cell::RefCell;

/// Buffer elements one constant may hold; a larger one runs its own
/// expression at each use instead.
const HEAP_LIMIT: usize = 1 << 16;
/// Elements set one by one; past it a buffer of constants is filled
/// from an array.
const UNROLL: usize = 16;

type Key = *const RefCell<Vec<Value>>;

/// The buffers built so far: the statements that build them and the
/// locals they use.
pub(crate) struct Heap {
    /// The id of the first local.
    base: usize,
    locals: Vec<HirTy>,
    stmts: Vec<HirStmt>,
    done: HashMap<Key, LocalId>,
    /// Being built: reached again, the buffer holds itself.
    open: HashSet<Key>,
    elems: usize,
}

impl Heap {
    fn local(&mut self, ty: HirTy) -> LocalId {
        let id = u32::try_from(self.base + self.locals.len()).expect("LocalId overflow");
        self.locals.push(ty);
        LocalId(id)
    }
}

/// `v` as an expression of type `ty`, as `embed`; a value holding
/// buffers as a block that builds them. `None`: the constant's own
/// expression runs at each use (a function value, a buffer that holds
/// itself, more than `HEAP_LIMIT` elements).
pub(crate) fn materialize(
    ctx: &mut LowerCtx<'_>,
    v: &Value,
    ty: &HirTy,
    span: Span,
) -> Option<HirExpr> {
    let heap = Heap {
        base: ctx.locals.len(),
        locals: Vec::new(),
        stmts: Vec::new(),
        done: HashMap::default(),
        open: HashSet::default(),
        elems: 0,
    };
    let mut e = Embed {
        ctx,
        heap: Some(heap),
    };
    let out = e.value(v, ty, span)?;
    let heap = e.heap.take()?;
    if heap.stmts.is_empty() {
        return Some(out);
    }
    for t in heap.locals {
        ctx.declare(None, t);
    }
    Some(HirExpr {
        kind: HirExprKind::Block(Box::new(HirBlock {
            stmts: heap.stmts,
            trailing: Some(out),
            label: None,
        })),
        ty: ty.clone(),
        span,
    })
}

impl Embed<'_, '_> {
    /// Buffer `b` of `elem`s: a local built before the value's
    /// expression, one per buffer however often the value reaches it.
    pub(crate) fn buf(
        &mut self,
        b: &Rc<RefCell<Vec<Value>>>,
        elem: &HirTy,
        span: Span,
    ) -> Option<HirExpr> {
        let key = Rc::as_ptr(b);
        let buf_ty = HirTy::GcBuf(Box::new(elem.clone()));
        let local = |id: LocalId, ty: &HirTy| HirExpr {
            kind: HirExprKind::Local(id),
            ty: ty.clone(),
            span,
        };
        if let Some(&id) = self.heap.as_ref()?.done.get(&key) {
            return Some(local(id, &buf_ty));
        }
        let items = b.borrow();
        // Zero elements stay as the allocation leaves them.
        let set: Vec<usize> = (0..items.len()).filter(|&i| !is_zero(&items[i])).collect();
        let end = set.last().map_or(0, |&i| i + 1);
        let table = set.len() > UNROLL
            && items[..end]
                .iter()
                .all(|x| !matches!(x, Value::Unit) && !holds_buf(x));
        {
            let heap = self.heap.as_mut()?;
            heap.elems += if table { end } else { set.len() };
            if heap.elems > HEAP_LIMIT || !heap.open.insert(key) {
                return None;
            }
        }
        let mut fill = Vec::new();
        if table {
            for x in &items[..end] {
                fill.push(self.value(x, elem, span)?);
            }
        } else {
            for &i in &set {
                fill.push(self.value(&items[i], elem, span)?);
            }
        }
        let len = items.len();
        drop(items);
        let heap = self.heap.as_mut()?;
        let n = |v: usize| hir_int(v as i128, PrimTy::Usize, span);
        let unit = |kind: HirExprKind| HirExpr {
            kind,
            ty: HirTy::Unit,
            span,
        };
        let id = heap.local(buf_ty.clone());
        heap.stmts.push(HirStmt::Let {
            local: id,
            init: HirExpr {
                kind: HirExprKind::BufNew {
                    elem: elem.clone(),
                    len: Box::new(n(len)),
                },
                ty: buf_ty.clone(),
                span,
            },
        });
        let store = |index: HirExpr, value: HirExpr| {
            HirStmt::Expr(unit(HirExprKind::BufSet {
                buf: Box::new(local(id, &buf_ty)),
                index: Box::new(index),
                value: Box::new(value),
                elem: elem.clone(),
            }))
        };
        if table {
            // `let a = [..]; let i = 0; while i < end { b[i] = a[i]; i += 1; }`
            let usize_ty = HirTy::Prim(PrimTy::Usize);
            let arr_ty = HirTy::Array(Box::new(elem.clone()), u32::try_from(end).ok()?);
            let a = heap.local(arr_ty.clone());
            let i = heap.local(usize_ty.clone());
            heap.stmts.push(HirStmt::Let {
                local: a,
                init: HirExpr {
                    kind: HirExprKind::ArrayInit {
                        elem_ty: elem.clone(),
                        elements: fill,
                    },
                    ty: arr_ty.clone(),
                    span,
                },
            });
            heap.stmts.push(HirStmt::Let {
                local: i,
                init: n(0),
            });
            let read = HirExpr {
                kind: HirExprKind::ArrayIndex {
                    array: Box::new(local(a, &arr_ty)),
                    index: Box::new(local(i, &usize_ty)),
                    elem_ty: elem.clone(),
                },
                ty: elem.clone(),
                span,
            };
            let body = HirBlock {
                stmts: vec![
                    store(local(i, &usize_ty), read),
                    HirStmt::Assign {
                        local: i,
                        value: hir_binop(
                            PrimOp::Add,
                            local(i, &usize_ty),
                            n(1),
                            usize_ty.clone(),
                            span,
                        ),
                    },
                ],
                trailing: None,
                label: None,
            };
            let cond = hir_binop(
                PrimOp::Lt,
                local(i, &usize_ty),
                n(end),
                HirTy::Prim(PrimTy::Bool),
                span,
            );
            heap.stmts.push(HirStmt::Expr(unit(HirExprKind::While {
                label: None,
                cond: Box::new(cond),
                body: Box::new(body),
            })));
        } else {
            for (i, x) in set.into_iter().zip(fill) {
                heap.stmts.push(store(n(i), x));
            }
        }
        heap.open.remove(&key);
        heap.done.insert(key, id);
        Some(local(id, &buf_ty))
    }
}

/// All zero bits, as a fresh buffer's elements are (`()` is the
/// evaluator's zero of any other type).
fn is_zero(v: &Value) -> bool {
    match v {
        Value::Unit => true,
        Value::Bool(b) => !b,
        Value::Int(i, _) => *i == 0,
        Value::Float(f, _) => f.to_bits() == 0,
        Value::Char(c) => *c == 0,
        Value::Tuple(vs) | Value::Array(vs) | Value::Struct(_, vs) => vs.iter().all(is_zero),
        _ => false,
    }
}

fn holds_buf(v: &Value) -> bool {
    match v {
        Value::Buf(_) => true,
        Value::Tuple(vs) | Value::Array(vs) | Value::Struct(_, vs) | Value::Enum(_, _, vs) => {
            vs.iter().any(holds_buf)
        }
        Value::Sum(_, Some(p)) | Value::Union(p) => holds_buf(p),
        Value::Closure(_, env) => holds_buf(env),
        _ => false,
    }
}
