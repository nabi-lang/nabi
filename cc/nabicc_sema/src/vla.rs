//! Variable length arrays: the object is a pointer to heap memory the
//! lowering frees when its block is left; sizes are kept in hidden
//! locals read at the declaration, element offsets computed from them.

use crate::check::{Cx, R, Slot};
use crate::{Arith, LocalId, TExpr, TK, TS, TStmt};
use nabicc_lex::Loc;
use nabicc_parse::tree::{Expr, ExprKind};
use nabicc_parse::ty::{QualType, Type, TypeId};

/// The largest element alignment the heap memory keeps.
const ALIGN: u64 = 16;

#[derive(Clone, Copy, Debug)]
pub(crate) enum Dim {
    Const(u64),
    /// A `size_t` local set at the declaration.
    Var(LocalId),
}

/// A variable length array local: its sizes (outermost first) and
/// element type. The local itself holds a pointer to the elements.
#[derive(Clone, Debug)]
pub(crate) struct Vla {
    pub dims: Vec<Dim>,
    pub elem: TypeId,
}

fn bx(e: TExpr) -> Box<TExpr> {
    Box::new(e)
}

impl Cx<'_> {
    /// Declaration of variable length array `id` (parser local `l`):
    /// the sizes read, the memory allocated.
    pub(crate) fn vla_decl(&mut self, id: LocalId, sizes: &[Expr], loc: Loc) -> R<Vec<TStmt>> {
        let st = self.prim_ty(self.types.t.size_t);
        let mut out = Vec::new();
        let mut dims = Vec::new();
        let mut sizes = sizes.iter();
        let mut t = self.locals[id as usize].ty;
        while let Type::Array { elem, len } = self.types.get(self.types.canon(t)).clone() {
            t = elem.ty;
            if let Some(n) = len {
                dims.push(Dim::Const(n));
                continue;
            }
            let Some(e) = sizes.next() else {
                return Err(self.err(loc, "an array of unknown size needs a size here"));
            };
            let v = self.value(e)?;
            if !self.is_int(v.ty) {
                return Err(self.err(
                    e.loc,
                    &format!(
                        "the size of a variable length array must be an integer, not `{}`",
                        self.spell(v.ty)
                    ),
                ));
            }
            let v = self.conv(v, st);
            let n = self.new_local("", st, e.loc);
            let set = TK::Assign(bx(TExpr::new(TK::Local(n), st, e.loc)), bx(v));
            out.push(TStmt::new(TS::Expr(TExpr::new(set, st, e.loc)), e.loc));
            dims.push(Dim::Var(n));
        }
        let elem = self.unqual(t);
        let Some((size, align)) = self.types.size_align(self.types.canon(elem)) else {
            return Err(self.err(
                loc,
                &format!(
                    "array element has incomplete type `{}`: define it before this declaration",
                    self.spell(elem)
                ),
            ));
        };
        let a = self.locals[id as usize].align.max(align);
        if a > ALIGN {
            return Err(self.err(
                loc,
                &format!(
                    "`nabi cc` aligns a variable length array to {ALIGN} bytes at most, not {a}; \
                     allocate it with `aligned_alloc` and free it yourself"
                ),
            ));
        }
        let mut total = TExpr::new(TK::Int(i128::from(size)), st, loc);
        for d in &dims {
            let d = self.dim(*d, st, loc);
            total = TExpr::new(TK::Bin(Arith::Mul, bx(d), bx(total)), st, loc);
        }
        let p = self.ptr_to(elem);
        self.locals[id as usize].ty = p;
        self.vlas.insert(id, Vla { dims, elem });
        out.push(TStmt::new(TS::VlaAlloc(id, total), loc));
        Ok(out)
    }

    /// Dimension `d` as a value of type `ty`.
    fn dim(&self, d: Dim, ty: TypeId, loc: Loc) -> TExpr {
        match d {
            Dim::Const(n) => TExpr::new(TK::Int(i128::from(n)), ty, loc),
            Dim::Var(l) => {
                let st = self.prim_ty(self.types.t.size_t);
                self.conv(TExpr::new(TK::Local(l), st, loc), ty)
            }
        }
    }

    /// `a`, `a[i]`, `a[i][j]` .. on variable length array `a`, no more
    /// subscripts than it has dimensions: the array and its indexes.
    pub(crate) fn vla_of<'e>(&self, e: &'e Expr) -> Option<(LocalId, Vec<&'e Expr>)> {
        let mut idx = Vec::new();
        let mut cur = e;
        loop {
            match &cur.kind {
                ExprKind::Index(a, i) => {
                    idx.push(&**i);
                    cur = a;
                }
                ExprKind::Local(l) => {
                    let Some(Slot::Local(id)) = self.slots.get(*l as usize).copied() else {
                        return None;
                    };
                    let v = self.vlas.get(&id)?;
                    if idx.len() > v.dims.len() {
                        return None;
                    }
                    idx.reverse();
                    return Some((id, idx));
                }
                _ => return None,
            }
        }
    }

    /// The lvalue `a[i]..` of variable length array `id`: an element, or
    /// an array whose inner sizes are constants.
    pub(crate) fn vla_lvalue(&mut self, id: LocalId, idx: &[&Expr], loc: Loc) -> R<TExpr> {
        let v = self.vlas[&id].clone();
        let pd = self.prim_ty(self.types.t.ptrdiff_t);
        let mut flat: Option<TExpr> = None;
        for (k, i) in idx.iter().enumerate() {
            let x = self.value(i)?;
            if !self.is_int(x.ty) {
                return Err(self.err(i.loc, "an array index must be an integer"));
            }
            let x = self.conv(x, pd);
            flat = Some(match flat {
                None => x,
                Some(f) => {
                    let d = self.dim(v.dims[k], pd, loc);
                    let m = TExpr::new(TK::Bin(Arith::Mul, bx(f), bx(d)), pd, loc);
                    TExpr::new(TK::Bin(Arith::Add, bx(m), bx(x)), pd, loc)
                }
            });
        }
        let rest = &v.dims[idx.len()..];
        let mut off = flat.unwrap_or_else(|| TExpr::new(TK::Int(0), pd, loc));
        for d in rest {
            let d = self.dim(*d, pd, loc);
            off = TExpr::new(TK::Bin(Arith::Mul, bx(off), bx(d)), pd, loc);
        }
        let ep = self.ptr_to(v.elem);
        let base = TExpr::new(TK::Local(id), ep, loc);
        let step = self.step(v.elem);
        let at = TExpr::new(TK::PtrAdd(bx(base), bx(off), step), ep, loc);
        let Some((first, inner)) = rest.split_first() else {
            return Ok(TExpr::new(TK::Deref(bx(at)), v.elem, loc));
        };
        // An array: its rows must have a constant size.
        let mut row = v.elem;
        for d in inner.iter().rev() {
            let Dim::Const(n) = d else {
                return Err(self.err(
                    loc,
                    "`nabi cc` reads a variable length array whose inner sizes vary only one \
                     element at a time; index every dimension (`a[i][j]`), or take the address \
                     of an element (`&a[i][0]`)",
                ));
            };
            row = self.types.add(Type::Array {
                elem: QualType::new(row),
                len: Some(*n),
            });
        }
        let len = match first {
            Dim::Const(n) => Some(*n),
            Dim::Var(_) => None,
        };
        let arr = self.types.add(Type::Array {
            elem: QualType::new(row),
            len,
        });
        let ap = self.ptr_to(arr);
        let at = TExpr::new(TK::Conv(bx(at)), ap, loc);
        Ok(TExpr::new(TK::Deref(bx(at)), arr, loc))
    }

    /// `sizeof` (`size`) or `_Alignof` of `e` if it is a variable length
    /// array or a part of one.
    pub(crate) fn vla_size(&self, e: &Expr, size: bool, loc: Loc) -> Option<TExpr> {
        let (id, idx) = self.vla_of(e)?;
        let v = &self.vlas[&id];
        let st = self.prim_ty(self.types.t.size_t);
        let (s, a) = self.types.size_align(self.types.canon(v.elem))?;
        if !size {
            return Some(TExpr::new(TK::Int(i128::from(a)), st, loc));
        }
        let mut total = TExpr::new(TK::Int(i128::from(s)), st, loc);
        for d in &v.dims[idx.len()..] {
            let d = self.dim(*d, st, loc);
            total = TExpr::new(TK::Bin(Arith::Mul, bx(d), bx(total)), st, loc);
        }
        Some(total)
    }
}
