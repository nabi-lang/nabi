//! Garbage collector: mark-region (Immix-style blocks and
//! lines), generational, with opportunistic evacuation and concurrent
//! marking ([`concurrent`]). Precise in the heap and roots; ambiguous
//! words pin what they reach.
//!
//! Objects below [`LOS_THRESHOLD`] live in 32 KiB blocks of 128-byte
//! lines. Each thread bump-allocates from its TLAB; compiled
//! code inlines the bump and calls [`alloc`] only on refill, which
//! zeroes the next free lines of a block the thread claimed whole,
//! lock-free ([`Claims`]). Large objects are one allocation each,
//! linked through a hidden [`Prefix`].
//!
//! Every `gc_word` holds the object's size (its new address
//! while evacuating) and block objects have a nonzero `type_id`, so a
//! block is parsable: non-object memory is zero. Per-block object-start
//! bitmaps are filled lazily, so an unreachable young block is freed
//! without being read.
//!
//! Generations use sticky mark bits. A minor collection
//! marks from the roots and the remembered set and sweeps only the
//! blocks handed out since the last collection (the claim lists carry
//! over, [`rebuild_claims`]). The write barrier tests
//! `UNLOGGED` on an old object; the slow path ([`write_barrier_slow`])
//! records it. An old LOS object is `CARDED` too: the barrier logs it on
//! the first store and dirties a 512-byte card, and a minor collection
//! scans only the dirty cards of the logged ones. A minor collection
//! runs once the young bytes of [`young_room`] are handed out (fewer
//! while most of them survive), a full one when old bytes exceed
//! `max(4 MiB, 2 x live)`; past
//! [`CONCURRENT_MIN`] it marks concurrently (no evacuation then), its
//! blocks swept after its last pause while mutators run. Marks of both
//! kinds run on worker threads too ([`parallel`]).
//!
//! Evacuation: when a quarter of
//! used lines are free, blocks at most half occupied are candidates
//! ([`select_candidates`]); survivors move into holes elsewhere and one
//! pass, on the worker threads too, rewrites every precise reference
//! ([`evacuate::fix_references`]). An object reached by a root or an
//! ambiguous word, pinned, or `NOMOVE` stays put: compiled code and
//! runtime calls derive raw pointers from rooted values. Free pages
//! beyond the next cycle's budget go back to the OS. Block objects are
//! remembered whole. A stop-the-world full collection evacuates in its
//! pause. After a concurrent mark, if every module was built with the
//! loaded-value barrier (`-C gc-load-barrier`), the copies and the
//! reference fixing run while mutators do ([`relocate`]); without it, a
//! fragmented heap waits for a stop-the-world full collection.
//!
//! A program steers it through [`control`]: a pause goal, minor
//! collections on demand, no-collect regions, a heap limit.
//!
//! Roots: compiled code links a frame `{ prev, count, slots[count] }` into `nabi_tls_shadow_stack_top` before
//! the first safepoint of each path and unlinks it on every return of a
//! path that linked it; each slot is the address of a word holding a GC
//! reference (0 = none), or (odd) `(n << 1) | 1` followed by the address
//! of the first of `n` consecutive such words.
//!
//! Children: [`register_type`] maps `type_id` to a `ScanTable`
//! ([`for_each_ref`]): `STRONG_REF` / `INTERIOR_REF` words, `ANY_SLOT`
//! (a reference iff the tag has [`ANY_BOXED`]), `SUM_PAYLOAD` (the tag
//! selects the variant, [`visit_sum`]), `AMBIGUOUS` and `WEAK_REF`
//! ([`clear_dead_weak`]). `TABLE_ARRAY` describes one element repeated
//! over a buffer. Type id 2 is all ambiguous words, 3 a weak cell
//! ([`weak_new`]). A word outside every object is ignored; an ambiguous
//! one only retains and pins the object it hits.
//!
//! Debug knobs (read once): `NABIR_GC_STRESS=N` (a collection every `N`
//! runtime allocations, every 8th full), `NABIR_GC_EVAC=always`
//! (`poison`: also every stress collection full, old copies poisoned),
//! `NABIR_GC_WORKERS=N` (parallel markers),
//! `NABIR_GC_CONCURRENT=always|off`, `NABIR_GC_CONCURRENT_EVAC=off`,
//! `NABIR_GC_STATS=1`, `NABIR_GC_LOG=1`
//! ([`Pause`]), `NABIR_HEAP_DUMP=on_oom` ([`heap_dump`]),
//! `NABIR_HEAP_PROFILE=<file>` ([`profile`]). Other values warn
//! ([`nabir_common::env_knob`]).

#![cfg_attr(not(test), no_std)]

pub mod migrate;
pub mod modules;
pub mod profile;
pub mod world;

mod barrier;
mod blocks;
mod collect;
mod concurrent;
mod control;
mod evacuate;
mod handles;
mod index;
mod los;
mod mark;
mod parallel;
mod pins;
mod relocate;
mod stats;
mod sweep;

pub use crate::barrier::*;
pub use crate::blocks::*;
pub use crate::collect::*;
pub use crate::control::*;
pub(crate) use crate::evacuate::{evacuate, select_candidates};
pub use crate::handles::*;
pub use crate::index::*;
pub(crate) use crate::los::LosOld;
pub use crate::mark::*;
pub(crate) use crate::parallel::{Item, ItemKind, SPLIT_MIN, STRESS, shared, split};
pub use crate::pins::*;
pub use crate::relocate::{ACTIVE as EVACUATING, load_ref, lvb, note_module};
pub(crate) use crate::stats::pause_max_since;
pub(crate) use crate::stats::{
    Hist, Kind, Phase, Phases, Stderr, heap_dump, lap, now_ns, print_stats, record,
};
pub use crate::stats::{RECENT_PAUSES, STATS_WORDS, counter, last_pauses, stats};
pub(crate) use crate::sweep::{
    SWEEPING, adopt_sweep, begin_lazy, finish_sweep, free_dead_los, release_free_blocks,
    set_full_lines_at, sweep_beside, sweep_blocks, sweep_los, sweep_some, to_sweep,
};
pub use nabir_common::gc_abi::{ANY_BOXED, SCAN_WORDS_TYPE_ID};

use core::cell::UnsafeCell;
use core::fmt::Write as _;
use core::mem::size_of;
use core::ptr;
use core::sync::atomic::{AtomicBool, AtomicPtr, AtomicUsize, Ordering};
use nabir_common::gc_abi::{
    AMBIGUOUS, ANY_SLOT, INTERIOR_REF, KIND_MASK, MIN_OBJECT_SIZE, PLAIN_TYPE_ID, STRONG_REF,
    SUM_DESC_SHIFT, SUM_PAYLOAD, USER_TYPE_BASE, WEAK_REF, WEAK_TYPE_ID,
};
use nabir_common::header::{
    FLAG_CARDED, FLAG_FORWARDED, FLAG_LARGE, FLAG_MARK, FLAG_NOEVAC, FLAG_NOMOVE, FLAG_PINNED,
    FLAG_SATB, FLAG_SCANNED, FLAG_STICKY, FLAG_UNLOGGED, FLAG_WIPE, HEADER_ALIGN, HEADER_SIZE,
    ObjectHeader,
};
#[cfg(target_os = "none")]
use nabir_common::sys::libc;
use nabir_common::{env_choice, env_flag, env_num, fatal, sys};

/// The `ScanTable` of a weak cell ([`WEAK_TYPE_ID`]): one `WEAK_REF`
/// word after the header.
static WEAK_TABLE: [u32; 4] = [24, 1 | (1 << 16), 16, WEAK_REF];

/// Old bytes (and old lines' bytes) below which no full collection
/// runs.
const MIN_HEAP: usize = if cfg!(miri) { 256 << 10 } else { 4 << 20 };
/// Young budget (bytes handed out between collections): this much per
/// thread that allocated in the last cycle, within
/// [`YOUNG_MIN`]..=[`YOUNG_MAX`]; a heap of more old bytes gets as many
/// young ones, up to 512 MiB, unless most survive ([`young_room`]). `NABIR_GC_YOUNG` sets it.
#[cfg(not(target_os = "none"))]
const YOUNG_PER_THREAD: usize = 8 << 20;
#[cfg(not(target_os = "none"))]
const YOUNG_MIN: usize = 32 << 20;
/// A board's heap is small (and it runs one thread).
#[cfg(target_os = "none")]
const YOUNG_PER_THREAD: usize = 4 << 20;
#[cfg(target_os = "none")]
const YOUNG_MIN: usize = 4 << 20;
const YOUNG_MAX: usize = 128 << 20;
const TABLE_ARRAY: u16 = nabir_common::gc_abi::TABLE_ARRAY as u16;

/// Immix block / line geometry.
pub const BLOCK_SIZE: usize = 32 << 10;
pub const LINE_SIZE: usize = 128;
const LINES: usize = BLOCK_SIZE / LINE_SIZE;
const GRANULES: usize = BLOCK_SIZE / 8;
/// Objects this large (header included) go to the LOS.
pub const LOS_THRESHOLD: usize = nabir_common::gc_abi::LOS_THRESHOLD as usize;
/// Payload alignment of a LOS object of at least [`LOS_THRESHOLD`] bytes.
pub const LOS_ALIGN: usize = nabir_common::gc_abi::LOS_ALIGN as usize;
/// Card size of an old LOS object (`FLAG_CARDED`): a reference store
/// dirties the card(s) of its slot and a minor collection scans only
/// dirty cards, not the whole object.
pub const CARD_SIZE: usize = 1 << nabir_common::gc_abi::CARD_SHIFT;
/// Address space reserved for blocks (committed one block at a time):
/// one reservation, the first of these sizes the OS grants. 64-bit: the
/// block heap is capped at 64 GiB. 32-bit (a heap of about
/// 3.5 GB): at most 2 GiB, the rest of the address space left to LOS
/// objects, `malloc` and the program. wasm32 and targets without an OS
/// (`nabi_flat`) reserve nothing: see `blocks::spare_block`. Miri
/// allocates what it maps: the floor there.
#[cfg(all(target_pointer_width = "64", not(miri)))]
const RESERVE: usize = 64 << 30;
#[cfg(all(miri, not(nabi_flat)))]
const RESERVE: usize = RESERVE_MIN;
#[cfg(all(target_pointer_width = "32", not(nabi_flat), not(miri)))]
const RESERVE: usize = 2 << 30;
#[cfg(not(nabi_flat))]
const RESERVE_MIN: usize = 64 << 20;

/// Line state of `nabi_flat` memory that is not a block of the heap:
/// `malloc`'s, or a block of a chunk not handed out yet
/// ([`spare_block`]). Never swept or moved.
#[cfg(nabi_flat)]
const FOREIGN: u8 = 4;

/// Line states.
const FREE: u8 = 0;
/// Holds (part of) an object that survived the last collection.
const LIVE: u8 = 1;
/// Handed out (TLAB or medium object) since the last collection.
const TAKEN: u8 = 2;
/// Handed out while a concurrent mark runs: its objects are younger than
/// the mark, which neither reads nor sweeps them (allocate-black, line
/// granular); `TAKEN` once the mark is done.
const BLACK: u8 = 3;

/// The state of line `l` of the block whose metadata is at `m`. Atomic:
/// a concurrent mark reads lines that refills write.
fn line(m: *const BlockMeta, l: usize) -> u8 {
    // SAFETY: `m` is a block's metadata, `l < LINES`.
    unsafe { core::sync::atomic::AtomicU8::from_ptr((&raw const (*m).lines[l]).cast_mut()) }
        .load(Ordering::Relaxed)
}

fn set_line(m: *mut BlockMeta, l: usize, state: u8) {
    // SAFETY: as in `line`.
    unsafe { core::sync::atomic::AtomicU8::from_ptr(&raw mut (*m).lines[l]) }
        .store(state, Ordering::Relaxed);
}

/// Granules (start bits) per line.
const LINE_GRANULES: usize = LINE_SIZE / 8;

/// [`BlockMeta::parse`] states.
const PARSING: u8 = 1;
const PARSED: u8 = 2;

/// Side metadata of one block.
#[allow(clippy::struct_excessive_bools)] // independent per-block states
struct BlockMeta {
    lines: [u8; LINES],
    /// Object starts (one bit per 8-byte granule): `TAKEN` lines are
    /// parsed in by every collection, dead objects cleared by its sweep.
    starts: [u64; GRANULES / 64],
    /// Holds objects or was handed out since the last sweep (else it
    /// is all zero and all `FREE`).
    used: bool,
    /// This collection parsed the `TAKEN` lines (on the first lookup
    /// that landed in one): a block nobody looked into this time holds
    /// no survivor there, so its `TAKEN` lines just become free.
    /// [`PARSED`]; parallel markers see [`PARSING`] meanwhile.
    parse: u8,
    /// Unparsed, but a minor collection set the start bits of the young
    /// objects references reached by their start ([`push_start`]): the
    /// only start bits in its `TAKEN` lines, all of survivors.
    seeded: bool,
    /// An evacuation candidate of the running full collection (or
    /// concurrent evacuation).
    evac: bool,
    /// Copies of a concurrent evacuation go here: in no claim list.
    to: bool,
    /// An ambiguous word a mark scanned points into the block where no
    /// object start is known (lines allocated during a concurrent mark):
    /// no candidate of the next concurrent evacuation.
    held: bool,
    /// Free, and its pages were given back to the OS (they fault in
    /// zeroed when the block is used again).
    released: bool,
    /// Claimed zeroed (fresh or released): its free lines need no
    /// zeroing when handed out. Valid while claimed.
    clean: bool,
    /// In a claim list, not claimed yet.
    listed: bool,
    /// In [`Heap::young_blocks`].
    young: bool,
    /// The lazy sweep of this concurrent mark (`Heap::cycles`) passes
    /// it by: it was free and listed when the mark finished.
    swept: u64,
}

/// Hidden bookkeeping right before each LOS object header.
#[repr(C)]
struct Prefix {
    /// Header of the next LOS object.
    next: *mut u8,
    /// Total object size, header included.
    size: usize,
    /// Bytes from the allocation base to the header.
    offset: usize,
    /// Card table (one byte per [`CARD_SIZE`] of the object, after its
    /// end in the same allocation). Last field: compiled code's
    /// barrier loads it from the word before the header.
    cards: *mut u8,
}

#[allow(clippy::struct_excessive_bools)] // independent states
struct Heap {
    /// Bytes of objects alive after the last collection plus the LOS
    /// objects since; the blocks claimed since are
    /// [`blocks::young_bytes`].
    live_bytes: usize,
    next_gc: usize,
    /// `NABIR_GC_YOUNG`: the young budget in bytes (0: by threads).
    young: usize,
    /// Threads that allocated from a block in the cycle the last pause
    /// ended.
    allocators: usize,
    collections: u64,
    /// Bytes alive after the last collection (all old).
    old_bytes: usize,
    /// The next automatic collection is full once
    /// `old_bytes` reaches this.
    full_at: usize,
    /// `LIVE` lines after the last sweep: old objects pin whole lines,
    /// so a few scattered survivors per line hold far more than their
    /// bytes.
    old_lines: usize,
    /// The next automatic collection is also full once `old_lines`
    /// cover this many bytes.
    full_lines_at: usize,
    minors: u64,
    /// Total / longest pause (`NABIR_GC_STATS`).
    gc_ns: u64,
    max_ns: u64,
    /// Collector-thread CPU time in pauses (robust on a loaded machine).
    gc_cpu_ns: u64,
    /// Pauses of full collections (both pauses of a concurrent one):
    /// count, total, longest.
    full_pauses: u64,
    full_ns: u64,
    full_max_ns: u64,
    /// Their collector-thread CPU time: total, longest.
    full_cpu_ns: u64,
    full_cpu_max_ns: u64,
    /// `NABIR_GC_*` read (first slow-path allocation or collection).
    configured: bool,
    /// `NABIR_GC_LOG`: a line per collection to stderr.
    log: bool,
    /// `NABIR_GC_STRESS`: collect every `stress` runtime allocations (0 =
    /// off); `allocs` counts them.
    stress: u64,
    allocs: u64,
    /// Bytes handed out since the last full collection `before_alloc`
    /// started (`NABIR_GC_STRESS` paces its full ones by it).
    since_full: usize,
    /// Block `i` is at `base + i * BLOCK_SIZE`; 0 until the first one.
    /// `meta` is reserved for every block of the reservation, so it never
    /// moves.
    base: usize,
    nblocks: usize,
    meta: *mut BlockMeta,
    /// Bytes reserved at `base`.
    reserved: usize,
    /// `nabi_flat`: the blocks of the last chunk not handed out yet.
    #[cfg(nabi_flat)]
    spare: [usize; 2],
    /// LOS objects, linked through their prefixes (newest first).
    los: *mut u8,
    los_count: usize,
    /// The old objects that end the LOS list, for minor collections.
    los_old: LosOld,
    /// A concurrent mark left dirty cards on objects it did not log: the
    /// next minor collection walks every LOS object's cards.
    los_cards_all: bool,
    /// LOS objects the running pause's sweep unlinked, linked through
    /// their prefixes ([`free_dead_los`]).
    los_dead: *mut u8,
    /// `NABIR_GC_EVAC=always`: every full collection evacuates every block
    /// it may (tests); otherwise only when fragmented.
    evac_always: bool,
    /// `NABIR_GC_EVAC=poison`: `evac_always`, every stress collection
    /// full, and the old copies of moved objects poisoned
    /// ([`evacuate::POISON`]).
    evac_poison: bool,
    /// `NABIR_GC_CONCURRENT`: whether full collections mark concurrently.
    concurrent: Concurrent,
    /// A concurrent mark runs: refills hand out `BLACK` lines.
    marking: bool,
    /// The last one found next to no garbage and no minor collection ran
    /// since ([`grown_since_mark`]).
    building: bool,
    /// The LOS list head when the running concurrent mark started (the
    /// objects in front of it are younger than the mark).
    los_mark_head: *mut u8,
    /// `live_bytes` when the running concurrent mark started.
    mark_start_live: usize,
    /// A concurrent mark found the heap fragmented: the next full
    /// collection stops the world and evacuates.
    stw_next: bool,
    /// The same, with the barrier in every module: the next minor
    /// collection starts a concurrent evacuation ([`relocate`]).
    evac_next: bool,
    /// `cycles` when the last concurrent evacuation started: the next
    /// one waits for a newer mark. Ambiguous words hold what they reach
    /// only through the marks since, and the last end cleared the holds
    /// of what stayed.
    evac_cycle: u64,
    /// `NABIR_GC_STATS`: concurrent marks, and those the allocation budget
    /// finished before the marker did.
    cycles: u64,
    forced: u64,
    /// Bytes mark assists granted the running mark beyond its budget,
    /// and the assists so far (`NABIR_GC_STATS`).
    assisted: usize,
    assists: u64,
    /// Copy allocator of an evacuation: bump `copy_cursor..copy_limit`
    /// (free lines of a non-candidate block); `copy_line` is the next
    /// global line index it looks at.
    copy_cursor: usize,
    copy_limit: usize,
    copy_line: usize,
    /// 0: holes of used blocks, 1: free blocks, 2: fresh blocks.
    copy_phase: u8,
    /// Fresh blocks the copy allocator may still commit (unbounded for
    /// `NABIR_GC_EVAC=always`).
    fresh_blocks: usize,
    /// `NABIR_GC_STATS`: evacuating collections, bytes moved.
    evacuations: u64,
    moved_bytes: u64,
    /// Pauses by [`Kind`].
    pauses: [Hist; 6],
    /// Where the running pause spends its time (`NABIR_GC_LOG`).
    phases: Phases,
    /// Blocks that may hold `TAKEN` lines: those claimed since the
    /// last pause (new ones as they are claimed, listed ones at the next
    /// pause) and, after a concurrent mark,
    /// those it handed out `BLACK` lines in. A minor collection sweeps
    /// only these, each once (`BlockMeta::young`), on several threads.
    young_blocks: *mut u32,
    young_len: usize,
    young_cap: usize,
    /// [`set_pause_goal`] (0: none), and what a minor collection costs
    /// ([`MinorCost`]); `minor_young_ns`: the part of the running one
    /// that grows with the young objects (their mark and sweep).
    pause_goal_ns: u64,
    minor: MinorCost,
    minor_young_ns: u64,
    /// What lately survived, for the next young budget.
    survival: Survival,
    /// Open frames ([`frame_mark`]): the minor collection a frame's
    /// allocation would start waits until half the young budget more.
    frames: usize,
    /// Open no-collect regions ([`no_collect`]); bytes they grew the
    /// heap by since the last pause, and in all.
    no_collect: usize,
    region_room: usize,
    grown_bytes: u64,
    /// [`set_heap_limit`] (0: none), and the collections it caused.
    heap_limit: usize,
    limit_collections: u64,
    /// Objects the last concurrent mark marked, and their bytes.
    last_marked: [usize; 2],
    /// Objects the running one is expected to mark ([`objects_in`]): its
    /// mark assists pace themselves by it.
    to_mark: usize,
}

/// `NABIR_GC_CONCURRENT`: `auto` marks concurrently once the old heap
/// reaches [`CONCURRENT_MIN`]; `always` / `off` are for tests.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Concurrent {
    Auto,
    Always,
    Off,
}

/// Old bytes from which `NABIR_GC_CONCURRENT=auto` marks concurrently.
const CONCURRENT_MIN: usize = 32 << 20;

struct Global<T>(UnsafeCell<T>);
// SAFETY: `HEAP` is only touched with the world lock held, `MARK` with
// the mark lock held (see their accessors).
unsafe impl<T> Sync for Global<T> {}

static HEAP: Global<Heap> = Global(UnsafeCell::new(Heap {
    live_bytes: 0,
    next_gc: MIN_HEAP,
    young: 0,
    allocators: 0,
    collections: 0,
    old_bytes: 0,
    full_at: MIN_HEAP,
    old_lines: 0,
    full_lines_at: MIN_HEAP,
    minors: 0,
    gc_ns: 0,
    max_ns: 0,
    gc_cpu_ns: 0,
    full_pauses: 0,
    full_ns: 0,
    full_max_ns: 0,
    full_cpu_ns: 0,
    full_cpu_max_ns: 0,
    configured: false,
    log: false,
    stress: 0,
    allocs: 0,
    since_full: 0,
    base: 0,
    nblocks: 0,
    reserved: 0,
    #[cfg(nabi_flat)]
    spare: [0; 2],
    meta: ptr::null_mut(),
    los: ptr::null_mut(),
    los_count: 0,
    los_old: LosOld::EMPTY,
    los_cards_all: false,
    los_dead: ptr::null_mut(),
    evac_always: false,
    evac_poison: false,
    concurrent: Concurrent::Auto,
    marking: false,
    building: false,
    los_mark_head: ptr::null_mut(),
    mark_start_live: 0,
    stw_next: false,
    evac_next: false,
    evac_cycle: 0,
    cycles: 0,
    forced: 0,
    assisted: 0,
    assists: 0,
    copy_cursor: 0,
    copy_limit: 0,
    copy_line: 0,
    copy_phase: 0,
    fresh_blocks: 0,
    evacuations: 0,
    moved_bytes: 0,
    pauses: [Hist::NEW; 6],
    phases: Phases::NEW,
    young_blocks: ptr::null_mut(),
    young_len: 0,
    young_cap: 0,
    pause_goal_ns: 0,
    minor: MinorCost::NEW,
    minor_young_ns: 0,
    survival: Survival::NEW,
    frames: 0,
    no_collect: 0,
    region_room: 0,
    grown_bytes: 0,
    heap_limit: 0,
    limit_collections: 0,
    last_marked: [0; 2],
    to_mark: 0,
}));

fn heap() -> &'static mut Heap {
    // SAFETY: callers hold the world lock; no caller keeps the reference
    // across another `heap()` call.
    unsafe { &mut *HEAP.0.get() }
}

/// Marking state: the collector's while the world is stopped, the
/// marker thread's while a concurrent mark runs. Guarded by
/// `concurrent::MARK_LOCK`. Marking never calls [`heap`]: mutators
/// may hold it meanwhile.
#[allow(clippy::struct_excessive_bools)] // independent states
struct Mark {
    /// Mark stack (grown with `realloc`), `len` entries.
    stack: *mut *mut u8,
    stack_cap: usize,
    len: usize,
    /// The blocks lookups land in: `nblocks` from `base` as of this
    /// collection's start (a concurrent mark ignores later ones).
    base: usize,
    nblocks: usize,
    meta: *mut BlockMeta,
    reserved: usize,
    /// Sorted LOS addresses as of this collection's start.
    index: *mut usize,
    index_cap: usize,
    los_count: usize,
    /// A full collection (a minor one marks young objects only).
    full: bool,
    /// A concurrent mark: lines may turn `BLACK` meanwhile, scanned
    /// objects get `SCANNED`.
    concurrent: bool,
    /// A minor collection that walks every LOS object's dirty cards
    /// ([`scan_dirty_cards`]), the logged ones' too.
    cards_all: bool,
    /// This (full) collection may evacuate: the mark records `pinned`.
    evacuating: bool,
    /// Block objects a root or an ambiguous word reaches (repeats
    /// allowed): an evacuation leaves them in place.
    pinned: *mut usize,
    pinned_len: usize,
    pinned_cap: usize,
    /// Addresses of exact stack root words (`MAP_MOVE`) whose object
    /// may move: an evacuation rewrites them ([`evacuate::fix_roots`]).
    moving: *mut usize,
    moving_len: usize,
    moving_cap: usize,
    /// Addresses of the `WEAK_REF` words of the scanned objects.
    weak: *mut usize,
    weak_len: usize,
    weak_cap: usize,
    /// Objects marked by this collection (`NABIR_GC_LOG`), and their
    /// bytes (a concurrent mark's survivors, before the lazy sweep).
    marked: usize,
    marked_bytes: usize,
    /// Bytes read in old objects for the remembered set (minor).
    remembered: usize,
}

/// CPU time of concurrent marking: the marker thread's and the
/// parallel markers' in its phases (`NABIR_GC_STATS`).
static MARKER_CPU_NS: nabir_common::AtomicU64 = nabir_common::AtomicU64::new(0);

static MARK: Global<Mark> = Global(UnsafeCell::new(Mark {
    stack: ptr::null_mut(),
    stack_cap: 0,
    len: 0,
    base: 0,
    nblocks: 0,
    reserved: 0,
    meta: ptr::null_mut(),
    index: ptr::null_mut(),
    index_cap: 0,
    los_count: 0,
    full: false,
    concurrent: false,
    cards_all: false,
    evacuating: false,
    pinned: ptr::null_mut(),
    pinned_len: 0,
    pinned_cap: 0,
    moving: ptr::null_mut(),
    moving_len: 0,
    moving_cap: 0,
    weak: ptr::null_mut(),
    weak_len: 0,
    weak_cap: 0,
    marked: 0,
    marked_bytes: 0,
    remembered: 0,
}));

fn mark() -> &'static mut Mark {
    // SAFETY: callers hold the mark lock; no caller keeps the reference
    // across another `mark()` call.
    unsafe { &mut *MARK.0.get() }
}

/// The mark state's heap view (blocks, LOS index, kind of mark), read by
/// every marking thread; nobody changes it while they mark.
fn view() -> &'static Mark {
    // SAFETY: as in `mark`; parallel markers only read, and the
    // collector takes no `mark()` reference while they run.
    unsafe { &*MARK.0.get() }
}

const fn prefix(obj: *mut u8) -> *mut Prefix {
    obj.wrapping_sub(size_of::<Prefix>()).cast()
}

const fn header(obj: *mut u8) -> *mut ObjectHeader {
    obj.cast()
}

/// Size of the object at `obj` (its `gc_word`; not of an evacuated
/// one, see [`moved_size`]).
fn obj_size(obj: *mut u8) -> usize {
    // SAFETY: callers pass object headers (or zeroed block memory, which
    // reads as 0).
    unsafe { (*header(obj)).gc_word as usize }
}

/// Bytes after the header of the live object `obj`.
///
/// # Safety
/// `obj` must be the start of a live GC object.
pub unsafe fn payload_bytes(obj: *mut u8) -> usize {
    obj_size(obj) - HEADER_SIZE
}

/// [`obj_size`] that also reads an evacuated object's (its copy's).
fn moved_size(obj: *mut u8) -> usize {
    // SAFETY: an object header; a forwarded one's `gc_word` is its copy.
    unsafe {
        let h = &*header(obj);
        if h.gc_flags.load(Ordering::Relaxed) & FLAG_FORWARDED != 0 {
            return obj_size(h.gc_word as *mut u8);
        }
        h.gc_word as usize
    }
}

/// Write a fresh header with `size` in `gc_word` into zeroed memory.
fn init_header(obj: *mut u8, type_id: u32, size: usize, flags: u32) {
    // SAFETY: `obj` is 8-aligned memory of at least `size` bytes we own.
    unsafe {
        ObjectHeader::init(obj, type_id);
        (*header(obj)).gc_word = size as u64;
        (*header(obj)).gc_flags.store(flags, Ordering::Relaxed);
    }
}

/// Bytes held by GC objects (headers included) as of the last
/// collection, plus everything handed out since (claimed blocks count
/// in full).
pub fn live_bytes() -> usize {
    world::lock();
    let n = heap().live_bytes + young_bytes();
    world::unlock();
    n
}

pub fn collections() -> u64 {
    world::lock();
    let n = heap().collections;
    world::unlock();
    n
}

/// Bytes evacuation has copied so far.
pub fn moved_bytes() -> u64 {
    world::lock();
    let n = heap().moved_bytes;
    world::unlock();
    n
}

#[cfg(test)]
#[allow(
    clippy::missing_const_for_fn,
    clippy::cast_ptr_alignment,
    clippy::items_after_statements
)]
mod tests {
    use super::*;
    use nabir_common::gc_abi::{MAP_MOVE, MAP_RELOAD, MAP_RUN_SHIFT, MAP_VERSION};
    use std::collections::VecDeque;

    #[repr(C)]
    struct Frame {
        prev: *mut Self,
        count: usize,
    }

    /// A clock that steps back inside a pause gives 0, not an overflow.
    #[test]
    fn pause_spans_survive_a_clock_step_back() {
        assert_eq!(collect::spans(100, 130, 200), (100, 30));
        assert_eq!(collect::spans(100, 130, 90), (0, 0));
        assert_eq!(collect::spans(100, 90, 200), (100, 0));
        assert_eq!(collect::spans(100, 150, 120), (20, 20));
    }

    #[test]
    #[allow(clippy::cast_ptr_alignment)] // GC objects are 8-aligned
    fn collect_frees_unreachable_and_keeps_traced_children() {
        // ScanTable: total 32, version 1, one STRONG_REF at offset 16.
        static TABLE: [u32; 4] = [32, 1 | (1 << 16), 16, STRONG_REF];
        let _attached = Attached::new();
        register_type(USER_TYPE_BASE, TABLE.as_ptr().cast());
        collect();
        let base = live_bytes();
        let a = alloc(32, 8, USER_TYPE_BASE);
        let b = alloc(24, 8, USER_TYPE_BASE + 1); // unregistered: leaf
        let garbage = alloc(24, 8, USER_TYPE_BASE + 1);
        // SAFETY: `a` has a 16-byte payload; frame layout matches
        // `Frame` + one slot; the frame is unlinked before it dies.
        unsafe {
            *garbage.add(16) = 7;
            *a.add(16).cast::<*mut u8>() = b;
            let mut junk = 0x1234usize; // inline `any` bits: ignored
            let mut root = a as usize;
            let mut frame: (Frame, *mut usize, *mut usize) = (
                Frame {
                    prev: ptr::null_mut(),
                    count: 2,
                },
                &raw mut root,
                &raw mut junk,
            );
            let top = nabir_common::tls::shadow_stack_top();
            *top = (&raw mut frame).cast();
            collect();
            assert_eq!(live_bytes(), base + 32 + 24);
            assert_eq!((*header(b)).type_id, USER_TYPE_BASE + 1);
            assert_eq!(object_in::<false>(garbage as usize + 16, false, true), None);
            *frame.1 = 0;
            collect();
            assert_eq!(live_bytes(), base);
            *top = ptr::null_mut();
        }
        frame_runs_root_each_word();
        frame_descriptor_roots_by_offset();
        scan_words_buffers_and_interior_pointers();
        medium_and_large_objects();
        free_lines_are_reused();
        minor_collection_keeps_logged_children();
        minor_collection_scans_dirty_cards();
        evacuation_moves_objects_and_fixes_references();
        stack_map_words_move_or_pin();
        sum_payloads_scan_the_active_variant();
        concurrent_mark_keeps_the_snapshot();
        concurrent_mark_leaves_large_dirty_cards();
        concurrent_allocation_is_not_fragmentation();
        evacuation_defragments_sparse_blocks();
        weak_cells_clear_and_follow_moves();
        secrets_stay_in_place_and_are_wiped();
        crate::modules::tests::a_retired_module_lives_while_reached();
        free_lines_count_free_bytes();
        pins_count_per_object();
        pause_histogram_percentiles();
        allocation_counts_are_exact();
        pause_ring_keeps_the_last();
        minor_cost_fits_floor_and_slope();
        survivors_bound_the_young_budget();
        a_heap_being_built_is_not_marked_again_at_once();
        assists_expect_as_many_objects_as_the_heap_has_now();
        assists_never_wrap_the_budget_and_read_whole_arrays();
        array_pieces_end_scanned_once_all_are_read();
        blocks_claimed_during_and_after_a_mark_are_young_once();
        a_large_remembered_set_keeps_every_referent();
        frames_hold_the_minor_back_until_their_end();
        frame_ends_reclaim_old_large_garbage();
        crate::profile::tests::a_profile_lists_the_live_heap();
        parallel_mark_keeps_every_object();
        mutators_keep_graphs_through_parallel_concurrent_marks();
        mutators_keep_graphs_through_concurrent_evacuation();
    }

    /// The calling thread, attached to the world until this drops, even
    /// when a test panics: a thread that ends attached would stall every
    /// later stop, and its record (its TLS, its shadow stack) would be
    /// read after the thread is gone by the marker finishing a mark the
    /// test left running.
    struct Attached;

    impl Attached {
        fn new() -> Self {
            nabir_common::tls::thread_init();
            world::attach_current();
            Self
        }
    }

    impl Drop for Attached {
        fn drop(&mut self) {
            if std::thread::panicking() {
                // SAFETY: this thread's own slot; the frames it points
                // at are unwound.
                unsafe { *nabir_common::tls::shadow_stack_top() = ptr::null_mut() };
                // A panic under the world lock leaves it held for good:
                // no stop reads the record then, and detaching would
                // deadlock.
                world::enter_native();
                let t0 = std::time::Instant::now();
                while !world::try_lock() {
                    if t0.elapsed().as_secs() >= 5 {
                        return;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(1));
                }
                world::unlock();
                world::leave_native();
            }
            world::detach();
        }
    }

    /// A graph wide enough to mark in parallel (the stress threshold):
    /// a full and a minor collection keep every reachable object, young
    /// ones in unparsed blocks included, and free the rest.
    fn parallel_mark_keeps_every_object() {
        static R: [u32; 4] = [8, 1 | TABLE_ARRAY as u32 | (1 << 16), 0, STRONG_REF];
        let (tr, leaf) = (USER_TYPE_BASE + 14, USER_TYPE_BASE + 1);
        register_type(tr, R.as_ptr().cast());
        heap().stress = 1 << 40;
        collect();
        let base = live_bytes();
        const ROWS: usize = 64;
        const COLS: usize = if cfg!(miri) { 64 } else { 512 };
        let top = alloc(16 + 8 * ROWS, 8, tr);
        // SAFETY: the frame is unlinked before it dies.
        unsafe {
            let mut root = top as usize;
            let mut frame: (Frame, *mut usize) = (
                Frame {
                    prev: ptr::null_mut(),
                    count: 1,
                },
                &raw mut root,
            );
            let stack = nabir_common::tls::shadow_stack_top();
            *stack = (&raw mut frame).cast();
            for r in 0..ROWS {
                let row = alloc(16 + 8 * COLS, 8, tr);
                set(top, 16 + 8 * r, row as usize);
                for c in 0..COLS {
                    let o = alloc(24, 8, leaf);
                    set(o, 16, r * COLS + c);
                    set(row, 16 + 8 * c, o as usize);
                }
            }
            let rows = 16 + 8 * ROWS + ROWS * (16 + 8 * COLS);
            collect_young();
            assert_eq!(live_bytes(), base + rows + ROWS * COLS * 24);
            collect();
            for r in 0..ROWS {
                let row = word(top, 16 + 8 * r) as *mut u8;
                for c in (0..COLS).step_by(7) {
                    assert_eq!(word(word(row, 16 + 8 * c) as *mut u8, 16), r * COLS + c);
                }
                // Half of each row dies.
                for c in (0..COLS).filter(|c| c % 2 == 1) {
                    set(row, 16 + 8 * c, 0);
                }
            }
            collect();
            assert_eq!(live_bytes(), base + rows + ROWS * COLS / 2 * 24);
            *frame.1 = 0;
            collect();
            assert_eq!(live_bytes(), base);
            *stack = ptr::null_mut();
        }
        heap().stress = 0;
    }

    /// Node of [`churn_graph`]: `next` (a reference) at 16, a value at 24.
    const NODE: u32 = USER_TYPE_BASE + 15;
    /// A buffer of references, one per word after the header.
    const SLOTS: u32 = USER_TYPE_BASE + 16;
    /// Slots of [`churn_graph`]'s stash (a LOS object: carded).
    const STASH: usize = 1024;

    /// A reference store as compiled code does it: the barrier, then the
    /// word (atomic: the markers read it meanwhile).
    fn store_ref(o: *mut u8, off: usize, v: usize) {
        // SAFETY: tests store into words inside their own live objects.
        unsafe {
            write_barrier(o, o.add(off));
            core::sync::atomic::AtomicUsize::from_ptr(o.add(off).cast())
                .store(v, Ordering::Relaxed);
        }
    }

    /// One mutator of [`mutators_keep_graphs_through_parallel_concurrent_marks`]:
    /// `slots` chains of nodes hang off a rooted buffer; each round
    /// pushes a node onto a chain, cuts one in half or drops one, and
    /// every chain is checked against a shadow copy now and then. Returns
    /// the mismatches.
    #[allow(clippy::many_single_char_names)]
    fn churn_graph(seed: usize, rounds: usize, slots: usize) -> usize {
        let _attached = Attached::new();
        let mut bad = 0;
        // A chain holds exactly its shadow's values, in order.
        let whole = |head: usize, want: &VecDeque<usize>| {
            let mut n = head;
            for &v in want {
                // SAFETY: a node of this thread's graph (no collection
                // runs while it is walked).
                if n == 0
                    || unsafe { (*header(n as *mut u8)).type_id } != NODE
                    || word(n as *mut u8, 24) != v
                {
                    return false;
                }
                n = follow(n as *mut u8, 16);
            }
            n == 0
        };
        let check = |buf: *mut u8, shadow: &[VecDeque<usize>]| {
            (0..shadow.len())
                .filter(|&i| !whole(follow(buf, 16 + 8 * i), &shadow[i]))
                .count()
        };
        let ours = |n: usize| {
            // SAFETY: a node this thread stashed (or a bad one).
            n == 0
                || (unsafe { (*header(n as *mut u8)).type_id } == NODE
                    && word(n as *mut u8, 24) >> 32 == seed)
        };
        // A stashed node and the one after it.
        let stashed = |stash: *mut u8| {
            (0..STASH)
                .filter(|&k| {
                    let n = follow(stash, 16 + 8 * k);
                    !ours(n) || (n != 0 && !ours(follow(n as *mut u8, 16)))
                })
                .count()
        };
        // SAFETY: the frame (the buffer, a node being linked, the stash)
        // is unlinked before it dies.
        unsafe {
            let buf = alloc(16 + 8 * slots, 8, SLOTS);
            let (mut rb, mut rn, mut rs) = (buf as usize, 0usize, 0usize);
            let mut frame: (Frame, *mut usize, *mut usize, *mut usize) = (
                Frame {
                    prev: ptr::null_mut(),
                    count: 3,
                },
                &raw mut rb,
                &raw mut rn,
                &raw mut rs,
            );
            let top = nabir_common::tls::shadow_stack_top();
            *top = (&raw mut frame).cast();
            // Only now: a LOS allocation takes the world lock and may
            // collect, which frees an unrooted buffer. Nodes reached
            // through raw copies of reference words: each still one of
            // this thread's (its value's top half is the seed). Rooted
            // objects never move, so both pointers stay valid.
            let stash = alloc(16 + 8 * STASH, 8, SLOTS);
            *frame.3 = stash as usize;
            let mut shadow = vec![VecDeque::new(); slots];
            let mut x = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
            for r in 0..rounds {
                x = x
                    .wrapping_mul(6_364_136_223_846_793_005)
                    .wrapping_add(1_442_695_040_888_963_407);
                let i = (x >> 33) % slots;
                let len = shadow[i].len();
                match (x >> 20) % 16 {
                    0 => {
                        store_ref(buf, 16 + 8 * i, 0);
                        shadow[i].clear();
                    }
                    1 | 2 if len > 1 => {
                        // The roots pin the buffer only: walk the chain
                        // anew (an evacuation may have moved it).
                        let mut n = load(buf, 16 + 8 * i) as *mut u8;
                        for _ in 1..len / 2 {
                            n = load(n, 16) as *mut u8;
                        }
                        store_ref(n, 16, 0);
                        shadow[i].truncate(len / 2);
                    }
                    // A value changes in place (an old node, mostly).
                    3 if len > 0 => {
                        let mut n = load(buf, 16 + 8 * i) as *mut u8;
                        for _ in 0..len / 3 {
                            n = load(n, 16) as *mut u8;
                        }
                        set(n, 24, word(n, 24) + 1);
                        shadow[i][len / 3] += 1;
                    }
                    // Raw copies of a reference word, as runtime code
                    // makes them (no barrier on the read): the head goes,
                    // its `next` stored into the old buffer; or the head
                    // is replaced by a young clone.
                    4 if len > 0 => {
                        let head = load(buf, 16 + 8 * i) as *mut u8;
                        let next = raw(head, 16);
                        store_ref(buf, 16 + 8 * i, next);
                        store_ref(stash, 16 + 8 * ((x >> 40) % STASH), next);
                        shadow[i].pop_front();
                    }
                    5 if len > 0 => {
                        let n = alloc(32, 8, NODE);
                        *frame.2 = n as usize;
                        let head = load(buf, 16 + 8 * i) as *mut u8;
                        set(n, 16, raw(head, 16));
                        set(n, 24, word(head, 24));
                        store_ref(buf, 16 + 8 * i, n as usize);
                        store_ref(stash, 16 + 8 * ((x >> 40) % STASH), n as usize);
                        *frame.2 = 0;
                    }
                    _ => {
                        let n = alloc(32, 8, NODE);
                        *frame.2 = n as usize;
                        let v = (seed << 32) | r;
                        set(n, 24, v);
                        store_ref(n, 16, load(buf, 16 + 8 * i));
                        store_ref(buf, 16 + 8 * i, n as usize);
                        *frame.2 = 0;
                        shadow[i].push_front(v);
                        // A long chain loses its tail.
                        if len >= 48 {
                            let mut m = n;
                            for _ in 1..len {
                                m = load(m, 16) as *mut u8;
                            }
                            store_ref(m, 16, 0);
                            shadow[i].truncate(len);
                        }
                    }
                }
                // The chain just changed, whole (a lost write to an old
                // copy, or a stale read, shows here).
                if !whole(follow(buf, 16 + 8 * i), &shadow[i]) {
                    bad += 1;
                }
                if r % 64 == 0 {
                    world::safepoint();
                }
                if r % 4096 == 4095 {
                    bad += check(buf, &shadow) + stashed(stash);
                }
            }
            world::safepoint();
            bad += check(buf, &shadow) + stashed(stash);
            *top = ptr::null_mut();
        }
        bad
    }

    /// Threads push, cut and drop chains of nodes while concurrent marks
    /// run on the marker and the parallel markers, interleaved with
    /// stop-the-world full collections that move what they can: every
    /// chain stays whole after every cycle, and once the threads are gone
    /// a full collection frees all they made.
    fn mutators_keep_graphs_through_parallel_concurrent_marks() {
        static N: [u32; 4] = [32, 1 | (1 << 16), 16, STRONG_REF];
        static R: [u32; 4] = [8, 1 | TABLE_ARRAY as u32 | (1 << 16), 0, STRONG_REF];
        register_type(NODE, N.as_ptr().cast());
        register_type(SLOTS, R.as_ptr().cast());
        let (threads, rounds, ballast) = if cfg!(miri) {
            (2, 600, 64)
        } else {
            (4, 300_000, 1 << 16)
        };
        collect();
        let base = live_bytes();
        // Old objects that keep each mark busy a while: a buffer of
        // two-node chains, rooted here.
        let keep = alloc(16 + 8 * ballast, 8, SLOTS);
        let (mut root, mut tmp) = (keep as usize, 0usize);
        let mut frame: (Frame, *mut usize, *mut usize) = (
            Frame {
                prev: ptr::null_mut(),
                count: 2,
            },
            &raw mut root,
            &raw mut tmp,
        );
        let stack = nabir_common::tls::shadow_stack_top();
        // SAFETY: the frame is unlinked before it dies.
        unsafe { *stack = (&raw mut frame).cast() };
        for i in 0..ballast {
            let a = alloc(32, 8, NODE);
            set(a, 24, i);
            // SAFETY: the frame's slot.
            unsafe { *frame.2 = a as usize };
            let b = alloc(32, 8, NODE);
            set(b, 24, !i);
            store_ref(a, 16, b as usize);
            store_ref(keep, 16 + 8 * i, a as usize);
        }
        // SAFETY: as above.
        unsafe { *frame.2 = 0 };
        world::lock();
        let h = heap();
        let saved = (h.young, h.stress, h.evac_always);
        // Small young budgets: the mark's budget runs out (assists and
        // forced finishes); share work from a few queued objects on.
        (h.young, h.stress, h.evac_always) = (256 << 10, 1 << 40, true);
        h.concurrent = Concurrent::Always;
        world::unlock();
        collect();
        let phases = parallel::CONCURRENT_PHASES.load(Ordering::Relaxed);
        let done = std::sync::Arc::new(AtomicUsize::new(0));
        // Every thread starts before the collections below.
        #[allow(clippy::needless_collect)]
        let hs: Vec<_> = (0..threads)
            .map(|t| {
                let done = done.clone();
                std::thread::spawn(move || {
                    let bad = churn_graph(t + 1, rounds, 128);
                    done.fetch_add(1, Ordering::Release);
                    bad
                })
            })
            .collect();
        let mut cycles = 0u64;
        while done.load(Ordering::Acquire) < threads {
            world::lock();
            if !heap().marking {
                collect_locked(true, true);
            }
            world::unlock();
            cycles += 1;
            // Let the mark run beside the threads, then now and then
            // finish it and collect stop-the-world (evacuating).
            world::enter_native();
            std::thread::sleep(std::time::Duration::from_micros(500));
            world::leave_native();
            if cycles.is_multiple_of(8) {
                collect();
            }
        }
        world::enter_native();
        let bad: usize = hs.into_iter().map(|h| h.join().unwrap()).sum();
        world::leave_native();
        assert_eq!(bad, 0, "chains broken");
        // The threads' assists and forced finishes may have taken every
        // mark from the marker before it shared one (a slow scheduler:
        // TSan, few cores). With them gone nothing takes the mark lock
        // from it: mark on until a concurrent phase has run.
        let t0 = std::time::Instant::now();
        while parallel::worker_count() > 0
            && parallel::CONCURRENT_PHASES.load(Ordering::Relaxed) == phases
            && t0.elapsed().as_secs() < 60
        {
            world::lock();
            if !heap().marking {
                collect_locked(true, true);
            }
            world::unlock();
            world::enter_native();
            std::thread::sleep(std::time::Duration::from_millis(1));
            world::leave_native();
        }
        if parallel::worker_count() > 0 {
            assert!(
                parallel::CONCURRENT_PHASES.load(Ordering::Relaxed) > phases,
                "no concurrent parallel phase"
            );
        }
        for i in 0..ballast {
            let a = word(keep, 16 + 8 * i) as *mut u8;
            assert_eq!(word(a, 24), i);
            assert_eq!(word(word(a, 16) as *mut u8, 24), !i);
        }
        // SAFETY: the frame's own.
        unsafe { *stack = ptr::null_mut() };
        world::lock();
        let h = heap();
        (h.young, h.stress, h.evac_always) = saved;
        h.concurrent = Concurrent::Auto;
        world::unlock();
        collect();
        assert_eq!(live_bytes(), base);
    }

    /// Threads push, cut and drop chains of nodes, loading references
    /// through the barrier, while concurrent marks and concurrent
    /// evacuations of every block run beside them (old copies poisoned
    /// once free): every chain stays whole, the marker ends evacuations
    /// itself, and objects really move.
    fn mutators_keep_graphs_through_concurrent_evacuation() {
        static N: [u32; 4] = [32, 1 | (1 << 16), 16, STRONG_REF];
        static R: [u32; 4] = [8, 1 | TABLE_ARRAY as u32 | (1 << 16), 0, STRONG_REF];
        register_type(NODE, N.as_ptr().cast());
        register_type(SLOTS, R.as_ptr().cast());
        let (threads, rounds, ballast) = if cfg!(miri) {
            (2, 600, 64)
        } else {
            (4, 300_000, 1 << 15)
        };
        relocate::note_module(true);
        collect();
        let base = live_bytes();
        let keep = alloc(16 + 8 * ballast, 8, SLOTS);
        let (mut root, mut tmp) = (keep as usize, 0usize);
        let mut frame: (Frame, *mut usize, *mut usize) = (
            Frame {
                prev: ptr::null_mut(),
                count: 2,
            },
            &raw mut root,
            &raw mut tmp,
        );
        let stack = nabir_common::tls::shadow_stack_top();
        // SAFETY: the frame is unlinked before it dies.
        unsafe { *stack = (&raw mut frame).cast() };
        for i in 0..ballast {
            let a = alloc(32, 8, NODE);
            set(a, 24, i);
            // SAFETY: the frame's slot.
            unsafe { *frame.2 = a as usize };
            let b = alloc(32, 8, NODE);
            set(b, 24, !i);
            store_ref(a, 16, b as usize);
            store_ref(keep, 16 + 8 * i, a as usize);
        }
        // SAFETY: as above.
        unsafe { *frame.2 = 0 };
        world::lock();
        let h = heap();
        let saved = (h.young, h.stress, h.evac_always);
        (h.young, h.stress, h.evac_always) = (16 << 20, 1 << 40, true);
        h.concurrent = Concurrent::Always;
        world::unlock();
        collect();
        let (moved0, ends0) = (moved_bytes(), relocate::MARKER_ENDS.load(Ordering::Relaxed));
        // The threads go on until an evacuation ran beside them: on a busy
        // machine the collector may start after their rounds are done. The
        // limit is for a collector that never evacuates.
        let t0 = std::time::Instant::now();
        let over = move || {
            (HEALED.load(Ordering::Relaxed) > 0
                && relocate::MARKER_ENDS.load(Ordering::Relaxed) > ends0)
                || t0.elapsed().as_secs() >= 60
        };
        let done = std::sync::Arc::new(AtomicUsize::new(0));
        #[allow(clippy::needless_collect)]
        let hs: Vec<_> = (0..threads)
            .map(|t| {
                let done = done.clone();
                std::thread::spawn(move || {
                    let mut bad = churn_graph(t + 11, rounds * 4, 128);
                    while !over() {
                        bad += churn_graph(t + 11, rounds, 128);
                    }
                    done.fetch_add(1, Ordering::Release);
                    bad
                })
            })
            .collect();
        while done.load(Ordering::Acquire) < threads {
            world::lock();
            let h = heap();
            adopt_sweep(h);
            if !h.marking && !relocate::ACTIVE.load(Ordering::Relaxed) {
                // A fragmented heap (every block, `evac_always`) after a
                // mark: a minor collection starts an evacuation.
                let evac = h.evac_next;
                collect_locked(!evac, true);
            }
            world::unlock();
            world::enter_native();
            std::thread::sleep(std::time::Duration::from_micros(500));
            world::leave_native();
        }
        world::enter_native();
        let bad: usize = hs.into_iter().map(|h| h.join().unwrap()).sum();
        world::leave_native();
        assert_eq!(bad, 0, "chains broken");
        collect();
        assert!(moved_bytes() > moved0, "nothing moved");
        assert!(HEALED.load(Ordering::Relaxed) > 0, "no load healed");
        assert!(
            relocate::MARKER_ENDS.load(Ordering::Relaxed) > ends0,
            "no evacuation ended on the marker"
        );
        for i in 0..ballast {
            let a = word(keep, 16 + 8 * i) as *mut u8;
            assert_eq!(word(a, 24), i);
            assert_eq!(word(word(a, 16) as *mut u8, 24), !i);
        }
        // SAFETY: the frame's own.
        unsafe { *stack = ptr::null_mut() };
        world::lock();
        let h = heap();
        (h.young, h.stress, h.evac_always) = saved;
        h.concurrent = Concurrent::Auto;
        world::unlock();
        relocate::forget_modules();
        collect();
        assert_eq!(live_bytes(), base);
    }

    /// Pins nest per object; the table survives growth and removals in
    /// any order, and an object is unpinned after its last unpin.
    fn pins_count_per_object() {
        let leaf = USER_TYPE_BASE + 1;
        let n0 = unsafe { &*PINS.table.get() }.objects().count();
        // Pinned as allocated, so no collection frees one meanwhile.
        let objs: Vec<*mut u8> = (0..200)
            .map(|i| {
                let o = alloc(24, 8, leaf);
                for _ in 0..=i % 3 {
                    // SAFETY: a live object.
                    unsafe { pin(o) };
                }
                o
            })
            .collect();
        let pinned =
            // SAFETY: live objects.
            |o: *mut u8| unsafe { (*header(o)).gc_flags.load(Ordering::Relaxed) } & FLAG_PINNED != 0;
        let count = || unsafe { &*PINS.table.get() }.objects().count();
        // SAFETY: live objects, unpinned as often as pinned.
        unsafe {
            assert_eq!(count(), n0 + objs.len());
            for (i, &o) in objs.iter().enumerate().rev().step_by(2) {
                for _ in 0..=i % 3 {
                    assert!(pinned(o));
                    unpin(o);
                }
                assert!(!pinned(o));
            }
            for (i, &o) in objs.iter().enumerate() {
                assert_eq!(pinned(o), (objs.len() - 1 - i) % 2 == 1, "{i}");
                if pinned(o) {
                    for _ in 0..=i % 3 {
                        unpin(o);
                    }
                }
                assert!(!pinned(o));
            }
        }
        assert_eq!(count(), n0);
    }

    /// Pause percentiles come from the log-linear buckets: within an
    /// eighth above the true value, never past the longest pause.
    fn pause_histogram_percentiles() {
        let mut h = Hist::NEW;
        for us in 1..=1000u64 {
            h.add(us * 1000, 0);
        }
        for (p, want) in [(50, 500_000u64), (90, 900_000), (99, 990_000)] {
            let got = h.percentile(p);
            assert!(got >= want && got <= want + want / 8, "p{p}: {got}");
        }
        assert_eq!(h.percentile(100), 1_000_000);
    }

    /// This thread's allocated bytes: every object, the unused tail of
    /// a range taken back by a pause left out; the total keeps up.
    fn allocation_counts_are_exact() {
        let (own, all) = (thread_allocated(), allocated());
        for _ in 0..1000 {
            alloc(24, 8, USER_TYPE_BASE + 1);
        }
        alloc(200, 8, USER_TYPE_BASE + 1);
        alloc(LOS_THRESHOLD, 8, USER_TYPE_BASE + 1);
        let want = 1000 * 24 + 200 + LOS_THRESHOLD as u64;
        assert_eq!(thread_allocated() - own, want);
        collect_young();
        assert_eq!(thread_allocated() - own, want);
        assert_eq!(allocated() - all, want);
    }

    /// The ring of pauses: the last `RECENT_PAUSES`, oldest first,
    /// numbered without gaps; the counters follow.
    fn pause_ring_keeps_the_last() {
        let before = counter(0);
        for _ in 0..RECENT_PAUSES + 5 {
            collect_young();
        }
        let n = counter(0);
        assert_eq!(n, before + RECENT_PAUSES as u64 + 5);
        let mut rows = [[0; 5]; RECENT_PAUSES];
        assert_eq!(last_pauses(&mut rows), RECENT_PAUSES);
        for (i, r) in rows.iter().enumerate() {
            assert_eq!(r[0], n - RECENT_PAUSES as u64 + i as u64);
            assert_eq!(r[1], Kind::Minor as u64);
            assert!(r[4] <= r[3] && r[3] <= counter(2));
        }
        let mut two = [[0; 5]; 2];
        assert_eq!(last_pauses(&mut two), 2);
        assert_eq!(two[1][0], n - 1);
        assert_eq!(pause_max_since(n), 0);
        assert_eq!(pause_max_since(n - 1), two[1][3]);
    }

    /// The floor and the cost per byte come from the timed parts of each
    /// minor collection, whatever the young sizes. A slow collection
    /// raises them at once, fast ones lower them slowly. A goal's room
    /// stays within twice the young bytes seen.
    fn minor_cost_fits_floor_and_slope() {
        let mut c = MinorCost::NEW;
        assert_eq!(c.fit(1_000_000), None);
        for i in 0..400u64 {
            let young = (1 + i % 4) << 20;
            c.note(young as usize, 300_000 + young / 10, young / 10);
        }
        let p = c.predict(8 << 20);
        assert!(p.abs_diff(300_000 + (8 << 20) / 10) < 5000, "{p}");
        let fit = c.fit(300_000 + (2 << 20) / 10).unwrap();
        assert!(fit.abs_diff(2 << 20) < 16 << 10, "{fit}");
        assert_eq!(c.fit(100_000), Some(0));
        assert!(c.fit(u64::MAX >> 8).unwrap() <= 8 << 20);
        let calm = c.fit(1_000_000).unwrap();
        c.note(2 << 20, 600_000 + (2 << 20) / 10, (2 << 20) / 10);
        let slow = c.fit(1_000_000).unwrap();
        assert!(slow < calm, "{slow} {calm}");
        c.note(2 << 20, 300_000 + (2 << 20) / 10, (2 << 20) / 10);
        assert!(c.fit(1_000_000).unwrap() < calm);
        let mut c = MinorCost::NEW;
        for _ in 0..10 {
            c.note(4 << 20, 700_000, 400_000);
        }
        assert!(c.predict(4 << 20).abs_diff(700_000) < 1000);
        assert!(c.predict(8 << 20).abs_diff(1_100_000) < 1000);
    }

    /// Few survivors allow any young budget; many bound it at once, and
    /// a remembered set that outweighs them raises the bound.
    fn survivors_bound_the_young_budget() {
        let mut s = Survival::NEW;
        let room = |s: &Survival| s.room(1 << 20);
        assert_eq!(room(&s), usize::MAX);
        s.note(256 << 20, 1 << 10, 0);
        assert!(room(&s) >= 512 << 20);
        s.note(256 << 20, 4 << 20, 0);
        assert_eq!(room(&s), 64 << 20);
        s.note(64 << 20, 1 << 20, 2 << 20);
        assert_eq!(room(&s), 128 << 20);
        // Too few young bytes to say anything about the rate.
        s.note(1 << 10, 1 << 20, 2 << 20);
        assert_eq!(room(&s), 128 << 20);
        for _ in 0..8 {
            s.note(64 << 20, 0, 0);
        }
        assert!(room(&s) >= 512 << 20);
    }

    /// The objects to mark follow the heap's size, not the last mark's
    /// count; before the first mark there is nothing to go by.
    fn assists_expect_as_many_objects_as_the_heap_has_now() {
        assert_eq!(
            concurrent::objects_in(3 << 30, [1 << 20, 64 << 20]),
            48 << 20
        );
        assert_eq!(concurrent::objects_in(3 << 30, [0, 0]), 0);
    }

    /// Every stressed allocation of a mark assists: what they earn adds up
    /// past 4 GiB, which must not wrap where `usize` is 32 bits wide. An
    /// assist reads as much of an array however small its pieces are.
    fn assists_never_wrap_the_budget_and_read_whole_arrays() {
        let size = 60 << 10;
        world::lock();
        heap().stress = 1 << 40;
        world::unlock();
        let o = alloc(size, 8, SCAN_WORDS_TYPE_ID);
        // Rooted: the mark starts with a minor collection.
        let mut root = o as usize;
        let mut frame: (Frame, *mut usize) = (
            Frame {
                prev: ptr::null_mut(),
                count: 1,
            },
            &raw mut root,
        );
        let stack = nabir_common::tls::shadow_stack_top();
        // SAFETY: the frame is unlinked before it dies.
        unsafe { *stack = (&raw mut frame).cast() };
        concurrent::HOLD.store(true, Ordering::Relaxed);
        world::lock();
        heap().concurrent = Concurrent::Always;
        collect_locked(true, true);
        concurrent::lock_mark();
        // Whatever the marker left; then one array in many pieces.
        parallel::drain_some(usize::MAX);
        while !parallel::dry() {
            parallel::drain_some(usize::MAX);
        }
        split(Item::new(ItemKind::Words, o, 0, size));
        parallel::drain_some(4096);
        parallel::drain_some(4096);
        assert!(parallel::dry());
        concurrent::unlock_mark();
        heap().assisted = usize::MAX - 1;
        assert!(concurrent::assist());
        assert_eq!(heap().assisted, usize::MAX);
        concurrent::HOLD.store(false, Ordering::Relaxed);
        if heap().marking {
            concurrent::finish(false);
        }
        finish_sweep(heap());
        heap().concurrent = Concurrent::Auto;
        heap().stress = 0;
        // SAFETY: as above.
        unsafe { *stack = ptr::null_mut() };
        world::unlock();
        collect();
    }

    /// What a concurrent mark over a heap without garbage let in counts
    /// before the next full collection is due; after a mark that found
    /// garbage only what it found does.
    fn a_heap_being_built_is_not_marked_again_at_once() {
        static R: [u32; 4] = [8, 1 | TABLE_ARRAY as u32 | (1 << 16), 0, STRONG_REF];
        let (refs, leaf) = (USER_TYPE_BASE + 14, USER_TYPE_BASE + 1);
        register_type(refs, R.as_ptr().cast());
        // Past `MIN_HEAP`.
        const N: usize = if cfg!(miri) { 100 } else { 1500 };
        const SIZE: usize = 4096;
        collect();
        let keep = alloc(16 + 8 * 2 * N, 8, refs);
        // SAFETY: the frame is unlinked before it dies.
        unsafe {
            let mut root = keep as usize;
            let mut frame: (Frame, *mut usize) = (
                Frame {
                    prev: ptr::null_mut(),
                    count: 1,
                },
                &raw mut root,
            );
            let stack = nabir_common::tls::shadow_stack_top();
            *stack = (&raw mut frame).cast();
            // A mark meanwhile `slots` are filled, then a minor collection:
            // what the mark found, what is old now, when a full one is due.
            let cycle = |slots: core::ops::Range<usize>| {
                concurrent::HOLD.store(true, Ordering::Relaxed);
                world::lock();
                heap().concurrent = Concurrent::Always;
                collect_locked(true, true);
                world::unlock();
                concurrent::lock_mark();
                for i in slots {
                    let o = alloc(SIZE, 8, leaf);
                    store_ref(keep, 16 + 8 * i, o as usize);
                }
                concurrent::unlock_mark();
                concurrent::HOLD.store(false, Ordering::Relaxed);
                world::lock();
                if heap().marking {
                    concurrent::finish(false);
                }
                heap().concurrent = Concurrent::Auto;
                let found = heap().old_bytes;
                world::unlock();
                collect_young();
                world::lock();
                let (old, due) = (heap().old_bytes, heap().full_at);
                world::unlock();
                (found, old, due)
            };
            for i in 0..N {
                let o = alloc(SIZE, 8, leaf);
                store_ref(keep, 16 + 8 * i, o as usize);
            }
            collect();
            let (found, old, due) = cycle(N..2 * N);
            assert!(old >= found + N * SIZE);
            assert_eq!(due, (old + old / 2).max(2 * found));
            assert!(due > 2 * found);
            // Half of it dies, as much comes again.
            for i in 0..N {
                store_ref(keep, 16 + 8 * i, 0);
            }
            let (found, old, due) = cycle(0..N);
            assert!(old >= found + N * SIZE);
            assert_eq!(due, 2 * found);
            *frame.1 = 0;
            *stack = ptr::null_mut();
        }
        collect();
    }

    /// The pieces of an array cover it once, and a concurrent mark sets
    /// `SCANNED` (the first store logs nothing any more) only after the
    /// last of them, in whatever order they end.
    fn array_pieces_end_scanned_once_all_are_read() {
        let size = 300 << 10;
        let o = alloc(size, 8, SCAN_WORDS_TYPE_ID);
        world::lock();
        concurrent::lock_mark();
        let was = core::mem::replace(&mut mark().concurrent, true);
        let pieces = parallel::scan_in_pieces(o, size);
        mark().concurrent = was;
        concurrent::unlock_mark();
        world::unlock();
        assert!(pieces.len() > 1);
        assert_eq!((pieces[0].0, pieces[pieces.len() - 1].1), (0, size));
        assert!(pieces.windows(2).all(|w| w[0].1 == w[1].0));
        collect();
    }

    /// A block that a concurrent mark left young and a thread claims
    /// again after the lazy sweep is in the young list once: two threads
    /// of a pause must not sweep it both.
    fn blocks_claimed_during_and_after_a_mark_are_young_once() {
        let leaf = USER_TYPE_BASE + 1;
        collect();
        concurrent::HOLD.store(true, Ordering::Relaxed);
        world::lock();
        heap().concurrent = Concurrent::Always;
        collect_locked(true, true);
        world::unlock();
        concurrent::lock_mark();
        for i in 0..(4 * BLOCK_SIZE / 64) {
            set(alloc(64, 8, leaf), 16, i);
        }
        concurrent::unlock_mark();
        concurrent::HOLD.store(false, Ordering::Relaxed);
        world::lock();
        if heap().marking {
            concurrent::finish(false);
        }
        // As a pause does: no lazy sweep runs beside it.
        finish_sweep(heap());
        heap().concurrent = Concurrent::Auto;
        let left = young_blocks(heap()).to_vec();
        assert_ne!(left.len(), 0);
        for &b in &left {
            push_young(heap(), b);
        }
        assert_eq!(young_blocks(heap()), left);
        world::unlock();
        collect_young();
        world::lock();
        for &b in &left {
            // SAFETY: a block of the heap.
            assert!(!unsafe { (*meta_of(b as usize)).young });
        }
        world::unlock();
        collect();
    }

    /// Young objects stored all over a large old array and into many
    /// small old objects survive minor collections that share the dirty
    /// cards, the log and the sweep among the markers, and every logged
    /// object is unlogged again.
    fn a_large_remembered_set_keeps_every_referent() {
        static R: [u32; 4] = [8, 1 | TABLE_ARRAY as u32 | (1 << 16), 0, STRONG_REF];
        let (refs, leaf) = (USER_TYPE_BASE + 14, USER_TYPE_BASE + 1);
        register_type(refs, R.as_ptr().cast());
        let n = if cfg!(miri) { 5000 } else { 60_000 };
        collect();
        heap().stress = 1 << 40;
        let base = live_bytes();
        let big = alloc(16 + 8 * n, 8, refs);
        // SAFETY: the frame is unlinked before it dies.
        unsafe {
            let mut root = big as usize;
            let mut frame: (Frame, *mut usize) = (
                Frame {
                    prev: ptr::null_mut(),
                    count: 1,
                },
                &raw mut root,
            );
            let stack = nabir_common::tls::shadow_stack_top();
            *stack = (&raw mut frame).cast();
            // Every other slot an old holder of one reference.
            for i in (0..n).step_by(2) {
                store_ref(big, 16 + 8 * i, alloc(24, 8, refs) as usize);
            }
            collect();
            let holder = |i: usize| word(big, 16 + 8 * i) as *mut u8;
            for round in 0..3usize {
                for i in 0..n {
                    let o = alloc(24, 8, leaf);
                    set(o, 16, i ^ round);
                    if i % 2 == 0 {
                        store_ref(holder(i), 16, o as usize);
                    } else if i / 1000 % 2 == 0 {
                        store_ref(big, 16 + 8 * i, o as usize);
                    }
                }
                collect_young();
                for i in 0..n {
                    let o = if i % 2 == 0 {
                        let h = holder(i);
                        let f = (*header(h)).gc_flags.load(Ordering::Relaxed);
                        assert_ne!(f & FLAG_UNLOGGED, 0);
                        word(h, 16)
                    } else {
                        word(big, 16 + 8 * i)
                    };
                    if o != 0 {
                        assert_eq!(word(o as *mut u8, 16), i ^ round);
                    }
                }
                let cards =
                    core::slice::from_raw_parts((*prefix(big)).cards, (16 + 8 * n) / CARD_SIZE);
                assert!(cards.iter().all(|&c| c == 0));
            }
            collect();
            let odd = (0..n).filter(|i| i % 2 == 1 && i / 1000 % 2 == 0).count();
            let evens = n.div_ceil(2);
            assert_eq!(live_bytes(), base + 16 + 8 * n + 24 * (2 * evens + odd));
            *frame.1 = 0;
            collect();
            assert_eq!(live_bytes(), base);
            *stack = ptr::null_mut();
        }
        heap().stress = 0;
    }

    /// An open frame moves the allocation trigger by half the young
    /// budget; its end collects when the next frame would. A closed
    /// frame's token closes nothing more.
    fn frames_hold_the_minor_back_until_their_end() {
        collect_young();
        let room0 = CLAIMS.room.load(Ordering::Relaxed);
        let (_, t) = frame_mark(u64::MAX, 0, true);
        assert_ne!(t, 0);
        let h = heap();
        let half = h.next_gc.saturating_sub(h.old_bytes) / 2;
        assert_eq!(CLAIMS.room.load(Ordering::Relaxed), room0 + half);
        let minors = heap().minors;
        assert_eq!(frame_end(u64::MAX, 0, t), 0);
        assert_eq!(heap().minors, minors);
        assert_eq!(CLAIMS.room.load(Ordering::Relaxed), room0);
        let (_, t) = frame_mark(u64::MAX, 0, true);
        assert_eq!(frame_end(u64::MAX, u64::MAX, t), FRAME_COLLECTED);
        assert_eq!(heap().minors, minors + 1);
        let (_, a) = frame_mark(u64::MAX, 0, true);
        let (_, b) = frame_mark(u64::MAX, 0, true);
        assert_eq!(a, b);
        frame_close(a);
        assert_eq!(heap().frames, 1);
        frame_end(u64::MAX, 0, 0);
        assert_eq!(heap().frames, 1);
        frame_close(b);
        frame_close(b);
        assert_eq!(heap().frames, 0);
        assert_eq!(frame_mark(u64::MAX, 0, false).1, a);
        assert_eq!(heap().frames, 0);
        frames_close_when_their_thread_ends();
        frame_max_sees_every_pause();
        frames_lower_the_pause_goal();
        regions_turn_down_offered_collections();
    }

    /// An open no-collect region turns down the collections that are
    /// only offered: `collect_young_within` and a frame end, forced or
    /// not. They run again once it closes.
    fn regions_turn_down_offered_collections() {
        collect_young();
        let minors = heap().minors;
        no_collect(true);
        assert!(!collect_young_within(u64::MAX));
        let (_, t) = frame_mark(u64::MAX, 0, true);
        assert_eq!(frame_end(u64::MAX, u64::MAX, t), 0);
        let (_, t) = frame_mark(u64::MAX, 0, true);
        assert_eq!(frame_end(0, u64::MAX, t), 0);
        assert_eq!(heap().minors, minors);
        no_collect(false);
        let (_, t) = frame_mark(u64::MAX, 0, true);
        assert_eq!(frame_end(u64::MAX, u64::MAX, t), FRAME_COLLECTED);
        assert_eq!(heap().minors, minors + 1);
    }

    /// A thread that ends with a frame open releases it; the frame's
    /// token, closed later on another thread, closes nothing more, and
    /// its longest pause comes from the ring.
    fn frames_close_when_their_thread_ends() {
        let (_, mine) = frame_mark(u64::MAX, 0, true);
        world::enter_native();
        let ([from, _, _], token) = std::thread::spawn(|| {
            let _attached = Attached::new();
            frame_mark(u64::MAX, 0, true)
        })
        .join()
        .unwrap();
        world::leave_native();
        assert_ne!(token, 0);
        assert_ne!(token, mine);
        assert_eq!(heap().frames, 1);
        frame_close(token);
        frame_end(0, 0, token);
        assert_eq!(heap().frames, 1);
        collect_young();
        let mut last = [[0; 5]; 1];
        last_pauses(&mut last);
        assert_eq!(frame_mark(from, token, false).0[2], last[0][3]);
        frame_close(mine);
        assert_eq!(heap().frames, 0);
    }

    /// The longest pause of a frame counts every pause since its mark,
    /// past the ring, for frames nested `FRAME_WATCHES` deep; deeper
    /// ones fall back to the ring and the newer marks.
    fn frame_max_sees_every_pause() {
        let long = |ns: u64| {
            world::lock();
            record(heap(), Kind::Minor, now_ns(), ns, 0);
            world::unlock();
        };
        // Each frame's first pause is its longest, and older than the
        // ring holds.
        const BIG: u64 = 1_000_000_000_000;
        let me = frame_mark(u64::MAX, 0, false).1;
        let mut froms = [0; FRAME_WATCHES + 1];
        for (i, f) in froms.iter_mut().enumerate() {
            *f = frame_mark(u64::MAX, 0, false).0[0];
            long(BIG - i as u64);
        }
        for _ in 0..2 * RECENT_PAUSES {
            collect_young();
        }
        // Looked up without marking (a mark evicts the oldest watch).
        let peek = |from: u64| {
            world::lock();
            let w = world::watches_of(me).unwrap();
            let max = w.max_since(from, counter(0));
            world::unlock();
            max
        };
        for (i, &f) in froms.iter().enumerate().skip(1) {
            assert_eq!(peek(f), BIG - i as u64);
        }
        // The oldest mark was evicted: its own pause is past the ring,
        // the next mark's is not.
        assert_eq!(peek(froms[0]), BIG - 1);
        // A frame that moved to another thread ends there, exact.
        world::enter_native();
        let f = froms[2];
        let ([at, _, max], other) = std::thread::spawn(move || {
            let _attached = Attached::new();
            frame_mark(f, me, false)
        })
        .join()
        .unwrap();
        world::leave_native();
        assert_ne!(other, me);
        assert_eq!((at, max), (counter(0), BIG - 2));
        // Without its watcher: the ring.
        assert!(frame_mark(froms[1], 0, false).0[2] < BIG - FRAME_WATCHES as u64);
        // A fresh mark watches from now: a frame with no pause sees none.
        let ([at, _, _], _) = frame_mark(u64::MAX, 0, false);
        assert_eq!(frame_mark(at, me, false).0[2], 0);
        long(7);
        assert_eq!(frame_mark(at, me, false).0[2], 7);
    }

    /// Frames lower the pause goal and never raise it; 0 sets none.
    fn frames_lower_the_pause_goal() {
        set_pause_goal(0);
        lower_pause_goal(0);
        assert_eq!(heap().pause_goal_ns, 0);
        lower_pause_goal(2_000_000);
        lower_pause_goal(3_000_000);
        assert_eq!(heap().pause_goal_ns, 2_000_000);
        lower_pause_goal(1_000_000);
        assert_eq!(heap().pause_goal_ns, 1_000_000);
        set_pause_goal(0);
    }

    /// Under a pause goal, frame ends collecting every frame still start
    /// the full collections the old generation is due: large buffers
    /// that outlive one frame (promoted, then dropped) stay bounded.
    fn frame_ends_reclaim_old_large_garbage() {
        const FRAMES: usize = 400;
        const BUF: usize = 256 << 10;
        set_pause_goal(1_000_000);
        collect();
        let base = heap().old_bytes;
        let marks = heap().cycles;
        let mut peak = 0;
        // SAFETY: the frame is unlinked before it dies.
        unsafe {
            let mut root = 0usize;
            let mut roots: (Frame, *mut usize) = (
                Frame {
                    prev: ptr::null_mut(),
                    count: 1,
                },
                &raw mut root,
            );
            let top = nabir_common::tls::shadow_stack_top();
            *top = (&raw mut roots).cast();
            for _ in 0..FRAMES {
                let (_, t) = frame_mark(u64::MAX, 0, true);
                *roots.1 = alloc(BUF, 8, USER_TYPE_BASE + 1) as usize;
                frame_end(u64::MAX, u64::MAX, t);
                // Under the world lock: the marker thread may be running.
                world::lock();
                peak = peak.max(heap().old_bytes);
                world::unlock();
            }
            *top = ptr::null_mut();
        }
        world::lock();
        if heap().marking {
            concurrent::finish(false);
        }
        world::unlock();
        set_pause_goal(0);
        assert!(
            peak < base + 64 * BUF,
            "old bytes grew from {base} to {peak}"
        );
        assert!(heap().cycles > marks);
        los_index_matches_the_list();
    }

    /// Old LOS objects survive, then young ones come in front: the
    /// kept old run ([`LosOld`]) and the index merged from it match a
    /// walk of the whole list.
    fn los_index_matches_the_list() {
        collect();
        let base = live_bytes();
        let keep: [*mut u8; 3] = core::array::from_fn(|i| {
            let ty = if i == 1 {
                SCAN_WORDS_TYPE_ID
            } else {
                PLAIN_TYPE_ID
            };
            alloc(LOS_THRESHOLD + 8 * i, 8, ty)
        });
        // SAFETY: the frame is unlinked before it dies.
        unsafe {
            let mut words = keep.map(|o| o as usize);
            let w = words.as_mut_ptr();
            let mut roots: (Frame, [*mut usize; 3]) = (
                Frame {
                    prev: ptr::null_mut(),
                    count: 3,
                },
                [w, w.add(1), w.add(2)],
            );
            let top = nabir_common::tls::shadow_stack_top();
            *top = (&raw mut roots).cast();
            collect_young();
            for _ in 0..3 {
                alloc(LOS_THRESHOLD, 8, PLAIN_TYPE_ID);
            }
            world::lock();
            let h = heap();
            assert!(h.los_old.ok);
            let mut all = std::vec::Vec::new();
            let mut o = h.los;
            while !o.is_null() {
                all.push(o as usize);
                o = (*prefix(o)).next;
            }
            let at = all.iter().position(|&o| o == h.los_old.head as usize);
            let mut old = all[at.unwrap()..].to_vec();
            old.sort_unstable();
            assert_eq!(h.los_old.sorted(), &old[..]);
            concurrent::lock_mark();
            build_index();
            all.sort_unstable();
            let m = mark();
            assert_eq!(core::slice::from_raw_parts(m.index, m.los_count), &all[..]);
            concurrent::unlock_mark();
            world::unlock();
            *top = ptr::null_mut();
        }
        collect();
        assert_eq!(live_bytes(), base);
    }

    /// A line table's `FREE` lines, counted a word at a time.
    fn free_lines_count_free_bytes() {
        let mut lines = [FREE; LINES];
        assert_eq!(free_lines(&lines), LINES);
        for (i, s) in [(0, LIVE), (7, TAKEN), (8, BLACK), (200, 0x80), (255, LIVE)] {
            lines[i] = s;
        }
        assert_eq!(free_lines(&lines), LINES - 5);
    }

    /// A frame entry `(n << 1) | 1` and an address roots `n` words.
    fn frame_runs_root_each_word() {
        let base = live_bytes();
        let x = alloc(24, 8, USER_TYPE_BASE + 1);
        let y = alloc(24, 8, USER_TYPE_BASE + 1);
        // SAFETY: the frame (a run of three words, then one word) is
        // unlinked before it dies.
        unsafe {
            let mut words = [x as usize, 0, y as usize];
            // Written only through `w` once the frame holds it.
            let w = words.as_mut_ptr();
            let mut lone = 0usize;
            let mut frame: (Frame, usize, *mut usize, *mut usize) = (
                Frame {
                    prev: ptr::null_mut(),
                    count: 3,
                },
                (3 << 1) | 1,
                w,
                &raw mut lone,
            );
            let top = nabir_common::tls::shadow_stack_top();
            *top = (&raw mut frame).cast();
            collect();
            assert_eq!(live_bytes(), base + 2 * 24);
            *w.add(2) = 0;
            *frame.3 = x as usize;
            *w = 0;
            collect();
            assert_eq!(live_bytes(), base + 24);
            *frame.3 = 0;
            collect();
            assert_eq!(live_bytes(), base);
            *top = ptr::null_mut();
        }
    }

    /// A count of 0: the frame's one slot is a static descriptor, its
    /// entries the words' offsets from the frame in words, doubled (a
    /// run, then one).
    fn frame_descriptor_roots_by_offset() {
        #[repr(C)]
        struct Fr {
            head: Frame,
            desc: *const u16,
            words: [usize; 3],
            lone: usize,
        }
        let base = live_bytes();
        let x = alloc(24, 8, USER_TYPE_BASE + 1);
        let y = alloc(24, 8, USER_TYPE_BASE + 1);
        let w = size_of::<usize>();
        static DESC: [u16; 4] = [3, (3 << 1) | 1, 3 << 1, 6 << 1];
        // SAFETY: the frame is unlinked before it dies; the descriptor's
        // offsets are those of `Fr`'s fields.
        unsafe {
            let mut fr = Fr {
                head: Frame {
                    prev: ptr::null_mut(),
                    count: 0,
                },
                desc: DESC.as_ptr(),
                words: [x as usize, 0, y as usize],
                lone: 0,
            };
            assert_eq!(core::mem::offset_of!(Fr, words), 3 * w);
            assert_eq!(core::mem::offset_of!(Fr, lone), 6 * w);
            // Written only through `p` once linked.
            let p = &raw mut fr;
            let top = nabir_common::tls::shadow_stack_top();
            *top = p.cast();
            collect();
            assert_eq!(live_bytes(), base + 2 * 24);
            (*p).words[2] = 0;
            (*p).lone = x as usize;
            (*p).words[0] = 0;
            collect();
            assert_eq!(live_bytes(), base + 24);
            (*p).lone = 0;
            collect();
            assert_eq!(live_bytes(), base);
            *top = ptr::null_mut();
        }
    }

    /// Secret buffers freed by a sweep, which wipes them first.
    pub static WIPED: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);

    /// A secret buffer: zeroed, a LOS object (never moved), kept by a
    /// collection while reachable, zeroed by `wipe`, and wiped by the
    /// sweep that frees it.
    fn secrets_stay_in_place_and_are_wiped() {
        let base = live_bytes();
        let s = alloc_secret(37);
        // SAFETY: `s` has a payload of 40 bytes; the frame is unlinked
        // before it dies.
        unsafe {
            let f = (*header(s)).gc_flags.load(Ordering::Relaxed);
            assert_eq!(f & (FLAG_LARGE | FLAG_WIPE), FLAG_LARGE | FLAG_WIPE);
            assert_eq!((*prefix(s)).size, HEADER_SIZE + 40);
            // A fresh slice each time: `wipe` writes through its own
            // pointer.
            let pay = || core::slice::from_raw_parts_mut(s.add(HEADER_SIZE), 40);
            assert!(pay().iter().all(|&b| b == 0));
            pay().fill(0xa5);
            let mut root = s as usize;
            let mut frame: (Frame, *mut usize) = (
                Frame {
                    prev: ptr::null_mut(),
                    count: 1,
                },
                &raw mut root,
            );
            let top = nabir_common::tls::shadow_stack_top();
            *top = (&raw mut frame).cast();
            collect();
            assert!(pay().iter().all(|&b| b == 0xa5));
            wipe(s);
            assert!(pay().iter().all(|&b| b == 0));
            pay().fill(0x5a);
            let wiped = WIPED.load(Ordering::Relaxed);
            *frame.1 = 0;
            collect();
            assert_eq!(WIPED.load(Ordering::Relaxed), wiped + 1);
            assert_eq!(live_bytes(), base);
            *top = ptr::null_mut();
        }
    }

    /// Weak cells: a minor collection clears the one whose young referent
    /// died and keeps an old referent; an evacuation updates a moved
    /// referent's; a full collection clears it once nothing else holds the
    /// referent. A referent read during a concurrent mark survives it.
    #[allow(clippy::many_single_char_names)]
    fn weak_cells_clear_and_follow_moves() {
        let leaf = USER_TYPE_BASE + 1;
        heap().evac_always = true;
        let base = live_bytes();
        let a = alloc(32, 8, USER_TYPE_BASE); // one STRONG_REF @16
        let (x, y) = (alloc(24, 8, leaf), alloc(24, 8, leaf));
        set(y, 16, 0xA);
        set(a, 16, y as usize);
        let (cx, cy) = (weak_new(x), weak_new(y));
        let cell = |c: *mut u8| word(c, 16);
        // SAFETY: frame layout matches `Frame` + three slots, unlinked
        // before it dies.
        unsafe {
            let (mut ra, mut rx, mut ry) = (a as usize, cx as usize, cy as usize);
            let mut frame: (Frame, *mut usize, *mut usize, *mut usize) = (
                Frame {
                    prev: ptr::null_mut(),
                    count: 3,
                },
                &raw mut ra,
                &raw mut rx,
                &raw mut ry,
            );
            let top = nabir_common::tls::shadow_stack_top();
            *top = (&raw mut frame).cast();
            collect_young();
            assert_eq!(cell(cx), 0);
            assert_eq!(cell(cy), y as usize);
            collect();
            let y2 = word(a, 16);
            assert_ne!(y2, y as usize);
            assert_eq!(cell(cy), y2);
            assert_eq!(word(weak_get(cy), 16), 0xA);
            collect_young();
            assert_eq!(cell(cy), y2);
            // A concurrent mark (held off): `y` is weakly reachable only
            // when it starts; read through the cell and stored into an
            // object younger than the mark (never scanned), it survives.
            set(a, 16, 0);
            // `heap()` under the world lock: the marker thread takes it too.
            concurrent::HOLD.store(true, Ordering::Relaxed);
            world::lock();
            heap().concurrent = Concurrent::Always;
            collect_locked(true, true);
            assert!(heap().marking);
            world::unlock();
            concurrent::lock_mark();
            let c = alloc(32, 8, USER_TYPE_BASE);
            set(c, 16, weak_get(cy) as usize);
            *frame.2 = c as usize;
            concurrent::unlock_mark();
            concurrent::HOLD.store(false, Ordering::Relaxed);
            world::lock();
            if heap().marking {
                concurrent::finish(false);
            }
            heap().concurrent = Concurrent::Auto;
            world::unlock();
            assert_eq!(cell(cy), word(c, 16));
            assert_eq!(word(weak_get(cy), 16), 0xA);
            *frame.2 = 0;
            collect();
            assert_eq!(cell(cy), 0);
            assert!(weak_get(cy).is_null());
            *frame.1 = 0;
            *frame.2 = 0;
            *frame.3 = 0;
            collect();
            assert_eq!(live_bytes(), base);
            *top = ptr::null_mut();
        }
        heap().evac_always = false;
    }

    fn word(o: *mut u8, off: usize) -> usize {
        // SAFETY: tests read words inside their own objects.
        unsafe { o.add(off).cast::<usize>().read_unaligned() }
    }

    /// A reference load as code built with `-C gc-load-barrier` does it:
    /// the word (atomic: the fix pass heals it meanwhile), then the
    /// barrier.
    fn load(o: *mut u8, off: usize) -> usize {
        // SAFETY: tests read reference words inside their own objects.
        unsafe {
            let at = o.add(off).cast::<usize>();
            // Acquire: compiled code's address dependency, for TSan.
            let v = core::sync::atomic::AtomicUsize::from_ptr(at).load(Ordering::Acquire);
            let r = load_ref(at, v);
            if r != v {
                HEALED.fetch_add(1, Ordering::Relaxed);
            }
            r
        }
    }

    /// A reference word read with no barrier, as runtime copies do
    /// (atomic: the fix pass heals it meanwhile).
    fn raw(o: *mut u8, off: usize) -> usize {
        // SAFETY: tests read reference words inside their own objects.
        unsafe {
            core::sync::atomic::AtomicUsize::from_ptr(o.add(off).cast()).load(Ordering::Acquire)
        }
    }

    /// [`load`] for the checks: always through the barrier, healing
    /// nothing (what the evacuation's own fixing missed stays to show).
    fn follow(o: *mut u8, off: usize) -> usize {
        // SAFETY: tests read reference words inside their own objects.
        unsafe { load_ref(ptr::null_mut(), raw(o, off)) }
    }

    /// Loads [`load`]'s barrier changed.
    static HEALED: AtomicUsize = AtomicUsize::new(0);

    fn set(o: *mut u8, off: usize, v: usize) {
        // SAFETY: tests write words inside their own objects.
        unsafe { o.add(off).cast::<usize>().write_unaligned(v) };
    }

    /// `NABIR_GC_EVAC=always`: a full collection moves what it may and
    /// fixes every precise reference (header, interior `str`, boxed
    /// `any` payload, array-table buffer element); roots, ambiguous
    /// words, `NOMOVE` objects and inline `any` payloads behave.
    #[allow(clippy::many_single_char_names)]
    fn evacuation_moves_objects_and_fixes_references() {
        // The `any` payload follows the tag by a pointer-size word.
        const ANY: usize = 32 + size_of::<usize>();
        // A: {ref @16, str ptr @24, any tag @32 + payload @32 + W}.
        static A: [u32; 8] = [
            48,
            1 | (3 << 16),
            16,
            STRONG_REF,
            24,
            INTERIOR_REF,
            32,
            ANY_SLOT,
        ];
        // R: a buffer of references (array table, 8-byte elements).
        static R: [u32; 4] = [8, 1 | TABLE_ARRAY as u32 | (1 << 16), 0, STRONG_REF];
        let (ta, tr, leaf) = (USER_TYPE_BASE + 10, USER_TYPE_BASE + 11, USER_TYPE_BASE + 1);
        register_type(ta, A.as_ptr().cast());
        register_type(tr, R.as_ptr().cast());
        heap().evac_always = true;
        let base = live_bytes();
        let a = alloc(48, 8, ta);
        let a2 = alloc(48, 8, ta);
        let (b, c, d, e, f, g) = (
            alloc(24, 8, leaf),
            alloc(32, 8, leaf),
            alloc(24, 8, leaf),
            alloc(24, 8, leaf),
            alloc(24, 8, leaf),
            alloc(24, 8, leaf),
        );
        let r = alloc(16 + 16, 8, tr);
        let w = alloc(16 + 8, 8, SCAN_WORDS_TYPE_ID);
        for (o, v) in [(b, 0xB), (c, 0xC), (d, 0xD), (e, 0xE), (f, 0xF)] {
            set(o, 16, v);
        }
        set(a, 16, b as usize);
        set(a, 24, c as usize + 20);
        // SAFETY: tests write their own objects' headers / words.
        unsafe {
            a.add(32).cast::<u32>().write(0x1234 | ANY_BOXED);
            a2.add(32).cast::<u32>().write(0x1234); // inline: payload is bits
            no_move(f);
        }
        set(a, ANY, r as usize);
        set(a2, ANY, g as usize);
        set(r, 16, e as usize);
        set(r, 24, f as usize);
        set(w, 16, d as usize);
        // SAFETY: frame layout matches `Frame` + three slots, unlinked
        // before it dies.
        unsafe {
            let (mut ra, mut ra2, mut rw) = (a as usize, a2 as usize, w as usize);
            let mut frame: (Frame, *mut usize, *mut usize, *mut usize) = (
                Frame {
                    prev: ptr::null_mut(),
                    count: 3,
                },
                &raw mut ra,
                &raw mut ra2,
                &raw mut rw,
            );
            let top = nabir_common::tls::shadow_stack_top();
            *top = (&raw mut frame).cast();
            let moved = heap().moved_bytes;
            collect();
            assert!(heap().moved_bytes > moved);
            // Rooted objects stay; what they reach precisely moves.
            assert_eq!((ra, ra2, rw), (a as usize, a2 as usize, w as usize));
            let b2 = word(a, 16) as *mut u8;
            assert_ne!(b2, b);
            assert_eq!(word(b2, 16), 0xB);
            let c2 = (word(a, 24) - 20) as *mut u8;
            assert_ne!(c2, c);
            assert_eq!(word(c2, 16), 0xC);
            let r2 = word(a, ANY) as *mut u8;
            assert_ne!(r2, r);
            assert_eq!((*header(r2)).type_id, tr);
            let e2 = word(r2, 16) as *mut u8;
            assert_ne!(e2, e);
            assert_eq!(word(e2, 16), 0xE);
            // Address-taken, ambiguous: in place.
            assert_eq!(word(r2, 24), f as usize);
            assert_eq!(word(f, 16), 0xF);
            assert_eq!(word(w, 16), d as usize);
            assert_eq!(word(d, 16), 0xD);
            // `g` was only behind an inline `any` payload: dead.
            assert_eq!(object_in::<false>(g as usize, false, true), None);
            assert_eq!(object_in::<false>(b as usize, false, true), None);
            assert_eq!(live_bytes(), base + 48 * 2 + 24 * 4 + 32 + 32 + 24);
            // A second round moves the copies again.
            collect();
            let b3 = word(a, 16) as *mut u8;
            assert_eq!(word(b3, 16), 0xB);
            assert_eq!(word(word(word(a, ANY) as *mut u8, 16) as *mut u8, 16), 0xE);
            *frame.1 = 0;
            *frame.2 = 0;
            *frame.3 = 0;
            collect();
            assert_eq!(live_bytes(), base);
            *top = ptr::null_mut();
        }
        heap().evac_always = false;
    }

    /// A stack-map frame (`gc_abi::STACK_MAP`): only the words of the
    /// site the frame is stopped at are roots; an exact one (`MAP_MOVE`)
    /// lets its object move and is rewritten, a plain one pins; poisoned
    /// old copies read `POISON`.
    #[allow(clippy::cast_ptr_alignment)] // frame words are word-aligned
    fn stack_map_words_move_or_pin() {
        let leaf = USER_TYPE_BASE + 1;
        heap().evac_always = true;
        heap().evac_poison = true;
        let base = live_bytes();
        // Frame words: 0 prev, 1 tag, 2 map, 3 site, 4..=7 roots.
        // Site 0: word 4 exact, words 5 and 6 (a run) pinned. Site 1:
        // word 7 exact only.
        let mv = MAP_MOVE | MAP_RELOAD;
        #[rustfmt::skip]
        let map: [u16; 12] = [
            MAP_VERSION, 2, 4, 9,
            2, 4, mv, 5, MAP_RELOAD | (1 << MAP_RUN_SHIFT),
            1, 7, mv,
        ];
        let objs: [*mut u8; 4] = core::array::from_fn(|_| alloc(24, 8, leaf));
        for (i, o) in objs.iter().enumerate() {
            set(*o, 16, 0x100 + i);
        }
        // SAFETY: an eight-word frame, unlinked before it dies.
        unsafe {
            let mut frame = [0usize; 8];
            frame[1] = !0;
            // Stored as a pointer: the collector reads it as one (Miri
            // provenance).
            frame
                .as_mut_ptr()
                .add(2)
                .cast::<*const u16>()
                .write(map.as_ptr());
            for (i, o) in objs.iter().enumerate() {
                frame[4 + i] = *o as usize;
            }
            let top = nabir_common::tls::shadow_stack_top();
            *top = frame.as_mut_ptr().cast();
            collect();
            // A copy of the whole frame the collector rewrote; no device
            // memory, so no width or order is asked of the read.
            #[allow(clippy::volatile_composites)]
            let f = core::ptr::read_volatile(&raw const frame);
            // The exact word moved, its old copy poisoned (or its
            // pages given back).
            assert_ne!(f[4], objs[0] as usize);
            assert_eq!(word(f[4] as *mut u8, 16), 0x100);
            assert!(matches!(*objs[0].add(16), evacuate::POISON | 0));
            // The run pinned in place.
            assert_eq!(f[5..7], [objs[1] as usize, objs[2] as usize]);
            assert_eq!(word(objs[2], 16), 0x102);
            // Word 7 is no root at site 0.
            assert_eq!(object_in::<false>(objs[3] as usize, false, true), None);
            assert_eq!(live_bytes(), base + 3 * 24);
            core::ptr::write_volatile(&raw mut frame[1], !1);
            core::ptr::write_volatile(&raw mut frame[7], f[4]);
            collect();
            #[allow(clippy::volatile_composites)]
            let g = core::ptr::read_volatile(&raw const frame);
            assert_ne!(g[7], f[4]);
            assert_eq!(word(g[7] as *mut u8, 16), 0x100);
            assert_eq!(live_bytes(), base + 24);
            *top = ptr::null_mut();
        }
        collect();
        assert_eq!(live_bytes(), base);
        heap().evac_always = false;
        heap().evac_poison = false;
    }

    /// A concurrent mark (held off by the test, so the stores below
    /// happen mid-mark): a reference moved out of a scanned-later old
    /// object into a new one survives through the snapshot barrier; a new
    /// object stored into an old one is young afterwards and survives the
    /// next minor collection through the carried remembered set.
    fn concurrent_mark_keeps_the_snapshot() {
        let leaf = USER_TYPE_BASE + 1;
        let base = live_bytes();
        let a = alloc(32, 8, USER_TYPE_BASE);
        let b = alloc(24, 8, leaf);
        set(b, 16, 0xB);
        set(a, 16, b as usize);
        // SAFETY: frame layout matches `Frame` + two slots, unlinked
        // before it dies.
        unsafe {
            let (mut ra, mut rc) = (a as usize, 0usize);
            let mut frame: (Frame, *mut usize, *mut usize) = (
                Frame {
                    prev: ptr::null_mut(),
                    count: 2,
                },
                &raw mut ra,
                &raw mut rc,
            );
            let top = nabir_common::tls::shadow_stack_top();
            *top = (&raw mut frame).cast();
            collect();
            // `b` may have moved (evacuation); `a` is rooted.
            let b = word(a, 16) as *mut u8;
            // `heap()` under the world lock: the marker thread takes it too.
            concurrent::HOLD.store(true, Ordering::Relaxed);
            world::lock();
            heap().concurrent = Concurrent::Always;
            collect_locked(true, true);
            assert!(heap().marking);
            world::unlock();
            concurrent::lock_mark();
            let c = alloc(32, 8, USER_TYPE_BASE);
            set(c, 16, b as usize);
            *frame.2 = c as usize;
            write_barrier(a, a.add(16));
            set(a, 16, 0);
            let d = alloc(24, 8, leaf);
            set(d, 16, 0xD);
            write_barrier(a, a.add(16));
            set(a, 16, d as usize);
            concurrent::unlock_mark();
            concurrent::HOLD.store(false, Ordering::Relaxed);
            world::lock();
            if heap().marking {
                concurrent::finish(false);
            }
            // `object_in` reads block metadata the marker's lazy sweep
            // writes: only in a pause, as the runtime does.
            finish_sweep(heap());
            heap().concurrent = Concurrent::Auto;
            world::unlock();
            assert_eq!(object_in::<false>(b as usize, false, true), Some(b));
            assert_eq!(word(b, 16), 0xB);
            collect_young();
            assert_eq!(word(a, 16), d as usize);
            assert_eq!(object_in::<false>(d as usize, false, true), Some(d));
            assert_eq!(word(d, 16), 0xD);
            assert_eq!(live_bytes(), base + 32 * 2 + 24 * 2);
            *frame.1 = 0;
            *frame.2 = 0;
            collect();
            assert_eq!(live_bytes(), base);
            *top = ptr::null_mut();
        }
    }

    /// A store into an old LOS object during a concurrent mark dirties a
    /// card without logging the object: the next minor collection still
    /// finds the young object the card holds.
    fn concurrent_mark_leaves_large_dirty_cards() {
        let base = live_bytes();
        let size = 64 << 10;
        let buf = alloc(size, 8, SCAN_WORDS_TYPE_ID);
        // SAFETY: frame layout matches `Frame` + one slot, unlinked
        // before it dies.
        unsafe {
            let mut root = buf as usize;
            let mut frame: (Frame, *mut usize) = (
                Frame {
                    prev: ptr::null_mut(),
                    count: 1,
                },
                &raw mut root,
            );
            let top = nabir_common::tls::shadow_stack_top();
            *top = (&raw mut frame).cast();
            collect();
            concurrent::HOLD.store(true, Ordering::Relaxed);
            world::lock();
            heap().concurrent = Concurrent::Always;
            collect_locked(true, true);
            assert!(heap().marking);
            world::unlock();
            concurrent::lock_mark();
            let young = alloc(24, 8, USER_TYPE_BASE + 1);
            let slot = buf.add(40_000);
            write_barrier(buf, slot);
            *slot.cast::<*mut u8>() = young;
            concurrent::unlock_mark();
            concurrent::HOLD.store(false, Ordering::Relaxed);
            world::lock();
            if heap().marking {
                concurrent::finish(false);
            }
            finish_sweep(heap());
            heap().concurrent = Concurrent::Auto;
            world::unlock();
            let f = (*header(buf)).gc_flags.load(Ordering::Relaxed);
            assert_ne!(f & FLAG_UNLOGGED, 0);
            assert_eq!(*(*prefix(buf)).cards.add(40_000 / CARD_SIZE), 1);
            collect_young();
            assert_eq!(*(*prefix(buf)).cards.add(40_000 / CARD_SIZE), 0);
            assert_eq!((*header(young)).type_id, USER_TYPE_BASE + 1);
            assert_eq!(live_bytes(), base + size + 24);
            *frame.1 = 0;
            collect();
            assert_eq!(live_bytes(), base);
            *top = ptr::null_mut();
        }
    }

    /// Blocks filled during a concurrent mark hold young objects, not
    /// holes: the finish must not take them for fragmentation and make
    /// the next full collection stop the world.
    fn concurrent_allocation_is_not_fragmentation() {
        let leaf = USER_TYPE_BASE + 1;
        collect();
        concurrent::HOLD.store(true, Ordering::Relaxed);
        world::lock();
        heap().concurrent = Concurrent::Always;
        collect_locked(true, true);
        assert!(heap().marking);
        world::unlock();
        concurrent::lock_mark();
        // Whole blocks of `BLACK` lines, more than the old ones.
        let blocks = if cfg!(miri) { 8 } else { 64 };
        for i in 0..(blocks * BLOCK_SIZE / 64) {
            set(alloc(64, 8, leaf), 16, i);
        }
        concurrent::unlock_mark();
        concurrent::HOLD.store(false, Ordering::Relaxed);
        world::lock();
        if heap().marking {
            concurrent::finish(false);
        }
        // The lazy sweep's verdict, as the next collection adopts it.
        finish_sweep(heap());
        heap().concurrent = Concurrent::Auto;
        assert!(!heap().stw_next);
        world::unlock();
        collect();
    }

    /// `SUM_PAYLOAD`: only the active variant's words are references -
    /// they move and are fixed; the same word under a scalar variant
    /// keeps nothing alive.
    #[allow(clippy::many_single_char_names)]
    fn sum_payloads_scan_the_active_variant() {
        // {u32 tag @16, payload @24..40}: variant 0 a reference @+8,
        // variant 2 a `str` @+16, variant 1 scalars. Descriptor at word
        // 4, variant entries at words 11 and 13.
        let (ts, leaf) = (USER_TYPE_BASE + 13, USER_TYPE_BASE + 1);
        static U: [u32; 15] = [
            40,
            1 | (1 << 16),
            16,
            SUM_PAYLOAD | (4 << SUM_DESC_SHIFT),
            2,
            0,
            1,
            11,
            2,
            1,
            13,
            8,
            STRONG_REF,
            16,
            INTERIOR_REF,
        ];
        register_type(ts, U.as_ptr().cast());
        heap().evac_always = true;
        let base = live_bytes();
        let (a, b, c) = (alloc(40, 8, ts), alloc(40, 8, ts), alloc(40, 8, ts));
        let (x, y, z) = (alloc(24, 8, leaf), alloc(24, 8, leaf), alloc(32, 8, leaf));
        set(x, 16, 0xA);
        set(z, 16, 0xC);
        // SAFETY: tests write their own objects' words.
        unsafe {
            a.add(16).cast::<u32>().write(0);
            b.add(16).cast::<u32>().write(1);
            c.add(16).cast::<u32>().write(2);
        }
        set(a, 24, x as usize);
        set(b, 24, y as usize); // scalar bits under variant 1
        set(c, 32, z as usize + 20); // `str` into `z`
        // SAFETY: frame layout matches `Frame` + three slots.
        unsafe {
            let (mut ra, mut rb, mut rc) = (a as usize, b as usize, c as usize);
            let mut frame: (Frame, *mut usize, *mut usize, *mut usize) = (
                Frame {
                    prev: ptr::null_mut(),
                    count: 3,
                },
                &raw mut ra,
                &raw mut rb,
                &raw mut rc,
            );
            let top = nabir_common::tls::shadow_stack_top();
            *top = (&raw mut frame).cast();
            collect();
            let x2 = word(a, 24) as *mut u8;
            assert_ne!(x2, x);
            assert_eq!(word(x2, 16), 0xA);
            let z2 = (word(c, 32) - 20) as *mut u8;
            assert_ne!(z2, z);
            assert_eq!(word(z2, 16), 0xC);
            assert_eq!(word(b, 24), y as usize);
            assert_eq!(object_in::<false>(y as usize, false, true), None);
            assert_eq!(live_bytes(), base + 40 * 3 + 24 + 32);
            *frame.1 = 0;
            *frame.2 = 0;
            *frame.3 = 0;
            collect();
            assert_eq!(live_bytes(), base);
            *top = ptr::null_mut();
        }
        heap().evac_always = false;
    }

    /// Default mode: after most of a block-filling population dies, the
    /// sparse blocks are emptied into one and the rest freed.
    fn evacuation_defragments_sparse_blocks() {
        static R: [u32; 4] = [8, 1 | TABLE_ARRAY as u32 | (1 << 16), 0, STRONG_REF];
        let (tr, leaf) = (USER_TYPE_BASE + 12, USER_TYPE_BASE + 1);
        register_type(tr, R.as_ptr().cast());
        assert!(!heap().evac_always);
        collect();
        let base = live_bytes();
        const N: usize = 4096;
        let r = alloc(16 + 8 * N, 8, tr);
        let used = || {
            // SAFETY: `nblocks` initialized metas.
            unsafe { core::slice::from_raw_parts(heap().meta, heap().nblocks) }
                .iter()
                .filter(|m| m.used)
                .count()
        };
        // SAFETY: as above.
        unsafe {
            let mut root = r as usize;
            let mut frame: (Frame, *mut usize) = (
                Frame {
                    prev: ptr::null_mut(),
                    count: 1,
                },
                &raw mut root,
            );
            let top = nabir_common::tls::shadow_stack_top();
            *top = (&raw mut frame).cast();
            let before = used();
            for i in 0..N {
                let o = alloc(64, 8, leaf);
                set(o, 16, i);
                set(r, 16 + 8 * i, o as usize);
            }
            collect();
            let full = used();
            assert!(full >= before + N * 64 / BLOCK_SIZE, "{before} -> {full}");
            for i in (0..N).filter(|i| i % 16 != 0) {
                set(r, 16 + 8 * i, 0);
            }
            let moved = heap().moved_bytes;
            collect(); // sweeps the dead: blocks 1/16 live
            collect(); // evacuates them
            assert!(heap().moved_bytes - moved >= (N / 16 * 64) as u64);
            assert!(used() <= before + 2, "{before} -> {full} -> {}", used());
            for i in (0..N).step_by(16) {
                assert_eq!(word(word(r, 16 + 8 * i) as *mut u8, 16), i);
            }
            assert_eq!(live_bytes(), base + 16 + 8 * N + N / 16 * 64);
            *frame.1 = 0;
            collect();
            *top = ptr::null_mut();
        }
    }

    /// Generational: a young object reachable only through an old one
    /// (stored behind the write barrier) survives minor collections;
    /// unreachable young objects do not.
    #[allow(clippy::cast_ptr_alignment)] // GC objects are 8-aligned
    fn minor_collection_keeps_logged_children() {
        let base = live_bytes();
        let old = alloc(32, 8, USER_TYPE_BASE);
        // SAFETY: as above.
        unsafe {
            let mut root = old as usize;
            let mut frame: (Frame, *mut usize) = (
                Frame {
                    prev: ptr::null_mut(),
                    count: 1,
                },
                &raw mut root,
            );
            let top = nabir_common::tls::shadow_stack_top();
            *top = (&raw mut frame).cast();
            collect();
            let flags = (*header(old)).gc_flags.load(Ordering::Relaxed);
            assert_eq!(
                flags & (FLAG_STICKY | FLAG_UNLOGGED),
                FLAG_STICKY | FLAG_UNLOGGED
            );
            let young = alloc(24, 8, USER_TYPE_BASE + 1);
            let garbage = alloc(24, 8, USER_TYPE_BASE + 1);
            write_barrier(old, old.add(16));
            *old.add(16).cast::<*mut u8>() = young;
            let minors = heap().minors;
            collect_young();
            collect_young();
            assert_eq!(heap().minors, minors + 2);
            assert_eq!((*header(young)).type_id, USER_TYPE_BASE + 1);
            assert_eq!(object_in::<false>(garbage as usize, false, true), None);
            assert_eq!(live_bytes(), base + 32 + 24);
            *old.add(16).cast::<*mut u8>() = ptr::null_mut();
            *frame.1 = 0;
            collect();
            assert_eq!(live_bytes(), base);
            *top = ptr::null_mut();
        }
    }

    /// Generational: an old LOS buffer is carded; a young object stored
    /// into it (behind the barrier) survives minors through its card
    /// alone; once overwritten it dies at the next minor.
    #[allow(clippy::cast_ptr_alignment)] // GC objects are 8-aligned
    fn minor_collection_scans_dirty_cards() {
        let base = live_bytes();
        let size = 64 << 10;
        let buf = alloc(size, 8, SCAN_WORDS_TYPE_ID);
        // SAFETY: as above.
        unsafe {
            let mut root = buf as usize;
            let mut frame: (Frame, *mut usize) = (
                Frame {
                    prev: ptr::null_mut(),
                    count: 1,
                },
                &raw mut root,
            );
            let top = nabir_common::tls::shadow_stack_top();
            *top = (&raw mut frame).cast();
            collect();
            let flags = || (*header(buf)).gc_flags.load(Ordering::Relaxed);
            let all = FLAG_STICKY | FLAG_UNLOGGED | FLAG_CARDED;
            assert_eq!(flags() & all, all);
            let young = alloc(24, 8, USER_TYPE_BASE + 1);
            let slot = buf.add(40_000);
            // The first store logs it, every store dirties its card.
            write_barrier(buf, slot);
            *slot.cast::<*mut u8>() = young;
            assert_eq!(flags() & all, FLAG_STICKY | FLAG_CARDED);
            assert_eq!(*(*prefix(buf)).cards.add(40_000 / CARD_SIZE), 1);
            collect_young();
            assert_eq!(flags() & all, all);
            assert_eq!(*(*prefix(buf)).cards.add(40_000 / CARD_SIZE), 0);
            assert_eq!((*header(young)).type_id, USER_TYPE_BASE + 1);
            assert_eq!(live_bytes(), base + size + 24);
            let young2 = alloc(24, 8, USER_TYPE_BASE + 1);
            write_barrier(buf, slot);
            *slot.cast::<*mut u8>() = young2;
            collect_young();
            // `young` is old now (it survived a minor): only a full
            // collection frees it.
            assert_eq!(live_bytes(), base + size + 48);
            collect();
            assert_eq!(live_bytes(), base + size + 24);
            *frame.1 = 0;
            collect();
            assert_eq!(live_bytes(), base);
            *top = ptr::null_mut();
        }
    }

    // Called from the test above: the heap is a single-mutator global,
    // so GC tests must not run on parallel test threads.
    #[allow(clippy::cast_ptr_alignment)] // GC objects are 8-aligned
    fn scan_words_buffers_and_interior_pointers() {
        let base = live_bytes();
        let buf = alloc(16 + 16, 8, SCAN_WORDS_TYPE_ID);
        let s = alloc(24, 8, USER_TYPE_BASE + 7);
        // SAFETY: as above; the buffer holds an interior pointer into `s`
        // and a non-pointer word; only the buffer's payload is rooted.
        unsafe {
            *buf.add(16).cast::<usize>() = 0x99;
            *buf.add(24).cast::<*mut u8>() = s.add(18);
            let mut root = buf as usize + 20; // interior root
            let mut frame: (Frame, *mut usize) = (
                Frame {
                    prev: ptr::null_mut(),
                    count: 1,
                },
                &raw mut root,
            );
            let top = nabir_common::tls::shadow_stack_top();
            *top = (&raw mut frame).cast();
            collect();
            assert_eq!(live_bytes(), base + 32 + 24);
            *frame.1 = 0;
            collect();
            assert_eq!(live_bytes(), base);
            *top = ptr::null_mut();
        }
    }

    /// Medium objects (several lines) and LOS objects are found through
    /// interior pointers and freed when unreachable.
    fn medium_and_large_objects() {
        let base = live_bytes();
        let medium = alloc(1000, 8, USER_TYPE_BASE + 1);
        let large = alloc(LOS_THRESHOLD + 8, 8, USER_TYPE_BASE + 1);
        // SAFETY: as above.
        unsafe {
            assert_ne!(
                (*header(large)).gc_flags.load(Ordering::Relaxed) & FLAG_LARGE,
                0
            );
            let mut r1 = medium as usize + 900;
            let mut r2 = large as usize + 5000;
            let mut frame: (Frame, *mut usize, *mut usize) = (
                Frame {
                    prev: ptr::null_mut(),
                    count: 2,
                },
                &raw mut r1,
                &raw mut r2,
            );
            let top = nabir_common::tls::shadow_stack_top();
            *top = (&raw mut frame).cast();
            collect();
            assert_eq!(live_bytes(), base + 1000 + LOS_THRESHOLD + 8);
            *frame.1 = 0;
            *frame.2 = 0;
            collect();
            assert_eq!(live_bytes(), base);
            *top = ptr::null_mut();
        }
        // A large payload starts on a cache line, for vector code.
        let l = alloc(LOS_THRESHOLD + 24, 8, PLAIN_TYPE_ID);
        assert_eq!((l as usize + HEADER_SIZE) % LOS_ALIGN, 0);
        // An over-aligned payload starts on its alignment.
        for align in [16, 32, 64, 4096] {
            let o = alloc(40, align, USER_TYPE_BASE + 1);
            assert_eq!((o as usize + HEADER_SIZE) % align, 0);
        }
        collect();
        assert_eq!(live_bytes(), base);
        // A big one has pages of its own, gone once it dies.
        let big = alloc(1 << 20, 8, USER_TYPE_BASE + 1);
        // SAFETY: the object and its prefix are live until the collection.
        let at = unsafe { big.sub((*prefix(big)).offset) };
        assert_eq!(at as usize % 4096, 0);
        collect();
        assert_eq!(live_bytes(), base);
        // Miri has no msync; its `map` is an allocation.
        #[cfg(all(unix, not(miri)))]
        {
            // SAFETY: msync only queries the range; ENOMEM: not mapped.
            let rc = unsafe { libc::msync(at.cast(), 4096, libc::MS_ASYNC) };
            assert_eq!(rc, -1);
        }
    }

    /// After a collection the dead objects' lines are handed out again
    /// (zeroed) instead of growing the heap.
    fn free_lines_are_reused() {
        collect();
        let blocks = heap().nblocks;
        for _ in 0..3 {
            for _ in 0..(4 * BLOCK_SIZE / 64) {
                let p = alloc(64, 8, USER_TYPE_BASE + 1);
                // SAFETY: a fresh 64-byte object.
                unsafe {
                    assert_eq!(*p.add(40), 0);
                    *p.add(40) = 1;
                }
            }
            collect();
        }
        assert!(heap().nblocks <= blocks + 5, "{} blocks", heap().nblocks);
    }
}
