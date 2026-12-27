//! Sorting a buffer of integers: `core`'s pattern-defeating sort, which
//! needs no order of equal values kept.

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
                parked(n >= LONG, || xs.sort_unstable());
            }
        )*
    };
}

sort! {
    nabi_sort_i8: i8,
    nabi_sort_i16: i16,
    nabi_sort_i32: i32,
    nabi_sort_i64: i64,
    nabi_sort_isize: isize,
    nabi_sort_u8: u8,
    nabi_sort_u16: u16,
    nabi_sort_u32: u32,
    nabi_sort_u64: u64,
    nabi_sort_usize: usize,
}
