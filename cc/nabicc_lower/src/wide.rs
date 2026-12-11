//! `__int128` and `unsigned __int128`: a MIR struct of two 64-bit
//! halves (`Lx::wide_ty`), computed half by half. Division is a
//! shift-and-subtract loop past 64 bits; conversions from floats split
//! at 2^64, to floats round once (the bits below the top 64 kept as a
//! sticky bit).

use crate::R;
use crate::body::Fb;
use crate::expr::Place;
use nabic_ir_common::{ConstVal, PrimOp, PrimTy};
use nabic_mir::{MirTy, Operand, RValue, Statement};
use nabicc_lex::Loc;
use nabicc_parse::ty::TypeId;
use nabicc_sema::{Arith, Cmp, TExpr, TK};
use nabicc_target::Prim;

const U: PrimTy = PrimTy::U64;
const UT: MirTy = MirTy::Prim(PrimTy::U64);
const ST: MirTy = MirTy::Prim(PrimTy::I64);
const BT: MirTy = MirTy::Prim(PrimTy::Bool);

/// A value's low and high halves.
pub(crate) type Pair = (Operand, Operand);

/// Constant `v` as a `u64`.
fn k(v: u64) -> Operand {
    Operand::Const(ConstVal::UInt {
        value: u128::from(v),
        ty: U,
    })
}

/// The value of a constant `u64` operand.
fn known(o: &Operand) -> Option<u64> {
    match o {
        Operand::Const(ConstVal::UInt { value, .. }) => u64::try_from(*value).ok(),
        Operand::Const(ConstVal::Int { value, .. }) => Some(*value as u64),
        _ => None,
    }
}

impl Fb<'_, '_> {
    /// Whether C type `t` is `__int128` or `unsigned __int128`.
    pub(crate) fn is_wide(&self, t: TypeId) -> bool {
        matches!(
            self.lx.u.types.prim_of(t),
            Some(Prim::Int128 | Prim::UInt128)
        )
    }

    fn signed_wide(&self, t: TypeId) -> bool {
        self.lx.u.types.prim_of(t) == Some(Prim::Int128)
    }

    /// The struct fields of the low and the high half.
    const fn halves(&self) -> (u32, u32) {
        if self.lx.u.types.t.big_endian {
            (1, 0)
        } else {
            (0, 1)
        }
    }

    pub(crate) fn split(&mut self, v: Operand) -> Pair {
        let (l, h) = self.halves();
        let lo = self.tmp(
            UT,
            RValue::FieldRead {
                target: v.clone(),
                index: l,
                field_ty: UT,
            },
        );
        let hi = self.tmp(
            UT,
            RValue::FieldRead {
                target: v,
                index: h,
                field_ty: UT,
            },
        );
        (lo, hi)
    }

    pub(crate) fn join(&mut self, (lo, hi): Pair) -> Operand {
        let ty = self.lx.wide_ty();
        let fields = if self.halves().0 == 0 {
            vec![lo, hi]
        } else {
            vec![hi, lo]
        };
        self.tmp(ty.clone(), RValue::StructInit { ty, fields })
    }

    fn u(&mut self, op: PrimOp, a: Operand, b: Operand) -> Operand {
        self.bin(op, U, a, b)
    }

    /// A `bool` as 0 or 1.
    fn bit(&mut self, b: Operand) -> Operand {
        self.cast(b, &BT, &UT)
    }

    /// All ones when the high half `hi` is negative, else 0.
    fn sign_mask(&mut self, hi: Operand) -> Operand {
        let s = self.cast(hi, &UT, &ST);
        let m = self.bin(
            PrimOp::Shr,
            PrimTy::I64,
            s,
            Operand::Const(crate::expr::cval(63, PrimTy::I64)),
        );
        self.cast(m, &ST, &UT)
    }

    fn add2(&mut self, (al, ah): Pair, (bl, bh): Pair) -> Pair {
        let lo = self.u(PrimOp::WrappingAdd, al.clone(), bl);
        let c = self.u(PrimOp::Lt, lo.clone(), al);
        let c = self.bit(c);
        let hi = self.u(PrimOp::WrappingAdd, ah, bh);
        let hi = self.u(PrimOp::WrappingAdd, hi, c);
        (lo, hi)
    }

    fn sub2(&mut self, (al, ah): Pair, (bl, bh): Pair) -> Pair {
        let b = self.u(PrimOp::Lt, al.clone(), bl.clone());
        let b = self.bit(b);
        let lo = self.u(PrimOp::WrappingSub, al, bl);
        let hi = self.u(PrimOp::WrappingSub, ah, bh);
        let hi = self.u(PrimOp::WrappingSub, hi, b);
        (lo, hi)
    }

    fn each(&mut self, op: PrimOp, (al, ah): Pair, (bl, bh): Pair) -> Pair {
        let lo = self.u(op, al, bl);
        let hi = self.u(op, ah, bh);
        (lo, hi)
    }

    /// `x` negated where mask `m` is all ones (`(x ^ m) - m`).
    fn negate_if(&mut self, x: Pair, m: &Operand) -> Pair {
        let mm = (m.clone(), m.clone());
        let f = self.each(PrimOp::BitXor, x, mm.clone());
        self.sub2(f, mm)
    }

    /// The high 64 bits of `a * b`, from 32-bit pieces.
    fn mul_hi(&mut self, a: Operand, b: Operand) -> Operand {
        let m = k(0xffff_ffff);
        let a0 = self.u(PrimOp::BitAnd, a.clone(), m.clone());
        let a1 = self.u(PrimOp::Shr, a, k(32));
        let b0 = self.u(PrimOp::BitAnd, b.clone(), m.clone());
        let b1 = self.u(PrimOp::Shr, b, k(32));
        let p00 = self.u(PrimOp::WrappingMul, a0.clone(), b0.clone());
        let p01 = self.u(PrimOp::WrappingMul, a0, b1.clone());
        let p10 = self.u(PrimOp::WrappingMul, a1.clone(), b0);
        let p11 = self.u(PrimOp::WrappingMul, a1, b1);
        let mid = self.u(PrimOp::Shr, p00, k(32));
        let x = self.u(PrimOp::BitAnd, p01.clone(), m.clone());
        let mid = self.u(PrimOp::WrappingAdd, mid, x);
        let x = self.u(PrimOp::BitAnd, p10.clone(), m);
        let mid = self.u(PrimOp::WrappingAdd, mid, x);
        let x = self.u(PrimOp::Shr, p01, k(32));
        let hi = self.u(PrimOp::WrappingAdd, p11, x);
        let x = self.u(PrimOp::Shr, p10, k(32));
        let hi = self.u(PrimOp::WrappingAdd, hi, x);
        let x = self.u(PrimOp::Shr, mid, k(32));
        self.u(PrimOp::WrappingAdd, hi, x)
    }

    fn mul2(&mut self, (al, ah): Pair, (bl, bh): Pair) -> Pair {
        let lo = self.u(PrimOp::WrappingMul, al.clone(), bl.clone());
        let hi = self.mul_hi(al.clone(), bl.clone());
        let x = self.u(PrimOp::WrappingMul, al, bh);
        let hi = self.u(PrimOp::WrappingAdd, hi, x);
        let x = self.u(PrimOp::WrappingMul, ah, bl);
        let hi = self.u(PrimOp::WrappingAdd, hi, x);
        (lo, hi)
    }

    /// A new `u64` local set to `v`.
    fn half_var(&mut self, v: Operand) -> nabic_ir_common::LocalId {
        let l = self.local(UT, None);
        self.set(l, v);
        l
    }

    fn set(&mut self, l: nabic_ir_common::LocalId, v: Operand) {
        self.push(Statement::Assign {
            target: l,
            rvalue: RValue::Use(v),
        });
    }

    /// `x` shifted by `n` (0 to 127): left, or right logically or (when
    /// `arith`) arithmetically.
    fn shift(&mut self, (lo, hi): Pair, n: Operand, left: bool, arith: bool) -> Pair {
        if let Some(c) = known(&n) {
            return self.shift_by(lo, hi, c & 127, left, arith);
        }
        let n = self.u(PrimOp::BitAnd, n, k(127));
        let (rl, rh) = (self.half_var(lo.clone()), self.half_var(hi.clone()));
        let (some, small, big, end) = (self.block(), self.block(), self.block(), self.block());
        let z = self.u(PrimOp::Eq, n.clone(), k(0));
        self.branch(z, end, some);
        self.cur = Some(self.idx(some));
        let lt = self.u(PrimOp::Lt, n.clone(), k(64));
        self.branch(lt, small, big);
        // 0 < n < 64: bits cross between the halves.
        self.cur = Some(self.idx(small));
        let back = self.u(PrimOp::WrappingSub, k(64), n.clone());
        let (l, h) = if left {
            let l = self.u(PrimOp::Shl, lo.clone(), n.clone());
            let h = self.u(PrimOp::Shl, hi.clone(), n.clone());
            let x = self.u(PrimOp::Shr, lo.clone(), back);
            (l, self.u(PrimOp::BitOr, h, x))
        } else {
            let l = self.u(PrimOp::Shr, lo.clone(), n.clone());
            let x = self.u(PrimOp::Shl, hi.clone(), back);
            let l = self.u(PrimOp::BitOr, l, x);
            (l, self.shr_half(hi.clone(), n.clone(), arith))
        };
        self.set(rl, l);
        self.set(rh, h);
        self.goto(end);
        // 64 <= n < 128: one half moves into the other.
        self.cur = Some(self.idx(big));
        let m = self.u(PrimOp::WrappingSub, n, k(64));
        let (l, h) = if left {
            (k(0), self.u(PrimOp::Shl, lo, m))
        } else {
            let l = self.shr_half(hi.clone(), m, arith);
            let h = if arith { self.sign_mask(hi) } else { k(0) };
            (l, h)
        };
        self.set(rl, l);
        self.set(rh, h);
        self.goto(end);
        self.cur = Some(self.idx(end));
        (Operand::Copy(rl), Operand::Copy(rh))
    }

    /// [`Self::shift`] by constant `c`.
    fn shift_by(&mut self, lo: Operand, hi: Operand, c: u64, left: bool, arith: bool) -> Pair {
        match (c, left) {
            (0, _) => (lo, hi),
            (1..64, true) => {
                let l = self.u(PrimOp::Shl, lo.clone(), k(c));
                let h = self.u(PrimOp::Shl, hi, k(c));
                let x = self.u(PrimOp::Shr, lo, k(64 - c));
                (l, self.u(PrimOp::BitOr, h, x))
            }
            (1..64, false) => {
                let l = self.u(PrimOp::Shr, lo, k(c));
                let x = self.u(PrimOp::Shl, hi.clone(), k(64 - c));
                let l = self.u(PrimOp::BitOr, l, x);
                (l, self.shr_half(hi, k(c), arith))
            }
            (_, true) => (k(0), self.u(PrimOp::Shl, lo, k(c - 64))),
            (_, false) => {
                let l = self.shr_half(hi.clone(), k(c - 64), arith);
                let h = if arith { self.sign_mask(hi) } else { k(0) };
                (l, h)
            }
        }
    }

    /// A half shifted right by `n` (below 64).
    fn shr_half(&mut self, h: Operand, n: Operand, arith: bool) -> Operand {
        if !arith {
            return self.u(PrimOp::Shr, h, n);
        }
        let s = self.cast(h, &UT, &ST);
        let n = self.cast(n, &UT, &ST);
        let r = self.bin(PrimOp::Shr, PrimTy::I64, s, n);
        self.cast(r, &ST, &UT)
    }

    /// `a < b`, the high halves compared as signed when `signed`.
    fn less(&mut self, (al, ah): Pair, (bl, bh): Pair, signed: bool) -> Operand {
        let hi_lt = if signed {
            let x = self.cast(ah.clone(), &UT, &ST);
            let y = self.cast(bh.clone(), &UT, &ST);
            self.bin(PrimOp::Lt, PrimTy::I64, x, y)
        } else {
            self.u(PrimOp::Lt, ah.clone(), bh.clone())
        };
        let hi_eq = self.u(PrimOp::Eq, ah, bh);
        let lo_lt = self.u(PrimOp::Lt, al, bl);
        let (a, b, c) = (self.bit(hi_lt), self.bit(hi_eq), self.bit(lo_lt));
        let d = self.u(PrimOp::BitAnd, b, c);
        let r = self.u(PrimOp::BitOr, a, d);
        self.u(PrimOp::Ne, r, k(0))
    }

    fn not(&mut self, b: Operand) -> Operand {
        self.tmp(
            BT,
            RValue::UnaryOp {
                op: PrimOp::LogicalNot,
                op_ty: BT,
                operand: b,
            },
        )
    }

    /// `a c b` as a `bool`.
    fn compare2(&mut self, c: Cmp, a: Pair, b: Pair, signed: bool) -> Operand {
        match c {
            Cmp::Eq | Cmp::Ne => {
                let x = self.each(PrimOp::BitXor, a, b);
                let o = self.u(PrimOp::BitOr, x.0, x.1);
                let op = if c == Cmp::Eq { PrimOp::Eq } else { PrimOp::Ne };
                self.u(op, o, k(0))
            }
            Cmp::Lt => self.less(a, b, signed),
            Cmp::Gt => self.less(b, a, signed),
            Cmp::Le => {
                let g = self.less(b, a, signed);
                self.not(g)
            }
            Cmp::Ge => {
                let l = self.less(a, b, signed);
                self.not(l)
            }
        }
    }

    /// `a / b` and `a % b`, both unsigned.
    fn divmod(&mut self, a: Pair, b: Pair) -> (Pair, Pair) {
        let (ql, qh) = (self.half_var(k(0)), self.half_var(k(0)));
        let (rl, rh) = (self.half_var(k(0)), self.half_var(k(0)));
        let (narrow, wide, head, body, end) = (
            self.block(),
            self.block(),
            self.block(),
            self.block(),
            self.block(),
        );
        let o = self.u(PrimOp::BitOr, a.1.clone(), b.1.clone());
        let z = self.u(PrimOp::Eq, o, k(0));
        self.branch(z, narrow, wide);
        // Both fit in 64 bits.
        self.cur = Some(self.idx(narrow));
        let q = self.u(PrimOp::Div, a.0.clone(), b.0.clone());
        let r = self.u(PrimOp::Rem, a.0.clone(), b.0.clone());
        self.set(ql, q);
        self.set(rl, r);
        self.goto(end);
        // A bit of `a` at a time into the remainder, from the top.
        self.cur = Some(self.idx(wide));
        let i = self.half_var(k(128));
        self.goto(head);
        self.cur = Some(self.idx(head));
        let done = self.u(PrimOp::Eq, Operand::Copy(i), k(0));
        self.branch(done, end, body);
        self.cur = Some(self.idx(body));
        let n = self.u(PrimOp::WrappingSub, Operand::Copy(i), k(1));
        self.set(i, n.clone());
        // The bit: of `a.1` when `n >= 64` (`n >> 6` is 1), else of `a.0`.
        let sel = self.u(PrimOp::Shr, n.clone(), k(6));
        let sel = self.u(PrimOp::WrappingSub, k(0), sel);
        let x = self.u(PrimOp::BitXor, a.0.clone(), a.1.clone());
        let x = self.u(PrimOp::BitAnd, x, sel);
        let word = self.u(PrimOp::BitXor, a.0, x);
        let at = self.u(PrimOp::BitAnd, n, k(63));
        let bit = self.u(PrimOp::Shr, word, at);
        let bit = self.u(PrimOp::BitAnd, bit, k(1));
        let r = self.shift_by(Operand::Copy(rl), Operand::Copy(rh), 1, true, false);
        let r = (self.u(PrimOp::BitOr, r.0, bit), r.1);
        let q = self.shift_by(Operand::Copy(ql), Operand::Copy(qh), 1, true, false);
        // `r >= b`: subtract it, and the quotient's new bit is 1.
        let lt = self.less(r.clone(), b.clone(), false);
        let ge = self.not(lt);
        let ge = self.bit(ge);
        let m = self.u(PrimOp::WrappingSub, k(0), ge.clone());
        let bm = self.each(PrimOp::BitAnd, b, (m.clone(), m));
        let r = self.sub2(r, bm);
        let q0 = self.u(PrimOp::BitOr, q.0, ge);
        self.set(rl, r.0);
        self.set(rh, r.1);
        self.set(ql, q0);
        self.set(qh, q.1);
        self.goto(head);
        self.cur = Some(self.idx(end));
        (
            (Operand::Copy(ql), Operand::Copy(qh)),
            (Operand::Copy(rl), Operand::Copy(rh)),
        )
    }

    /// `a op b` (`b` the shift count for shifts, a `u64`).
    fn arith2(&mut self, op: Arith, a: Pair, b: Pair, signed: bool) -> Pair {
        match op {
            Arith::Add => self.add2(a, b),
            Arith::Sub => self.sub2(a, b),
            Arith::Mul => self.mul2(a, b),
            Arith::And => self.each(PrimOp::BitAnd, a, b),
            Arith::Or => self.each(PrimOp::BitOr, a, b),
            Arith::Xor => self.each(PrimOp::BitXor, a, b),
            Arith::Shl => self.shift(a, b.0, true, false),
            Arith::Shr => self.shift(a, b.0, false, signed),
            Arith::Div | Arith::Rem if !signed => {
                let (q, r) = self.divmod(a, b);
                if op == Arith::Div { q } else { r }
            }
            Arith::Div | Arith::Rem => {
                // On the magnitudes; the quotient negative when the signs
                // differ, the remainder takes the dividend's.
                let sa = self.sign_mask(a.1.clone());
                let sb = self.sign_mask(b.1.clone());
                let ua = self.negate_if(a, &sa);
                let ub = self.negate_if(b, &sb);
                let (q, r) = self.divmod(ua, ub);
                if op == Arith::Div {
                    let s = self.u(PrimOp::BitXor, sa, sb);
                    self.negate_if(q, &s)
                } else {
                    self.negate_if(r, &sa)
                }
            }
        }
    }

    /// The `u64` shift count of `e` (of its own promoted type).
    fn count(&mut self, e: &TExpr) -> R<Operand> {
        if self.is_wide(e.ty) {
            let v = self.wide(e)?;
            return Ok(self.split(v).0);
        }
        let t = self.lx.mir_ty(e.ty, e.loc)?;
        let v = self.val(e)?;
        Ok(self.cast(v, &t, &UT))
    }

    /// Value `v` of scalar C type `from` (MIR `ft`) as an `__int128`.
    fn widen(&mut self, v: Operand, from: TypeId, ft: &MirTy) -> Pair {
        let types = &self.lx.u.types;
        let p = types.prim_of(from);
        if p.is_some_and(Prim::is_float) {
            return self.wide_of_float(v, ft);
        }
        let signed = p.is_some_and(|p| p != Prim::Bool && types.t.signed(p));
        if signed {
            let s = self.cast(v, ft, &ST);
            let lo = self.cast(s, &ST, &UT);
            let hi = self.sign_mask(lo.clone());
            (lo, hi)
        } else {
            (self.cast(v, ft, &UT), k(0))
        }
    }

    /// `x` (signed when `signed`) as scalar C type `to` (MIR `tt`).
    fn narrow(&mut self, x: Pair, signed: bool, to: TypeId, tt: &MirTy) -> Operand {
        if *tt == BT {
            let o = self.u(PrimOp::BitOr, x.0, x.1);
            return self.u(PrimOp::Ne, o, k(0));
        }
        if self.lx.u.types.prim_of(to).is_some_and(Prim::is_float) {
            return self.float_of_wide(x, signed, tt);
        }
        self.cast(x.0, &UT, tt)
    }

    /// One of two values of `ty` by `c`.
    fn select(&mut self, c: Operand, a: Operand, b: Operand, ty: &MirTy) -> Operand {
        let r = self.local(ty.clone(), None);
        let (t, f, end) = (self.block(), self.block(), self.block());
        self.branch(c, t, f);
        for (bb, v) in [(t, a), (f, b)] {
            self.cur = Some(self.idx(bb));
            self.set(r, v);
            self.goto(end);
        }
        self.cur = Some(self.idx(end));
        Operand::Copy(r)
    }

    fn float(v: f64, tt: &MirTy) -> Operand {
        let bits = if *tt == MirTy::Prim(PrimTy::F32) {
            u64::from((v as f32).to_bits())
        } else {
            v.to_bits()
        };
        let ty = if *tt == MirTy::Prim(PrimTy::F32) {
            PrimTy::F32
        } else {
            PrimTy::F64
        };
        Operand::Const(ConstVal::Float { bits, ty })
    }

    fn fop(&mut self, op: PrimOp, tt: &MirTy, a: Operand, b: Operand) -> Operand {
        let MirTy::Prim(p) = tt else {
            unreachable!("a float")
        };
        self.bin(op, *p, a, b)
    }

    /// Float `v` (of MIR type `ft`) truncated to an `__int128`.
    fn wide_of_float(&mut self, v: Operand, ft: &MirTy) -> Pair {
        let zero = Self::float(0.0, ft);
        let neg = self.fop(PrimOp::Lt, ft, v.clone(), zero);
        let minus = self.tmp(
            ft.clone(),
            RValue::UnaryOp {
                op: PrimOp::Neg,
                op_ty: ft.clone(),
                operand: v.clone(),
            },
        );
        let m = self.select(neg.clone(), minus, v, ft);
        let (rl, rh) = (self.half_var(k(0)), self.half_var(k(0)));
        let (small, big, end) = (self.block(), self.block(), self.block());
        let two64 = Self::float(18_446_744_073_709_551_616.0, ft);
        let fits = self.fop(PrimOp::Lt, ft, m.clone(), two64.clone());
        self.branch(fits, small, big);
        self.cur = Some(self.idx(small));
        let lo = self.cast(m.clone(), ft, &UT);
        self.set(rl, lo);
        self.goto(end);
        // Past 2^64 the value is a whole number: high half, then the rest.
        self.cur = Some(self.idx(big));
        let h = self.fop(PrimOp::Div, ft, m.clone(), two64.clone());
        let hi = self.cast(h, ft, &UT);
        let hf = self.cast(hi.clone(), &UT, ft);
        let hf = self.fop(PrimOp::Mul, ft, hf, two64);
        let rest = self.fop(PrimOp::Sub, ft, m, hf);
        let lo = self.cast(rest, ft, &UT);
        self.set(rl, lo);
        self.set(rh, hi);
        self.goto(end);
        self.cur = Some(self.idx(end));
        let sign = self.bit(neg);
        let sign = self.u(PrimOp::WrappingSub, k(0), sign);
        self.negate_if((Operand::Copy(rl), Operand::Copy(rh)), &sign)
    }

    /// `x` as float type `tt`, rounded once.
    fn float_of_wide(&mut self, x: Pair, signed: bool, tt: &MirTy) -> Operand {
        if !signed {
            return self.float_of_wide_u(x, tt);
        }
        let s = self.sign_mask(x.1.clone());
        let m = self.negate_if(x, &s);
        let f = self.float_of_wide_u(m, tt);
        let neg = self.u(PrimOp::Ne, s, k(0));
        let minus = self.tmp(
            tt.clone(),
            RValue::UnaryOp {
                op: PrimOp::Neg,
                op_ty: tt.clone(),
                operand: f.clone(),
            },
        );
        self.select(neg, minus, f, tt)
    }

    fn float_of_wide_u(&mut self, (lo, hi): Pair, tt: &MirTy) -> Operand {
        let r = self.local(tt.clone(), None);
        let (small, big, end) = (self.block(), self.block(), self.block());
        let z = self.u(PrimOp::Eq, hi.clone(), k(0));
        self.branch(z, small, big);
        self.cur = Some(self.idx(small));
        let f = self.cast(lo.clone(), &UT, tt);
        self.set(r, f);
        self.goto(end);
        // The top 64 bits from the highest one, a sticky bit for any one
        // below them, then times 2^n.
        self.cur = Some(self.idx(big));
        let z = self.tmp(
            UT,
            RValue::UnaryOp {
                op: PrimOp::LeadingZeros,
                op_ty: UT,
                operand: hi.clone(),
            },
        );
        let n = self.u(PrimOp::WrappingSub, k(64), z.clone());
        let top = self.u(PrimOp::Shl, hi, z.clone());
        let n1 = self.u(PrimOp::WrappingSub, n, k(1));
        let low = self.u(PrimOp::Shr, lo.clone(), k(1));
        let low = self.u(PrimOp::Shr, low, n1.clone());
        let v = self.u(PrimOp::BitOr, top, low);
        let lost = self.u(PrimOp::Shl, lo, z);
        let lost = self.u(PrimOp::Ne, lost, k(0));
        let lost = self.bit(lost);
        let v = self.u(PrimOp::BitOr, v, lost);
        let f = self.cast(v, &UT, tt);
        let p = self.u(PrimOp::Shl, k(1), n1);
        let p = self.cast(p, &UT, tt);
        let two = Self::float(2.0, tt);
        let p = self.fop(PrimOp::Mul, tt, p, two);
        let f = self.fop(PrimOp::Mul, tt, f, p);
        self.set(r, f);
        self.goto(end);
        self.cur = Some(self.idx(end));
        Operand::Copy(r)
    }

    /// Scalar `e` converted to an `__int128`.
    fn widen_expr(&mut self, e: &TExpr) -> R<Pair> {
        if self.is_wide(e.ty) {
            let v = self.wide(e)?;
            return Ok(self.split(v));
        }
        let ft = self.lx.mir_ty(e.ty, e.loc)?;
        let v = self.val(e)?;
        Ok(self.widen(v, e.ty, &ft))
    }

    /// Wide `x` (of C type `from`) as the scalar C type `to`.
    pub(crate) fn narrow_expr(&mut self, x: &TExpr, to: TypeId, loc: Loc) -> R<Operand> {
        let v = self.wide(x)?;
        let p = self.split(v);
        let tt = self.lx.mir_ty(to, loc)?;
        let signed = self.signed_wide(x.ty);
        Ok(self.narrow(p, signed, to, &tt))
    }

    /// `a c b` of `__int128` operands, as a `bool`.
    pub(crate) fn compare_wide(&mut self, c: Cmp, a: &TExpr, b: &TExpr) -> R<Operand> {
        let signed = self.signed_wide(a.ty);
        let x = self.wide(a)?;
        let x = self.split(x);
        let y = self.wide(b)?;
        let y = self.split(y);
        Ok(self.compare2(c, x, y, signed))
    }

    /// `e != 0` of an `__int128`.
    pub(crate) fn truth_wide(&mut self, e: &TExpr) -> R<Operand> {
        let v = self.wide(e)?;
        let (lo, hi) = self.split(v);
        let o = self.u(PrimOp::BitOr, lo, hi);
        Ok(self.u(PrimOp::Ne, o, k(0)))
    }

    /// The shift count `b` of a narrower shift, as MIR type `ty`.
    pub(crate) fn wide_count(&mut self, b: &TExpr, ty: &MirTy) -> R<Operand> {
        let c = self.count(b)?;
        Ok(self.cast(c, &UT, ty))
    }

    /// `p op= v` computed in `__int128` (`op_ty`) on a narrower place.
    pub(crate) fn op_assign_wide(
        &mut self,
        op: Arith,
        p: &TExpr,
        v: &TExpr,
        op_ty: TypeId,
    ) -> R<Operand> {
        let ty = self.lx.mir_ty(p.ty, p.loc)?;
        let pl = self.place(p)?;
        let old = self.load(&pl, &ty);
        let a = self.widen(old, p.ty, &ty);
        let b = self.widen_expr(v)?;
        let r = self.arith2(op, a, b, self.signed_wide(op_ty));
        let r = self.narrow(r, self.signed_wide(op_ty), p.ty, &ty);
        self.store(&pl, r.clone(), &ty);
        Ok(r)
    }

    fn refuse(&self, loc: Loc, what: &str) -> nabicc_pp::Error {
        self.lx.err(
            loc,
            &format!(
                "`nabi cc` does not take `__int128` {what}; convert it to `long long` first, or \
                 work on its two 64-bit halves"
            ),
        )
    }

    /// The value of `__int128` expression `e`, in a struct of its halves.
    pub(crate) fn wide(&mut self, e: &TExpr) -> R<Operand> {
        let ty = self.lx.mir_ty(e.ty, e.loc)?;
        let signed = self.signed_wide(e.ty);
        Ok(match &e.kind {
            TK::Int(v) => {
                let v = *v as u128;
                self.join((k(v as u64), k((v >> 64) as u64)))
            }
            TK::Local(_) | TK::Global(_) | TK::Deref(_) | TK::Member(..) | TK::Compound(..) => {
                let p = self.place(e)?;
                if let Place::Mem(_, Some(_)) = p {
                    return Err(self.refuse(e.loc, "as a bitfield"));
                }
                self.load(&p, &ty)
            }
            TK::Conv(x) => {
                let p = self.widen_expr(x)?;
                self.join(p)
            }
            TK::Neg(x) => {
                let p = self.widen_expr(x)?;
                let r = self.sub2((k(0), k(0)), p);
                self.join(r)
            }
            TK::BitNot(x) => {
                let p = self.widen_expr(x)?;
                let r = self.each(PrimOp::BitXor, p, (k(u64::MAX), k(u64::MAX)));
                self.join(r)
            }
            TK::Bin(op, a, b) => {
                let x = self.widen_expr(a)?;
                let y = if matches!(op, Arith::Shl | Arith::Shr) {
                    (self.count(b)?, k(0))
                } else {
                    self.widen_expr(b)?
                };
                let r = self.arith2(*op, x, y, signed);
                self.join(r)
            }
            TK::Cond(c, a, b) => {
                let r = self.local(ty, None);
                let (t, f, end) = (self.block(), self.block(), self.block());
                self.cond_branch(c, t, f)?;
                for (bb, x) in [(t, a), (f, b)] {
                    self.cur = Some(self.idx(bb));
                    let v = self.wide(x)?;
                    self.set(r, v);
                    self.goto(end);
                }
                self.cur = Some(self.idx(end));
                Operand::Copy(r)
            }
            TK::Comma(a, b) => {
                self.effect(a)?;
                self.wide(b)?
            }
            TK::Assign(p, v) => {
                let x = self.wide(v)?;
                let pl = self.place(p)?;
                if let Place::Mem(_, Some(_)) = pl {
                    return Err(self.refuse(e.loc, "as a bitfield"));
                }
                self.store(&pl, x.clone(), &ty);
                x
            }
            TK::OpAssign(op, p, v, op_ty) => {
                let pl = self.place(p)?;
                if let Place::Mem(_, Some(_)) = pl {
                    return Err(self.refuse(e.loc, "as a bitfield"));
                }
                let old = self.load(&pl, &ty);
                let old = self.split(old);
                let y = if matches!(op, Arith::Shl | Arith::Shr) {
                    (self.count(v)?, k(0))
                } else {
                    self.widen_expr(v)?
                };
                let r = self.arith2(*op, old, y, self.signed_wide(*op_ty));
                let r = self.join(r);
                self.store(&pl, r.clone(), &ty);
                r
            }
            TK::IncDec(p, pre, inc, _) => {
                let pl = self.place(p)?;
                if let Place::Mem(_, Some(_)) = pl {
                    return Err(self.refuse(e.loc, "as a bitfield"));
                }
                let old = self.load(&pl, &ty);
                let old = match old {
                    Operand::Copy(_) => self.tmp(ty.clone(), RValue::Use(old)),
                    c @ Operand::Const(_) => c,
                };
                let x = self.split(old.clone());
                let one = (k(1), k(0));
                let r = if *inc {
                    self.add2(x, one)
                } else {
                    self.sub2(x, one)
                };
                let r = self.join(r);
                self.store(&pl, r.clone(), &ty);
                if *pre { r } else { old }
            }
            TK::Call(f, args, fty) => self.call(f, args, *fty, &ty, e.loc)?,
            TK::StmtExpr(ss, last) => {
                for s in ss {
                    self.stmt(s)?;
                }
                match last {
                    Some(l) => self.wide(l)?,
                    None => {
                        return Err(self.lx.err(e.loc, "a statement expression without a value"));
                    }
                }
            }
            TK::VaArg(_) => return Err(self.refuse(e.loc, "through `va_arg`")),
            TK::Builtin(..) => return Err(self.refuse(e.loc, "in this builtin")),
            _ => {
                return Err(self
                    .lx
                    .err(e.loc, "an `__int128` value of an unexpected form"));
            }
        })
    }
}
