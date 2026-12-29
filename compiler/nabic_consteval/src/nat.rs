//! The `int` kernels (`nabi_nat_*`) at compile time: `nabir_abi::nat`,
//! what the runtime runs, on copies of the limbs.

#[allow(clippy::wildcard_imports)]
use crate::externs::*;
use crate::{PrimTy, Value};
use nabir_abi::nat;
use std::rc::Rc;

/// The kernels a constant reaches. Not the transform ones: here
/// `nabi_nat_ntt_len` answers 0, so nothing prepares an operand.
pub(crate) const EVALUABLE: &[&str] = &[
    "nabi_nat_add",
    "nabi_nat_sub",
    "nabi_nat_shl",
    "nabi_nat_shr",
    "nabi_nat_mul_scratch",
    "nabi_nat_mul",
    "nabi_nat_mulmod_len",
    "nabi_nat_mulmod_scratch",
    "nabi_nat_mulmod",
    "nabi_nat_ntt_len",
    "nabi_nat_divmod_small",
    "nabi_nat_divmod_scratch",
    "nabi_nat_divmod",
    "nabi_nat_gcd_scratch",
    "nabi_nat_gcd",
    "nabi_nat_put_digits",
];

/// Limb products and limbs copied that one step pays for.
const PRODUCTS: u64 = 64;
const COPIES: u64 = 8;
/// A long product or gcd costs at most this many steps per limb: its
/// algorithm is not quadratic.
const LONG_MUL: u64 = 4;
const LONG_GCD: u64 = 64;

/// The steps kernel `name` costs on `args`, paid before it runs. The
/// buffers it fills were paid for when they were allocated.
pub(crate) fn steps(name: &str, args: &[Value]) -> u64 {
    let n = |i: usize| {
        let v = args.get(i).and_then(|a| usize_of(a).ok());
        v.unwrap_or(0) as u64
    };
    let product = |a: u64, b: u64, long: u64| {
        let (all, len) = (a.saturating_mul(b) / PRODUCTS, a.saturating_add(b));
        all.min(len.saturating_mul(long)) + len / COPIES
    };
    match name {
        "nabi_nat_add" | "nabi_nat_sub" => (n(2) + n(4)) / COPIES,
        "nabi_nat_shl" => n(3) / COPIES,
        "nabi_nat_shr" | "nabi_nat_divmod_small" => n(2) / COPIES,
        "nabi_nat_mul" => product(n(2), n(4), LONG_MUL),
        "nabi_nat_mulmod" => product(n(2), n(4), LONG_MUL) + n(5) / COPIES,
        // Schoolbook: quotient by divisor limbs.
        "nabi_nat_divmod" => product(n(3).saturating_sub(n(5)) + 1, n(5), u64::MAX),
        "nabi_nat_gcd" => product(n(2), n(4), LONG_GCD),
        "nabi_nat_put_digits" => n(3) * n(3) / PRODUCTS + n(4) / COPIES,
        _ => 0,
    }
}

/// The first `n` limbs of buffer `v`.
fn limbs(v: &Value, n: usize) -> Result<Vec<u32>, Ext> {
    let items = buf_of(v)?.borrow();
    let part = items.get(..n).ok_or(Ext::No)?;
    part.iter()
        .map(|x| Ok(u32::try_from(int_of(x)?)?))
        .collect()
}

/// `buf[off..] = r`.
fn put(buf: &Value, off: usize, r: &[u32]) -> Result<Value, Ext> {
    let mut items = buf_of(buf)?.borrow_mut();
    let end = off.checked_add(r.len()).ok_or(Ext::No)?;
    let part = items.get_mut(off..end).ok_or(Ext::No)?;
    for (slot, &x) in part.iter_mut().zip(r) {
        *slot = u32_value(x);
    }
    Ok(Value::Unit)
}

fn u32_value(x: u32) -> Value {
    Value::Int(i128::from(x), PrimTy::U32)
}

/// One buffer as both operands: a square.
fn same(a: &Value, b: &Value) -> Result<bool, Ext> {
    Ok(Rc::ptr_eq(buf_of(a)?, buf_of(b)?))
}

/// `n` limbs for a result: no more than the interpreter's own buffers
/// can hold.
fn zeros(n: usize) -> Result<Vec<u32>, Ext> {
    let ok = n <= crate::STEP_LIMIT as usize;
    ok.then(|| vec![0; n]).ok_or(Ext::No)
}

/// Kernel `name` on `args`, as `nabir` computes it.
pub(crate) fn run(name: &str, args: &[Value]) -> Result<Value, Ext> {
    Ok(match (name, args) {
        // The kernels below bring their own scratch.
        (
            "nabi_nat_mul_scratch"
            | "nabi_nat_mulmod_scratch"
            | "nabi_nat_divmod_scratch"
            | "nabi_nat_gcd_scratch"
            | "nabi_nat_ntt_len",
            _,
        ) => usize_value(0),
        ("nabi_nat_mulmod_len", [an, bn, n]) => {
            usize_value(nat::mulmod_len(usize_of(an)?, usize_of(bn)?, usize_of(n)?))
        }
        ("nabi_nat_add" | "nabi_nat_sub", [r, a, an, b, bn]) => {
            let (a, b) = (limbs(a, usize_of(an)?)?, limbs(b, usize_of(bn)?)?);
            let mut out = zeros(a.len())?;
            let carry = if name == "nabi_nat_add" {
                u32_value(nat::add(&mut out, &a, &b))
            } else {
                nat::sub(&mut out, &a, &b);
                Value::Unit
            };
            put(r, 0, &out)?;
            carry
        }
        ("nabi_nat_shl", [r, off, a, n, s]) => {
            let a = limbs(a, usize_of(n)?)?;
            let mut out = zeros(a.len() + 1)?;
            nat::shl(&mut out, &a, u32::try_from(int_of(s)?)?);
            put(r, usize_of(off)?, &out)?
        }
        ("nabi_nat_shr", [r, a, n, s]) => {
            let (a, s) = (limbs(a, usize_of(n)?)?, usize_of(s)?);
            let a = a.get(s / 32..).ok_or(Ext::No)?;
            let mut out = zeros(a.len())?;
            nat::shr(&mut out, a, u32::try_from(s % 32)?);
            put(r, 0, &out)?
        }
        ("nabi_nat_mul", [r, a, an, b, bn, _]) => {
            let square = same(a, b)? && int_of(an)? == int_of(bn)?;
            let (a, b) = (limbs(a, usize_of(an)?)?, limbs(b, usize_of(bn)?)?);
            let mut out = zeros(a.len() + b.len())?;
            let mut t = vec![0; nat::product_scratch(a.len(), b.len())];
            nat::product(&mut out, &a, &b, square, &mut t);
            put(r, 0, &out)?
        }
        ("nabi_nat_mulmod", [r, a, an, b, bn, m, _]) => {
            let square = same(a, b)? && int_of(an)? == int_of(bn)?;
            let (a, b) = (limbs(a, usize_of(an)?)?, limbs(b, usize_of(bn)?)?);
            let mut out = zeros(usize_of(m)?)?;
            let mut t = vec![0; nat::mulmod_scratch(a.len(), b.len(), out.len())];
            nat::mulmod(&mut out, &a, &b, square, &mut t);
            put(r, 0, &out)?
        }
        ("nabi_nat_divmod_small", [q, a, n, v]) => {
            let a = limbs(a, usize_of(n)?)?;
            let mut out = zeros(a.len())?;
            let rem = nat::divmod_small(&mut out, &a, u32::try_from(int_of(v)?)?);
            put(q, 0, &out)?;
            u32_value(rem)
        }
        ("nabi_nat_divmod", [q, r, a, an, b, bn, _]) => {
            let (a, b) = (limbs(a, usize_of(an)?)?, limbs(b, usize_of(bn)?)?);
            let extra = a.len().checked_sub(b.len()).ok_or(Ext::No)?;
            let (mut quot, mut rem) = (zeros(extra + 1)?, zeros(b.len())?);
            let mut t = vec![0; nat::divmod_scratch(a.len(), b.len())];
            nat::divmod(&mut quot, &mut rem, &a, &b, &mut t);
            put(q, 0, &quot)?;
            put(r, 0, &rem)?
        }
        ("nabi_nat_gcd", [r, a, an, b, bn, _]) => {
            let (a, b) = (limbs(a, usize_of(an)?)?, limbs(b, usize_of(bn)?)?);
            let mut out = zeros(b.len())?;
            let mut t = vec![0; nat::gcd_scratch(a.len(), b.len())];
            let n = nat::gcd(&mut out, &a, &b, &mut t);
            put(r, 0, &out[..n])?;
            usize_value(n)
        }
        ("nabi_nat_put_digits", [out, end, a, n, width, radix]) => {
            let (end, width) = (usize_of(end)?, usize_of(width)?);
            let a = limbs(a, usize_of(n)?)?;
            // The digits alone: a radix above 1 gives at most a bit each.
            let mut text = vec![0; width.max(32 * a.len() + 1).min(end)];
            let at = nat::put_digits(&mut text, &a, width, u32::try_from(int_of(radix)?)?);
            let start = end - text.len() + at;
            put_bytes(out, start, &text[at..])?;
            usize_value(start)
        }
        _ => return Err(Ext::No),
    })
}
