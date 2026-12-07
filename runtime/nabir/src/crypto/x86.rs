//! AES-NI and the SHA extensions (SHA256RNDS2 / SHA256MSG1 /
//! SHA256MSG2).

use crate::crypto::{HW_AES, HW_SHA256, K256, counter_block};
#[allow(clippy::wildcard_imports)]
use core::arch::x86_64::*;

/// CPUID: AES-NI (leaf 1 ECX bit 25); the SHA extensions (leaf 7 EBX
/// bit 29) with the SSSE3 and SSE4.1 shuffles and blends the code uses
/// (leaf 1 ECX bits 9 and 19).
pub(crate) fn detect() -> u32 {
    // SAFETY: CPUID exists on every x86_64 CPU.
    let (max, l1) = unsafe { (__cpuid(0).eax, __cpuid(1)) };
    let mut v = 0;
    if l1.ecx & (1 << 25) != 0 {
        v |= HW_AES;
    }
    let ssse3_sse41 = l1.ecx & (1 << 9) != 0 && l1.ecx & (1 << 19) != 0;
    // SAFETY: leaf 7 exists when the maximum leaf is at least 7.
    if max >= 7 && ssse3_sse41 && unsafe { __cpuid_count(7, 0) }.ebx & (1 << 29) != 0 {
        v |= HW_SHA256;
    }
    v
}

/// AES-CTR over `len` bytes (see `nabi_aes_ctr`).
///
/// # Safety
/// The CPU has AES-NI; `rk` holds `16 * (rounds + 1)` bytes, `src` and
/// `dst` `len` each.
#[target_feature(enable = "aes,sse2")]
pub(crate) unsafe fn aes_ctr(
    rk: *const u8,
    rounds: usize,
    iv: &[u8; 16],
    ctr: u32,
    src: *const u8,
    dst: *mut u8,
    len: usize,
) {
    // SAFETY: caller contract; each load and store stays in its buffer.
    unsafe {
        let mut keys = [_mm_setzero_si128(); 15];
        for (i, k) in keys.iter_mut().enumerate().take(rounds + 1) {
            *k = _mm_loadu_si128(rk.add(16 * i).cast());
        }
        let mut c = ctr;
        let mut at = 0;
        while at < len {
            let block = counter_block(iv, c);
            c = c.wrapping_add(1);
            let mut x = _mm_xor_si128(_mm_loadu_si128(block.as_ptr().cast()), keys[0]);
            for k in &keys[1..rounds] {
                x = _mm_aesenc_si128(x, *k);
            }
            x = _mm_aesenclast_si128(x, keys[rounds]);
            let n = (len - at).min(16);
            if n == 16 {
                let p = _mm_loadu_si128(src.add(at).cast());
                _mm_storeu_si128(dst.add(at).cast(), _mm_xor_si128(p, x));
            } else {
                let mut tail = [0u8; 16];
                core::ptr::copy_nonoverlapping(src.add(at), tail.as_mut_ptr(), n);
                let p = _mm_loadu_si128(tail.as_ptr().cast());
                _mm_storeu_si128(tail.as_mut_ptr().cast(), _mm_xor_si128(p, x));
                core::ptr::copy_nonoverlapping(tail.as_ptr(), dst.add(at), n);
            }
            at += n;
        }
        keys.fill(_mm_setzero_si128());
    }
}

/// `blocks` compressions of `data` into `state` (Intel's SHA-NI
/// layout: the state as ABEF and CDGH).
///
/// # Safety
/// The CPU has SHA, SSSE3 and SSE4.1; `state` holds eight words, `data`
/// `64 * blocks` bytes.
#[target_feature(enable = "sha,sse2,ssse3,sse4.1")]
pub(crate) unsafe fn sha256(state: *mut u32, data: *const u8, blocks: usize) {
    // SAFETY: caller contract.
    unsafe {
        let mask = _mm_set_epi64x(0x0c0d_0e0f_0809_0a0b, 0x0405_0607_0001_0203);
        let dcba = _mm_shuffle_epi32(_mm_loadu_si128(state.cast()), 0xb1);
        let hgfe = _mm_shuffle_epi32(_mm_loadu_si128(state.add(4).cast()), 0x1b);
        let mut s0 = _mm_alignr_epi8(dcba, hgfe, 8);
        let mut s1 = _mm_blend_epi16(hgfe, dcba, 0xf0);
        for b in 0..blocks {
            let p = data.add(64 * b);
            let (save0, save1) = (s0, s1);
            let mut m = [_mm_setzero_si128(); 4];
            for (i, w) in m.iter_mut().enumerate() {
                *w = _mm_shuffle_epi8(_mm_loadu_si128(p.add(16 * i).cast()), mask);
            }
            for g in 0..16 {
                let mut wk =
                    _mm_add_epi32(m[g % 4], _mm_loadu_si128(K256.as_ptr().add(4 * g).cast()));
                s1 = _mm_sha256rnds2_epu32(s1, s0, wk);
                wk = _mm_shuffle_epi32(wk, 0x0e);
                s0 = _mm_sha256rnds2_epu32(s0, s1, wk);
                if g < 12 {
                    let t = _mm_add_epi32(
                        _mm_sha256msg1_epu32(m[g % 4], m[(g + 1) % 4]),
                        _mm_alignr_epi8(m[(g + 3) % 4], m[(g + 2) % 4], 4),
                    );
                    m[g % 4] = _mm_sha256msg2_epu32(t, m[(g + 3) % 4]);
                }
            }
            s0 = _mm_add_epi32(s0, save0);
            s1 = _mm_add_epi32(s1, save1);
        }
        let feba = _mm_shuffle_epi32(s0, 0x1b);
        let dchg = _mm_shuffle_epi32(s1, 0xb1);
        _mm_storeu_si128(state.cast(), _mm_blend_epi16(feba, dchg, 0xf0));
        _mm_storeu_si128(state.add(4).cast(), _mm_alignr_epi8(dchg, feba, 8));
    }
}
