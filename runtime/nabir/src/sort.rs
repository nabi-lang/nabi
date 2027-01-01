//! Sorting a buffer of integers: by their bits, a few by `core`'s
//! comparing sort. Equal ones are the same value.

mod radix;

use crate::park::parked;
use nabir_common::header::HEADER_SIZE;

/// Elements from which a sort runs parked: about 100 us of work.
const LONG: usize = 1 << 13;

macro_rules! sort {
    ($($name:ident: $t:ty),* $(,)?) => {
        $(
            /// `b[at..at + n]` ascending.
            ///
            /// # Safety
            /// `b` is a live buffer of the type with `at + n` elements.
            #[unsafe(no_mangle)]
            #[allow(clippy::cast_ptr_alignment)] // a buffer's elements are aligned
            pub unsafe extern "C" fn $name(b: *mut u8, at: usize, n: usize) {
                // SAFETY: caller contract; elements start after the header.
                let xs = unsafe {
                    core::slice::from_raw_parts_mut(b.add(HEADER_SIZE).cast::<$t>().add(at), n)
                };
                parked(n >= LONG, || radix::sort(xs));
            }
        )*
    };
}

sort! {
    nabi_sort_i8: i8,
    nabi_sort_i16: i16,
    nabi_sort_i32: i32,
    nabi_sort_i64: i64,
    nabi_sort_u8: u8,
    nabi_sort_u16: u16,
    nabi_sort_u32: u32,
    nabi_sort_u64: u64,
}

/// The order of the `n` integers of `kind` (`core`'s `num_kind`: the
/// bits, 100 more when signed) at the front of `keys`: `pairs` gets
/// `(key, index)` each, ascending, equal keys by index.
///
/// # Safety
/// `keys` is a live buffer of `n` such integers, `pairs` one of `2 * n`
/// `u64`s.
#[unsafe(no_mangle)]
#[allow(clippy::cast_ptr_alignment)] // a buffer's elements are aligned
pub unsafe extern "C" fn nabi_sort_order(keys: *mut u8, n: usize, kind: u32, pairs: *mut u8) {
    // SAFETY: caller contract; elements start after the header.
    let (keys, pairs) = unsafe {
        let pairs = pairs.add(HEADER_SIZE).cast::<[u64; 2]>();
        (
            keys.add(HEADER_SIZE),
            core::slice::from_raw_parts_mut(pairs, n),
        )
    };
    parked(n >= LONG, || {
        let size = (kind % 100) as usize / 8;
        // A signed key's order is the unsigned one past the sign bit.
        let flip = if kind > 100 { 1u64 << 63 } else { 0 };
        for (i, p) in pairs.iter_mut().enumerate() {
            // SAFETY: element `i` of `keys`.
            let k = unsafe {
                let at = keys.add(i * size);
                match kind {
                    8 => u64::from(at.read()),
                    16 => u64::from(at.cast::<u16>().read()),
                    32 => u64::from(at.cast::<u32>().read()),
                    108 => i64::from(at.cast::<i8>().read()).cast_unsigned(),
                    116 => i64::from(at.cast::<i16>().read()).cast_unsigned(),
                    132 => i64::from(at.cast::<i32>().read()).cast_unsigned(),
                    _ => at.cast::<u64>().read(),
                }
            };
            *p = [k ^ flip, i as u64];
        }
        radix::sort(pairs);
    });
}
