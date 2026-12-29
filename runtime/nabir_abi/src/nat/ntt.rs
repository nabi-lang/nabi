//! Three-prime NTT products and products mod B^n - 1.

#[allow(clippy::wildcard_imports)]
use crate::nat::*;

// NTT multiplication. The `u32` digits of both operands are
// coefficients; their cyclic convolution is computed modulo three
// primes p < 2^30 with 2^23 | p - 1
// (Montgomery arithmetic, R = 2^32) and put back together by Garner's
// CRT. A coefficient of the product is below min(len) 2^64 <= 2^86 <
// p1 p2 p3 (2^88.2), so transform lengths up to 2^23 are exact. The
// butterflies keep values in [0, 2p) (Harvey's lazy reduction, which
// needs 4p < 2^32).

/// The primes.
pub(crate) const P1: u32 = 998_244_353;

pub(crate) const P2: u32 = 754_974_721;

pub(crate) const P3: u32 = 469_762_049;

/// The longest transform (`u32` coefficients).
pub(crate) const NTT_MAX: usize = 1 << 23;

pub(crate) const fn pow_mod(b: u64, e: u64, p: u64) -> u64 {
    let (mut b, mut e, mut r) = (b % p, e, 1u64);
    while e > 0 {
        if e & 1 == 1 {
            r = r * b % p;
        }
        b = b * b % p;
        e >>= 1;
    }
    r
}

/// Montgomery arithmetic modulo the prime `P` (R = 2^32).
pub(crate) struct Mont<const P: u32>;

impl<const P: u32> Mont<P> {
    /// -P^-1 mod 2^32 (Newton: x (2 - P x) doubles the correct bits).
    pub(crate) const PINV: u32 = {
        assert!(P < 1 << 30);
        let mut x = 1u32;
        let mut i = 0;
        while i < 5 {
            x = x.wrapping_mul(2u32.wrapping_sub(P.wrapping_mul(x)));
            i += 1;
        }
        x.wrapping_neg()
    };

    /// a b / R mod P, in [0, 2P) for `a b < 2^32 P` (`a < 4P, b < P`, or
    /// both below 2P).
    #[inline]
    pub(crate) const fn mul(a: u32, b: u32) -> u32 {
        let t = a as u64 * b as u64;
        // The low half of `t`, as 32-bit products (vectorizes).
        let m = a.wrapping_mul(b).wrapping_mul(Self::PINV);
        ((t + m as u64 * P as u64) >> 32) as u32
    }

    /// [0, 2k P) to [0, k P) (`k` = 1, 2, 4; `4 P < 2^32`): wraps unless
    /// `x >= k P`.
    #[inline]
    pub(crate) const fn fold<const K: u32>(x: u32) -> u32 {
        let y = x.wrapping_sub(K * P);
        if y < x { y } else { x }
    }

    /// `x R mod P`.
    pub(crate) const fn to_mont(x: u64) -> u32 {
        (((x % P as u64) << 32) % P as u64) as u32
    }

    /// Root tables for length `n`: `rt[h + j] = w_2h^j` for each half
    /// length `h` (Montgomery form, below P), `irt` the same for the
    /// inverses.
    pub(crate) fn roots(g: u32, n: usize, rt: &mut [u32], irt: &mut [u32]) {
        // The first `K` powers in sequence, then each from the one `K`
        // back: independent products instead of one chain of `h`.
        const K: usize = 16;
        let p = u64::from(P);
        let w = pow_mod(u64::from(g), (p - 1) / n as u64, p);
        let wi = pow_mod(w, p - 2, p);
        let h = n / 2;
        let (mut x, mut y) = (Self::to_mont(1), Self::to_mont(1));
        let (wm, wim) = (Self::to_mont(w), Self::to_mont(wi));
        for j in 0..h.min(K) {
            rt[h + j] = x;
            irt[h + j] = y;
            x = Self::fold::<1>(Self::mul(x, wm));
            y = Self::fold::<1>(Self::mul(y, wim));
        }
        for j in K..h {
            rt[h + j] = Self::fold::<1>(Self::mul(rt[h + j - K], x));
            irt[h + j] = Self::fold::<1>(Self::mul(irt[h + j - K], y));
        }
        let mut h = h / 2;
        while h >= 1 {
            for j in 0..h {
                rt[h + j] = rt[2 * h + 2 * j];
                irt[h + j] = irt[2 * h + 2 * j];
            }
            h /= 2;
        }
    }

    /// Forward transform (decimation in frequency, length >= 4): natural
    /// order in, bit-reversed out; values in [0, 2P) both ends.
    pub(crate) fn forward(a: &mut [u32], rt: &[u32]) {
        let mut h = a.len() / 2;
        while h >= 4 {
            let w = &rt[h..2 * h];
            for blk in a.chunks_exact_mut(2 * h) {
                let (x, y) = blk.split_at_mut(h);
                for ((u, v), &w) in x.iter_mut().zip(y.iter_mut()).zip(w) {
                    let (s, d) = (*u, *v);
                    *u = Self::fold::<2>(s + d);
                    *v = Self::mul(s + 2 * P - d, w);
                }
            }
            h /= 2;
        }
        // h = 2 and 1 together; the twiddles are 1 but for w_4.
        let w4 = rt[3];
        for p in a.as_chunks_mut::<4>().0 {
            let (y0, y2) = (
                Self::fold::<2>(p[0] + p[2]),
                Self::fold::<2>(p[0] + 2 * P - p[2]),
            );
            let (y1, y3) = (
                Self::fold::<2>(p[1] + p[3]),
                Self::mul(p[1] + 2 * P - p[3], w4),
            );
            p[0] = Self::fold::<2>(y0 + y1);
            p[1] = Self::fold::<2>(y0 + 2 * P - y1);
            p[2] = Self::fold::<2>(y2 + y3);
            p[3] = Self::fold::<2>(y2 + 2 * P - y3);
        }
    }

    /// Inverse transform without the 1/n (decimation in time, length >=
    /// 4): bit-reversed in, natural order out; values in [0, 2P) both
    /// ends.
    pub(crate) fn inverse(a: &mut [u32], irt: &[u32]) {
        let n = a.len();
        // h = 1 and 2 together; the twiddles are 1 but for w_4^-1.
        let w4 = irt[3];
        for p in a.as_chunks_mut::<4>().0 {
            let (y0, y1) = (
                Self::fold::<2>(p[0] + p[1]),
                Self::fold::<2>(p[0] + 2 * P - p[1]),
            );
            let (y2, y3) = (
                Self::fold::<2>(p[2] + p[3]),
                Self::fold::<2>(p[2] + 2 * P - p[3]),
            );
            let t = Self::mul(y3, w4);
            p[0] = Self::fold::<2>(y0 + y2);
            p[2] = Self::fold::<2>(y0 + 2 * P - y2);
            p[1] = Self::fold::<2>(y1 + t);
            p[3] = Self::fold::<2>(y1 + 2 * P - t);
        }
        let mut h = 4;
        while h < n {
            let w = &irt[h..2 * h];
            for blk in a.chunks_exact_mut(2 * h) {
                let (x, y) = blk.split_at_mut(h);
                for ((u, v), &w) in x.iter_mut().zip(y.iter_mut()).zip(w) {
                    let (s, d) = (*u, Self::mul(*v, w));
                    *u = Self::fold::<2>(s + d);
                    *v = Self::fold::<2>(s + 2 * P - d);
                }
            }
            h *= 2;
        }
    }

    /// `f = d mod P`, zero-extended.
    pub(crate) fn load(f: &mut [u32], d: &[u32]) {
        for (x, &v) in f.iter_mut().zip(d) {
            *x = v % P;
        }
        f[d.len()..].fill(0);
    }

    /// `f = f g` pointwise (`g` empty: `f^2`).
    pub(crate) fn pointwise(f: &mut [u32], g: &[u32]) {
        if g.is_empty() {
            for x in f.iter_mut() {
                *x = Self::mul(*x, *x);
            }
        } else {
            for (x, &y) in f.iter_mut().zip(g) {
                *x = Self::mul(*x, y);
            }
        }
    }

    /// The factor that undoes the 1/R of the pointwise products and the
    /// factor `n` of the transforms (applied in the CRT pass).
    pub(crate) const fn scale(n: usize) -> u32 {
        let p = P as u64;
        let r2 = (1u64 << 32) % p;
        (r2 * r2 % p * pow_mod(n as u64, p - 2, p) % p) as u32
    }
}

/// Primitive roots of P1, P2, P3.
pub(crate) const G: [u32; 3] = [3, 11, 3];

/// The `u32` limbs of `res` (three residue vectors of `n`, in [0, 2p),
/// each times its `s`) put back together (Garner: x = x1 + p1 t2 + p1
/// p2 t3) and carried into `out`; the carry out of its top. `signed`:
/// coefficients past p1 p2 p3 / 2 are negative, `out` is then two's
/// complement and the carry its sign. `res` is overwritten.
pub(crate) fn garner(
    out: &mut [u32],
    res: &mut [u32],
    n: usize,
    s: [u32; 3],
    signed: bool,
) -> i128 {
    let (r1, rest) = res.split_at_mut(n);
    let (r2, r3) = rest.split_at_mut(n);
    let (p1, p2, p3) = (u64::from(P1), u64::from(P2), u64::from(P3));
    let i12 = const { pow_mod(P1 as u64, P2 as u64 - 2, P2 as u64) };
    let i123 = const { pow_mod(P1 as u64 * P2 as u64 % P3 as u64, P3 as u64 - 2, P3 as u64) };
    // t2 = (x2 - x1) i12, t3 = (x3 - x1 - p1 t2) i123 as Montgomery
    // products, the scales folded into the constants.
    let c2a = (u64::from(s[1]) * i12 % p2) as u32;
    let c2b = Mont::<P2>::to_mont(i12);
    let c3a = (u64::from(s[2]) * i123 % p3) as u32;
    let c3b = Mont::<P3>::to_mont(i123);
    let c3c = Mont::<P3>::to_mont(p1 % p3 * i123 % p3);
    let len = out.len();
    for ((a, b), c) in r1[..len].iter_mut().zip(&mut r2[..len]).zip(&mut r3[..len]) {
        let x1 = Mont::<P1>::fold::<1>(Mont::<P1>::mul(*a, s[0]));
        let u2 = Mont::<P2>::mul(*b, c2a) + 2 * P2 - Mont::<P2>::mul(x1, c2b);
        let t2 = Mont::<P2>::fold::<1>(Mont::<P2>::fold::<2>(u2));
        let u3 =
            Mont::<P3>::mul(*c, c3a) + 4 * P3 - Mont::<P3>::mul(x1, c3b) - Mont::<P3>::mul(t2, c3c);
        let t3 = Mont::<P3>::fold::<1>(Mont::<P3>::fold::<2>(Mont::<P3>::fold::<4>(u3)));
        (*a, *b, *c) = (x1, t2, t3);
    }
    let pp = u128::from(p1 * p2) * u128::from(p3);
    let mut carry = 0i128;
    for (i, o) in out.iter_mut().enumerate() {
        let x12 = u64::from(r1[i]) + p1 * u64::from(r2[i]);
        let x = x12 as u128 + (p1 * p2) as u128 * u128::from(r3[i]);
        let x = if signed && x > pp / 2 {
            x as i128 - pp as i128
        } else {
            x as i128
        };
        let v = carry + x;
        *o = v as u32;
        carry = v >> 32;
    }
    carry
}

/// `r += c` mod `B^r.len() - 1` (`B = 2^32`; a carry off the top comes
/// back in at the bottom), with `B^r.len() - 1` itself made 0.
pub(crate) fn wrap_in(r: &mut [u32], mut c: u128) {
    while c != 0 {
        for x in r.iter_mut() {
            let v = u128::from(*x) + c;
            *x = v as u32;
            c = v >> 32;
            if c == 0 {
                break;
            }
        }
    }
    if r.iter().all(|&x| x == u32::MAX) {
        r.fill(0);
    }
}

/// Root tables for transforms up to length `n`: per prime `rt` then
/// `irt`, `n` each. `rt[h + j]` depends on `h` only, so a table serves
/// every shorter transform.
pub fn ntt_roots(w: &mut [u32], n: usize) {
    assert!(n.is_power_of_two() && n <= NTT_MAX);
    let (w1, rest) = w.split_at_mut(2 * n);
    let (w2, w3) = rest.split_at_mut(2 * n);
    let (a, b) = w1.split_at_mut(n);
    Mont::<P1>::roots(G[0], n, a, b);
    let (a, b) = w2.split_at_mut(n);
    Mont::<P2>::roots(G[1], n, a, b);
    let (a, b) = w3[..2 * n].split_at_mut(n);
    Mont::<P3>::roots(G[2], n, a, b);
}

/// The forward transforms of `d` into `f` (`n` per prime), roots `w`
/// (`ntt_roots` for at least `n`, of `wn`).
pub fn ntt_forward(f: &mut [u32], n: usize, d: &[u32], w: &[u32], wn: usize) {
    assert!(n.is_power_of_two() && d.len() <= n && n <= wn);
    let (f1, rest) = f.split_at_mut(n);
    let (f2, f3) = rest.split_at_mut(n);
    Mont::<P1>::load(f1, d);
    Mont::<P1>::forward(f1, &w[..wn]);
    Mont::<P2>::load(f2, d);
    Mont::<P2>::forward(f2, &w[2 * wn..3 * wn]);
    Mont::<P3>::load(&mut f3[..n], d);
    Mont::<P3>::forward(&mut f3[..n], &w[4 * wn..5 * wn]);
}

/// `res = ntt_forward(d) * g` pointwise, inverted (`g` the transforms of
/// the other operand, empty to square `d`); the CRT factors.
pub(crate) fn ntt_finish(res: &mut [u32], n: usize, g: &[u32], w: &[u32], wn: usize) -> [u32; 3] {
    let (f1, rest) = res.split_at_mut(n);
    let (f2, f3) = rest.split_at_mut(n);
    let f3 = &mut f3[..n];
    let gi = |i: usize| {
        if g.is_empty() {
            g
        } else {
            &g[i * n..(i + 1) * n]
        }
    };
    Mont::<P1>::pointwise(f1, gi(0));
    Mont::<P1>::inverse(f1, &w[wn..2 * wn]);
    Mont::<P2>::pointwise(f2, gi(1));
    Mont::<P2>::inverse(f2, &w[3 * wn..4 * wn]);
    Mont::<P3>::pointwise(f3, gi(2));
    Mont::<P3>::inverse(f3, &w[5 * wn..6 * wn]);
    [
        Mont::<P1>::scale(n),
        Mont::<P2>::scale(n),
        Mont::<P3>::scale(n),
    ]
}

/// The `u32` digits of `a`.
pub(crate) const fn digits32(a: &[L]) -> &[u32] {
    // SAFETY: `L` is `PER` little-endian `u32`s (see `pack`).
    unsafe { slice::from_raw_parts(a.as_ptr().cast::<u32>(), a.len() * PER) }
}

/// Transform length (`u32` coefficients) for an `n` x `m` product.
pub(crate) const fn ntt_len(n: usize, m: usize) -> usize {
    ((n + m) * PER).next_power_of_two()
}

/// Scratch `L`s `ntt_mul` uses.
pub(crate) const fn ntt_scratch(n: usize, m: usize) -> usize {
    6 * ntt_len(n, m) / PER
}

/// `f` = the cyclic convolution of `da` and `db` (`db` empty: `da` with
/// itself) mod P, in [0, 2P); `fb`, `rt`, `irt` scratch of `f.len()`.
pub(crate) fn convolve<const P: u32>(
    g: u32,
    f: &mut [u32],
    fb: &mut [u32],
    rt: &mut [u32],
    irt: &mut [u32],
    da: &[u32],
    db: &[u32],
) {
    Mont::<P>::roots(g, f.len(), rt, irt);
    Mont::<P>::load(f, da);
    Mont::<P>::forward(f, rt);
    if db.is_empty() {
        Mont::<P>::pointwise(f, &[]);
    } else {
        Mont::<P>::load(fb, db);
        Mont::<P>::forward(fb, rt);
        Mont::<P>::pointwise(f, fb);
    }
    Mont::<P>::inverse(f, irt);
}

/// A product sum `x[a] x[b] + x[c] x[d]` (`-` when `neg`).
pub(crate) type Term = (usize, usize, usize, usize, bool);

/// `out[k] = terms[k]` over operands `x` (`u32` digits): each operand
/// transformed once per prime (length `n`, at least the longest
/// result), the sums taken pointwise; the signs of the results (a
/// negative one is left as two's complement). `t` holds `(x.len() + 3
/// terms.len() + 2) n` `u32`s.
pub(crate) fn ntt_dot(
    out: &mut [&mut [u32]],
    x: &[&[u32]],
    terms: &[Term],
    n: usize,
    t: &mut [u32],
) -> [bool; 4] {
    let (f, t) = t.split_at_mut(x.len() * n);
    let (res, t) = t.split_at_mut(3 * terms.len() * n);
    let (rt, irt) = t[..2 * n].split_at_mut(n);
    dot_prime::<P1>(G[0], f, res, 0, rt, irt, x, terms, n);
    dot_prime::<P2>(G[1], f, res, 1, rt, irt, x, terms, n);
    dot_prime::<P3>(G[2], f, res, 2, rt, irt, x, terms, n);
    let s = [
        Mont::<P1>::scale(n),
        Mont::<P2>::scale(n),
        Mont::<P3>::scale(n),
    ];
    let mut neg = [false; 4];
    for (k, (o, r)) in out.iter_mut().zip(res.chunks_exact_mut(3 * n)).enumerate() {
        let c = garner(o, r, n, s, terms[k].4);
        debug_assert!(c == 0 || c == -1);
        neg[k] = c < 0;
    }
    neg
}

/// `ntt_dot` modulo `P`: residues `which` of each term in `res`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn dot_prime<const P: u32>(
    g: u32,
    f: &mut [u32],
    res: &mut [u32],
    which: usize,
    rt: &mut [u32],
    irt: &mut [u32],
    x: &[&[u32]],
    terms: &[Term],
    n: usize,
) {
    Mont::<P>::roots(g, n, rt, irt);
    for (fi, xi) in f.chunks_exact_mut(n).zip(x) {
        Mont::<P>::load(fi, xi);
        Mont::<P>::forward(fi, rt);
    }
    for (k, &(a, b, c, d, minus)) in terms.iter().enumerate() {
        let o = &mut res[(3 * k + which) * n..(3 * k + which + 1) * n];
        let fi = |i: usize| &f[i * n..(i + 1) * n];
        let (fa, fb, fc, fd) = (fi(a), fi(b), fi(c), fi(d));
        for ((v, (&xa, &xb)), (&xc, &xd)) in
            o.iter_mut().zip(fa.iter().zip(fb)).zip(fc.iter().zip(fd))
        {
            let u = Mont::<P>::mul(xa, xb);
            let w = Mont::<P>::mul(xc, xd);
            *v = Mont::<P>::fold::<2>(if minus { u + 2 * P - w } else { u + w });
        }
        Mont::<P>::inverse(o, irt);
    }
}

/// The transform length `ntt_dot` takes for results of `total` limbs
/// from operands of at least `lo`, or none.
pub(crate) const fn dot_len(lo: usize, total: usize) -> Option<usize> {
    let n = (total * PER).next_power_of_two();
    if lo >= NTT / 2 && n <= NTT_MAX {
        Some(n)
    } else {
        None
    }
}

/// `L`s as `u32` digits, mutable.
pub(crate) const fn digits32_mut(a: &mut [L]) -> &mut [u32] {
    // SAFETY: as in `digits32`.
    unsafe { slice::from_raw_parts_mut(a.as_mut_ptr().cast::<u32>(), a.len() * PER) }
}

/// `r = a * b` by the NTT (`b` empty squares `a`), scratch `t`: one
/// prime at a time.
pub(crate) fn ntt_mul(r: &mut [L], a: &[L], b: &[L], t: &mut [L]) {
    let n = ntt_len(a.len(), if b.is_empty() { a.len() } else { b.len() });
    let (da, db) = (digits32(a), digits32(b));
    // SAFETY: `t` is `L`s; any bit pattern is a `u32`.
    let t = unsafe { slice::from_raw_parts_mut(t.as_mut_ptr().cast::<u32>(), t.len() * PER) };
    let (res, t) = t.split_at_mut(3 * n);
    let (fb, t) = t.split_at_mut(n);
    let (rt, t) = t.split_at_mut(n);
    let irt = &mut t[..n];
    let (r1, rest) = res.split_at_mut(n);
    let (r2, r3) = rest.split_at_mut(n);
    convolve::<P1>(G[0], r1, fb, rt, irt, da, db);
    convolve::<P2>(G[1], r2, fb, rt, irt, da, db);
    convolve::<P3>(G[2], r3, fb, rt, irt, da, db);
    // SAFETY: as `t` above.
    let out = unsafe { slice::from_raw_parts_mut(r.as_mut_ptr().cast::<u32>(), r.len() * PER) };
    let s = [
        Mont::<P1>::scale(n),
        Mont::<P2>::scale(n),
        Mont::<P3>::scale(n),
    ];
    let c = garner(out, res, n, s, false);
    debug_assert_eq!(c, 0);
}

/// The transform length `product` takes for `an` x `bn` limbs, 0 when it
/// does not use the NTT.
pub const fn product_ntt_len(an: usize, bn: usize) -> usize {
    let (na, nb) = (packed(an), packed(bn));
    let lo = if na < nb { na } else { nb };
    let n = ntt_len(na, nb);
    if lo >= NTT && n <= NTT_MAX { n } else { 0 }
}

/// `r = a * b mod (B^n - 1)` in `min(an + bn, n)` limbs (`B = 2^32`;
/// the exact product when `an + bn <= n`) for `b` of `bn` prepared in
/// `f` (`ntt_forward`, length `n >= an, bn`, roots `w` of `wn`); `t` of
/// `3 n`.
#[allow(clippy::too_many_arguments)]
pub fn ntt_product(
    r: &mut [u32],
    a: &[u32],
    f: &[u32],
    bn: usize,
    n: usize,
    w: &[u32],
    wn: usize,
    t: &mut [u32],
) {
    assert!(a.len() <= n && bn <= n && n <= wn);
    ntt_forward(t, n, a, w, wn);
    let s = ntt_finish(t, n, f, w, wn);
    let c = garner(r, t, n, s, false);
    let wrap = a.len() + bn > n;
    if wrap {
        wrap_in(r, c as u128);
    }
    debug_assert!(wrap || c == 0);
}

/// Whether `mulmod` takes an `an` x `bn` product mod `B^m - 1`
/// as one cyclic transform of length `m`.
pub(crate) const fn wrap_ntt(an: usize, bn: usize, m: usize) -> bool {
    let lo = if an < bn { an } else { bn };
    m.is_power_of_two() && m <= NTT_MAX && an <= m && bn <= m && packed(lo) >= NTT / 2
}

/// The modulus length `m >= n` (`B^m - 1`) `mulmod` serves best for an
/// `an` x `bn` product: a transform length, or `n` itself.
pub const fn mulmod_len(an: usize, bn: usize, n: usize) -> usize {
    let m = n.next_power_of_two();
    if wrap_ntt(an, bn, m) { m } else { n }
}

/// Scratch `L`s `mulmod` needs.
pub const fn mulmod_scratch(an: usize, bn: usize, m: usize) -> usize {
    if wrap_ntt(an, bn, m) {
        6 * m / PER
    } else {
        packed(an + bn) + product_scratch(an, bn)
    }
}

/// `r = a * b mod (B^m - 1)` (`m = r.len()`, `B = 2^32`; `a` squared
/// when `square`): a cyclic convolution when `m` is from `mulmod_len`,
/// else the product folded; `t` of `mulmod_scratch(an, bn, m)`.
pub fn mulmod(r: &mut [u32], a: &[u32], b: &[u32], square: bool, t: &mut [L]) {
    let (m, n) = (r.len(), a.len() + b.len());
    if wrap_ntt(a.len(), b.len(), m) {
        let (res, rest) = digits32_mut(t).split_at_mut(3 * m);
        let (fb, rest) = rest.split_at_mut(m);
        let (rt, irt) = rest.split_at_mut(m);
        let irt = &mut irt[..m];
        let db = if square { &[][..] } else { b };
        let (r1, rest) = res.split_at_mut(m);
        let (r2, r3) = rest.split_at_mut(m);
        convolve::<P1>(G[0], r1, fb, rt, irt, a, db);
        convolve::<P2>(G[1], r2, fb, rt, irt, a, db);
        convolve::<P3>(G[2], r3, fb, rt, irt, a, db);
        let s = [
            Mont::<P1>::scale(m),
            Mont::<P2>::scale(m),
            Mont::<P3>::scale(m),
        ];
        let c = garner(r, res, m, s, false);
        wrap_in(r, c as u128);
        return;
    }
    let (p, t) = t.split_at_mut(packed(n));
    let p = &mut digits32_mut(p)[..n];
    product(p, a, b, square, t);
    r.fill(0);
    for chunk in p.chunks(m) {
        let mut c = 0u64;
        for (x, &v) in r.iter_mut().zip(chunk) {
            let s = u64::from(*x) + u64::from(v) + c;
            *x = s as u32;
            c = s >> 32;
        }
        for x in &mut r[chunk.len()..] {
            if c == 0 {
                break;
            }
            let s = u64::from(*x) + c;
            *x = s as u32;
            c = s >> 32;
        }
        wrap_in(r, u128::from(c));
    }
    wrap_in(r, 0);
}
