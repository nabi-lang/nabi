//! Heap profiles: every live object with its type and references, the
//! roots, and sampled allocation sites, as `nabi inspect` reads them.
//!
//! `NABIR_HEAP_PROFILE=<file>` ([`read_env`]) samples an allocation
//! about every [`SAMPLE`] bytes and writes the heap whenever it has
//! grown by a fifth over the last one written, so the file holds it near
//! its largest. [`take`] writes the heap now (`bare::gc::heap_profile`).
//! Off, nothing here runs: the hooks sit behind `CLAIMS.stress` and in
//! slow paths.
//!
//! The format ([`MAGIC`], then records, each a tag byte and ULEB128
//! numbers; a string is its length and bytes):
//!
//! - `H` sampled (0 | 1), milliseconds since the collector started
//! - `T` type id, element size (0: not a buffer), text (`TABLE_NAMED`): a
//!   type of `--heap-profile` code
//! - `C` function: a call in progress on the thread that wrote this,
//!   innermost first
//! - `R` kind ([`ROOT_LOCAL`] ..), object, thread (0: that one), number of
//!   the call it is a local of (from 1; 0: unknown), name
//! - `O` object, type id, size, n, then n times offset, object
//! - `A` object, bytes it stands for, n, then n return addresses
//! - `F` return address, function, path, line
//! - `E` the end

#[allow(clippy::wildcard_imports)]
use crate::*;
#[cfg(not(any(test, target_os = "none", all(nabi_solo, target_env = "p1"))))]
use nabir_common::env_knob;
use nabir_common::gc_abi::TABLE_NAMED;
use world::Source;

/// The first bytes; the last one is the version.
pub const MAGIC: &[u8; 9] = b"NABIHEAP\x01";

/// A local variable.
const ROOT_LOCAL: u64 = 0;
/// A static; the name is its path, if known.
const ROOT_STATIC: u64 = 1;
/// A pin (`gc::pin`).
const ROOT_PIN: u64 = 2;
/// What a thread starts with.
const ROOT_THREAD: u64 = 3;

/// Bytes allocated between two samples, at least.
const SAMPLE: u64 = 16 << 10;
/// Bytes allocated between two looks at the live heap, at least: a
/// quarter of all allocated so far, within these. A small heap comes and
/// goes in less than the upper one; the lower one all the time would be a
/// collection per few objects.
const STEP: (u64, u64) = (1 << 10, 64 << 10);
/// Return addresses a sample keeps.
pub const DEPTH: usize = 32;
/// Calls a profile names; a recursion deeper than this hides its callers.
const CALLS: usize = 1024;

/// The calls [`roots`] looks at, too many for a stack (world lock).
static STACK: Global<[Call; CALLS]> = Global(UnsafeCell::new([Call { pc: 0, top: 0 }; CALLS]));

/// One compiled function in progress.
#[derive(Clone, Copy)]
pub struct Call {
    /// The return address into it.
    pub pc: usize,
    /// The end of its frame: its locals lie below, its callees' too.
    pub top: usize,
}

/// What the runtime above the collector does for a profile.
pub struct Host {
    /// This thread's calls, innermost first; how many. 0 where the
    /// stack cannot be walked.
    pub calls: fn(&mut [Call]) -> usize,
    pub place: fn(usize) -> Place,
    /// Write the file `NABIR_HEAP_PROFILE` names, if it names one.
    pub save: fn(&mut Fill<'_>),
}

/// Where a return address is; empty or 0 what is unknown.
#[derive(Clone, Copy, Default)]
pub struct Place {
    /// The function.
    pub name: &'static [u8],
    pub path: &'static [u8],
    pub line: u32,
}

/// Takes the profile's bytes in order.
pub type Put<'a> = dyn FnMut(&[u8]) + 'a;

/// Writes a profile into what it is given.
pub type Fill<'a> = dyn FnMut(&mut Put<'_>) + 'a;

/// One sampled object.
struct Sample {
    obj: usize,
    weight: u64,
    n: usize,
    pcs: [usize; DEPTH],
}

struct State {
    host: Option<&'static Host>,
    /// [`allocated`] at the last sample, and at the last look.
    sampled: u64,
    looked: u64,
    step: u64,
    /// Live bytes of the last profile written.
    best: usize,
    samples: *mut Sample,
    len: usize,
    cap: usize,
}

static STATE: Global<State> = Global(UnsafeCell::new(State {
    host: None,
    sampled: 0,
    looked: 0,
    step: 0,
    best: 0,
    samples: ptr::null_mut(),
    len: 0,
    cap: 0,
}));

/// `NABIR_HEAP_PROFILE` is set.
static ON: AtomicBool = AtomicBool::new(false);

/// The names of static roots (`name_roots`), newest first.
struct Named {
    next: *mut Self,
    list: *const [*const u8; 2],
    n: usize,
}

static NAMED: AtomicPtr<Named> = AtomicPtr::new(ptr::null_mut());

fn state() -> &'static mut State {
    // SAFETY: callers hold the world lock; nobody keeps the reference
    // across another `state()` call.
    unsafe { &mut *STATE.0.get() }
}

/// Constant where nothing sets the variable (a browser's module, a
/// board): the hooks are not in those programs.
pub(crate) fn on() -> bool {
    const ENV: bool = !cfg!(any(target_os = "none", all(nabi_solo, target_env = "p1")));
    ENV && ON.load(Ordering::Relaxed)
}

/// Read `NABIR_HEAP_PROFILE`: a file (the runtime above opens it).
#[cold]
#[allow(clippy::missing_const_for_fn)] // empty without an environment
pub(crate) fn read_env() {
    // The runtime above the collector: its unit tests have none.
    #[cfg(not(any(test, target_os = "none", all(nabi_solo, target_env = "p1"))))]
    if env_knob(c"NABIR_HEAP_PROFILE", "a file", |_| Some(())).is_some() {
        unsafe extern "C" {
            safe fn nabi_heap_profile_start();
        }
        nabi_heap_profile_start();
    }
}

/// Profile from here on, with `host`; with the world lock held.
pub fn start(host: &'static Host) {
    state().host = Some(host);
    ON.store(true, Ordering::Relaxed);
}

/// The names of `n` static root words: pairs of a word's address and a
/// NUL-terminated name, both there for good.
pub fn name_roots(list: *const [*const u8; 2], n: usize) {
    // SAFETY: plain allocation, written before it is published.
    unsafe {
        let p = libc::malloc(size_of::<Named>()).cast::<Named>();
        if p.is_null() {
            nabir_common::oom();
        }
        let mut next = NAMED.load(Ordering::Relaxed);
        loop {
            p.write(Named { next, list, n });
            match NAMED.compare_exchange_weak(next, p, Ordering::Release, Ordering::Relaxed) {
                Ok(_) => return,
                Err(now) => next = now,
            }
        }
    }
}

/// Whether the next object should be sampled: it is then allocated on
/// its own, as a LOS object, which never moves.
pub(crate) fn due() -> bool {
    on() && {
        // SAFETY: a racy read of a counter: a sample more or less.
        let last = unsafe { ptr::read_volatile(&raw const (*STATE.0.get()).sampled) };
        allocated().wrapping_sub(last) >= SAMPLE
    }
}

/// With the world lock held: `obj`, just made, is a sample if one is due.
#[cold]
#[inline(never)]
#[optimize(size)]
pub(crate) fn note(obj: *mut u8) {
    if !due() {
        return;
    }
    let s = state();
    let Some(host) = s.host else {
        return;
    };
    if s.len == s.cap {
        let cap = (s.cap * 2).max(64);
        // SAFETY: realloc of our own list (or null).
        let p = unsafe { libc::realloc(s.samples.cast(), cap * size_of::<Sample>()) };
        if p.is_null() {
            return;
        }
        (s.samples, s.cap) = (p.cast(), cap);
    }
    let mut calls = [Call { pc: 0, top: 0 }; DEPTH];
    let n = (host.calls)(&mut calls);
    let now = allocated();
    let sample = Sample {
        obj: obj as usize,
        weight: now.wrapping_sub(s.sampled),
        n,
        pcs: calls.map(|c| c.pc),
    };
    s.sampled = now;
    // SAFETY: `len < cap`.
    unsafe { s.samples.add(s.len).write(sample) };
    s.len += 1;
}

/// After a mark, before its sweep: forget the samples it frees.
#[cold]
#[inline(never)]
#[optimize(size)]
pub(crate) fn drop_dead(full: bool) {
    let s = state();
    let mut kept = 0;
    for i in 0..s.len {
        // SAFETY: `len` samples; one this mark did not look at (made
        // meanwhile) is not found and stays.
        unsafe {
            let e = s.samples.add(i);
            if let Some(o) = object_in::<false>((*e).obj, false, true) {
                let f = (*header(o)).gc_flags.load(Ordering::Relaxed);
                if f & FLAG_MARK == 0 && (full || f & FLAG_STICKY == 0) {
                    continue;
                }
            }
            if kept != i {
                ptr::copy_nonoverlapping(e, s.samples.add(kept), 1);
            }
            kept += 1;
        }
    }
    s.len = kept;
}

/// With the world lock held, before an allocation: after every
/// [`State::step`] bytes, write the heap if it outgrew the last profile.
#[cold]
#[inline(never)]
#[optimize(size)]
pub(crate) fn look() {
    let s = state();
    let now = allocated();
    let least = (s.looked / 4).clamp(STEP.0, STEP.1);
    if now.wrapping_sub(s.looked) < s.step.max(least) || heap().no_collect > 0 {
        return;
    }
    s.looked = now;
    paused(save_larger);
    let live = heap().old_bytes as u64;
    state().step = live / 4;
}

/// In a full pause: write the file if the heap grew by a fifth.
#[optimize(size)]
fn save_larger() {
    let live = heap().live_bytes;
    let s = state();
    if live >= s.best + s.best / 5 && live != 0 {
        s.best = live;
        save();
    }
}

/// In a full pause: write the file.
#[optimize(size)]
fn save() {
    if let Some(host) = state().host {
        (host.save)(&mut |put| write(Some(host), put));
    }
}

/// At exit: a program that never had anything alive at a [`look`] still
/// writes a profile, of what is left.
pub fn finish() {
    world::lock_at_exit();
    if state().best == 0 {
        configure(heap());
        paused(save);
    }
    world::unlock();
}

/// The heap as it is now, into `put`.
pub fn take(host: &'static Host, put: &mut Put<'_>) {
    world::lock();
    configure(heap());
    paused(|| write(Some(host), put));
    world::unlock();
}

/// With the world lock held: a full collection, `f` before its pause
/// ends, when the heap is its survivors.
#[optimize(size)]
fn paused(f: impl FnOnce()) {
    if heap().marking {
        concurrent::finish(false);
    }
    if relocate::ACTIVE.load(Ordering::Relaxed) {
        relocate::finish();
    }
    adopt_sweep(heap());
    let p = Pause::begin();
    mark_sweep(true);
    f();
    p.end(Kind::Full);
}

/// Buffers records on their way to `put`.
struct Out<'a, 'b> {
    buf: [u8; 4096],
    n: usize,
    put: &'a mut Put<'b>,
}

impl Out<'_, '_> {
    fn bytes(&mut self, b: &[u8]) {
        if self.n + b.len() > self.buf.len() {
            self.flush();
            if b.len() > self.buf.len() {
                (self.put)(b);
                return;
            }
        }
        self.buf[self.n..self.n + b.len()].copy_from_slice(b);
        self.n += b.len();
    }

    fn flush(&mut self) {
        (self.put)(&self.buf[..self.n]);
        self.n = 0;
    }

    fn num(&mut self, mut v: u64) {
        let mut b = [0u8; 10];
        let mut n = 0;
        loop {
            b[n] = v as u8 & 0x7f | u8::from(v > 0x7f) << 7;
            v >>= 7;
            n += 1;
            if v == 0 {
                break;
            }
        }
        self.bytes(&b[..n]);
    }

    fn rec(&mut self, tag: u8, nums: &[u64]) {
        self.bytes(&[tag]);
        for &v in nums {
            self.num(v);
        }
    }

    fn text(&mut self, s: &[u8]) {
        self.num(s.len() as u64);
        self.bytes(s);
    }
}

/// The object an interior or exact word reaches.
fn referent(word: usize, exact: bool) -> Option<u64> {
    if word == 0 {
        return None;
    }
    object_in::<false>(word, false, exact).map(|o| o as u64)
}

/// In a full pause, swept: the profile, into `put`.
#[optimize(size)]
fn write(host: Option<&Host>, put: &mut Put<'_>) {
    // Survivors may have moved into blocks the mark did not know.
    build_index();
    let mut out = Out {
        buf: [0; 4096],
        n: 0,
        put,
    };
    out.bytes(MAGIC);
    let ms = now_ns().saturating_sub(heap().phases.epoch) / 1_000_000;
    out.rec(b'H', &[u64::from(on()), ms]);
    types(&mut out);
    roots(host, &mut out);
    objects(&mut out);
    samples(host, &mut out);
    out.bytes(b"E");
    out.flush();
}

/// The text after the `ScanTable` at `t`, if it is named.
#[optimize(size)]
fn name_of(t: *const u8) -> Option<&'static [u8]> {
    /// The word after `n` entries at word `at` and their descriptors.
    fn end(word: &dyn Fn(usize) -> u32, at: usize, n: usize) -> usize {
        let mut e = at + 2 * n;
        for i in 0..n {
            let kind = word(at + 2 * i + 1);
            if kind & KIND_MASK == SUM_PAYLOAD {
                let desc = (kind >> SUM_DESC_SHIFT) as usize;
                let vs = word(desc) as usize;
                e = e.max(desc + 1 + 3 * vs);
                for v in 0..vs {
                    let head = desc + 1 + 3 * v;
                    let (n, at) = (word(head + 1) as usize, word(head + 2) as usize);
                    e = e.max(end(word, at, n));
                }
            }
        }
        e
    }
    // SAFETY: a registered `ScanTable`, whole with its name.
    unsafe {
        let word = |i: usize| t.add(4 * i).cast::<u32>().read_unaligned();
        let head = word(1);
        if head & TABLE_NAMED == 0 {
            return None;
        }
        let at = end(&word, 2, (head >> 16) as usize);
        Some(core::slice::from_raw_parts(
            t.add(4 * at + 4),
            word(at) as usize,
        ))
    }
}

#[optimize(size)]
fn types(out: &mut Out<'_, '_>) {
    let t = TABLES.load(Ordering::Acquire);
    // SAFETY: null, or `[len, tables..]`.
    let n = if t.is_null() { 0 } else { unsafe { *t } };
    for id in (USER_TYPE_BASE..).take(n) {
        let t = scan_table(id);
        if let Some(text) = (!t.is_null()).then(|| name_of(t)).flatten() {
            // SAFETY: a registered `ScanTable`'s header.
            let [size, head] = unsafe { t.cast::<[u32; 2]>().read_unaligned() };
            let stride = if head as u16 & TABLE_ARRAY == 0 {
                0
            } else {
                size
            };
            out.rec(b'T', &[u64::from(id), u64::from(stride)]);
            out.text(text);
        }
    }
}

/// The name of the static root word at `at` (empty: none).
#[optimize(size)]
fn static_name(at: usize) -> &'static [u8] {
    let mut p = NAMED.load(Ordering::Acquire).cast_const();
    // SAFETY: lists live for good, each with `n` entries.
    unsafe {
        while let Some(l) = p.as_ref() {
            for e in core::slice::from_raw_parts(l.list, l.n) {
                if e[0] as usize == at {
                    return core::ffi::CStr::from_ptr(e[1].cast()).to_bytes();
                }
            }
            p = l.next;
        }
    }
    b""
}

#[optimize(size)]
fn roots(host: Option<&Host>, out: &mut Out<'_, '_>) {
    // SAFETY: with the world lock held, and nobody keeps it.
    let calls = unsafe { &mut *STACK.0.get() };
    let n = host.map_or(0, |h| (h.calls)(calls));
    let calls = &calls[..n];
    for c in calls {
        out.rec(b'C', &[]);
        out.text(host.map_or(b"", |h| (h.place)(c.pc).name));
    }
    world::roots(|word, _, from| {
        let Some(o) = referent(word, true) else {
            return;
        };
        let (kind, thread, call, name) = match from {
            // Each frame is below its function's top and above the callee's.
            Source::Frame(0, at) => {
                let i = calls.iter().position(|c| at < c.top);
                (ROOT_LOCAL, 0, i.map_or(0, |i| i as u64 + 1), &b""[..])
            }
            Source::Frame(t, _) => (ROOT_LOCAL, u64::from(t), 0, &b""[..]),
            Source::Static(at) => (ROOT_STATIC, 0, 0, static_name(at as usize)),
            Source::Thread(t) => (ROOT_THREAD, u64::from(t), 0, &b""[..]),
        };
        out.rec(b'R', &[kind, o, thread, call]);
        out.text(name);
    });
    // SAFETY: the world is stopped: nobody is inside `pin` / `unpin`.
    for o in unsafe { &*PINS.table.get() }.objects() {
        out.rec(b'R', &[ROOT_PIN, o as u64, 0, 0]);
        out.text(b"");
    }
}

#[optimize(size)]
fn objects(out: &mut Out<'_, '_>) {
    let (blocks, base, meta) = {
        let h = heap();
        (h.nblocks, h.base, h.meta)
    };
    for b in 0..blocks {
        // SAFETY: `b < nblocks`; a raw pointer, as `line` reads through an
        // atomic, which a shared reference does not allow.
        let (m, used, lines, starts) = unsafe {
            let m = meta.add(b);
            (m, (*m).used, &(*m).lines, &(*m).starts)
        };
        if used {
            for_each_start(lines, starts, true, |off| {
                if line(m, off / LINE_SIZE) == LIVE {
                    object((base + b * BLOCK_SIZE + off) as *mut u8, out);
                }
            });
        }
    }
    let mut o = heap().los;
    while !o.is_null() {
        object(o, out);
        // SAFETY: walks the LOS list.
        o = unsafe { (*prefix(o)).next };
    }
}

#[optimize(size)]
fn object(o: *mut u8, out: &mut Out<'_, '_>) {
    let refs = |f: &mut dyn FnMut(usize, u64)| {
        for_each_ref(o, 0, usize::MAX, |off, kind| {
            if kind != WEAK_REF {
                // SAFETY: a word of the live `o`.
                let w = load_word(unsafe { o.add(off) });
                if let Some(to) = referent(w, kind == AMBIGUOUS) {
                    f(off, to);
                }
            }
        });
    };
    let mut n = 0;
    refs(&mut |_, _| n += 1);
    // SAFETY: a live object's header.
    let type_id = unsafe { (*header(o)).type_id };
    out.rec(b'O', &[o as u64, u64::from(type_id), obj_size(o) as u64, n]);
    refs(&mut |off, to| {
        out.num(off as u64);
        out.num(to);
    });
}

#[optimize(size)]
fn samples(host: Option<&Host>, out: &mut Out<'_, '_>) {
    let s = state();
    if s.len == 0 {
        return;
    }
    // SAFETY: `len` samples.
    let samples = unsafe { core::slice::from_raw_parts(s.samples, s.len) };
    // Return addresses named lately: most samples share theirs.
    let mut named = [0usize; 256];
    for e in samples {
        let pcs = &e.pcs[..e.n];
        for &pc in pcs {
            let slot = &mut named[(pc >> 2) % 256];
            if *slot != pc
                && let Some(h) = host
            {
                *slot = pc;
                let p = (h.place)(pc);
                out.rec(b'F', &[pc as u64]);
                out.text(p.name);
                out.text(p.path);
                out.num(u64::from(p.line));
            }
        }
        out.rec(b'A', &[e.obj as u64, e.weight, pcs.len() as u64]);
        for &pc in pcs {
            out.num(pc as u64);
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A `ScanTable` of a sum in a struct with its name: the name is
    /// after the sum's descriptor and entries.
    #[test]
    fn a_name_follows_its_table() {
        let named = 1 | TABLE_NAMED;
        let name = u32::from_ne_bytes(*b"Node");
        let plain = [32, named | (1 << 16), 16, STRONG_REF, 4, name];
        let table = |t: &[u32]| name_of(t.as_ptr().cast());
        assert_eq!(table(&plain), Some(&b"Node"[..]));
        let desc = (4 << SUM_DESC_SHIFT) | SUM_PAYLOAD;
        let sum = [
            48,
            named | (1 << 16),
            16,
            desc,
            // Two variants of one entry each.
            2,
            1,
            1,
            11,
            2,
            1,
            13,
            8,
            STRONG_REF,
            16,
            STRONG_REF,
            4,
            name,
        ];
        assert_eq!(table(&sum), Some(&b"Node"[..]));
        assert_eq!(table(&[24, 1]), None);
    }

    /// Part of the collector's one test (it runs alone): two objects,
    /// one held by the other, one by a pin, and garbage.
    #[allow(clippy::cast_ptr_alignment)] // GC objects are 8-aligned
    pub(crate) fn a_profile_lists_the_live_heap() {
        static HOST: Host = Host {
            calls: |_| 0,
            place: |_| Place::default(),
            save: |_| {},
        };
        static T: [u32; 7] = [
            32,
            1 | TABLE_NAMED | (1 << 16),
            16,
            STRONG_REF,
            4,
            u32::from_ne_bytes(*b"Pair"),
            0,
        ];
        let ty = USER_TYPE_BASE + 40;
        register_type(ty, T.as_ptr().cast());
        let a = alloc(32, 8, ty);
        // SAFETY: a live object.
        unsafe { pin(a) };
        let b = alloc(24, 8, USER_TYPE_BASE + 1);
        // SAFETY: `a` is pinned and has a word at 16.
        unsafe {
            write_barrier(a, a.add(16));
            a.add(16).cast::<usize>().write(b as usize);
        }
        let dead = alloc(24, 8, USER_TYPE_BASE + 1) as usize;
        let mut out = std::vec::Vec::new();
        take(&HOST, &mut |x: &[u8]| out.extend_from_slice(x));
        // SAFETY: `a` is alive.
        let b = unsafe { a.add(16).cast::<usize>().read() };
        let has = |tag: u8, nums: &[usize]| {
            let mut want = std::vec![tag];
            for &n in nums {
                let mut n = n;
                while n > 0x7f {
                    want.push(n as u8 | 0x80);
                    n >>= 7;
                }
                want.push(n as u8);
            }
            out.windows(want.len()).any(|w| w == want)
        };
        assert!(out.starts_with(MAGIC) && out.ends_with(b"E"));
        assert!(has(b'O', &[a as usize, ty as usize, 32, 1, 16, b]));
        assert!(has(b'O', &[b, USER_TYPE_BASE as usize + 1, 24, 0]));
        assert!(has(b'R', &[ROOT_PIN as usize, a as usize, 0, 0]));
        assert!(!has(b'O', &[dead]));
        assert!(out.windows(5).any(|w| w == b"\x04Pair"));
        // SAFETY: pinned above.
        unsafe { unpin(a) };
        collect();
    }
}
