//! What a program asks of the collector: a pause goal, minor
//! collections on demand, regions that never collect, a heap limit,
//! frames.

#[allow(clippy::wildcard_imports)]
use crate::*;

/// A no-collect region is open on some thread (`Heap::no_collect`,
/// for the marker, which does not take the world lock to look).
pub(crate) static NO_COLLECT: AtomicUsize = AtomicUsize::new(0);

/// The young budget of a pause goal never drops below this.
const GOAL_YOUNG_MIN: usize = 1 << 20;
/// A region that runs out of budget grows the heap this much at a time.
const REGION_GROWTH: usize = 1 << 20;
/// A minor collection costs at least about this, whatever its size.
const MINOR_FLOOR_NS: u64 = 50_000;

/// The pause goal (`bare::gc::set_pause_goal`), in nanoseconds; 0: none.
///
/// The collector keeps minor collections near it by sizing the young
/// generation from the cost of the last ones, marks every full
/// collection concurrently and never compacts on its own.
pub fn set_pause_goal(ns: u64) {
    world::lock();
    let h = heap();
    configure(h);
    goal_locked(h, ns);
    world::unlock();
}

/// With the world lock held: the pause goal is `ns`.
fn goal_locked(h: &mut Heap, ns: u64) {
    h.pause_goal_ns = ns;
    h.next_gc = h.old_bytes.saturating_add(young_room(h, h.old_bytes));
    CLAIMS.room.store(room(h), Ordering::Relaxed);
}

/// The heap limit (`bare::gc::set_heap_limit`) in bytes; 0: none.
///
/// Collections run sooner as the heap nears it, and full ones once it is
/// reached. Live data beyond it does not fail: the heap grows past it a
/// little at a time, collecting fully each step.
pub fn set_heap_limit(bytes: usize) {
    world::lock();
    let h = heap();
    configure(h);
    h.heap_limit = bytes;
    CLAIMS.room.store(room(h), Ordering::Relaxed);
    world::unlock();
}

/// A minor collection when the last ones say it takes at most `ns`
/// (`nabi_gc_collect_young_within`); whether it ran.
///
/// None runs while a concurrent mark does (it would finish the mark in
/// a pause), nor while a no-collect region is open on any thread (the
/// region promises no pause; this collection is only an offer). When the old generation is due a full collection, the minor one starts a
/// concurrent mark; with no concurrent mark, none runs (allocation
/// starts the full one).
pub fn collect_young_within(ns: u64) -> bool {
    world::lock();
    let h = heap();
    configure(h);
    let young = young_bytes() + h.live_bytes.saturating_sub(h.old_bytes);
    let (marking, region) = (h.marking, h.no_collect != 0);
    let (full, stw) = due();
    let ok = !region && !marking && !stw && predict_minor(heap(), young) <= ns;
    if ok {
        collect_due(full);
    }
    world::unlock();
    ok
}

/// Whether the next collection should be full, and whether that would
/// stop the world for the whole mark. Minor collections on request
/// must not skip the full ones: old garbage (large objects above all)
/// would pile up without bound. Takes no `&Heap`: `wants_concurrent`
/// reborrows the heap.
fn due() -> (bool, bool) {
    let full = full_due(heap());
    (full, full && !wants_concurrent())
}

/// With the world lock held: a minor collection, or with `full` a full
/// one (a concurrent mark's start where one may run).
fn collect_due(full: bool) {
    if full {
        heap().since_full = 0;
    }
    collect_locked(full, true);
}

/// The pause a minor collection of `young` bytes is expected to take.
fn predict_minor(h: &Heap, young: usize) -> u64 {
    h.minor.predict(young)
}

/// How fast [`MinorCost`] follows a minor collection that took longer
/// than it said, and one that took less: it tracks the slow ones (a
/// thread moved to a slower core, a cold cache), not the mean.
const RISE: f64 = 0.25;
const FALL: f64 = 0.025;
/// Young bytes below which a minor collection says little about the
/// cost per byte.
const RATE_MIN: usize = 256 << 10;
/// How much the most young bytes seen decays per minor collection.
const DECAY: f64 = 0.9;

/// What a minor collection costs: a floor whatever its size (stopping,
/// roots, the remembered set, dirty cards, the LOS index: they grow
/// with the old heap and with what was stored into it) plus a cost per
/// young byte (marking the survivors, sweeping). Both parts are timed
/// in each collection and followed online, quickly upwards and slowly
/// downwards ([`RISE`], [`FALL`]): an estimate near the slow end of the
/// last ones, so a pause goal holds for most pauses, not half of them.
#[derive(Clone, Copy)]
pub(crate) struct MinorCost {
    /// Minor collections seen.
    n: u64,
    /// The fit: ns, and ns per young byte (0: unknown).
    floor: f64,
    per_byte: f64,
    /// The most young bytes collected lately, decaying: a goal's room
    /// is at most twice that, as the fit says little past what it saw.
    seen: f64,
}

/// `est` moved towards the sample `x`.
// `mul_add` is not in `core`.
#[allow(clippy::suboptimal_flops)]
fn follow(est: f64, x: f64) -> f64 {
    est + (x - est) * if x > est { RISE } else { FALL }
}

#[allow(clippy::suboptimal_flops)]
impl MinorCost {
    pub(crate) const NEW: Self = Self {
        n: 0,
        floor: 0.0,
        per_byte: 0.0,
        seen: 0.0,
    };

    /// The pause expected for `young` bytes.
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    pub(crate) fn predict(&self, young: usize) -> u64 {
        (self.floor.max(MINOR_FLOOR_NS as f64) + self.per_byte * young as f64) as u64
    }

    /// Young bytes a pause of `ns` has room for, `None` while unknown.
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    pub(crate) fn fit(&self, ns: u64) -> Option<usize> {
        if self.n == 0 || self.per_byte <= 0.0 {
            return None;
        }
        let fit = (ns as f64 - self.floor.max(MINOR_FLOOR_NS as f64)).max(0.0) / self.per_byte;
        Some(fit.min(2.0 * self.seen) as usize)
    }

    /// A minor collection of `young` bytes took `ns`, `young_ns` of it
    /// on the young objects.
    pub(crate) fn note(&mut self, young: usize, ns: u64, young_ns: u64) {
        let y = young_ns.min(ns);
        let (fixed, x) = ((ns - y) as f64, young as f64);
        self.floor = if self.n == 0 {
            fixed
        } else {
            follow(self.floor, fixed)
        };
        if young >= RATE_MIN {
            let rate = y as f64 / x;
            self.per_byte = if self.per_byte == 0.0 {
                rate
            } else {
                follow(self.per_byte, rate)
            };
        }
        self.seen = x.max(self.seen * DECAY);
        self.n += 1;
    }
}

/// After a minor collection of `young` bytes that took `ns`, `young_ns`
/// of it on the young objects: learn what minor collections cost.
pub(crate) fn note_minor(h: &mut Heap, young: usize, ns: u64, young_ns: u64) {
    h.minor.note(young, ns, young_ns);
}

/// Lower the pause goal to `ns` (`bare::gc::Frame::new`): never raise
/// it, and 0 changes nothing. Frames with different budgets keep the
/// smallest, which holds for all of them.
pub fn lower_pause_goal(ns: u64) {
    world::lock();
    let h = heap();
    configure(h);
    if ns != 0 && (h.pause_goal_ns == 0 || ns < h.pause_goal_ns) {
        goal_locked(h, ns);
    }
    world::unlock();
}

/// Frame marks a thread remembers the longest pause since: frames
/// nested this deep on one thread report it exactly.
pub const FRAME_WATCHES: usize = 4;

/// The longest pause numbered `since` on (`since` `u64::MAX`: unused).
#[derive(Clone, Copy)]
pub(crate) struct Watch {
    since: u64,
    max: u64,
}

/// A thread's [`Watch`]es, updated by every pause (world lock held).
#[derive(Clone, Copy)]
pub(crate) struct Watches([Watch; FRAME_WATCHES]);

impl Watches {
    pub(crate) const NEW: Self = Self(
        [Watch {
            since: u64::MAX,
            max: 0,
        }; FRAME_WATCHES],
    );

    /// A pause of `ns` ends.
    pub(crate) fn note(&mut self, ns: u64) {
        for w in &mut self.0 {
            w.max = w.max.max(ns);
        }
    }

    /// Start watching at pause `n`: in a fresh watch, the one already at
    /// `n`, or the oldest.
    fn start(&mut self, n: u64) {
        if self.0.iter().any(|w| w.since == n) {
            return;
        }
        // Unused ones (`u64::MAX`) wrap to 0: first.
        if let Some(w) = self.0.iter_mut().min_by_key(|w| w.since.wrapping_add(1)) {
            *w = Watch { since: n, max: 0 };
        }
    }

    /// The longest pause numbered `from` to `n` (excluded): exact from
    /// a watch started at `from`, else the newer watches and the ring
    /// (the last [`RECENT_PAUSES`]).
    pub(crate) fn max_since(&self, from: u64, n: u64) -> u64 {
        if from >= n {
            return 0;
        }
        if let Some(w) = self.0.iter().find(|w| w.since == from) {
            return w.max;
        }
        let newer = self
            .0
            .iter()
            .filter(|w| w.since != u64::MAX && w.since > from);
        newer
            .map(|w| w.max)
            .max()
            .unwrap_or(0)
            .max(pause_max_since(from))
    }
}

/// With the world lock held: a pause of `ns` ends on every thread's
/// watches.
pub(crate) fn note_pause(ns: u64) {
    world::each_watches(|w| w.note(ns));
}

/// A frame starts on the calling thread (`bare::gc::Frame::new`,
/// `begin`, `end`).
///
/// The pause count, their total in ns and the longest pause numbered
/// `from` on, as of now (no pause runs between them), from the watches
/// of thread `watcher` (the one that started the frame before); the
/// calling thread watches for the longest pause from now on. Returns
/// its serial (0: a thread the collector does not know), the next
/// `watcher`. With `open` the frame opens too, on this thread: the
/// serial is the token [`frame_close`] and [`frame_end`] take.
///
/// While a frame is open, the minor collection allocation would start
/// waits until half the young budget more is handed out, so it comes
/// at [`frame_end`] instead. Never longer: memory stays bounded. A
/// concurrent mark still finishes on its own. A thread that ends
/// releases the frames it opened.
pub fn frame_mark(from: u64, watcher: u64, open: bool) -> ([u64; 3], u64) {
    world::lock();
    configure(heap());
    let n = counter(0);
    let max =
        world::watches_of(watcher).map_or_else(|| pause_max_since(from), |w| w.max_since(from, n));
    let me = world::current_serial();
    if let Some(w) = world::watches_of(me) {
        w.start(n);
    }
    if open && world::open_frame(me) {
        let h = heap();
        h.frames += 1;
        CLAIMS.room.store(room(h), Ordering::Relaxed);
    }
    let words = [n, counter(1), max];
    world::unlock();
    (words, me)
}

/// With the world lock held: the frame `token` opened closes, unless
/// its thread ended first (that released it).
fn close_frame(token: u64) {
    if world::close_frame(token) {
        let h = heap();
        h.frames = h.frames.saturating_sub(1);
        CLAIMS.room.store(room(h), Ordering::Relaxed);
    }
}

/// With the world lock held: a thread ends with `open` frames open.
pub(crate) fn release_frames(open: usize) {
    if open != 0 {
        let h = heap();
        h.frames = h.frames.saturating_sub(open);
        CLAIMS.room.store(room(h), Ordering::Relaxed);
    }
}

/// The open frame `token` closes without collecting
/// (`bare::gc::Frame::cancel`).
pub fn frame_close(token: u64) {
    world::lock();
    close_frame(token);
    world::unlock();
}

/// [`frame_end`] ran a minor collection.
pub const FRAME_COLLECTED: u32 = 1;
/// It did though the collection was not expected to fit `idle_ns`: the
/// young generation was full.
pub const FRAME_FORCED: u32 = 2;

/// A frame ends (`bare::gc::Frame::end`) with `idle_ns` to spare,
/// closing the open frame `token` (0: none); [`FRAME_COLLECTED`] and
/// [`FRAME_FORCED`].
///
/// The frame allocated `alloc` bytes. Sweep what a concurrent mark left
/// (a pause would finish it), then run a minor collection if the next
/// frame would start one and it is expected to fit what is left of
/// `idle_ns`, or if the young generation is full whatever it costs.
/// When the old generation is due a full collection, the minor one
/// starts a concurrent mark instead; with no concurrent mark, a full
/// collection runs only once the young generation is full. Both sweep
/// and collection go by estimates: a sweep step or the collection may
/// run past `idle_ns`.
pub fn frame_end(idle_ns: u64, alloc: u64, token: u64) -> u32 {
    let deadline = now_ns().saturating_add(idle_ns);
    world::lock();
    let h = heap();
    configure(h);
    close_frame(token);
    let h = heap();
    let reserve = predict_minor(h, h.next_gc.saturating_sub(h.old_bytes));
    world::unlock();
    // Sweep, keeping time for a collection.
    while now_ns().saturating_add(reserve) < deadline && sweep_some() {}
    world::lock();
    let h = heap();
    let young = young_bytes() + h.live_bytes.saturating_sub(h.old_bytes);
    let room = h.next_gc.saturating_sub(h.old_bytes);
    let mut done = 0;
    // An open no-collect region grows the heap instead: no collection
    // here, forced or not.
    if h.no_collect == 0 && !h.marking && young.saturating_add(alloc as usize) > room {
        let (full, stw) = due();
        let fits = !stw && now_ns().saturating_add(predict_minor(heap(), young)) <= deadline;
        if fits || young >= room {
            collect_due(full);
            done = FRAME_COLLECTED | if fits { 0 } else { FRAME_FORCED };
        }
    }
    world::unlock();
    done
}

/// Into (`true`) or out of a no-collect region (`nabi_gc_no_collect`).
///
/// While one is open on any thread, allocation never collects; once the
/// young budget is spent the heap grows instead ([`region_grows`]). A
/// concurrent mark keeps marking but waits to finish until the last
/// region closes.
pub fn no_collect(enter: bool) {
    world::lock();
    let h = heap();
    configure(h);
    if enter {
        h.no_collect += 1;
    } else {
        h.no_collect = h.no_collect.saturating_sub(1);
    }
    NO_COLLECT.store(h.no_collect, Ordering::Release);
    if h.no_collect == 0 && h.marking {
        // The marker may be waiting for the regions to close.
        concurrent::wake_marker();
    }
    world::unlock();
}

/// With the world lock held, in a no-collect region, when `want` more
/// bytes would pass the budget: grow the heap instead of collecting
/// (counted in `bare::gc::stats`). False past the heap limit, which
/// regions do not lift.
pub(crate) fn region_grows(h: &mut Heap, live: usize, want: usize) -> bool {
    if h.no_collect == 0 || (h.heap_limit != 0 && live.saturating_add(want) > limit_cap(h)) {
        return false;
    }
    let grant = want.max(REGION_GROWTH);
    h.region_room += grant;
    h.grown_bytes += grant as u64;
    CLAIMS.room.store(room(h), Ordering::Relaxed);
    true
}

/// The heap size the limit allows: the limit, or a little more than the
/// live data when that alone exceeds it.
pub(crate) fn limit_cap(h: &Heap) -> usize {
    h.heap_limit
        .max(h.old_bytes.saturating_add((h.old_bytes / 8).max(4 << 20)))
}

/// Young bytes as many as old ones stop here: a minor collection sweeps
/// every block handed out since the last one.
const YOUNG_OLD_MAX: usize = 512 << 20;
/// Without a pause goal: the work ([`young_work`]) a minor collection may
/// find in its young objects, about 5 ms for eight markers. While most of
/// them die that allows the most there may be. While most survive (a
/// heap being built), more of them make the pause longer but save
/// nothing: each survivor is marked once either way.
const YOUNG_WORK: usize = 4 << 20;

/// Marking and sweeping survivors, in units of about one lookup each: an
/// object, and more for a large one.
pub(crate) const fn young_work(objects: usize, bytes: usize) -> usize {
    objects + bytes / 64
}

/// Reading `bytes` of old objects for the remembered set: a unit per
/// `any`.
pub(crate) const fn old_work(bytes: usize) -> usize {
    bytes / 16
}

/// What the last minor collections found, counted, not timed: a busy
/// machine must not get more of them, and a program collects alike each
/// time it runs.
#[derive(Clone, Copy)]
pub(crate) struct Survival {
    /// Work per young byte, and in the remembered set: up at once, down
    /// by half the way each collection.
    rate: f64,
    old: f64,
}

impl Survival {
    pub(crate) const NEW: Self = Self {
        rate: 0.0,
        old: 0.0,
    };

    /// A minor collection of `young` bytes did `work` for them and `old`
    /// for the remembered set.
    pub(crate) fn note(&mut self, young: usize, work: usize, old: usize) {
        let old = old as f64;
        self.old = old.max(f64::midpoint(self.old, old));
        if young >= RATE_MIN {
            let rate = work as f64 / young as f64;
            self.rate = rate.max(f64::midpoint(self.rate, rate));
        }
    }

    /// The young bytes with about `work` in them; or with as much as the
    /// remembered set when that has more. Fewer young bytes do not shorten
    /// that part, they pay it more often: at most half of the time goes
    /// there.
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    pub(crate) fn room(&self, work: usize) -> usize {
        if self.rate <= 0.0 {
            return usize::MAX;
        }
        (self.old.max(work as f64) / self.rate) as usize
    }
}

/// The young part of the next budget over `live` old bytes: as many
/// young bytes as old ones (within the young budget and
/// [`YOUNG_OLD_MAX`], and past the young budget only as far as few of
/// them survive, [`YOUNG_WORK`]), or with a pause goal what the last minor
/// collections say fits in it (the least until they say).
pub(crate) fn young_room(h: &Heap, live: usize) -> usize {
    let yb = young_budget(h);
    if h.pause_goal_ns != 0 {
        // Three quarters of the goal: the rest for pauses past the fit.
        let fit = h.minor.fit(h.pause_goal_ns / 4 * 3).unwrap_or(0);
        return fit.clamp(GOAL_YOUNG_MIN, yb.max(GOAL_YOUNG_MIN));
    }
    if h.young != 0 {
        return yb;
    }
    live.min(YOUNG_OLD_MAX)
        .min(h.survival.room(YOUNG_WORK))
        .max(yb)
}
