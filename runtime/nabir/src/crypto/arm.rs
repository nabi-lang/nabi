//! The `ARMv8` cryptographic extension: AESE / AESMC and SHA256H /
//! SHA256H2 / SHA256SU0 / SHA256SU1.

#[cfg(any(target_os = "linux", target_os = "android", windows))]
use crate::crypto::{HW_AES, HW_SHA256};
use crate::crypto::{K256, counter_block};
#[allow(clippy::wildcard_imports)]
use core::arch::aarch64::*;

/// `HWCAP_AES` / `HWCAP_SHA2` from the kernel, or the Windows
/// processor feature that covers both; none elsewhere.
#[cfg(not(target_vendor = "apple"))]
#[allow(clippy::missing_const_for_fn)]
pub(crate) fn detect() -> u32 {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        // SAFETY: plain libc call.
        let hw = unsafe { libc::getauxval(libc::AT_HWCAP) };
        let mut v = 0;
        if hw & libc::HWCAP_AES != 0 {
            v |= HW_AES;
        }
        if hw & libc::HWCAP_SHA2 != 0 {
            v |= HW_SHA256;
        }
        v
    }
    #[cfg(windows)]
    {
        /// `PF_ARM_V8_CRYPTO_INSTRUCTIONS_AVAILABLE`.
        const PF_ARM_V8_CRYPTO: u32 = 30;
        // SAFETY: plain Win32 call.
        if unsafe { nabir_common::win::IsProcessorFeaturePresent(PF_ARM_V8_CRYPTO) } != 0 {
            HW_AES | HW_SHA256
        } else {
            0
        }
    }
    #[cfg(not(any(target_os = "linux", target_os = "android", windows)))]
    {
        0
    }
}

/// AES-CTR over `len` bytes (see `nabi_aes_ctr`).
///
/// # Safety
/// The CPU has AES; `rk` holds `16 * (rounds + 1)` bytes, `src` and
/// `dst` `len` each.
#[target_feature(enable = "aes,neon")]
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
        let mut keys = [vdupq_n_u8(0); 15];
        for (i, k) in keys.iter_mut().enumerate().take(rounds + 1) {
            *k = vld1q_u8(rk.add(16 * i));
        }
        let mut c = ctr;
        let mut at = 0;
        while at < len {
            let block = counter_block(iv, c);
            c = c.wrapping_add(1);
            let mut x = vld1q_u8(block.as_ptr());
            for k in &keys[..rounds - 1] {
                x = vaesmcq_u8(vaeseq_u8(x, *k));
            }
            x = veorq_u8(vaeseq_u8(x, keys[rounds - 1]), keys[rounds]);
            let n = (len - at).min(16);
            if n == 16 {
                let p = vld1q_u8(src.add(at));
                vst1q_u8(dst.add(at), veorq_u8(p, x));
            } else {
                let mut tail = [0u8; 16];
                core::ptr::copy_nonoverlapping(src.add(at), tail.as_mut_ptr(), n);
                let p = vld1q_u8(tail.as_ptr());
                vst1q_u8(tail.as_mut_ptr(), veorq_u8(p, x));
                core::ptr::copy_nonoverlapping(tail.as_ptr(), dst.add(at), n);
            }
            at += n;
        }
        keys.fill(vdupq_n_u8(0));
    }
}

/// `blocks` compressions of `data` into `state`.
///
/// # Safety
/// The CPU has SHA2; `state` holds eight words, `data` `64 * blocks`
/// bytes.
#[target_feature(enable = "sha2,neon")]
pub(crate) unsafe fn sha256(state: *mut u32, data: *const u8, blocks: usize) {
    // SAFETY: caller contract.
    unsafe {
        let mut s0 = vld1q_u32(state);
        let mut s1 = vld1q_u32(state.add(4));
        for b in 0..blocks {
            let p = data.add(64 * b);
            let (save0, save1) = (s0, s1);
            let mut m = [vdupq_n_u32(0); 4];
            for (i, w) in m.iter_mut().enumerate() {
                *w = vreinterpretq_u32_u8(vrev32q_u8(vld1q_u8(p.add(16 * i))));
            }
            for g in 0..16 {
                let wk = vaddq_u32(m[g % 4], vld1q_u32(K256.as_ptr().add(4 * g)));
                let abcd = s0;
                s0 = vsha256hq_u32(s0, s1, wk);
                s1 = vsha256h2q_u32(s1, abcd, wk);
                if g < 12 {
                    m[g % 4] = vsha256su1q_u32(
                        vsha256su0q_u32(m[g % 4], m[(g + 1) % 4]),
                        m[(g + 2) % 4],
                        m[(g + 3) % 4],
                    );
                }
            }
            s0 = vaddq_u32(s0, save0);
            s1 = vaddq_u32(s1, save1);
        }
        vst1q_u32(state, s0);
        vst1q_u32(state.add(4), s1);
    }
}
