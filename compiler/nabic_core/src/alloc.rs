//! An allocator for processes that compile (`nabic`, the browser's
//! language server; each names it `#[global_allocator]`): small blocks come from lists the
//! thread keeps, larger ones from the system's.
//!
//! A compile makes hundreds of thousands of small values (the library's
//! signatures, HIR, MIR), most of which live until it exits. A block is
//! a multiple of [`GRAIN`] bytes cut from a [`CHUNK`]; a freed one goes to
//! the freeing thread's list for its size. Chunks are never given back.

#![allow(clippy::cast_ptr_alignment)] // blocks are `GRAIN`-aligned

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::UnsafeCell;
use std::ptr;

/// A block's size is a multiple of this, and its alignment.
const GRAIN: usize = 16;
/// The largest block served from the lists.
const SMALL: usize = 1024;
const CHUNK: usize = 256 << 10;

struct Local {
    /// Freed blocks of `(i + 1) * GRAIN` bytes, each holding the next.
    free: [*mut u8; SMALL / GRAIN],
    /// What is left of the current chunk.
    at: *mut u8,
    left: usize,
}

thread_local! {
    // No destructor: usable until the thread is gone.
    static LOCAL: UnsafeCell<Local> = const {
        UnsafeCell::new(Local {
            free: [ptr::null_mut(); SMALL / GRAIN],
            at: ptr::null_mut(),
            left: 0,
        })
    };
}

/// The system's allocator behind lists of small blocks.
#[derive(Debug)]
pub struct Alloc;

const fn small(l: Layout) -> bool {
    l.size() <= SMALL && l.align() <= GRAIN
}

/// The list serving `size` bytes.
const fn class(size: usize) -> usize {
    size.saturating_sub(1) / GRAIN
}

#[cold]
#[inline(never)]
fn cut(t: &mut Local, size: usize) -> *mut u8 {
    // SAFETY: a nonzero size and a valid alignment.
    let p = unsafe { System.alloc(Layout::from_size_align_unchecked(CHUNK, GRAIN)) };
    if p.is_null() {
        return p;
    }
    // SAFETY: `size <= SMALL < CHUNK`.
    t.at = unsafe { p.add(size) };
    t.left = CHUNK - size;
    p
}

// SAFETY: a small block belongs to one owner at a time: it is cut from a
// chunk once, and is in a thread's list only between a `dealloc` and the
// `alloc` that takes it. Everything else is the system allocator's.
unsafe impl GlobalAlloc for Alloc {
    #[inline]
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        if !small(l) {
            // SAFETY: the caller's contract.
            return unsafe { System.alloc(l) };
        }
        let c = class(l.size());
        LOCAL.with(|t| {
            // SAFETY: this thread's own, and nothing here allocates
            // through it again.
            let t = unsafe { &mut *t.get() };
            let p = t.free[c];
            if !p.is_null() {
                // SAFETY: a freed block holds the next one.
                t.free[c] = unsafe { p.cast::<*mut u8>().read() };
                return p;
            }
            let size = (c + 1) * GRAIN;
            if size > t.left {
                return cut(t, size);
            }
            let p = t.at;
            // SAFETY: `size` bytes are left.
            t.at = unsafe { p.add(size) };
            t.left -= size;
            p
        })
    }

    #[inline]
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        if !small(l) {
            // SAFETY: the caller's contract; not one of ours.
            return unsafe { System.dealloc(p, l) };
        }
        LOCAL.with(|t| {
            // SAFETY: as in `alloc`; the block is free and holds a pointer.
            unsafe {
                let t = &mut *t.get();
                let c = class(l.size());
                p.cast::<*mut u8>().write(t.free[c]);
                t.free[c] = p;
            }
        });
    }

    #[inline]
    unsafe fn alloc_zeroed(&self, l: Layout) -> *mut u8 {
        if !small(l) {
            // SAFETY: the caller's contract.
            return unsafe { System.alloc_zeroed(l) };
        }
        // SAFETY: the caller's contract; a block of at least `l.size()`.
        unsafe {
            let p = self.alloc(l);
            if !p.is_null() {
                p.write_bytes(0, l.size());
            }
            p
        }
    }

    #[inline]
    unsafe fn realloc(&self, p: *mut u8, l: Layout, size: usize) -> *mut u8 {
        // SAFETY: the caller's contract.
        let new = unsafe { Layout::from_size_align_unchecked(size, l.align()) };
        match (small(l), small(new)) {
            // SAFETY: the system's block stays the system's.
            (false, false) => unsafe { System.realloc(p, l, size) },
            (true, true) if class(l.size()) == class(size) => p,
            // SAFETY: a new block, no overlap with the old one.
            _ => unsafe {
                let q = self.alloc(new);
                if !q.is_null() {
                    ptr::copy_nonoverlapping(p, q, l.size().min(size));
                    self.dealloc(p, l);
                }
                q
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Alloc, CHUNK, GRAIN, SMALL};
    use std::alloc::{GlobalAlloc, Layout};

    fn filled(p: *const u8, n: usize, v: u8) -> bool {
        // SAFETY: the tests pass live, written blocks.
        unsafe { std::slice::from_raw_parts(p, n) }
            .iter()
            .all(|&b| b == v)
    }

    #[test]
    fn blocks_are_aligned_and_apart() {
        let mut live = Vec::new();
        // Over a chunk of every size on both sides of the limit.
        for round in 0..2 * CHUNK / SMALL {
            for size in [1, 15, 16, 17, 100, SMALL - 1, SMALL, SMALL + 1, 5000] {
                let l = Layout::from_size_align(size, 8).unwrap();
                let v = (live.len() % 251) as u8;
                // SAFETY: a nonzero size; written within it.
                let p = unsafe { Alloc.alloc(l) };
                assert!(p.addr().is_multiple_of(GRAIN));
                unsafe { p.write_bytes(v, size) };
                live.push((p, l, v));
            }
            if round % 3 == 0 {
                let (p, l, v) = live.swap_remove(round);
                assert!(filled(p, l.size(), v));
                // SAFETY: allocated above with `l`.
                unsafe { Alloc.dealloc(p, l) };
            }
        }
        for (p, l, v) in live {
            assert!(filled(p, l.size(), v));
            // SAFETY: as above.
            unsafe { Alloc.dealloc(p, l) };
        }
    }

    #[test]
    fn realloc_keeps_the_bytes() {
        let mut l = Layout::from_size_align(8, 8).unwrap();
        // SAFETY: `l` is the block's layout throughout.
        unsafe {
            let mut p = Alloc.alloc_zeroed(l);
            assert!(filled(p, 8, 0));
            p.write_bytes(7, 8);
            for size in [16, 17, SMALL, SMALL + 1, 9000, 40, 8] {
                p = Alloc.realloc(p, l, size);
                l = Layout::from_size_align(size, 8).unwrap();
                assert!(filled(p, 8, 7));
            }
            Alloc.dealloc(p, l);
        }
    }

    #[test]
    fn a_reused_block_is_zeroed() {
        let l = Layout::from_size_align(48, 16).unwrap();
        // SAFETY: allocated and freed with `l`.
        unsafe {
            let p = Alloc.alloc(l);
            p.write_bytes(9, 48);
            Alloc.dealloc(p, l);
            let q = Alloc.alloc_zeroed(l);
            assert!(filled(q, 48, 0));
            Alloc.dealloc(q, l);
        }
    }

    #[test]
    fn another_thread_frees() {
        let made: Vec<Box<[u8]>> = (0..5000)
            .map(|i| vec![i as u8; 1 + i % 900].into())
            .collect();
        std::thread::spawn(move || {
            for (i, b) in made.iter().enumerate() {
                assert!(b.iter().all(|&x| x == i as u8));
            }
            drop(made);
        })
        .join()
        .unwrap();
    }
}
