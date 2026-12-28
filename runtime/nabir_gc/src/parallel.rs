//! Parallel marking: worker threads drain the mark stack beside the
//! thread that owns it, in stop-the-world pauses ([`drain_parallel`])
//! and in concurrent marks ([`drain_concurrent`]). Each marks from a
//! stack of its own and shares with the others through one locked pool
//! (the owner's stack, handed over for the phase); the phase ends when
//! the pool is empty and every marker idles. Marking itself is already
//! safe to run on several threads: mark bits are set with `fetch_or`,
//! start bits atomically, and a block's lines are parsed by one marker
//! while the others wait ([`crate::object_in`]).
//!
//! A concurrent phase also ends early once a pause wants the mark lock
//! (its stop test): each marker looks at the test every [`STEP`]
//! objects, puts what it still holds back into the pool and idles; the
//! owner takes the pool back as its mark stack, so nothing queued is
//! lost. A phase runs only under the mark lock, so phases never overlap
//! and the workers' slots belong to one phase at a time.
//!
//! A marker that meets a large array, many dirty cards of one object or
//! a long remembered set queues it as an [`Item`] instead of scanning it:
//! the markers take it from the pool a piece at a time ([`split`]). Else one thread would read all of it, and queue every
//! element, while the others wait; and a pause that wants the mark lock
//! would wait for the end of the array. Items outlive a phase that ends
//! early.
//!
//! A pause also hands the workers jobs over an index range
//! ([`for_each_index`]: the reference fixing of an evacuation), each
//! index taken once from a shared counter; so does a concurrent
//! evacuation ([`crate::relocate`]), with a stop test as a concurrent
//! mark has.

#[allow(clippy::wildcard_imports)]
use crate::*;

/// Worker threads besides the collector, at most.
const WORKERS_MAX: usize = 7;
/// Queued objects from which a pause marks in parallel (fewer:
/// waking the workers costs more than it saves).
const PARALLEL_MIN: usize = 8192;
/// The same under `NABIR_GC_STRESS`, so tests mark in parallel often.
const PARALLEL_MIN_STRESS: usize = 64;
/// Objects a marker takes from the pool at a time, and the length of
/// its own stack past which it gives half to an idle one.
const GRAB: usize = 1024;
const SHARE: usize = 4096;
/// Objects a concurrent marker marks between two looks at its stop test.
const STEP: usize = 256;

/// Bytes of an array from which the markers share it, and those one takes
/// at a time.
pub(crate) const SPLIT_MIN: usize = 128 << 10;
const WORDS_STEP: usize = 32 << 10;

/// `NABIR_GC_STRESS` of the last collection: everything is shared from a
/// little on ([`shared`]).
pub(crate) static STRESS: AtomicBool = AtomicBool::new(false);

/// The threshold `n`, or `stress` under `NABIR_GC_STRESS`.
pub(crate) fn shared(n: usize, stress: usize) -> usize {
    if STRESS.load(Ordering::Relaxed) {
        stress
    } else {
        n
    }
}

/// Work of the running mark that is read a piece at a time.
#[derive(Clone, Copy)]
pub(crate) struct Item {
    /// Which item a piece is of. Not `at`: an object may be logged twice
    /// (its lazy sweep sets `UNLOGGED` again).
    id: usize,
    /// The object, or a log chunk.
    at: *mut u8,
    /// Its byte offsets no marker took yet (a chunk: `0..1`).
    lo: usize,
    hi: usize,
    /// Pieces taken and not scanned to the end yet.
    out: usize,
    kind: ItemKind,
}

#[derive(Clone, Copy)]
pub(crate) enum ItemKind {
    /// Every reference word.
    Words,
    /// Those of the dirty cards of a LOS object ([`scan_card_range`]).
    Cards,
    /// The objects logged in a chunk ([`scan_log`]).
    Log,
}

impl Item {
    pub(crate) const fn new(kind: ItemKind, at: *mut u8, lo: usize, hi: usize) -> Self {
        Self {
            id: 0,
            at,
            lo,
            hi,
            out: 0,
            kind,
        }
    }

    /// Cut the next piece off the front.
    fn cut(&mut self) -> Self {
        let step = match self.kind {
            ItemKind::Words => shared(WORDS_STEP, 512),
            ItemKind::Cards => shared(CARD_STEP, 8) * CARD_SIZE,
            ItemKind::Log => 1,
        };
        let piece = Self {
            hi: self.hi.min(self.lo + step),
            ..*self
        };
        self.lo = piece.hi;
        self.out += 1;
        piece
    }

    fn scan(self, w: &mut impl Out) {
        let Self {
            at, lo, hi, kind, ..
        } = self;
        match kind {
            ItemKind::Words => scan_range(w, at, lo, hi),
            ItemKind::Cards => {
                scan_card_range(w, at, lo / CARD_SIZE, hi.div_ceil(CARD_SIZE));
            }
            #[allow(clippy::cast_ptr_alignment)] // a chunk's own address
            ItemKind::Log => scan_log(w, at.cast()),
        }
    }
}

/// Queue `item` for every marker. The mark is not done before it was
/// scanned ([`dry`]).
pub(crate) fn split(item: Item) {
    POOL_LOCK.lock();
    let p = pool();
    if p.items_len == p.items_cap {
        let cap = (p.items_cap * 2).max(64);
        // SAFETY: realloc of the pool's list (or null).
        let at = unsafe { libc::realloc(p.items.cast(), cap * size_of::<Item>()) };
        if at.is_null() {
            nabir_common::oom();
        }
        (p.items, p.items_cap) = (at.cast(), cap);
    }
    // SAFETY: `items_len < items_cap`.
    unsafe { p.items.add(p.items_len).write(Item { id: p.next, ..item }) };
    p.next = p.next.wrapping_add(1);
    p.items_len += 1;
    p.open += 1;
    POOL_COND.broadcast();
    POOL_LOCK.unlock();
}

/// With the mark lock held, between phases: nothing is queued.
pub(crate) fn dry() -> bool {
    mark().len == 0 && !has_items()
}

fn has_items() -> bool {
    POOL_LOCK.lock();
    let n = pool().items_len;
    POOL_LOCK.unlock();
    n != 0
}

/// With the mark lock held, between phases: scan a piece of an item in
/// this thread; its bytes, 0 if there is none.
fn scan_piece() -> usize {
    POOL_LOCK.lock();
    let piece = pool().cut();
    POOL_LOCK.unlock();
    let Some(it) = piece else {
        return 0;
    };
    it.scan(&mut Main);
    POOL_LOCK.lock();
    pool().scanned(it);
    POOL_LOCK.unlock();
    it.hi - it.lo
}

/// With the mark lock held, between phases: mark about `n` objects in
/// this thread, or read [`WORDS_STEP`] bytes of arrays (more than a piece
/// under `NABIR_GC_STRESS`: marks must end there too).
pub(crate) fn drain_some(n: usize) {
    let mut read = 0;
    while mark().len < n && read < WORDS_STEP {
        match scan_piece() {
            0 => break,
            bytes => read += bytes,
        }
    }
    drain(n);
}

/// What ends a phase early: nothing in a pause; in a concurrent mark, a
/// test that holds once a pause waits for the mark lock.
pub(crate) type Stop = Option<fn() -> bool>;

/// Tests: concurrent phases the workers were woken for.
#[cfg(test)]
pub(crate) static CONCURRENT_PHASES: AtomicUsize = AtomicUsize::new(0);

/// Worker threads (started on first use).
#[cfg(test)]
pub(crate) fn worker_count() -> usize {
    workers()
}

fn stopped(stop: Stop) -> bool {
    stop.is_some_and(|s| s())
}

/// A marker's own stack, counts and lists.
pub(crate) struct Worker {
    stack: *mut *mut u8,
    len: usize,
    cap: usize,
    marked: usize,
    marked_bytes: usize,
    remembered: usize,
    pinned: *mut usize,
    pinned_len: usize,
    pinned_cap: usize,
    weak: *mut usize,
    weak_len: usize,
    weak_cap: usize,
}

impl Worker {
    const NEW: Self = Self {
        stack: ptr::null_mut(),
        len: 0,
        cap: 0,
        marked: 0,
        marked_bytes: 0,
        remembered: 0,
        pinned: ptr::null_mut(),
        pinned_len: 0,
        pinned_cap: 0,
        weak: ptr::null_mut(),
        weak_len: 0,
        weak_cap: 0,
    };

    fn push(&mut self, o: *mut u8) {
        if self.len == self.cap {
            let cap = (self.cap * 2).max(1024);
            // SAFETY: realloc of our own stack (or null).
            let p = unsafe { libc::realloc(self.stack.cast(), cap * size_of::<*mut u8>()) };
            if p.is_null() {
                nabir_common::oom();
            }
            self.stack = p.cast();
            self.cap = cap;
        }
        // SAFETY: `len < cap`.
        unsafe { *self.stack.add(self.len) = o };
        self.len += 1;
    }

    /// Give the older half of the stack to the pool.
    fn share(&mut self) {
        let half = self.len / 2;
        POOL_LOCK.lock();
        let p = pool();
        for i in 0..half {
            // SAFETY: entries below `len`.
            p.push(unsafe { *self.stack.add(i) });
        }
        POOL_COND.broadcast();
        POOL_LOCK.unlock();
        // SAFETY: entries `half..len` move down.
        unsafe { ptr::copy(self.stack.add(half), self.stack, self.len - half) };
        self.len -= half;
    }
}

impl Out for Worker {
    fn obj(&mut self, o: *mut u8) {
        self.push(o);
        if self.len > SHARE && IDLE.load(Ordering::Relaxed) > 0 {
            self.share();
        }
    }

    fn pinned(&mut self, o: usize) {
        append(
            &mut self.pinned,
            &mut self.pinned_len,
            &mut self.pinned_cap,
            o,
        );
    }

    fn weak(&mut self, at: usize) {
        append(&mut self.weak, &mut self.weak_len, &mut self.weak_cap, at);
    }

    fn pop(&mut self) -> Option<*mut u8> {
        if self.len == 0 {
            return None;
        }
        self.len -= 1;
        // SAFETY: entries below `len` are queued objects.
        Some(unsafe { *self.stack.add(self.len) })
    }

    fn marked(&mut self, size: usize) {
        self.marked += 1;
        self.marked_bytes += size;
    }

    fn queued(&self) -> usize {
        self.len
    }

    fn remembered(&mut self, n: usize) {
        self.remembered += n;
    }
}

/// The shared pool, guarded by [`POOL_LOCK`]: the owner's mark stack
/// for the phase; the [`Item`]s left to scan (kept between phases); how
/// many markers joined it, and how many of those idle; the workers still
/// inside it; whether it ended (a worker that wakes late stays out); its
/// stop test; or, instead of a mark, the job
/// of an [`for_each_index`] phase. The phase ends once every thread
/// that joined idles with the pool empty (or stopped), so a worker the
/// OS runs late delays nothing.
struct Pool {
    stack: *mut *mut u8,
    len: usize,
    cap: usize,
    items: *mut Item,
    items_len: usize,
    items_cap: usize,
    /// The items with bytes nobody took.
    open: usize,
    /// The next item's `id`.
    next: usize,
    active: usize,
    idle: usize,
    inside: usize,
    closed: bool,
    stop: Stop,
    job: Option<(fn(usize), usize)>,
}

impl Pool {
    fn push(&mut self, o: *mut u8) {
        if self.len == self.cap {
            let cap = (self.cap * 2).max(1024);
            // SAFETY: realloc of the pool's stack (or null).
            let p = unsafe { libc::realloc(self.stack.cast(), cap * size_of::<*mut u8>()) };
            if p.is_null() {
                nabir_common::oom();
            }
            self.stack = p.cast();
            self.cap = cap;
        }
        // SAFETY: `len < cap`.
        unsafe { *self.stack.add(self.len) = o };
        self.len += 1;
    }

    /// Nothing is left to take.
    const fn dry(&self) -> bool {
        self.len == 0 && self.open == 0
    }

    const fn items(&mut self) -> &mut [Item] {
        if self.items_len == 0 {
            return &mut [];
        }
        // SAFETY: `items_len` written entries.
        unsafe { core::slice::from_raw_parts_mut(self.items, self.items_len) }
    }

    /// The next piece of the last item that has one.
    fn cut(&mut self) -> Option<Item> {
        // Past it lie only items whose last pieces are being scanned.
        let it = self.items().iter_mut().rev().find(|i| i.lo < i.hi)?;
        let piece = it.cut();
        if it.lo >= it.hi {
            self.open -= 1;
        }
        Some(piece)
    }

    /// The piece `p` was scanned. After the last one of an array a
    /// concurrent mark reads, the object is `SCANNED`: the others' reads
    /// happened before, under this lock.
    fn scanned(&mut self, p: Item) {
        let Some(i) = self.items().iter().rposition(|i| i.id == p.id) else {
            return;
        };
        let it = &mut self.items()[i];
        it.out -= 1;
        if it.out > 0 || it.lo < it.hi {
            return;
        }
        if matches!(it.kind, ItemKind::Words) && view().concurrent {
            // SAFETY: a marked object.
            let flags = unsafe { &(*header(it.at)).gc_flags };
            flags.fetch_or(FLAG_SCANNED, Ordering::Release);
        }
        self.items_len -= 1;
        let last = self.items_len;
        // SAFETY: entries `i` and `last` were written.
        unsafe { *self.items.add(i) = *self.items.add(last) };
    }
}

/// Tests, with the mark lock held between phases: the item over
/// `0..size` of `o`, cut to pieces that end in another order, sets
/// `SCANNED` after its last one; the pieces' offsets in order.
#[cfg(test)]
pub(crate) fn scan_in_pieces(o: *mut u8, size: usize) -> Vec<(usize, usize)> {
    assert!(dry());
    split(Item::new(ItemKind::Words, o, 0, size));
    let mut pieces = vec![];
    // SAFETY: a live object.
    let scanned = || unsafe { (*header(o)).gc_flags.load(Ordering::Relaxed) } & FLAG_SCANNED != 0;
    while let Some(p) = pool().cut() {
        pieces.push(p);
    }
    let cut = pieces.iter().map(|p| (p.lo, p.hi)).collect();
    // All taken, none done: the mark must not end here.
    assert!(pool().dry() && !dry());
    while let Some(p) = pieces.pop() {
        assert!(!scanned());
        pool().scanned(p);
    }
    assert!(scanned() && dry());
    cut
}

static POOL: Global<Pool> = Global(UnsafeCell::new(Pool {
    stack: ptr::null_mut(),
    len: 0,
    cap: 0,
    items: ptr::null_mut(),
    items_len: 0,
    items_cap: 0,
    open: 0,
    next: 0,
    active: 0,
    idle: 0,
    inside: 0,
    closed: true,
    stop: None,
    job: None,
}));
static POOL_LOCK: sys::Lock = sys::Lock::new();
/// Idle markers sleep on it until work is shared or the phase ends.
static POOL_COND: sys::Cond = sys::Cond::new();
/// `Pool::idle`, for a busy marker to see without the lock.
static IDLE: AtomicUsize = AtomicUsize::new(0);
/// The next index of the running [`for_each_index`] job.
static CURSOR: AtomicUsize = AtomicUsize::new(0);

fn pool() -> &'static mut Pool {
    // SAFETY: callers hold `POOL_LOCK`; no caller keeps the reference
    // across another call.
    unsafe { &mut *POOL.0.get() }
}

/// The markers' slots: 0 is the collector's, `1..` the workers'. Each
/// thread touches only its own during a phase; the collector merges
/// them after it.
static WORKERS: Global<[Worker; WORKERS_MAX + 1]> =
    Global(UnsafeCell::new([const { Worker::NEW }; WORKERS_MAX + 1]));

fn slot(i: usize) -> &'static mut Worker {
    // SAFETY: slot `i` belongs to one thread at a time (see `WORKERS`).
    unsafe { &mut (*WORKERS.0.get())[i] }
}

/// Phases so far (a worker joins the newest when it wakes), workers
/// started.
static PHASE: AtomicUsize = AtomicUsize::new(0);
static READY: AtomicUsize = AtomicUsize::new(0);
static NEXT: AtomicUsize = AtomicUsize::new(0);
/// Workers there are (0: not started yet, or none on this machine).
static COUNT: AtomicUsize = AtomicUsize::new(usize::MAX);
static WAKE_LOCK: sys::Lock = sys::Lock::new();
static WAKE: sys::Cond = sys::Cond::new();

/// The workers, started on first use: `NABIR_GC_WORKERS`, else one per
/// usable CPU (`nabir_common::cpu`) beyond the collector's; at most
/// [`WORKERS_MAX`], none where threads cannot run.
fn workers() -> usize {
    let n = COUNT.load(Ordering::Acquire);
    if n != usize::MAX {
        return n;
    }
    let want = if cfg!(any(nabi_solo, nabi_flat)) {
        0
    } else {
        env_num(c"NABIR_GC_WORKERS", false)
            .map_or_else(|| nabir_common::cpu::available() - 1, |n| n as usize)
            .min(WORKERS_MAX)
    };
    let mut started = 0;
    while started < want && sys::spawn_detached(worker) {
        started += 1;
    }
    while READY.load(Ordering::Acquire) < started {
        sys::yield_now();
    }
    COUNT.store(started, Ordering::Release);
    started
}

/// A worker thread: takes part in every phase from its start on.
extern "C" fn worker() {
    let i = NEXT.fetch_add(1, Ordering::Relaxed) + 1;
    WAKE_LOCK.lock();
    let mut seen = PHASE.load(Ordering::Relaxed);
    READY.fetch_add(1, Ordering::Release);
    loop {
        while PHASE.load(Ordering::Relaxed) == seen {
            WAKE.wait(&WAKE_LOCK);
        }
        seen = PHASE.load(Ordering::Relaxed);
        WAKE_LOCK.unlock();
        POOL_LOCK.lock();
        let p = pool();
        let join = !p.closed;
        let (stop, job) = (p.stop, p.job);
        if join {
            p.active += 1;
            p.inside += 1;
        }
        POOL_LOCK.unlock();
        if join {
            let c0 = sys::thread_cpu_ns() as u64;
            if let Some((f, n)) = job {
                claim(f, n, stop);
                POOL_LOCK.lock();
                let p = pool();
                p.idle += 1;
                if p.idle == p.active {
                    POOL_COND.broadcast();
                }
                POOL_LOCK.unlock();
            } else {
                work(slot(i), stop);
            }
            // Concurrent marking time counts as the marker's.
            if stop.is_some() {
                MARKER_CPU_NS.fetch_add(
                    (sys::thread_cpu_ns() as u64).saturating_sub(c0),
                    Ordering::Relaxed,
                );
            }
            POOL_LOCK.lock();
            pool().inside -= 1;
            POOL_LOCK.unlock();
        }
        WAKE_LOCK.lock();
    }
}

/// Mark until the pool is empty and every marker idles, or until the
/// stop test holds: then what this marker holds goes back to the pool.
fn work(w: &mut Worker, stop: Stop) {
    // The piece scanned last, not reported yet.
    let mut done = None;
    loop {
        let quit = match stop {
            None => {
                drain_into(w, usize::MAX);
                false
            }
            Some(s) => loop {
                drain_into(w, STEP);
                if s() {
                    break true;
                }
                if w.len == 0 {
                    break false;
                }
            },
        };
        POOL_LOCK.lock();
        let p = pool();
        if let Some(it) = done.take() {
            p.scanned(it);
        }
        if quit {
            while let Some(o) = w.pop() {
                p.push(o);
            }
        }
        if p.dry() || quit {
            p.idle += 1;
            IDLE.store(p.idle, Ordering::Relaxed);
            // The pool anew after each wait: others change it meanwhile.
            loop {
                let p = pool();
                // A phase that ended early leaves its items: a late waker
                // must not take one while a pause owns the mark.
                if p.closed {
                    POOL_LOCK.unlock();
                    return;
                }
                if !p.dry() && !stopped(stop) {
                    break;
                }
                if p.idle == p.active {
                    p.closed = true;
                    POOL_COND.broadcast();
                    POOL_LOCK.unlock();
                    return;
                }
                POOL_COND.wait(&POOL_LOCK);
            }
            let p = pool();
            p.idle -= 1;
            IDLE.store(p.idle, Ordering::Relaxed);
        }
        let p = pool();
        // Queued objects first: an item adds to them.
        if p.len == 0 {
            let piece = p.cut();
            POOL_LOCK.unlock();
            if let Some(it) = piece {
                it.scan(w);
                done = piece;
            }
            continue;
        }
        let take = p.len.min(GRAB);
        for _ in 0..take {
            p.len -= 1;
            // SAFETY: entries below `len` are queued objects.
            w.push(unsafe { *p.stack.add(p.len) });
        }
        POOL_LOCK.unlock();
    }
}

/// A worker of the last phase may still be on its way out: wait for it.
fn wait_out() {
    loop {
        POOL_LOCK.lock();
        let left = pool().inside;
        POOL_LOCK.unlock();
        if left == 0 {
            return;
        }
        sys::yield_now();
    }
}

/// Wake the workers for a new phase.
fn wake() {
    WAKE_LOCK.lock();
    PHASE.fetch_add(1, Ordering::Release);
    WAKE.broadcast();
    WAKE_LOCK.unlock();
}

/// Run `f(i)` for the indexes of the running job not taken yet, until
/// `stop` holds.
fn claim(f: fn(usize), n: usize, stop: Stop) {
    loop {
        if stopped(stop) {
            return;
        }
        let i = CURSOR.fetch_add(1, Ordering::Relaxed);
        if i >= n {
            return;
        }
        f(i);
    }
}

/// In a stop-the-world pause with the mark lock held: `f(i)` for every
/// `i < n`, each once, on the collector and the workers; returns when
/// all are done. `f` must be safe to run for different indexes at once
/// and must not call [`crate::heap`].
pub(crate) fn for_each_index(n: usize, f: fn(usize)) {
    for_each_index_until(0, n, f, None);
}

/// [`for_each_index`] of `from..n`, also on the marker thread while
/// mutators run: with `stop`, no index is taken once it holds. Every
/// index taken is run; the first one not taken (`n` when all were).
pub(crate) fn for_each_index_until(from: usize, n: usize, f: fn(usize), stop: Stop) -> usize {
    let w = workers();
    if w == 0 || n < from + 2 {
        for i in from..n {
            if stopped(stop) {
                return i;
            }
            f(i);
        }
        return n;
    }
    wait_out();
    CURSOR.store(from, Ordering::Relaxed);
    POOL_LOCK.lock();
    let p = pool();
    (p.active, p.idle, p.inside, p.closed) = (1, 0, 0, false);
    (p.stop, p.job) = (stop, Some((f, n)));
    POOL_LOCK.unlock();
    wake();
    claim(f, n, stop);
    // Every thread that joined has run its last index once it idles.
    POOL_LOCK.lock();
    pool().idle += 1;
    loop {
        let p = pool();
        if p.idle == p.active {
            (p.closed, p.job) = (true, None);
            break;
        }
        POOL_COND.wait(&POOL_LOCK);
    }
    POOL_LOCK.unlock();
    CURSOR.load(Ordering::Relaxed).min(n)
}

/// In a stop-the-world pause with the mark lock held: [`drain`] the
/// mark stack, with the workers once it holds enough to share.
pub(crate) fn drain_parallel() {
    run(None);
}

/// In a concurrent mark, on the marker thread with the mark lock held:
/// [`drain`] the mark stack as [`drain_parallel`] does, until it is
/// empty or `stop` holds. Whatever is still queued then is back on the
/// mark stack, or among the items.
pub(crate) fn drain_concurrent(stop: fn() -> bool) {
    run(Some(stop));
}

#[allow(clippy::many_single_char_names)]
fn run(stop: Stop) {
    let min = shared(PARALLEL_MIN, PARALLEL_MIN_STRESS);
    loop {
        if dry() || stopped(stop) {
            return;
        }
        if mark().len >= min || has_items() {
            break;
        }
        drain(256);
    }
    let n = workers();
    if n == 0 {
        while !dry() && !stopped(stop) {
            if mark().len == 0 {
                scan_piece();
            }
            drain(if stop.is_some() { STEP } else { usize::MAX });
        }
        return;
    }
    wait_out();
    #[cfg(test)]
    if stop.is_some() {
        CONCURRENT_PHASES.fetch_add(1, Ordering::Relaxed);
    }
    // The owner's stack becomes the pool for the phase.
    let m = mark();
    POOL_LOCK.lock();
    let p = pool();
    (p.stack, p.len, p.cap) = (m.stack, m.len, m.stack_cap);
    (p.active, p.idle, p.inside, p.closed) = (1, 0, 0, false);
    (p.stop, p.job) = (stop, None);
    POOL_LOCK.unlock();
    (m.stack, m.len, m.stack_cap) = (ptr::null_mut(), 0, 0);
    IDLE.store(0, Ordering::Relaxed);
    wake();
    work(slot(0), stop);
    // Every marker that joined idles now: its slot is final, though it
    // may not have left `work` yet (the next phase waits for that). A
    // worker woken by the closing broadcast still reads `len` and
    // `closed` under the lock, so take the stack back under it too: all
    // of it if the phase stopped early.
    let m = mark();
    POOL_LOCK.lock();
    let p = pool();
    (m.stack, m.len, m.stack_cap) = (p.stack, p.len, p.cap);
    (p.stack, p.len, p.cap) = (ptr::null_mut(), 0, 0);
    POOL_LOCK.unlock();
    for i in 0..=n {
        let w = slot(i);
        m.marked += w.marked;
        m.marked_bytes += w.marked_bytes;
        m.remembered += w.remembered;
        for k in 0..w.pinned_len {
            // SAFETY: entries below `pinned_len`.
            let o = unsafe { *w.pinned.add(k) };
            append(&mut m.pinned, &mut m.pinned_len, &mut m.pinned_cap, o);
        }
        for k in 0..w.weak_len {
            // SAFETY: entries below `weak_len`.
            let at = unsafe { *w.weak.add(k) };
            append(&mut m.weak, &mut m.weak_len, &mut m.weak_cap, at);
        }
        (w.marked, w.marked_bytes, w.remembered) = (0, 0, 0);
        (w.pinned_len, w.weak_len) = (0, 0);
    }
}
