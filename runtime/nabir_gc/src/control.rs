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
    h.pause_goal_ns = ns;
    h.next_gc = h.old_bytes.saturating_add(young_room(h, h.old_bytes));
    CLAIMS.room.store(room(h), Ordering::Relaxed);
    world::unlock();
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
/// a pause). When the old generation is due a full collection, the minor one starts a
/// concurrent mark; with no concurrent mark, none runs (allocation
/// starts the full one).
pub fn collect_young_within(ns: u64) -> bool {
    world::lock();
    let h = heap();
    configure(h);
    let young = young_bytes() + h.live_bytes.saturating_sub(h.old_bytes);
    let (full, stw) = due(h);
    let ok = !h.marking && !stw && predict_minor(h, young) <= ns;
    if ok {
        collect_due(full);
    }
    world::unlock();
    ok
}

/// Whether the next collection should be full, and whether that would
/// stop the world for the whole mark. Minor collections on request
/// must not skip the full ones: old garbage (large objects above all)
/// would pile up without bound.
fn due(h: &Heap) -> (bool, bool) {
    let full = full_due(h);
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

/// Young bytes below which a minor collection's sweep says little about
/// the cost per byte.
const RATE_MIN: usize = 256 << 10;

/// How much each minor collection's weight in [`MinorCost`] decays per
/// collection: about the last ten count.
const DECAY: f64 = 0.9;

/// What a minor collection costs: a floor whatever its size (roots,
/// the remembered set, cards, large objects: they grow with the old
/// heap) plus a cost per young byte, fit online to the last ones by
/// exponentially weighted least squares. While the young sizes hardly
/// vary, the cost per byte is that of sweeping the young blocks.
#[derive(Clone, Copy)]
pub(crate) struct MinorCost {
    /// Weight of the collections seen; means of their young bytes and
    /// pauses (ns); their covariances.
    w: f64,
    mx: f64,
    my: f64,
    cxx: f64,
    cxy: f64,
    /// The fit: ns, and ns per young byte (0: unknown).
    floor: f64,
    per_byte: f64,
    /// Mean square of how far pauses ran past the fit (ns²): a goal
    /// leaves room for twice its root.
    over: f64,
}

// `mul_add` is not in `core`.
#[allow(clippy::suboptimal_flops)]
impl MinorCost {
    pub(crate) const NEW: Self = Self {
        w: 0.0,
        mx: 0.0,
        my: 0.0,
        cxx: 0.0,
        cxy: 0.0,
        floor: 0.0,
        per_byte: 0.0,
        over: 0.0,
    };

    /// The pause expected for `young` bytes.
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    pub(crate) fn predict(&self, young: usize) -> u64 {
        (self.floor.max(MINOR_FLOOR_NS as f64) + self.per_byte * young as f64) as u64
    }

    /// Young bytes a pause of `ns` has room for, `None` while unknown.
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    pub(crate) fn fit(&self, ns: u64) -> Option<usize> {
        if self.per_byte <= 0.0 {
            return None;
        }
        let floor = self.floor.max(MINOR_FLOOR_NS as f64) + 2.0 * sqrt(self.over);
        Some(((ns as f64 - floor).max(0.0) / self.per_byte) as usize)
    }

    /// A minor collection of `young` bytes took `ns`, `sweep_ns` of it
    /// sweeping the young blocks.
    pub(crate) fn note(&mut self, young: usize, ns: u64, sweep_ns: u64) {
        let (x, y) = (young as f64, ns as f64);
        if self.per_byte > 0.0 {
            let past = (y - self.floor - self.per_byte * x).max(0.0);
            self.over = self.over * DECAY + past * past * (1.0 - DECAY);
        }
        self.w = self.w * DECAY + 1.0;
        let a = 1.0 / self.w;
        let (dx, dy) = (x - self.mx, y - self.my);
        self.mx += a * dx;
        self.my += a * dy;
        self.cxx = (1.0 - a) * (self.cxx + a * dx * dx);
        self.cxy = (1.0 - a) * (self.cxy + a * dx * dy);
        // The young sizes spread by a tenth of their mean: the slope says
        // what a byte costs, the sweep alone would miss marking.
        let spread = self.mx * 0.1;
        if self.cxx > spread * spread && self.cxy > 0.0 {
            self.per_byte = self.cxy / self.cxx;
        } else if young >= RATE_MIN {
            let rate = sweep_ns as f64 / x;
            self.per_byte = if self.per_byte == 0.0 {
                rate
            } else {
                (self.per_byte * 3.0 + rate) / 4.0
            };
        }
        self.floor = (self.my - self.per_byte * self.mx).max(0.0);
    }
}

/// The square root of `x >= 0` (`core` has none): Newton's method.
fn sqrt(x: f64) -> f64 {
    if x <= 0.0 {
        return 0.0;
    }
    let mut r = if x > 1.0 { x / 2.0 } else { 1.0 };
    for _ in 0..64 {
        let next = r.midpoint(x / r);
        if next >= r {
            break;
        }
        r = next;
    }
    r
}

/// After a minor collection of `young` bytes that took `ns`, `sweep_ns`
/// of it sweeping the young blocks: learn what minor collections cost.
pub(crate) fn note_minor(h: &mut Heap, young: usize, ns: u64, sweep_ns: u64) {
    h.minor.note(young, ns, sweep_ns);
}

/// A frame opens (`true`, `bare::gc::Frame::begin`) or closes unended.
///
/// While one is open, the minor collection allocation would start waits
/// until half the young budget more is handed out, so it comes at
/// [`frame_end`] instead. Never longer: memory stays bounded. A
/// concurrent mark still finishes on its own.
pub fn frame(open: bool) {
    world::lock();
    let h = heap();
    configure(h);
    if open {
        h.frames += 1;
    } else {
        h.frames = h.frames.saturating_sub(1);
    }
    CLAIMS.room.store(room(h), Ordering::Relaxed);
    world::unlock();
}

/// [`frame_end`] ran a minor collection.
pub const FRAME_COLLECTED: u32 = 1;
/// It did though the collection was not expected to fit `idle_ns`: the
/// young generation was full.
pub const FRAME_FORCED: u32 = 2;

/// An open frame ends (`bare::gc::Frame::end`) with `idle_ns` to spare;
/// [`FRAME_COLLECTED`] and [`FRAME_FORCED`].
///
/// The frame allocated `alloc` bytes. Sweep what a concurrent mark left
/// (a pause would finish it), then run a minor collection if the next
/// frame would start one and it is expected to fit what is left of
/// `idle_ns`, or if the young generation is full whatever it costs.
/// When the old generation is due a full collection, the minor one
/// starts a concurrent mark instead; with no concurrent mark, a full
/// collection runs only once the young generation is full.
pub fn frame_end(idle_ns: u64, alloc: u64) -> u32 {
    let deadline = now_ns().saturating_add(idle_ns);
    world::lock();
    let h = heap();
    configure(h);
    h.frames = h.frames.saturating_sub(1);
    CLAIMS.room.store(room(h), Ordering::Relaxed);
    let reserve = predict_minor(h, h.next_gc.saturating_sub(h.old_bytes));
    world::unlock();
    // Sweep, keeping time for a collection.
    while now_ns().saturating_add(reserve) < deadline && sweep_some() {}
    world::lock();
    let h = heap();
    let young = young_bytes() + h.live_bytes.saturating_sub(h.old_bytes);
    let room = h.next_gc.saturating_sub(h.old_bytes);
    let mut done = 0;
    if !h.marking && young.saturating_add(alloc as usize) > room {
        let (full, stw) = due(h);
        let fits = !stw && now_ns().saturating_add(predict_minor(h, young)) <= deadline;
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

/// The young part of the next budget over `live` old bytes: as many
/// young bytes as old ones (within the young budget and
/// [`YOUNG_OLD_MAX`]), or with a pause goal what the last minor
/// collections say fits in it.
pub(crate) fn young_room(h: &Heap, live: usize) -> usize {
    let yb = young_budget(h);
    if h.pause_goal_ns != 0
        && let Some(fit) = h.minor.fit(h.pause_goal_ns)
    {
        return (fit / 4 * 3).clamp(GOAL_YOUNG_MIN, yb.max(GOAL_YOUNG_MIN));
    }
    if h.young != 0 {
        return yb;
    }
    live.max(yb).min(YOUNG_OLD_MAX.max(yb))
}
