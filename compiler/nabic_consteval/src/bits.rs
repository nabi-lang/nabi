//! Structs of named bits as their integer, and back.

use crate::{Interp, Value, prim_of};
use nabic_hir::HirTy;
use nabic_ir_common::PrimTy;

impl Interp<'_> {
    /// `v` cast between a struct of bits and its integer; `None` for any
    /// other cast.
    pub(crate) fn bits_cast(&mut self, v: &Value, from: &HirTy, to: &HirTy) -> Option<Value> {
        if let (HirTy::Struct(id), Value::Struct(_, fs)) = (from, v) {
            let (l, _) = self.bodies.bit_fields(*id)?;
            let mut word = 0u64;
            for (f, at) in fs.iter().zip(&l.fields) {
                let v = match f {
                    Value::Bool(b) => i128::from(*b),
                    Value::Int(a, _) => *a,
                    Value::Enum(e, i, _) => self.bodies.enum_tag(*e, *i)?,
                    _ => return None,
                };
                #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                let v = v as u64 & at.low();
                word |= v << at.lo;
            }
            return Some(Value::Int(word.into(), l.ty));
        }
        let (HirTy::Struct(id), Value::Int(word, _)) = (to, v) else {
            return None;
        };
        let (l, tys) = self.bodies.bit_fields(*id)?;
        let word = u64::try_from(*word).ok()?;
        let mut fields = Vec::new();
        for (at, ty) in l.fields.iter().zip(&tys) {
            let v = i128::from(word >> at.lo & at.low());
            fields.push(match (ty, prim_of(ty)) {
                (_, Some(PrimTy::Bool)) => Value::Bool(v != 0),
                (_, Some(p)) if p.is_signed_int() && v >> (at.len - 1) != 0 => {
                    Value::Int(v - (1 << at.len), p)
                }
                (_, Some(p)) => Value::Int(v, p),
                (HirTy::Enum(e), None) => {
                    let n = 1u32.checked_shl(at.len)?;
                    let i = (0..n).find(|i| self.bodies.enum_tag(*e, *i) == Some(v))?;
                    Value::Enum(*e, i, Vec::new())
                }
                _ => return None,
            });
        }
        Some(Value::Struct(*id, fields))
    }
}
