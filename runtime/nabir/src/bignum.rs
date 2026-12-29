//! `int` limb kernels (`library/core/src/num/bigint.nabi`) over
//! `GcBuf<u32>` limbs (little-endian, base 2^32): `nabir_abi::nat` on
//! the buffers' elements. The library does the rest (signs, recursive
//! division, radix conversion, allocation of results and scratch). The
//! long ones run parked ([`parked`]).

// `nat`'s names (q, r, a, b, m, n).
#![allow(clippy::many_single_char_names)]
// `GcBuf` elements start 8-aligned after the header.
#![allow(clippy::cast_ptr_alignment)]

use crate::park;
use core::slice;
use nabir_abi::nat;
use nabir_common::header::HEADER_SIZE;

/// `u32` limbs of work from which a kernel runs parked.
const PARK: usize = 2048;

/// `f()`, parked when `work` reaches `PARK` limbs ([`park::parked`]).
fn parked<R>(work: usize, f: impl FnOnce() -> R) -> R {
    park::parked(work >= PARK, f)
}

/// Limbs from which a linear kernel (add, sub, shifts, division by one
/// limb) runs parked: about 64 us of work.
const PARK_LINEAR: usize = 1 << 16;

/// The first `n` limbs of the `GcBuf<u32>` at `buf`.
///
/// # Safety
/// `buf` is a live `GcBuf<u32>` of at least `n` elements.
const unsafe fn limbs<'a>(buf: *mut u8, n: usize) -> &'a mut [u32] {
    // SAFETY: caller contract; elements start after the header.
    unsafe { slice::from_raw_parts_mut(buf.add(HEADER_SIZE).cast::<u32>(), n) }
}

/// The scratch buffer `t` as `n` machine-word limbs.
///
/// # Safety
/// `t` is a live `GcBuf<u32>` of at least `n * nat::PER` elements.
const unsafe fn words<'a>(t: *mut u8, n: usize) -> &'a mut [nat::L] {
    // SAFETY: caller contract; elements are 8-aligned.
    unsafe { slice::from_raw_parts_mut(t.add(HEADER_SIZE).cast::<nat::L>(), n) }
}

/// `r[0..an] = a + b` (`an >= bn`); the carry.
///
/// # Safety
/// Live `GcBuf<u32>`s of at least those lengths; `r` distinct from `a`
/// and `b`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nabi_nat_add(
    r: *mut u8,
    a: *mut u8,
    an: usize,
    b: *mut u8,
    bn: usize,
) -> u32 {
    // SAFETY: caller contract; `a` / `b` only read.
    let (r, a, b) = unsafe { (limbs(r, an), &*limbs(a, an), &*limbs(b, bn)) };
    park::parked(an >= PARK_LINEAR, || nat::add(r, a, b))
}

/// `r[0..an] = a - b` (`a >= b`, `an >= bn`).
///
/// # Safety
/// As `nabi_nat_add`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nabi_nat_sub(r: *mut u8, a: *mut u8, an: usize, b: *mut u8, bn: usize) {
    // SAFETY: as in `nabi_nat_add`.
    let (r, a, b) = unsafe { (limbs(r, an), &*limbs(a, an), &*limbs(b, bn)) };
    park::parked(an >= PARK_LINEAR, || nat::sub(r, a, b));
}

/// `r[off..=off + n] = a[0..n] << s` (`s < 32`).
///
/// # Safety
/// Live, distinct `GcBuf<u32>`s of at least those lengths.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nabi_nat_shl(r: *mut u8, off: usize, a: *mut u8, n: usize, s: u32) {
    // SAFETY: caller contract.
    let (r, a) = unsafe { (&mut limbs(r, off + n + 1)[off..], &*limbs(a, n)) };
    park::parked(n >= PARK_LINEAR, || nat::shl(r, a, s));
}

/// `r[0..n - s / 32] = a[0..n] >> s` (`s < 32 n`).
///
/// # Safety
/// Live, distinct `GcBuf<u32>`s of at least those lengths.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nabi_nat_shr(r: *mut u8, a: *mut u8, n: usize, s: u64) {
    let skip = (s / 32) as usize;
    // SAFETY: caller contract.
    let (r, a) = unsafe { (limbs(r, n - skip), &limbs(a, n)[skip..]) };
    park::parked(n >= PARK_LINEAR, || nat::shr(r, a, (s % 32) as u32));
}

/// `q[0..n] = a / v`; the remainder.
///
/// # Safety
/// Live, distinct `GcBuf<u32>`s of at least `n` elements; `v != 0`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nabi_nat_divmod_small(q: *mut u8, a: *mut u8, n: usize, v: u32) -> u32 {
    // SAFETY: caller contract.
    let (q, a) = unsafe { (limbs(q, n), &*limbs(a, n)) };
    park::parked(n >= PARK_LINEAR, || nat::divmod_small(q, a, v))
}

/// `u32` limbs of scratch `nabi_nat_divmod` needs.
#[unsafe(no_mangle)]
pub const extern "C" fn nabi_nat_divmod_scratch(an: usize, bn: usize) -> usize {
    nat::divmod_scratch(an, bn) * nat::PER
}

/// `q[0..=an - bn] = a / b`, `r[0..bn] = a % b` for `an >= bn >= 2`, the
/// top limb of `b` nonzero; `t` holds `nabi_nat_divmod_scratch(an, bn)`.
///
/// # Safety
/// Live `GcBuf<u32>`s of at least those lengths; `q`, `r` and `t`
/// distinct from each other and from `a` / `b`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nabi_nat_divmod(
    q: *mut u8,
    r: *mut u8,
    a: *mut u8,
    an: usize,
    b: *mut u8,
    bn: usize,
    t: *mut u8,
) {
    // SAFETY: caller contract; `a` / `b` only read.
    let (a, b, q, r, t) = unsafe {
        (
            &*limbs(a, an),
            &*limbs(b, bn),
            limbs(q, an - bn + 1),
            limbs(r, bn),
            words(t, nat::divmod_scratch(an, bn)),
        )
    };
    parked(an, || nat::divmod(q, r, a, b, t));
}

/// `u32` limbs of scratch `nabi_nat_mul` needs for an `an` x `bn` product.
#[unsafe(no_mangle)]
pub const extern "C" fn nabi_nat_mul_scratch(an: usize, bn: usize) -> usize {
    nat::product_scratch(an, bn) * nat::PER
}

/// `r[0..an + bn] = a * b`; `t` holds `nabi_nat_mul_scratch(an, bn)`
/// limbs. `a` and `b` may be the same buffer (`an == bn` squares).
///
/// # Safety
/// Live `GcBuf<u32>`s of at least those lengths; `r` and `t` distinct
/// from each other and from `a` / `b`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nabi_nat_mul(
    r: *mut u8,
    a: *mut u8,
    an: usize,
    b: *mut u8,
    bn: usize,
    t: *mut u8,
) {
    let square = a == b && an == bn;
    // SAFETY: caller contract; `a` / `b` only read.
    let (a, b, r, t) = unsafe {
        (
            &*limbs(a, an),
            &*limbs(b, bn),
            limbs(r, an + bn),
            words(t, nat::product_scratch(an, bn)),
        )
    };
    parked(an + bn, || nat::product(r, a, b, square, t));
}

/// The transform length `nabi_nat_mul` takes for an `an` x `bn` product
/// (`u32` limbs), 0 when it does not use the NTT.
#[unsafe(no_mangle)]
pub const extern "C" fn nabi_nat_ntt_len(an: usize, bn: usize) -> usize {
    nat::product_ntt_len(an, bn)
}

/// `w[0..6 n]` = root tables for transforms up to length `n` (a power of
/// two, at most what `nabi_nat_ntt_len` returns).
///
/// # Safety
/// A live `GcBuf<u32>` of at least `6 n` elements.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nabi_nat_ntt_roots(w: *mut u8, n: usize) {
    // SAFETY: caller contract.
    let w = unsafe { limbs(w, 6 * n) };
    parked(n, || nat::ntt_roots(w, n));
}

/// `f[0..3 n]` = the transforms of `b[0..bn]` for products of up to `n`
/// limbs, roots `w` from `nabi_nat_ntt_roots(w, wn)`, `wn >= n`.
///
/// # Safety
/// Live `GcBuf<u32>`s of at least those lengths; `f` distinct from the
/// others.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nabi_nat_ntt_prep(
    f: *mut u8,
    b: *mut u8,
    bn: usize,
    n: usize,
    w: *mut u8,
    wn: usize,
) {
    // SAFETY: caller contract; `b` and `w` only read.
    let (f, b, w) = unsafe { (limbs(f, 3 * n), &*limbs(b, bn), &*limbs(w, 6 * wn)) };
    parked(n, || nat::ntt_forward(f, n, b, w, wn));
}

/// `r = a * b mod (B^n - 1)` in `min(an + bn, n)` limbs (`B = 2^32`;
/// the exact product when `an + bn <= n`) for `b` prepared in `f`
/// (`nabi_nat_ntt_prep`, length `n >= an, bn`, roots `w` of `wn`); `t`
/// holds `3 n` limbs.
///
/// # Safety
/// Live `GcBuf<u32>`s of at least those lengths; `r` and `t` distinct
/// from each other and from the rest.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nabi_nat_ntt_mul(
    r: *mut u8,
    a: *mut u8,
    an: usize,
    f: *mut u8,
    bn: usize,
    n: usize,
    w: *mut u8,
    wn: usize,
    t: *mut u8,
) {
    // SAFETY: caller contract; `a`, `f` and `w` only read.
    let (r, a, f, w, t) = unsafe {
        (
            limbs(r, n.min(an + bn)),
            &*limbs(a, an),
            &*limbs(f, 3 * n),
            &*limbs(w, 6 * wn),
            limbs(t, 3 * n),
        )
    };
    parked(n, || nat::ntt_product(r, a, f, bn, n, w, wn, t));
}

/// The modulus length `m >= n` (`B^m - 1`) `nabi_nat_mulmod` serves best
/// for an `an` x `bn` product: a transform length, or `n` itself.
#[unsafe(no_mangle)]
pub const extern "C" fn nabi_nat_mulmod_len(an: usize, bn: usize, n: usize) -> usize {
    nat::mulmod_len(an, bn, n)
}

/// `u32` limbs of scratch `nabi_nat_mulmod` needs.
#[unsafe(no_mangle)]
pub const extern "C" fn nabi_nat_mulmod_scratch(an: usize, bn: usize, m: usize) -> usize {
    nat::mulmod_scratch(an, bn, m) * nat::PER
}

/// `r[0..m] = a * b mod (B^m - 1)` (`B = 2^32`); `t` holds
/// `nabi_nat_mulmod_scratch(an, bn, m)` limbs. `a` and `b` may be the
/// same buffer (`an == bn` squares).
///
/// # Safety
/// Live `GcBuf<u32>`s of at least those lengths; `r` and `t` distinct
/// from each other and from `a` / `b`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nabi_nat_mulmod(
    r: *mut u8,
    a: *mut u8,
    an: usize,
    b: *mut u8,
    bn: usize,
    m: usize,
    t: *mut u8,
) {
    let square = a == b && an == bn;
    // SAFETY: caller contract; `a` / `b` only read.
    let (a, b, r, t) = unsafe {
        (
            &*limbs(a, an),
            &*limbs(b, bn),
            limbs(r, m),
            words(t, nat::mulmod_scratch(an, bn, m)),
        )
    };
    parked(an + bn, || nat::mulmod(r, a, b, square, t));
}

/// `u32` limbs of scratch `nabi_nat_gcd` needs.
#[unsafe(no_mangle)]
pub const extern "C" fn nabi_nat_gcd_scratch(an: usize, bn: usize) -> usize {
    nat::gcd_scratch(an, bn) * nat::PER
}

/// `r = gcd(a, b)` (`an >= bn >= 1`, `a >= b`, both without leading
/// zero limbs); its limbs (at most `bn`). `t` holds
/// `nabi_nat_gcd_scratch(an, bn)` limbs.
///
/// # Safety
/// Live `GcBuf<u32>`s of at least those lengths (`r` of `bn`); `r` and
/// `t` distinct from each other and from `a` / `b`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nabi_nat_gcd(
    r: *mut u8,
    a: *mut u8,
    an: usize,
    b: *mut u8,
    bn: usize,
    t: *mut u8,
) -> usize {
    // SAFETY: caller contract; `a` / `b` only read.
    let (a, b, r, t) = unsafe {
        (
            &*limbs(a, an),
            &*limbs(b, bn),
            limbs(r, bn),
            words(t, nat::gcd_scratch(an, bn)),
        )
    };
    parked(an, || nat::gcd(r, a, b, t))
}

/// Writes the digits of `a[0..n]` (`n <= 64`) in base `radix` ending at
/// `out[end]` (exclusive), zero-padded to `width`; the start.
///
/// # Safety
/// Live `GcBuf`s: `out` (`u8`) of at least `end` bytes with room for the
/// digits, `a` (`u32`) of at least `n` limbs.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nabi_nat_put_digits(
    out: *mut u8,
    end: usize,
    a: *mut u8,
    n: usize,
    width: usize,
    radix: u32,
) -> usize {
    // SAFETY: caller contract.
    let (out, a) = unsafe {
        (
            slice::from_raw_parts_mut(out.add(HEADER_SIZE), end),
            &*limbs(a, n),
        )
    };
    nat::put_digits(out, a, width, radix)
}
