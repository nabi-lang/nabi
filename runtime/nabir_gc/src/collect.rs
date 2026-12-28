//! Collections and pauses: roots, minor and full cycles.

#[allow(clippy::wildcard_imports)]
use crate::*;

/// Full stop-the-world collection (`nabi_gc_collect`); a running
/// concurrent mark is finished first.
pub fn collect() {
    world::lock();
    configure(heap());
    if heap().marking {
        concurrent::finish(false);
    }
    if relocate::ACTIVE.load(Ordering::Relaxed) {
        relocate::finish();
    }
    collect_locked(true, false);
    world::unlock();
}

/// A minor collection (`nabi_gc_collect_young`); none while a
/// concurrent mark runs (it would finish the mark in a pause).
pub fn collect_young() {
    world::lock();
    configure(heap());
    if relocate::ACTIVE.load(Ordering::Relaxed) {
        relocate::finish();
    }
    if !heap().marking {
        collect_locked(false, false);
    }
    world::unlock();
}

/// With the world lock held: stop every other mutator, collect, resume.
/// While a concurrent mark runs, finish it instead (no minor collection
/// runs meanwhile). A full collection that `may_concur` marks
/// concurrently if `NABIR_GC_CONCURRENT` says so: this pause is then a
/// minor collection that starts the mark. A concurrent evacuation is
/// finished first (its own pause); a minor collection after a
/// fragmented concurrent mark starts one ([`relocate`]).
pub(crate) fn collect_locked(full: bool, may_concur: bool) {
    adopt_sweep(heap());
    if heap().marking {
        if !concurrent::assist() {
            concurrent::finish(true);
        }
        return;
    }
    if relocate::ACTIVE.load(Ordering::Relaxed) {
        relocate::finish();
    }
    let h = heap();
    let relocate = !full
        && core::mem::take(&mut h.evac_next)
        && h.evac_cycle != h.cycles
        && relocate::enabled();
    let concur = full && may_concur && wants_concurrent();
    let mut p = Pause::begin();
    if relocate {
        mark_sweep(false);
        p.marked = Some(mark().marked);
        let started = relocate::start();
        lap(Phase::Evac);
        p.end(if started {
            Kind::EvacStart
        } else {
            Kind::Minor
        });
    } else if concur {
        mark_sweep(false);
        // The minor's count: the mark starts from zero.
        p.marked = Some(mark().marked);
        concurrent::start();
        lap(Phase::Mark);
        p.end(Kind::Start);
    } else {
        mark_sweep(full);
        p.end(if full { Kind::Full } else { Kind::Minor });
    }
}

/// A full collection due now should mark concurrently.
pub(crate) fn wants_concurrent() -> bool {
    let h = heap();
    match h.concurrent {
        Concurrent::Always => true,
        Concurrent::Off => false,
        // A pause goal: always, and never stop the world to compact.
        Concurrent::Auto => {
            !h.evac_always
                && (h.pause_goal_ns != 0 || (!h.stw_next && h.old_bytes >= CONCURRENT_MIN))
        }
    }
}

/// A stop-the-world pause: every other mutator stopped, every TLAB and
/// medium range empty, the mark lock held (the marker thread waits).
/// Its end hands out the blocks anew ([`rebuild_claims`]).
pub(crate) struct Pause {
    t0: u64,
    c0: u64,
    /// When every other mutator stood still.
    stopped: u64,
    /// Other mutators registered.
    threads: usize,
    /// `live_bytes` before, and the young bytes of it.
    live: usize,
    young: usize,
    /// Objects marked, when not the mark state's count.
    pub(crate) marked: Option<usize>,
}

impl Pause {
    /// With the world lock held.
    #[optimize(size)]
    pub(crate) fn begin() -> Self {
        let (t0, c0) = (now_ns(), sys::thread_cpu_ns() as u64);
        let threads = world::stop();
        let stopped = now_ns();
        let h = heap();
        h.phases.at = stopped;
        h.phases.ns = [0; 3];
        h.allocators = world::reset_tlabs();
        h.live_bytes += take_young();
        let live = h.live_bytes;
        let young = live.saturating_sub(h.old_bytes);
        concurrent::lock_mark();
        let h = heap();
        finish_sweep(h);
        note_claimed(h);
        Self {
            t0,
            c0,
            stopped,
            threads,
            live,
            young,
            marked: None,
        }
    }

    /// The pause of a `kind` collection ends.
    #[optimize(size)]
    pub(crate) fn end(self, kind: Kind) {
        let marked = self.marked.unwrap_or_else(|| mark().marked);
        let h = heap();
        h.region_room = 0;
        let how = match kind {
            Kind::Minor | Kind::Start => Rebuild::Young,
            Kind::Full | Kind::EvacStart => Rebuild::Full,
            Kind::EvacEnd => Rebuild::Relocated,
            Kind::Finish => Rebuild::Lazy,
        };
        rebuild_claims(h, how);
        // The lists' rebuild grows with the young blocks: part of the pause.
        let (dt, ttsp) = spans(self.t0, self.stopped, now_ns());
        if h.log {
            let us = |ns: u64| ns / 1000;
            let [mk, sw, ev] = h.phases.ns;
            let at = self.t0.saturating_sub(h.phases.epoch);
            let _ = writeln!(
                Stderr,
                "nabi gc: #{} {}: {}.{:03} ms pause, {marked} objects marked, {} -> {} KiB; ttsp {} us, mark {} us, sweep {} us, evac {} us, threads {}, at {}.{:03} ms",
                h.collections,
                kind.label(),
                dt / 1_000_000,
                dt / 1000 % 1000,
                self.live >> 10,
                h.live_bytes >> 10,
                us(ttsp),
                us(mk),
                us(sw),
                us(ev),
                self.threads + 1,
                at / 1_000_000,
                at / 1000 % 1000
            );
        }
        // A thread's CPU clock may step back a little (FreeBSD).
        let cpu = (sys::thread_cpu_ns() as u64).saturating_sub(self.c0);
        h.gc_cpu_ns += cpu;
        h.gc_ns += dt;
        h.max_ns = h.max_ns.max(dt);
        if kind.full() {
            h.full_pauses += 1;
            h.full_ns += dt;
            h.full_max_ns = h.full_max_ns.max(dt);
            h.full_cpu_ns += cpu;
            h.full_cpu_max_ns = h.full_cpu_max_ns.max(cpu);
        }
        record(h, kind, self.t0, dt, ttsp);
        if matches!(kind, Kind::Minor) {
            note_minor(h, self.young, dt - ttsp, h.minor_young_ns);
            h.minor_young_ns = 0;
        }
        // Only now: the marker's lazy sweep appends to the claim lists.
        concurrent::unlock_mark();
        world::resume();
        free_dead_los();
    }
}

/// A pause's length and its time to safepoint, from its start `t0`,
/// the stop of every other mutator and its end. The monotonic clock
/// may step back a little (FreeBSD's kvmclock): a negative span is 0,
/// and the time to safepoint is at most the pause.
pub(crate) fn spans(t0: u64, stopped: u64, end: u64) -> (u64, u64) {
    let dt = end.saturating_sub(t0);
    (dt, stopped.saturating_sub(t0).min(dt))
}

/// Queue the pinned objects and every root. `pin`: their referents must
/// not move (an evacuating collection).
pub(crate) fn mark_roots(pin: bool) {
    // SAFETY: the world is stopped: nobody is inside `pin` / `unpin`.
    // Through the lookup, so a young one's block gets parsed.
    for o in unsafe { &*PINS.table.get() }.objects() {
        push(o as usize, pin);
    }
    // Roots pin their referents: a root word may be an inline `any`
    // payload, and compiled code / runtime calls derive pointers from
    // rooted values (`str` bytes handed to C, element addresses), so an
    // object a frame reaches directly never moves. Except through an
    // exact word of a stack map (`MAP_MOVE`): the compiler proved no
    // pointer derived from it outlives the safepoint, and the code reads
    // the word again after it.
    world::for_each_root_word(|word, exact| match exact {
        Some(at) if pin => push_exact_root(at),
        _ => push(word, pin),
    });
}

/// In a pause: mark from all registered threads' shadow stacks, pinned
/// objects and (minor) the remembered set, sweep, maybe evacuate.
pub(crate) fn mark_sweep(full: bool) {
    build_index();
    debug_assert!(parallel::dry());
    let m = mark();
    (m.full, m.concurrent, m.evacuating, m.len) = (full, false, full, 0);
    (m.marked, m.marked_bytes) = (0, 0);
    m.remembered = 0;
    STRESS.store(heap().stress != 0, Ordering::Relaxed);
    mark_roots(true);
    // Nobody logs while the world is stopped (the barrier has no
    // safepoint): every thread's chunk joins the retired ones.
    world::for_each_wb_log(retire_log);
    let log = LOG_FULL.swap(ptr::null_mut(), Ordering::Acquire);
    if full {
        heap().los_cards_all = false;
    } else {
        check_cards();
        // After a concurrent mark the walk below takes every card, logged
        // or not: no object's cards are scanned from two places.
        mark().cards_all = heap().los_cards_all;
        scan_logs(log);
        scan_dirty_cards();
    }
    // What follows grows with the young objects.
    let (t, old) = (now_ns(), mark().remembered);
    parallel::drain_parallel();
    if full && crate::modules::late() {
        parallel::drain_parallel();
    }
    clear_dead_weak(full);
    lap(Phase::Mark);
    // The markers read the chunks until the drain above ended.
    free_logs(log);
    let swept = now_ns();
    let survived = sweep_blocks(full) + sweep_los(full, false);
    let drained = swept.saturating_sub(t);
    heap().minor_young_ns =
        young_part(drained, mark().remembered - old) + now_ns().saturating_sub(swept);
    lap(Phase::Sweep);
    if mark().evacuating {
        if select_candidates() {
            evacuate();
        }
        lap(Phase::Evac);
        let m = mark();
        m.evacuating = false;
        m.pinned_len = 0;
        m.moving_len = 0;
    }
    let h = heap();
    let live = if full {
        survived
    } else {
        let (m, young) = (mark(), h.live_bytes.saturating_sub(h.old_bytes));
        let work = young_work(m.marked, m.marked_bytes);
        h.survival.note(young, work, old_work(m.remembered));
        h.old_bytes + survived
    };
    h.live_bytes = live;
    h.old_bytes = live;
    h.next_gc = live.saturating_add(young_room(h, live));
    if full {
        h.full_at = live.saturating_mul(2).max(MIN_HEAP);
        set_full_lines_at(h);
        h.stw_next = false;
        // Its evacuation cleared `NOEVAC`: the next concurrent one waits
        // for the next mark.
        h.evac_next = false;
    } else {
        h.minors += 1;
        if core::mem::take(&mut h.building) {
            grown_since_mark(h);
        }
    }
    h.collections += 1;
    if full {
        release_free_blocks();
    }
}

/// The first minor collection after a concurrent mark that found next to
/// no garbage: a heap that is being built, now with what it allocated
/// during the mark. The next full collection is due at twice what the
/// mark found, which may be reached already: it would mark again at once
/// for nothing, and grow again until that mark is done. So first let it
/// grow by half of what is old now. Not where the mark found garbage:
/// there what is promoted replaces what died, and is garbage soon.
fn grown_since_mark(h: &mut Heap) {
    let next = |n: usize| n.saturating_add(n / 2);
    h.full_at = h.full_at.max(next(h.old_bytes));
    h.full_lines_at = h.full_lines_at.max(next(h.old_lines * LINE_SIZE));
}

/// The part of `ns` marking that went to young objects: meanwhile the
/// markers read `old` bytes of the remembered set, which does not shrink
/// with the young generation.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn young_part(ns: u64, old: usize) -> u64 {
    let m = mark();
    let young = young_work(m.marked, m.marked_bytes) as f64;
    (ns as f64 * (young / (young + old_work(old) as f64).max(1.0))) as u64
}

/// Logged objects from which the markers share the remembered set.
const LOGS_MIN: usize = 4096;

/// Minor collection: queue the young referents of the remembered set
/// `log`, a chunk per piece of work when it is long.
fn scan_logs(log: *mut LogChunk) {
    let (mut c, mut words) = (log, 0);
    // SAFETY: retired chunks, linked until `free_logs`.
    unsafe {
        while !c.is_null() {
            words += ((*c).end - c.add(1) as usize) / size_of::<usize>();
            c = (*c).next;
        }
        c = log;
        while !c.is_null() {
            if words < shared(LOGS_MIN, 1) {
                scan_log(&mut Main, c);
            } else {
                split(Item::new(ItemKind::Log, c.cast(), 0, 1));
            }
            c = (*c).next;
        }
    }
}

/// Queue the young referents of the objects logged in the chunk `c`. They
/// are old and all survive, so they are unlogged again at once: nothing
/// reads `UNLOGGED` before the world runs. A LOS object: its dirty cards
/// only.
pub(crate) fn scan_log(out: &mut impl Out, c: *mut LogChunk) {
    for_each_in_chunk(c, |o| {
        // SAFETY: logged objects are live.
        let flags = unsafe { &(*header(o)).gc_flags };
        if flags.load(Ordering::Relaxed) & FLAG_LARGE == 0 {
            out.remembered(obj_size(o));
            scan_children(out, o);
        } else if !view().cards_all {
            scan_cards(out, o);
        }
        flags.fetch_or(FLAG_UNLOGGED, Ordering::Relaxed);
    });
}

/// Minor collection, after a concurrent mark: queue the referents in
/// the dirty cards of every carded (old LOS) object, cleaning the cards
/// (every survivor of this collection is old, so no old -> young
/// reference outlives it). Otherwise the logged ones are all there is:
/// an old LOS object is `UNLOGGED` too, so the first store into it
/// since the last minor collection logs it before dirtying a card.
pub(crate) fn scan_dirty_cards() {
    let h = heap();
    if !core::mem::take(&mut h.los_cards_all) {
        return;
    }
    // SAFETY: walks the LOS list.
    unsafe {
        let mut o = h.los;
        while !o.is_null() {
            scan_cards(&mut Main, o);
            o = (*prefix(o)).next;
        }
    }
}

/// `NABIR_GC_STRESS` or a debug runtime: before a minor collection
/// scans the cards, check that every carded object with a dirty card was
/// logged (or that all are walked).
fn check_cards() {
    let h = heap();
    if (h.stress == 0 && !cfg!(debug_assertions)) || h.los_cards_all {
        return;
    }
    // SAFETY: walks the LOS list; each card table covers its object.
    unsafe {
        let mut o = h.los;
        while !o.is_null() {
            let p = prefix(o);
            let f = (*header(o)).gc_flags.load(Ordering::Relaxed);
            if f & (FLAG_CARDED | FLAG_UNLOGGED) == FLAG_CARDED | FLAG_UNLOGGED
                && core::slice::from_raw_parts((*p).cards, (*p).size.div_ceil(CARD_SIZE))
                    .iter()
                    .any(|&c| c != 0)
            {
                nabir_common::fatal(b"fatal error: a dirty card on an unlogged large object");
            }
            o = (*p).next;
        }
    }
}

/// Cards one marker looks through at a time.
pub(crate) const CARD_STEP: usize = 64;
/// Objects a marker queues from one object's cards before it leaves the
/// rest of them to the others.
const CARDS_QUEUED: usize = 16384;

/// Queue the referents in the dirty cards of the LOS object `o`, if
/// carded, and clean them. Once they turn out to be many, the markers
/// share what is left.
fn scan_cards(out: &mut impl Out, o: *mut u8) {
    // SAFETY: a live LOS object; its prefix's card table covers it.
    let n = unsafe {
        if (*header(o)).gc_flags.load(Ordering::Relaxed) & FLAG_CARDED == 0 {
            return;
        }
        (*prefix(o)).size.div_ceil(CARD_SIZE)
    };
    let enough = out.queued() + shared(CARDS_QUEUED, 8);
    let step = shared(CARD_STEP, 8);
    let mut c = 0;
    while c < n {
        let end = (c + step).min(n);
        scan_card_range(out, o, c, end);
        c = end;
        if c < n && out.queued() >= enough {
            split(Item::new(ItemKind::Cards, o, c * CARD_SIZE, n * CARD_SIZE));
            return;
        }
    }
}

/// [`scan_cards`] of the cards `c..n`, which this marker alone touches:
/// an old LOS object is logged once between two minor collections, and
/// pieces of its cards do not overlap. A word lies in one card, so an
/// element across two pieces is not queued twice.
pub(crate) fn scan_card_range(out: &mut impl Out, o: *mut u8, mut c: usize, n: usize) {
    // SAFETY: a carded LOS object; its prefix's card table covers it.
    unsafe {
        let cards = (*prefix(o)).cards;
        while c < n {
            // Clean runs a word at a time.
            if c.is_multiple_of(8) && c + 8 <= n && cards.add(c).cast::<u64>().read_unaligned() == 0
            {
                c += 8;
                continue;
            }
            if *cards.add(c) == 0 {
                c += 1;
                continue;
            }
            // A run of dirty cards at once.
            let from = c;
            while c < n && *cards.add(c) != 0 {
                *cards.add(c) = 0;
                c += 1;
            }
            out.remembered((c - from) * CARD_SIZE);
            scan_range(out, o, from * CARD_SIZE, c * CARD_SIZE);
        }
    }
}

/// After marking: whether `obj` lives on (it was marked); a survivor's
/// mark is cleared and it becomes old (`STICKY | UNLOGGED`, and
/// `CARDED` too for a LOS object).
pub(crate) fn survives(obj: *mut u8) -> bool {
    // SAFETY: `obj` is an object header; the world is stopped, or the
    // lazy sweep owns its block (mutators may pin it or log it meanwhile:
    // one atomic update keeps their bits).
    let flags = unsafe { &(*header(obj)).gc_flags };
    let large = flags.load(Ordering::Relaxed) & FLAG_LARGE != 0;
    flags
        .try_update(Ordering::Relaxed, Ordering::Relaxed, |f| {
            if f & FLAG_MARK == 0 {
                return None;
            }
            let f = f & !(FLAG_MARK
                | FLAG_STICKY
                | FLAG_UNLOGGED
                | FLAG_CARDED
                | FLAG_SATB
                | FLAG_SCANNED);
            Some(if large {
                f | FLAG_STICKY | FLAG_UNLOGGED | FLAG_CARDED
            } else {
                f | FLAG_STICKY | FLAG_UNLOGGED
            })
        })
        .is_ok()
}
