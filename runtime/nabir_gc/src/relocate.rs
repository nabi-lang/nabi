//! Concurrent evacuation: survivors move out of sparse blocks while
//! mutators run. Code built with `-C gc-load-barrier` passes every
//! reference it loads from the heap through a loaded-value barrier
//! ([`lvb`]): while an evacuation runs (`nabi_tls_evac_flag`), a value
//! that points into a candidate block is replaced by its object's new
//! address, copying the object first if nobody has, and the slot it
//! came from is healed. Mutators thus only ever hold addresses that no
//! longer move.
//!
//! - Start ([`start`], a pause after a minor collection, once the lazy
//!   sweep of a concurrent mark found the heap fragmented): candidates
//!   as a stop-the-world evacuation picks them, room for their copies
//!   (whole free blocks, out of the claim lists), and the objects that
//!   stay: those a root reaches (compiled code and runtime calls derive
//!   raw pointers from rooted values), pinned, `NOMOVE`, or reached by
//!   an ambiguous word (`NOEVAC`, set by every mark that scans one:
//!   [`hold`]).
//! - Copy: the marker thread and the workers forward every survivor of
//!   the candidates ([`forward`]). A thread claims an object with
//!   `COPYING`, copies it and publishes the copy with `FORWARDED`
//!   (release); racers wait. No room: it stays (`NOEVAC`).
//! - Fix: every old object (copies included) has its references into
//!   the candidates healed by CAS, so a racing store wins.
//! - End ([`finish`], a pause): what a pause cut short is done there;
//!   then the objects stored into since the start (the remembered set
//!   and dirty cards) and those allocated since are healed, the
//!   candidates' lines recomputed, and the old copies freed.
//!
//! Nothing writes an old copy: a mutator reaches a moving object only
//! through the barrier, which returns the copy. A pause during an
//! evacuation finishes it first ([`crate::collect_locked`]).

#[allow(clippy::wildcard_imports)]
use crate::*;
use nabir_common::header::FLAG_COPYING;

/// An evacuation runs: from its first pause to its last.
pub static ACTIVE: AtomicBool = AtomicBool::new(false);
/// Modules built with and without the barrier
/// (`nabi_gc_module_barrier`).
static WITH: AtomicUsize = AtomicUsize::new(0);
static WITHOUT: AtomicUsize = AtomicUsize::new(0);
/// `NABIR_GC_CONCURRENT_EVAC=off`.
static OFF: AtomicBool = AtomicBool::new(false);
/// Tests: evacuations the marker thread ended.
#[cfg(test)]
pub(crate) static MARKER_ENDS: AtomicUsize = AtomicUsize::new(0);

/// Tests: back to no module registered.
#[cfg(test)]
pub(crate) fn forget_modules() {
    WITH.store(0, Ordering::Relaxed);
    WITHOUT.store(0, Ordering::Relaxed);
}

/// The running evacuation, for every thread: candidates are the blocks
/// whose `evac` is set, of the `nblocks` from `base` (metadata never
/// moves; nobody writes `evac` or a candidate's start bits until the
/// end). `to`: the blocks copies go to, `to_len` of them.
struct Run {
    base: AtomicUsize,
    nblocks: AtomicUsize,
    meta: AtomicPtr<BlockMeta>,
    /// Candidate block indexes, `cands_len` of them.
    cands: AtomicPtr<u32>,
    cands_len: AtomicUsize,
    /// The LOS list head at the start: the objects in front of it are
    /// younger than the evacuation.
    los: AtomicPtr<u8>,
    /// The next index of the copy and of the fix job not run yet.
    copied: AtomicUsize,
    fixed: AtomicUsize,
    /// Bytes copied.
    moved: AtomicUsize,
    /// The end pause: the young blocks, `young_len` of them, and the LOS
    /// list head (its objects down to `los` are young).
    young: AtomicPtr<u32>,
    young_len: AtomicUsize,
    los_now: AtomicPtr<u8>,
}

static RUN: Run = Run {
    base: AtomicUsize::new(0),
    nblocks: AtomicUsize::new(0),
    meta: AtomicPtr::new(ptr::null_mut()),
    cands: AtomicPtr::new(ptr::null_mut()),
    cands_len: AtomicUsize::new(0),
    los: AtomicPtr::new(ptr::null_mut()),
    copied: AtomicUsize::new(0),
    fixed: AtomicUsize::new(0),
    moved: AtomicUsize::new(0),
    young: AtomicPtr::new(ptr::null_mut()),
    young_len: AtomicUsize::new(0),
    los_now: AtomicPtr::new(ptr::null_mut()),
};

/// Where copies go: the reserved blocks `blocks[..len]`, filled in
/// order by a lock-free bump of `cursor`: the index of the block in
/// `blocks` above [`AT_BITS`], the offset in it below.
struct Space {
    blocks: AtomicPtr<u32>,
    len: AtomicUsize,
    cursor: AtomicUsize,
}

static SPACE: Space = Space {
    blocks: AtomicPtr::new(ptr::null_mut()),
    len: AtomicUsize::new(0),
    cursor: AtomicUsize::new(0),
};

/// Bits of [`Space::cursor`] for the offset in a block.
const AT_BITS: u32 = 20;

/// `nabi_gc_module_barrier`: a module registers its types.
///
/// `barrier`: it was built with the loaded-value barrier. One module
/// without it turns concurrent evacuation off for good (a running one
/// is finished first).
pub fn note_module(barrier: bool) {
    if barrier {
        WITH.fetch_add(1, Ordering::Relaxed);
        return;
    }
    WITHOUT.fetch_add(1, Ordering::Relaxed);
    if ACTIVE.load(Ordering::Relaxed) {
        world::lock();
        if ACTIVE.load(Ordering::Relaxed) {
            finish();
        }
        world::unlock();
    }
}

/// Whether evacuations may run concurrently: every module has the
/// barrier, and threads can run beside the mutator.
pub(crate) fn enabled() -> bool {
    !cfg!(any(nabi_solo, nabi_flat))
        && WITH.load(Ordering::Relaxed) > 0
        && WITHOUT.load(Ordering::Relaxed) == 0
        && !OFF.load(Ordering::Relaxed)
}

/// Read `NABIR_GC_CONCURRENT_EVAC` (with the other knobs).
pub(crate) fn configure() {
    OFF.store(
        env_choice(c"NABIR_GC_CONCURRENT_EVAC", "on|off") == Some("off"),
        Ordering::Relaxed,
    );
}

/// A mark scans the ambiguous word `w`: the block object it hits must
/// not move in the next concurrent evacuation, which cannot fix the
/// word. `NOEVAC` stays until an evacuation has looked at the object.
pub(crate) fn hold(w: usize) {
    if !enabled() {
        return;
    }
    let v = view();
    if w < v.base || w >= v.base + v.nblocks * BLOCK_SIZE || foreign(v, w) {
        return;
    }
    // An old object too: a minor mark does not visit it.
    if let Some(o) = object_in::<false>(w, false, true) {
        // SAFETY: an object header.
        unsafe {
            (*header(o))
                .gc_flags
                .fetch_or(FLAG_NOEVAC, Ordering::Relaxed)
        };
        return;
    }
    // No start known (a line allocated during a concurrent mark): the
    // whole block stays.
    let b = (w - v.base) / BLOCK_SIZE;
    // SAFETY: `b < nblocks`; metadata never moves.
    let m = unsafe { v.meta.add(b) };
    if line(m, (w - v.base) % BLOCK_SIZE / LINE_SIZE) != FREE {
        // SAFETY: as above; marks on several threads may set it.
        unsafe { AtomicBool::from_ptr(&raw mut (*m).held) }.store(true, Ordering::Relaxed);
    }
}

/// Set `PINNED` in `flags`, an object's. During a concurrent evacuation
/// it may not be copied after that, even unpinned: the pinner holds its
/// address (`NOEVAC`). A copy under way is waited for.
pub(crate) fn pin(flags: &core::sync::atomic::AtomicU32) {
    let mut f = flags.load(Ordering::Acquire);
    loop {
        if f & FLAG_COPYING != 0 {
            core::hint::spin_loop();
            f = flags.load(Ordering::Acquire);
            continue;
        }
        let n = f
            | FLAG_PINNED
            | if ACTIVE.load(Ordering::Relaxed) {
                FLAG_NOEVAC
            } else {
                0
            };
        match flags.compare_exchange_weak(f, n, Ordering::AcqRel, Ordering::Acquire) {
            Ok(_) => return,
            Err(now) => f = now,
        }
    }
}

/// A runtime read of the reference word at `slot` (or of the value `v`
/// read elsewhere when `slot` is null): [`lvb`] while an evacuation
/// runs.
///
/// # Safety
/// As for [`lvb`].
pub unsafe fn load_ref(slot: *mut usize, v: usize) -> usize {
    if ACTIVE.load(Ordering::Relaxed) {
        // SAFETY: caller contract.
        unsafe { lvb(slot, v) }
    } else {
        v
    }
}

/// `nabi_gc_lvb`, the loaded-value barrier's slow path.
///
/// `v` was loaded from the reference word at `slot` (null: none to
/// heal). If it points into an object being evacuated, its new address
/// (the object copied first if nobody has), and `slot` is healed unless
/// a store changed it meanwhile; else `v`. Not a safepoint.
///
/// # Safety
/// `v` must be a precise reference (an object start, an address in or
/// one past an object, or outside the heap); `slot`, if not null, a
/// word of a live object.
pub unsafe fn lvb(slot: *mut usize, v: usize) -> usize {
    let n = heal_value(v);
    if n != v && !slot.is_null() {
        // Release: a thread that loads `n` from the slot reads the copy
        // through it (an address dependency in compiled code).
        // SAFETY: caller contract.
        let _ = unsafe { AtomicUsize::from_ptr(slot) }.compare_exchange(
            v,
            n,
            Ordering::Release,
            Ordering::Relaxed,
        );
    }
    n
}

/// The candidate metadata of the block `w` lies in, if it is one.
fn candidate(w: usize) -> Option<(*mut BlockMeta, usize)> {
    let base = RUN.base.load(Ordering::Relaxed);
    let n = RUN.nblocks.load(Ordering::Relaxed);
    if w < base || w >= base + n * BLOCK_SIZE {
        return None;
    }
    let b = (w - base) / BLOCK_SIZE;
    // SAFETY: `b < nblocks`; `evac` is not written until the end.
    let m = unsafe { RUN.meta.load(Ordering::Relaxed).add(b) };
    unsafe { (*m).evac }.then_some((m, base + b * BLOCK_SIZE))
}

/// The new value of the precise reference `v`.
fn heal_value(v: usize) -> usize {
    let Some((m, block)) = candidate(v) else {
        return v;
    };
    let Some(o) = start_before(m, block, v) else {
        return v;
    };
    let to = forward(o as *mut u8) as usize;
    to + (v - o)
}

/// The nearest object start at or before `w` in the candidate block at
/// `block` (a precise reference points into its object, or one past).
fn start_before(m: *mut BlockMeta, block: usize, w: usize) -> Option<usize> {
    let granule = (w - block) / 8;
    let lowest = granule.saturating_sub(LOS_THRESHOLD / 8);
    let mut i = granule / 64;
    let mut bits = start_word(m, i) & (u64::MAX >> (63 - granule % 64));
    loop {
        if bits != 0 {
            return Some(block + (i * 64 + 63 - bits.leading_zeros() as usize) * 8);
        }
        if i == 0 || (i - 1) * 64 + 63 < lowest {
            return None;
        }
        i -= 1;
        bits = start_word(m, i);
    }
}

/// The `gc_word` of `o`, atomically (a forwarder writes it).
#[allow(clippy::cast_ptr_alignment)] // headers are 8-aligned
const fn gc_word(o: *mut u8) -> &'static nabir_common::AtomicU64 {
    // SAFETY: an object header's aligned `gc_word`.
    unsafe {
        nabir_common::AtomicU64::from_ptr(
            o.add(nabir_common::gc_abi::GC_WORD_OFFSET as usize)
                .cast::<u64>(),
        )
    }
}

/// The address the candidate object `o` has from now on: its copy's
/// (made here if no thread made it yet), or `o` if it stays.
pub(crate) fn forward(o: *mut u8) -> *mut u8 {
    // SAFETY: `o` is a survivor in a candidate block.
    let flags = unsafe { &(*header(o)).gc_flags };
    let mut spins = 0u32;
    let f = loop {
        let f = flags.load(Ordering::Acquire);
        if f & FLAG_FORWARDED != 0 {
            return gc_word(o).load(Ordering::Relaxed) as *mut u8;
        }
        if f & (FLAG_NOEVAC | FLAG_NOMOVE | FLAG_PINNED) != 0 {
            return o;
        }
        if f & FLAG_COPYING != 0 {
            // The copier may be descheduled: spin a little, then yield.
            if spins < 64 {
                spins += 1;
                core::hint::spin_loop();
            } else {
                sys::yield_now();
            }
            continue;
        }
        if flags
            .compare_exchange_weak(f, f | FLAG_COPYING, Ordering::Acquire, Ordering::Relaxed)
            .is_ok()
        {
            break f;
        }
    };
    let size = gc_word(o).load(Ordering::Relaxed) as usize;
    let Some(to) = copy_alloc(size) else {
        flags
            .try_update(Ordering::Release, Ordering::Relaxed, |f| {
                Some((f | FLAG_NOEVAC) & !FLAG_COPYING)
            })
            .ok();
        return o;
    };
    // SAFETY: nobody writes the payload of `o` (mutators reach it only
    // through the barrier, which waits); `to` is `size` bytes of ours.
    // The header is written field by field: its flags are atomic.
    unsafe {
        ptr::copy_nonoverlapping(o.add(HEADER_SIZE), to.add(HEADER_SIZE), size - HEADER_SIZE);
        init_header(
            to,
            (*header(o)).type_id,
            size,
            f & !(FLAG_COPYING | FLAG_FORWARDED | FLAG_NOEVAC | FLAG_MARK),
        );
    }
    gc_word(o).store(to as u64, Ordering::Relaxed);
    flags
        .try_update(Ordering::Release, Ordering::Relaxed, |f| {
            Some((f | FLAG_FORWARDED) & !FLAG_COPYING)
        })
        .ok();
    // `NABIR_GC_STRESS`: nothing reads the old payload from now on.
    if POISON.load(Ordering::Relaxed) {
        // SAFETY: the old copy's payload, ours since the claim.
        unsafe { ptr::write_bytes(o.add(HEADER_SIZE), 0xdb, size - HEADER_SIZE) };
    }
    RUN.moved.fetch_add(size, Ordering::Relaxed);
    to
}

/// `size` bytes for a copy in the reserved blocks; `None`: they are
/// full.
fn copy_alloc(size: usize) -> Option<*mut u8> {
    let mask = (1 << AT_BITS) - 1;
    let mut c = SPACE.cursor.load(Ordering::Relaxed);
    let (i, off) = loop {
        let (i, off) = (c >> AT_BITS, c & mask);
        if i >= SPACE.len.load(Ordering::Relaxed) {
            return None;
        }
        // Past the block's end: on to the next one.
        let next = if off + size <= BLOCK_SIZE {
            c + size
        } else {
            (i + 1) << AT_BITS
        };
        match SPACE
            .cursor
            .compare_exchange_weak(c, next, Ordering::Relaxed, Ordering::Relaxed)
        {
            Ok(_) if next == c + size => break (i, off),
            Ok(_) => c = next,
            Err(now) => c = now,
        }
    };
    // SAFETY: `i < len`.
    let b = unsafe { *SPACE.blocks.load(Ordering::Relaxed).add(i) } as usize;
    // SAFETY: a reserved block; these bytes are ours.
    let m = unsafe { RUN.meta.load(Ordering::Relaxed).add(b) };
    for l in off / LINE_SIZE..(off + size).div_ceil(LINE_SIZE) {
        set_line(m, l, LIVE);
    }
    set_start(m, off);
    Some((RUN.base.load(Ordering::Relaxed) + b * BLOCK_SIZE + off) as *mut u8)
}

/// Heal every precise (or weak) reference word of the object `o` that
/// points into a candidate (CAS: a racing store wins).
fn heal_object(o: *mut u8) {
    heal_range(o, 0, usize::MAX);
}

#[allow(clippy::cast_ptr_alignment)] // reference words are 8-aligned
fn heal_range(o: *mut u8, lo: usize, hi: usize) {
    for_each_ref(o, lo, hi, |off, kind| {
        if kind == AMBIGUOUS {
            return;
        }
        // SAFETY: a reference word inside the live `o`.
        let slot = unsafe { o.add(off) }.cast::<usize>();
        let v = load_word(slot.cast());
        if v != 0 && candidate(v).is_some() {
            // SAFETY: as above; a precise (or weak) word.
            unsafe { lvb(slot, v) };
        }
    });
}

/// Copy job: forward every survivor of candidate `i`.
fn copy_index(i: usize) {
    // SAFETY: `i < cands_len`.
    let b = unsafe { *RUN.cands.load(Ordering::Relaxed).add(i) } as usize;
    let base = RUN.base.load(Ordering::Relaxed);
    // SAFETY: a candidate's metadata.
    let m = unsafe { RUN.meta.load(Ordering::Relaxed).add(b) };
    let block = base + b * BLOCK_SIZE;
    for w in 0..GRANULES / 64 {
        let mut bits = start_word(m, w);
        while bits != 0 {
            let off = (w * 64 + bits.trailing_zeros() as usize) * 8;
            forward((block + off) as *mut u8);
            bits &= bits - 1;
        }
    }
}

/// Fix job: heal the old objects of block `b` (not a candidate), or
/// (`b == nblocks`) the LOS objects older than the evacuation.
fn fix_index(b: usize) {
    let n = RUN.nblocks.load(Ordering::Relaxed);
    if b == n {
        let mut o = RUN.los.load(Ordering::Relaxed);
        while !o.is_null() {
            heal_object(o);
            // SAFETY: an LOS object older than the evacuation: its link
            // does not change until a pause.
            o = unsafe { (*prefix(o)).next };
        }
        return;
    }
    // SAFETY: `b < nblocks`.
    let m = unsafe { RUN.meta.load(Ordering::Relaxed).add(b) };
    // SAFETY: as in `candidate`.
    let evac = unsafe { (*m).evac };
    let block = RUN.base.load(Ordering::Relaxed) + b * BLOCK_SIZE;
    // Start bits: the old objects and the copies (young objects have
    // none until a pause parses them; the end heals those). In a
    // candidate, those that stayed (every one is decided by now).
    for w in 0..GRANULES / 64 {
        let mut bits = start_word(m, w);
        while bits != 0 {
            let o = (block + (w * 64 + bits.trailing_zeros() as usize) * 8) as *mut u8;
            // SAFETY: a survivor's header.
            if !evac
                || unsafe { (*header(o)).gc_flags.load(Ordering::Relaxed) } & FLAG_FORWARDED == 0
            {
                heal_object(o);
            }
            bits &= bits - 1;
        }
    }
}

/// In the pause of a minor collection (world stopped, mark lock held):
/// start a concurrent evacuation if the heap is fragmented. Whether
/// one started.
pub(crate) fn start() -> bool {
    if !select_candidates() {
        return false;
    }
    let h = heap();
    let (base, nblocks, meta) = (h.base, h.nblocks, h.meta);
    // SAFETY: `nblocks` initialized metas; the world is stopped.
    let metas = unsafe { core::slice::from_raw_parts_mut(meta, nblocks) };
    let mut cands = Vec32::new();
    let mut lines = 0;
    for (b, m) in metas.iter_mut().enumerate() {
        // Read in this pause: the marks since the last one set it again.
        if core::mem::take(&mut m.held) {
            m.evac = false;
        }
        if m.evac {
            cands.push(b as u32);
            lines += LINES - free_lines(&m.lines);
        }
    }
    // Objects never straddle blocks: a block's tail may stay unused.
    let want = lines.div_ceil(LINES) + cands.len.div_ceil(8) + 2;
    let mut to = Vec32::new();
    for (b, m) in metas.iter_mut().enumerate() {
        if to.len == want {
            break;
        }
        if !m.used && !m.evac {
            m.to = true;
            to.push(b as u32);
        }
    }
    while to.len < want {
        let b = new_block();
        // SAFETY: a fresh block of ours.
        unsafe { (*heap().meta.add(b)).to = true };
        to.push(b as u32);
    }
    // `new_block` may have added blocks: candidates are below the old
    // count, copies may land in the new ones.
    let h = heap();
    for &b in to.as_slice() {
        // SAFETY: a block of the heap.
        let m = unsafe { &mut *h.meta.add(b as usize) };
        (m.used, m.released) = (true, false);
    }
    // Roots stay put: compiled code and runtime calls derive raw
    // pointers from rooted values. Pinned ones are flagged already.
    RUN.base.store(base, Ordering::Relaxed);
    RUN.nblocks.store(h.nblocks, Ordering::Relaxed);
    RUN.meta.store(h.meta, Ordering::Relaxed);
    world::for_each_root(|w| stay(w as usize));
    // Pinned ones: their pinners hold the address past the unpin.
    crate::pins::with_pins(|t| {
        for o in t.objects() {
            stay(o as usize);
        }
    });
    let (at, len, _) = to.into_raw();
    free_vec(SPACE.blocks.swap(at, Ordering::Relaxed));
    SPACE.len.store(len, Ordering::Relaxed);
    SPACE.cursor.store(0, Ordering::Relaxed);
    let (c, n, _) = cands.into_raw();
    free_vec(RUN.cands.swap(c, Ordering::Relaxed));
    RUN.cands_len.store(n, Ordering::Relaxed);
    RUN.los.store(h.los, Ordering::Relaxed);
    RUN.copied.store(0, Ordering::Relaxed);
    RUN.fixed.store(0, Ordering::Relaxed);
    RUN.moved.store(0, Ordering::Relaxed);
    h.evacuations += 1;
    h.evac_cycle = h.cycles;
    POISON.store(h.stress != 0, Ordering::Relaxed);
    ACTIVE.store(true, Ordering::Relaxed);
    world::set_evac_flags(true);
    concurrent::wake_relocator();
    true
}

/// A root word `w`: the candidate object it hits stays.
fn stay(w: usize) {
    let Some((m, block)) = candidate(w) else {
        return;
    };
    let Some(o) = start_before(m, block, w) else {
        return;
    };
    // SAFETY: a survivor's header.
    let flags = unsafe { &(*header(o as *mut u8)).gc_flags };
    if w < o + flags_size(o) {
        flags.fetch_or(FLAG_NOEVAC, Ordering::Relaxed);
    }
}

/// The size of the not yet forwarded object `o`.
fn flags_size(o: usize) -> usize {
    gc_word(o as *mut u8).load(Ordering::Relaxed) as usize
}

/// Whether the marker has evacuation work left.
pub(crate) fn pending() -> bool {
    ACTIVE.load(Ordering::Relaxed)
        && RUN.fixed.load(Ordering::Relaxed) <= RUN.nblocks.load(Ordering::Relaxed)
}

/// The marker's work is done: [`finish`] may end the evacuation.
pub(crate) fn done() -> bool {
    ACTIVE.load(Ordering::Relaxed) && !pending()
}

/// On the marker thread with the mark lock held: copy, then fix, until
/// `stop` holds. Whether all of it is done.
pub(crate) fn work(stop: fn() -> bool) -> bool {
    let n = RUN.cands_len.load(Ordering::Relaxed);
    let c = RUN.copied.load(Ordering::Relaxed);
    if c < n {
        let c = parallel::for_each_index_until(c, n, copy_index, Some(stop));
        RUN.copied.store(c, Ordering::Relaxed);
        if c < n {
            return false;
        }
    }
    let n = RUN.nblocks.load(Ordering::Relaxed) + 1;
    let f = RUN.fixed.load(Ordering::Relaxed);
    let f = parallel::for_each_index_until(f, n, fix_index, Some(stop));
    RUN.fixed.store(f, Ordering::Relaxed);
    f == n
}

/// With the world lock held, while an evacuation runs: end it in a
/// pause.
#[optimize(size)]
pub(crate) fn finish() {
    let pause = Pause::begin();
    // What the marker did not get to.
    let cands = RUN.cands_len.load(Ordering::Relaxed);
    parallel::for_each_index_until(RUN.copied.load(Ordering::Relaxed), cands, copy_index, None);
    RUN.copied.store(cands, Ordering::Relaxed);
    let jobs = RUN.nblocks.load(Ordering::Relaxed) + 1;
    parallel::for_each_index_until(RUN.fixed.load(Ordering::Relaxed), jobs, fix_index, None);
    RUN.fixed.store(jobs, Ordering::Relaxed);
    // Stored into since the start: the remembered set (kept for the next
    // minor collection) and the dirty cards.
    world::for_each_wb_log(retire_log);
    let log = LOG_FULL.load(Ordering::Acquire);
    // A logged LOS object's stores are in its dirty cards.
    for_each_logged(log, |o| {
        // SAFETY: logged objects are live.
        if unsafe { (*header(o)).gc_flags.load(Ordering::Relaxed) } & FLAG_LARGE == 0 {
            heal_object(o);
        }
    });
    heal_cards();
    heal_young();
    let moved = RUN.moved.load(Ordering::Relaxed);
    release_candidates();
    let at = SPACE.blocks.load(Ordering::Relaxed);
    for i in 0..SPACE.len.swap(0, Ordering::Relaxed) {
        // SAFETY: reserved blocks of the heap; the world is stopped.
        let m = unsafe { &mut *heap().meta.add(*at.add(i) as usize) };
        m.to = false;
        m.used = m.lines.contains(&LIVE);
    }
    ACTIVE.store(false, Ordering::Relaxed);
    world::set_evac_flags(false);
    let h = heap();
    h.moved_bytes += moved as u64;
    set_full_lines_at(h);
    lap(Phase::Evac);
    pause.end(Kind::EvacEnd);
}

/// The dirty cards of every carded LOS object: their words are healed
/// (and stay dirty for the next minor collection).
fn heal_cards() {
    // SAFETY: walks the LOS list; each card table covers its object.
    unsafe {
        let mut o = heap().los;
        while !o.is_null() {
            let p = prefix(o);
            if (*header(o)).gc_flags.load(Ordering::Relaxed) & FLAG_CARDED != 0 {
                for c in 0..(*p).size.div_ceil(CARD_SIZE) {
                    if *(*p).cards.add(c) != 0 {
                        heal_range(o, c * CARD_SIZE, (c + 1) * CARD_SIZE);
                    }
                }
            }
            o = (*p).next;
        }
    }
}

/// Objects allocated since the start: the young LOS ones and those in
/// the `TAKEN` lines of the young blocks (parsed here, start bits left
/// alone: the next minor collection parses them its own way). On the
/// workers: one index per young block, the last for the LOS objects.
fn heal_young() {
    let h = heap();
    let young = young_blocks(h);
    RUN.young
        .store(young.as_ptr().cast_mut(), Ordering::Relaxed);
    RUN.young_len.store(young.len(), Ordering::Relaxed);
    RUN.los_now.store(h.los, Ordering::Relaxed);
    parallel::for_each_index(young.len() + 1, heal_young_index);
}

fn heal_young_index(i: usize) {
    if i == RUN.young_len.load(Ordering::Relaxed) {
        let old = RUN.los.load(Ordering::Relaxed);
        let mut o = RUN.los_now.load(Ordering::Relaxed);
        while !o.is_null() && o != old {
            heal_object(o);
            // SAFETY: walks the LOS list; the world is stopped.
            o = unsafe { (*prefix(o)).next };
        }
        return;
    }
    // SAFETY: `i < young_len`.
    let b = unsafe { *RUN.young.load(Ordering::Relaxed).add(i) } as usize;
    let block = RUN.base.load(Ordering::Relaxed) + b * BLOCK_SIZE;
    // SAFETY: a block of the heap (metadata never moves).
    let m = unsafe { RUN.meta.load(Ordering::Relaxed).add(b) };
    let mut off = 0;
    while off < BLOCK_SIZE {
        if line(m, off / LINE_SIZE) != TAKEN {
            off = (off / LINE_SIZE + 1) * LINE_SIZE;
            continue;
        }
        let obj = (block + off) as *mut u8;
        // SAFETY: inside a `TAKEN` run: an object header or zeroes
        // (every bump range was emptied by the pause).
        if unsafe { (*header(obj)).type_id } == 0 {
            off += 8;
        } else {
            heal_object(obj);
            off += obj_size(obj);
        }
    }
}

/// The candidates' lines from what stayed; their old copies cleared. On
/// the workers, a candidate each.
fn release_candidates() {
    parallel::for_each_index(RUN.cands_len.load(Ordering::Relaxed), release_index);
}

/// `NABIR_GC_STRESS`: old copies are filled with `0xdb` once copied, so
/// a read through a stale address shows.
static POISON: AtomicBool = AtomicBool::new(false);

#[optimize(size)]
fn release_index(i: usize) {
    // SAFETY: `i < cands_len`.
    let b = unsafe { *RUN.cands.load(Ordering::Relaxed).add(i) } as usize;
    // SAFETY: the world is stopped; this job alone writes this block's
    // metadata (it never moves).
    let m = unsafe { &mut *RUN.meta.load(Ordering::Relaxed).add(b) };
    m.evac = false;
    let block = RUN.base.load(Ordering::Relaxed) + b * BLOCK_SIZE;
    let (lines, starts) = (m.lines, m.starts);
    m.lines = [FREE; LINES];
    for_each_start(&lines, &starts, true, |off| {
        let obj = (block + off) as *mut u8;
        // SAFETY: an object header (moved or not).
        let flags = unsafe { &(*header(obj)).gc_flags };
        let f = flags.fetch_and(!FLAG_NOEVAC, Ordering::Relaxed);
        if f & FLAG_FORWARDED != 0 {
            m.starts[off / 8 / 64] &= !(1 << (off / 8 % 64));
        } else {
            let end = (off + obj_size(obj)).div_ceil(LINE_SIZE);
            m.lines[off / LINE_SIZE..end].fill(LIVE);
        }
    });
    m.used = m.lines.contains(&LIVE);
}

/// A `malloc`ed list of `u32`s.
struct Vec32 {
    at: *mut u32,
    len: usize,
    cap: usize,
}

impl Vec32 {
    const fn new() -> Self {
        Self {
            at: ptr::null_mut(),
            len: 0,
            cap: 0,
        }
    }

    fn push(&mut self, v: u32) {
        if self.len == self.cap {
            self.cap = (self.cap * 2).max(64);
            // SAFETY: realloc of our own list (or null).
            let p = unsafe { libc::realloc(self.at.cast(), self.cap * size_of::<u32>()) };
            if p.is_null() {
                nabir_common::oom();
            }
            self.at = p.cast();
        }
        // SAFETY: `len < cap`.
        unsafe { self.at.add(self.len).write(v) };
        self.len += 1;
    }

    const fn as_slice(&self) -> &[u32] {
        if self.len == 0 {
            return &[];
        }
        // SAFETY: `len` written entries.
        unsafe { core::slice::from_raw_parts(self.at, self.len) }
    }

    const fn into_raw(self) -> (*mut u32, usize, usize) {
        (self.at, self.len, self.cap)
    }
}

fn free_vec(p: *mut u32) {
    // SAFETY: from `Vec32` (or null).
    unsafe { libc::free(p.cast()) };
}
