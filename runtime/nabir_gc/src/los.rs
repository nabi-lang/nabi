//! The old LOS objects, kept across minor collections.
//!
//! New large objects go to the front of the LOS list and survive a
//! collection as old ones (`STICKY`), which only a full sweep or a
//! migration frees. So after each sweep the list ends in a run of old
//! objects, from [`LosOld::head`] on. A minor collection walks only the
//! objects in front of it; for the rest it reads two arrays: the old
//! objects sorted (the lookup index, [`build_index`]) and those that may
//! hold references (their dirty cards, [`scan_dirty_cards`]).

#[allow(clippy::wildcard_imports)]
use crate::*;

/// The run of old objects that ends the LOS list.
pub(crate) struct LosOld {
    /// The arrays hold exactly the list from `head` on (none: walk the
    /// whole list).
    pub(crate) ok: bool,
    /// The first object of the run (null: none).
    pub(crate) head: *mut u8,
    sorted: *mut usize,
    len: usize,
    cap: usize,
    refs: *mut usize,
    refs_len: usize,
    refs_cap: usize,
}

impl LosOld {
    pub(crate) const EMPTY: Self = Self {
        ok: false,
        head: ptr::null_mut(),
        sorted: ptr::null_mut(),
        len: 0,
        cap: 0,
        refs: ptr::null_mut(),
        refs_len: 0,
        refs_cap: 0,
    };

    /// Old objects in address order.
    pub(crate) const fn sorted(&self) -> &[usize] {
        if self.len == 0 {
            return &[];
        }
        // SAFETY: `len` entries written by `push`.
        unsafe { core::slice::from_raw_parts(self.sorted, self.len) }
    }

    /// Old objects whose cards may hold references.
    pub(crate) const fn refs(&self) -> &[usize] {
        if self.refs_len == 0 {
            return &[];
        }
        // SAFETY: `refs_len` entries written by `push`.
        unsafe { core::slice::from_raw_parts(self.refs, self.refs_len) }
    }

    pub(crate) const fn len(&self) -> usize {
        self.len
    }

    /// Forget every object (a sweep that walks the whole list refills).
    pub(crate) const fn clear(&mut self) {
        self.len = 0;
        self.refs_len = 0;
        self.head = ptr::null_mut();
    }

    /// Add the old object `o`, out of order until [`Self::seal`].
    pub(crate) fn push(&mut self, o: *mut u8) {
        mark::append(&mut self.sorted, &mut self.len, &mut self.cap, o as usize);
        if holds_refs(o) {
            mark::append(
                &mut self.refs,
                &mut self.refs_len,
                &mut self.refs_cap,
                o as usize,
            );
        }
    }

    /// After a sweep: the run starts at `head`; the entries pushed since
    /// the first `from` (sorted already) go in order.
    pub(crate) fn seal(&mut self, head: *mut u8, from: usize) {
        self.head = head;
        self.ok = true;
        let from = from.min(self.len);
        if self.len == from {
            return;
        }
        // SAFETY: `len` entries; the tail is ours to sort.
        let all = unsafe { core::slice::from_raw_parts_mut(self.sorted, self.len) };
        let (old, new) = all.split_at_mut(from);
        new.sort_unstable();
        if old.last().is_none_or(|&l| l < new[0]) {
            return;
        }
        // Merge from the back, the new entries copied out first.
        let k = new.len();
        // SAFETY: a scratch buffer of `k` words.
        let tmp = unsafe { libc::malloc(size_of_val(new)).cast::<usize>() };
        if tmp.is_null() {
            nabir_common::oom();
        }
        // SAFETY: `tmp` holds `k` words; the writes stay at or above
        // `i + j`, never past an entry not read yet.
        unsafe {
            ptr::copy_nonoverlapping(new.as_ptr(), tmp, k);
            let (mut i, mut j) = (from, k);
            while j > 0 {
                if i > 0 && *self.sorted.add(i - 1) > *tmp.add(j - 1) {
                    *self.sorted.add(i + j - 1) = *self.sorted.add(i - 1);
                    i -= 1;
                } else {
                    *self.sorted.add(i + j - 1) = *tmp.add(j - 1);
                    j -= 1;
                }
            }
            libc::free(tmp.cast());
        }
    }
}

/// Whether the LOS object `o` may hold references ([`for_each_ref`]
/// finds some). A user type not registered yet counts as one that may.
fn holds_refs(o: *mut u8) -> bool {
    // SAFETY: `o` is a live LOS object.
    let id = unsafe { (*header(o)).type_id };
    if id == SCAN_WORDS_TYPE_ID {
        return true;
    }
    let t = scan_table(id);
    if t.is_null() {
        return id >= USER_TYPE_BASE;
    }
    // SAFETY: a registered table: its head word follows the size.
    let head = unsafe { t.add(4).cast::<u32>().read_unaligned() };
    head >> 16 != 0
}
