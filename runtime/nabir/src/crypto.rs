//! AES and SHA-256 on CPU instructions, for `core::crypto`: AES-NI and
//! SHA-NI on `x86_64`, the `ARMv8` cryptographic extension on aarch64. The
//! library asks `nabi_crypto_hw` once per key or hash and keeps its
//! bitsliced and portable code where it says no. The instructions take
//! the same time for every input, and the code around them has no
//! branch or address that depends on key, data or state.
//! `NABI_CRYPTO_SOFT=1` turns them off (the software paths' tests).

#[cfg(target_arch = "aarch64")]
mod arm;
#[cfg(target_arch = "x86_64")]
mod x86;

use core::sync::atomic::{AtomicU32, Ordering};
use nabir_common::header::HEADER_SIZE;

/// AES rounds on the CPU.
const HW_AES: u32 = 1;
/// SHA-256 compression on the CPU.
const HW_SHA256: u32 = 2;
/// Not looked up yet.
const UNKNOWN: u32 = u32::MAX;

static HW: AtomicU32 = AtomicU32::new(UNKNOWN);

/// What this CPU does in hardware: `HW_AES | HW_SHA256` bits.
#[unsafe(no_mangle)]
pub extern "C" fn nabi_crypto_hw() -> u32 {
    let v = HW.load(Ordering::Relaxed);
    if v != UNKNOWN {
        return v;
    }
    let soft = nabir_common::env_knob(c"NABI_CRYPTO_SOFT", "1", |v| (v == b"1").then_some(()));
    let v = if soft.is_some() { 0 } else { detect() };
    HW.store(v, Ordering::Relaxed);
    v
}

#[cfg(target_arch = "x86_64")]
fn detect() -> u32 {
    x86::detect()
}

/// Every Apple arm64 core has both.
#[cfg(all(target_arch = "aarch64", target_vendor = "apple"))]
const fn detect() -> u32 {
    HW_AES | HW_SHA256
}

#[cfg(all(target_arch = "aarch64", not(target_vendor = "apple")))]
fn detect() -> u32 {
    arm::detect()
}

#[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
const fn detect() -> u32 {
    0
}

/// Word `i` of the `GcBuf<u32>` `buf`.
#[allow(clippy::cast_ptr_alignment)] // GC payloads are 8-aligned
const unsafe fn words(buf: *const u8, i: usize) -> *const u32 {
    // SAFETY: caller contract; elements follow the header.
    unsafe { buf.add(HEADER_SIZE).cast::<u32>().add(i) }
}

/// AES-CTR as GCM runs it: `dst[doff..][..len]` = `src[soff..][..len]`
/// XOR the key stream of the counter blocks `nonce[noff..][..12] ||
/// be32(ctr)`, `ctr + 1`, ... The round keys are the `4 * (rounds + 1)`
/// FIPS 197 words of the `GcBuf<u32>` `k` from word `at`, each the
/// little-endian load of its four key bytes. `src` and `dst` may be the
/// same buffer at the same offset.
///
/// # Safety
/// The library calls it only when `nabi_crypto_hw` has `HW_AES`, with
/// live buffers holding the ranges named.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nabi_aes_ctr(
    k: *const u8,
    at: usize,
    rounds: usize,
    nonce: *const u8,
    noff: usize,
    ctr: u32,
    src: *const u8,
    soff: usize,
    dst: *mut u8,
    doff: usize,
    len: usize,
) {
    if nabi_crypto_hw() & HW_AES == 0 || !(rounds == 10 || rounds == 14) {
        nabir_common::fatal(b"nabi: AES hardware path called without AES instructions");
    }
    // SAFETY: caller contract.
    unsafe {
        let rk = words(k, at).cast::<u8>();
        let mut iv = [0u8; 16];
        core::ptr::copy_nonoverlapping(nonce.add(HEADER_SIZE + noff), iv.as_mut_ptr(), 12);
        let src = src.add(HEADER_SIZE + soff);
        let dst = dst.add(HEADER_SIZE + doff);
        #[cfg(target_arch = "x86_64")]
        x86::aes_ctr(rk, rounds, &iv, ctr, src, dst, len);
        #[cfg(target_arch = "aarch64")]
        arm::aes_ctr(rk, rounds, &iv, ctr, src, dst, len);
        #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
        let _ = (rk, iv, ctr, src, dst, len);
    }
}

/// `blocks` SHA-256 compressions of `data[off..][..64 * blocks]` into
/// the eight state words of the `GcBuf<u32>` `state`.
///
/// # Safety
/// The library calls it only when `nabi_crypto_hw` has `HW_SHA256`,
/// with live buffers holding the ranges named.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nabi_sha256_blocks(
    state: *mut u8,
    data: *const u8,
    off: usize,
    blocks: usize,
) {
    if nabi_crypto_hw() & HW_SHA256 == 0 {
        nabir_common::fatal(b"nabi: SHA-256 hardware path called without SHA-256 instructions");
    }
    // SAFETY: caller contract.
    unsafe {
        let st = words(state, 0).cast_mut();
        let p = data.add(HEADER_SIZE + off);
        #[cfg(target_arch = "x86_64")]
        x86::sha256(st, p, blocks);
        #[cfg(target_arch = "aarch64")]
        arm::sha256(st, p, blocks);
        #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
        let _ = (st, p, blocks);
    }
}

/// SHA-256's round constants.
#[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
const K256: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

/// The counter block for `ctr`: `iv[..12] || be32(ctr)`.
#[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
fn counter_block(iv: &[u8; 16], ctr: u32) -> [u8; 16] {
    let mut b = *iv;
    b[12..].copy_from_slice(&ctr.to_be_bytes());
    b
}

#[cfg(all(test, any(target_arch = "x86_64", target_arch = "aarch64")))]
mod tests {
    use super::*;

    /// FIPS 197 C.1 / C.3 keys, expanded the way the library does.
    fn expand(key: &[u8]) -> ([u32; 60], usize) {
        const SBOX: [u8; 256] = {
            // Built from the GF(2^8) inverse and the affine map.
            let mut s = [0u8; 256];
            let mut i = 0;
            while i < 256 {
                let mut inv = 0u8;
                if i != 0 {
                    let mut j = 1;
                    while j < 256 {
                        let (mut a, mut b, mut p) = (i as u8, j as u8, 0u8);
                        while b != 0 {
                            if b & 1 != 0 {
                                p ^= a;
                            }
                            let hi = a & 0x80;
                            a <<= 1;
                            if hi != 0 {
                                a ^= 0x1b;
                            }
                            b >>= 1;
                        }
                        if p == 1 {
                            inv = j as u8;
                            break;
                        }
                        j += 1;
                    }
                }
                s[i] = inv
                    ^ inv.rotate_left(1)
                    ^ inv.rotate_left(2)
                    ^ inv.rotate_left(3)
                    ^ inv.rotate_left(4)
                    ^ 0x63;
                i += 1;
            }
            s
        };
        let nk = key.len() / 4;
        let rounds = nk + 6;
        let mut w = [0u32; 60];
        for i in 0..nk {
            w[i] = u32::from_le_bytes(key[4 * i..4 * i + 4].try_into().unwrap());
        }
        let mut rcon = 1u8;
        for i in nk..4 * (rounds + 1) {
            let mut t = w[i - 1];
            if i % nk == 0 {
                t = t.rotate_right(8);
                t = u32::from_le_bytes(t.to_le_bytes().map(|b| SBOX[b as usize])) ^ u32::from(rcon);
                rcon = (rcon << 1) ^ if rcon & 0x80 != 0 { 0x1b } else { 0 };
            } else if nk > 6 && i % nk == 4 {
                t = u32::from_le_bytes(t.to_le_bytes().map(|b| SBOX[b as usize]));
            }
            w[i] = w[i - nk] ^ t;
        }
        (w, rounds)
    }

    fn hex(s: &str) -> Vec<u8> {
        (0..s.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
            .collect()
    }

    /// One block: the key stream of a counter block equal to `pt`.
    fn encrypt(key: &str, pt: &str) -> Vec<u8> {
        let (w, rounds) = expand(&hex(key));
        let p = hex(pt);
        let mut iv = [0u8; 16];
        iv[..12].copy_from_slice(&p[..12]);
        let ctr = u32::from_be_bytes(p[12..].try_into().unwrap());
        let zero = [0u8; 16];
        let mut out = [0u8; 16];
        // SAFETY: 16 bytes each; `w` holds the schedule.
        unsafe {
            let rk = w.as_ptr().cast::<u8>();
            #[cfg(target_arch = "x86_64")]
            x86::aes_ctr(rk, rounds, &iv, ctr, zero.as_ptr(), out.as_mut_ptr(), 16);
            #[cfg(target_arch = "aarch64")]
            arm::aes_ctr(rk, rounds, &iv, ctr, zero.as_ptr(), out.as_mut_ptr(), 16);
        }
        out.to_vec()
    }

    #[test]
    fn aes_fips197() {
        if detect() & HW_AES == 0 {
            return;
        }
        let pt = "00112233445566778899aabbccddeeff";
        assert_eq!(
            encrypt("000102030405060708090a0b0c0d0e0f", pt),
            hex("69c4e0d86a7b0430d8cdb78070b4c55a")
        );
        assert_eq!(
            encrypt(
                "000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f",
                pt
            ),
            hex("8ea2b7ca516745bfeafc49904b496089")
        );
    }

    #[test]
    fn sha256_abc() {
        if detect() & HW_SHA256 == 0 {
            return;
        }
        let mut st: [u32; 8] = [
            0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
            0x5be0cd19,
        ];
        let mut block = [0u8; 64];
        block[..3].copy_from_slice(b"abc");
        block[3] = 0x80;
        block[63] = 24;
        // SAFETY: one block, eight state words.
        unsafe {
            #[cfg(target_arch = "x86_64")]
            x86::sha256(st.as_mut_ptr(), block.as_ptr(), 1);
            #[cfg(target_arch = "aarch64")]
            arm::sha256(st.as_mut_ptr(), block.as_ptr(), 1);
        }
        assert_eq!(
            st,
            [
                0xba7816bf, 0x8f01cfea, 0x414140de, 0x5dae2223, 0xb00361a3, 0x96177a9c, 0xb410ff61,
                0xf20015ad
            ]
        );
    }
}
