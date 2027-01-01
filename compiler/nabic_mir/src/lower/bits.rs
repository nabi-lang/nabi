//! Structs of named bits (`#[repr(u8)]` with `#[bits(..)]` fields).
//!
//! HIR sees their fields; here such a struct is one integer, a field read
//! a shift and a mask, a field write a merge.

// `p` the integer, `l` the layout, `k` a field, `v` a value.
#![allow(clippy::many_single_char_names)]

#[allow(clippy::wildcard_imports)]
use crate::lower::*;
use nabic_hir::{BitLayout, StructId};

impl FnBuilder<'_> {
    /// The bits of `ty`, if it is a struct of them.
    pub(crate) fn bits_of(&self, ty: &HirTy) -> Option<(StructId, &BitLayout)> {
        let HirTy::Struct(id) = ty else { return None };
        let l = self.module.structs[id.0 as usize].bits.as_ref()?;
        Some((*id, l))
    }

    /// Whether place `e` is a field of bits: it has no address.
    pub(crate) fn in_bits(&self, e: &HirExpr) -> bool {
        matches!(&e.kind, HirExprKind::FieldRead { target, .. } if self.bits_of(&target.ty).is_some())
    }

    fn word_op(&mut self, p: PrimTy, op: PrimOp, lhs: Operand, rhs: u64) -> Operand {
        self.word_ops(p, op, lhs, constant(p, rhs))
    }

    fn word_ops(&mut self, p: PrimTy, op: PrimOp, lhs: Operand, rhs: Operand) -> Operand {
        self.set(
            MirTy::Prim(p),
            RValue::BinOp {
                op,
                op_ty: MirTy::Prim(p),
                lhs,
                rhs,
            },
        )
    }

    fn whole(&mut self, value: Operand, p: PrimTy) -> Operand {
        self.set(
            MirTy::Prim(p),
            RValue::FieldRead {
                target: value,
                index: 0,
                field_ty: MirTy::Prim(p),
            },
        )
    }

    /// Field `k` of `value`, a struct `id` of bits.
    pub(crate) fn bits_read(&mut self, id: StructId, value: Operand, k: u32) -> Operand {
        let def = &self.module.structs[id.0 as usize];
        let l = def.bits.as_ref().expect("a struct of bits");
        let (p, at) = (l.ty, l.fields[k as usize]);
        let of = &def.fields[k as usize].ty;
        // An enum's tag may have a signed type; its bits are not signed.
        let negative = matches!(of, HirTy::Prim(t) if t.is_signed_int());
        let to = self.ty(of);
        let word = self.whole(value, p);
        if to == MirTy::Prim(PrimTy::Bool) {
            let bit = self.word_op(p, PrimOp::BitAnd, word, 1 << at.lo);
            return self.set(
                to,
                RValue::BinOp {
                    op: PrimOp::Ne,
                    op_ty: MirTy::Prim(p),
                    lhs: bit,
                    rhs: constant(p, 0),
                },
            );
        }
        let width = p.bit_width(self.target.pointer_width);
        if negative {
            let s = signed(p);
            let up = width - at.lo - at.len;
            let mut v = self.cast_to(word, &MirTy::Prim(p), &MirTy::Prim(s));
            if up > 0 {
                v = self.word_op(s, PrimOp::Shl, v, up.into());
            }
            if at.len < width {
                v = self.word_op(s, PrimOp::Shr, v, (width - at.len).into());
            }
            return self.cast_to(v, &MirTy::Prim(s), &to);
        }
        let mut v = word;
        if at.lo > 0 {
            v = self.word_op(p, PrimOp::Shr, v, at.lo.into());
        }
        if at.lo + at.len < width {
            v = self.word_op(p, PrimOp::BitAnd, v, at.low());
        }
        self.cast_to(v, &MirTy::Prim(p), &to)
    }

    /// `value` of type `from` where field `k` has its bits, the rest 0.
    fn bits_place(&mut self, id: StructId, k: u32, value: Operand, from: &MirTy) -> Operand {
        let l = self.module.structs[id.0 as usize].bits.as_ref();
        let l = l.expect("a struct of bits");
        let (p, at) = (l.ty, l.fields[k as usize]);
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let known = match &value {
            Operand::Const(ConstVal::Bool(b)) => Some(u64::from(*b)),
            Operand::Const(ConstVal::Int { value, .. }) => Some(*value as u64),
            Operand::Const(ConstVal::UInt { value, .. }) => Some(*value as u64),
            _ => None,
        };
        if let Some(v) = known {
            return constant(p, (v & at.low()) << at.lo);
        }
        let width = p.bit_width(self.target.pointer_width);
        let mut v = self.cast_to(value, from, &MirTy::Prim(p));
        // The bits of a negative value above its field.
        if at.lo + at.len < width && matches!(from, MirTy::Prim(t) if t.is_signed_int()) {
            v = self.word_op(p, PrimOp::BitAnd, v, at.low());
        }
        if at.lo > 0 {
            v = self.word_op(p, PrimOp::Shl, v, at.lo.into());
        }
        v
    }

    fn bits_struct(&self, id: StructId, word: Operand) -> RValue {
        RValue::StructInit {
            ty: self.ty(&HirTy::Struct(id)),
            fields: vec![word],
        }
    }

    /// A struct `id` of bits out of its fields.
    pub(crate) fn bits_init(&mut self, id: StructId, fields: &[HirExpr]) -> Operand {
        let l = self.module.structs[id.0 as usize].bits.as_ref();
        let p = l.expect("a struct of bits").ty;
        let values: Vec<Operand> = fields
            .iter()
            .map(|f| self.lower_expr_to_operand(f))
            .collect();
        let mut word: Option<Operand> = None;
        for ((k, f), v) in (0u32..).zip(fields).zip(values) {
            let from = self.ty(&f.ty);
            let v = self.bits_place(id, k, v, &from);
            word = Some(match word {
                Some(w) if is_zero(&v) => w,
                Some(w) if is_zero(&w) => v,
                Some(w) => self.word_ops(p, PrimOp::BitOr, w, v),
                None => v,
            });
        }
        let r = self.bits_struct(id, word.unwrap_or_else(|| constant(p, 0)));
        self.set(self.ty(&HirTy::Struct(id)), r)
    }

    /// `target` with field `k` replaced; the bits no field names stay.
    pub(crate) fn bits_with(
        &mut self,
        id: StructId,
        target: &HirExpr,
        k: u32,
        value: &HirExpr,
    ) -> Operand {
        // The value first: it may write another field of the same word.
        let v = self.lower_expr_to_operand(value);
        let from = self.ty(&value.ty);
        let v = self.bits_place(id, k, v, &from);
        let target = self.lower_expr_to_operand(target);
        let l = self.module.structs[id.0 as usize].bits.as_ref();
        let l = l.expect("a struct of bits");
        let (p, at, all) = (l.ty, l.fields[k as usize], l.all());
        let word = self.whole(target, p);
        let kept = self.word_op(p, PrimOp::BitAnd, word, all & !at.mask());
        let word = if is_zero(&v) {
            kept
        } else {
            self.word_ops(p, PrimOp::BitOr, kept, v)
        };
        let r = self.bits_struct(id, word);
        self.set(self.ty(&HirTy::Struct(id)), r)
    }

    /// `to_bits` / `from_bits`: a struct of bits as its integer or back,
    /// the bits no field names 0. `None` for any other cast.
    pub(crate) fn bits_cast(
        &mut self,
        source: &Operand,
        from: &HirTy,
        to: &HirTy,
    ) -> Option<RValue> {
        if let Some((_, l)) = self.bits_of(from) {
            let (p, named) = (l.ty, l.named());
            let word = self.whole(source.clone(), p);
            return Some(RValue::BinOp {
                op: PrimOp::BitAnd,
                op_ty: MirTy::Prim(p),
                lhs: word,
                rhs: constant(p, named),
            });
        }
        let (id, l) = self.bits_of(to)?;
        let (p, named) = (l.ty, l.named());
        let word = self.word_op(p, PrimOp::BitAnd, source.clone(), named);
        Some(self.bits_struct(id, word))
    }

    /// Field `k` of the struct in local `scrut` of MIR type `ty`, in a
    /// local, and its type.
    pub(crate) fn matched_field(
        &mut self,
        scrut: LocalId,
        ty: &MirTy,
        k: u32,
    ) -> Option<(LocalId, MirTy)> {
        let MirTy::Struct(id, tys) = ty else {
            return None;
        };
        let def = &self.module.structs[id.0 as usize];
        if def.bits.is_some() {
            let to = self.ty(&def.fields[k as usize].ty);
            let v = self.bits_read(def.id, Operand::Copy(scrut), k);
            let Operand::Copy(l) = v else {
                unreachable!("a read has a local")
            };
            return Some((l, to));
        }
        let field_ty = tys.get(k as usize)?.clone();
        let l = self.fresh_local(field_ty.clone());
        self.push_stmt(Statement::Assign {
            target: l,
            rvalue: RValue::FieldRead {
                target: Operand::Copy(scrut),
                index: k,
                field_ty: field_ty.clone(),
            },
        });
        Some((l, field_ty))
    }
}

/// `p`'s signed counterpart.
const fn signed(p: PrimTy) -> PrimTy {
    match p {
        PrimTy::U8 => PrimTy::I8,
        PrimTy::U16 => PrimTy::I16,
        PrimTy::U32 => PrimTy::I32,
        PrimTy::U64 => PrimTy::I64,
        p => p,
    }
}

const fn is_zero(v: &Operand) -> bool {
    matches!(v, Operand::Const(ConstVal::UInt { value: 0, .. }))
}

fn constant(p: PrimTy, v: u64) -> Operand {
    Operand::Const(if p.is_signed_int() {
        ConstVal::Int {
            value: v.into(),
            ty: p,
        }
    } else {
        ConstVal::UInt {
            value: v.into(),
            ty: p,
        }
    })
}
