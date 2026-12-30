# Concurrent evacuation

How the collector moves survivors out of fragmented blocks while mutators run
(`runtime/nabir_gc/src/relocate.rs`), and the barrier compiled code pays for it
(`-C gc-load-barrier`, `compiler/nabic_codegen_native/src/lower/gc.rs`).

Before this, evacuation ran only inside a stop-the-world full collection
(`evacuate.rs`): after a concurrent mark found the heap fragmented, the next
collection was a full STW one, whose pause grew with the live heap. Concurrent
marking (and its parallel workers) took the mark out of the pause; this takes
the copy and the reference fixing out of it too.
What is left, minor collections, is in [gc-pauses.md](gc-pauses.md).

## The barrier

Three ways to let a mutator run while objects move were weighed.

|                                           | Brooks pointer                                   | read barrier in chosen operations | loaded-value barrier (chosen)                                 |
| ----------------------------------------- | ------------------------------------------------ | --------------------------------- | ------------------------------------------------------------- |
| object layout                             | one more header word, every object               | unchanged                         | unchanged                                                     |
| cost when idle                            | an indirection on every access, reads and writes | a test in the chosen operations   | a TLS byte test after each heap reference load                |
| raw pointers (`bare::ptr`, `str::as_ptr`) | point at either copy: the write may be lost      | as Brooks                         | the object they come from is rooted or pinned and never moves |
| FFI                                       | C sees a copy that may go stale                  | as Brooks                         | as raw pointers                                               |
| interior references                       | need the forwarding word of their object         | as Brooks                         | healed by offset (`to + (v - o)`)                             |
| SATB write barrier                        | must store into the to-space copy                | as Brooks                         | unchanged: stores only ever see addresses that stay           |

A Brooks pointer makes every object a word larger and every access an
indirection, and interior and raw pointers would still see the old copy. A read
barrier in some operations only (field reads of known types) misses reference
loads the operation set does not list: buffer elements, `any` payloads, sum
variants, atomics. The loaded-value barrier checks the reference itself, at the
one place every reference enters a mutator: its load from the heap. After it, a
mutator holds only addresses that no longer move, so stores, the SATB barrier,
the remembered set, raw pointers and FFI all stay as they are.

Fast path (one per load of a value with movable references, any number of
words):

```
ldrb  w9, [tls, #evac_flag]     ; nabi_tls_evac_flag
cbnz  w9, slow                  ; cold, out of line
```

Slow path, per movable word of the loaded value: `v = nabi_gc_lvb(&slot, v)`.
`any` slots call it only when their tag says boxed, sum values only for the
words of the variant their tag selects; a union payload loaded away from its
tag, for the words every variant either holds as a reference or ends before. Ambiguous words get none: what they
reach never moves (below). Atomic updates of a reference word heal the word
first, so a compare sees the address that stays.

The flag is a byte in the thread's TLS block (`tls::EVAC_FLAG`), set for every
attached thread at the start pause and cleared at the end pause, so the fast
path costs a load and a predicted branch, without an atomic.

Gating: code built without `-C gc-load-barrier` emits no barrier. Each module's
`register_types` calls `nabi_gc_module_barrier(0 | 1)`; the runtime evacuates
concurrently only if every module registered says 1 (and not on targets
without threads, `nabi_solo` and `nabi_flat`, nor under
`NABIR_GC_CONCURRENT_EVAC=off`). Otherwise evacuation stays where it was: in a
STW full collection.

## Protocol

Steps of one evacuation, between two pauses:

1. **Start** (`start`, a pause). The minor collection after a concurrent
   mark's lazy sweep found the heap fragmented (`evac_next`, where
   `stw_next` used to be set) also:
   - picks the candidates as STW evacuation does (`select_candidates`);
   - reserves room for their copies: whole unused blocks (new ones if
     needed), flagged `to` and kept out of the claim lists (as are the
     candidates);
   - marks `NOEVAC` every candidate object a root word reaches, and every
     pinned one;
   - drops the candidate blocks a mark held (below);
   - sets `ACTIVE`, every thread's TLS flag, and wakes the marker thread.
2. **Copy** (marker thread plus the parallel workers, one candidate block per
   job). `forward(o)` for every survivor: claim it by CAS of `COPYING`
   (header bit 5, freed by the immortal bit), copy payload and header, store
   the new address in the old copy's `gc_word`, then set `FORWARDED` with
   release ordering. A thread that finds `COPYING` waits for `FORWARDED`. A
   mutator's barrier calls the same `forward`, so whoever touches an object
   first copies it. No room left: the object gets `NOEVAC` and stays. Copies
   are bump-allocated lock-free from the reserved blocks. Under
   `NABIR_GC_STRESS` the old payload is filled with `0xdb` as soon as the
   copy is published, so a read through a stale address shows at once.
3. **Fix** (same threads, one block per job, plus one job for the LOS list as
   it was at the start). Every object with a start bit outside the
   candidates, the copies and the candidates' objects that stayed has each
   precise or weak reference word into a candidate healed by CAS from the old
   value, so a racing store wins.
4. **End** (`finish`, a pause, started by the marker thread when it is done,
   or by any collection that comes first). Finishes what the marker did not,
   then heals what the fix pass could not see, on the parallel workers:
   - the objects stored into since the start (the remembered set, kept for
     the next minor collection) and the dirty cards of carded LOS objects;
   - the objects allocated since the start: young LOS objects and the
     `TAKEN` lines of the young blocks, parsed;
   - recomputes the candidates' lines from what stayed (one job per
     candidate), clears `NOEVAC`, frees the old copies, and clears `ACTIVE`
     and the flags.

A pause that comes during an evacuation (a minor or full collection, a module
without the barrier being loaded) ends it first, so marking, sweeping and the
next evacuation never see one half done.

### Invariants

- **No mutator holds an old copy.** The start pause marks every object a root
  reaches `NOEVAC`; after it, a mutator gets references only by loading them
  from the heap, through the barrier, which returns the new address. Under
  `NABIR_GC_STRESS` old copies are poisoned when published, so a stale read
  crashes. (Roots are not checked at the end: stack words are conservative,
  and the inactive words of a sum value copied whole may hold dead bits that
  name an old copy.)
- **Nothing writes an old copy after it is copied.** Writes go through
  references a mutator holds, so they go to the copy. Runtime code that
  copies reference words without a barrier (`memcpy` of an element range)
  stores stale words only into objects that are healed at the end: old ones
  are logged by the write barrier, young ones are parsed.
- **What may not move, stays.** Roots (compiled code and runtime calls derive
  raw pointers from rooted values), `PINNED` and `NOMOVE` objects (FFI,
  `str::as_ptr`, `bare::ptr`), and every object an ambiguous word reaches. The
  last are found by the marks, not at the start: every mark that scans an
  ambiguous word (`SCAN_WORDS` objects such as coroutine frames, deques,
  transfer buffers) sets `NOEVAC` on its target, old targets of a minor mark
  included (`relocate::hold`). An ambiguous word that hits a line with no
  object start found (a `BLACK` line marked as a whole) holds its whole
  block (`BlockMeta.held`), which the start pause drops from the
  candidates. A concurrent evacuation always follows a full concurrent mark
  with no full collection between, so every ambiguous word of the heap was
  seen. At most one evacuation per mark (`Heap::evac_cycle`): the end of one
  clears `NOEVAC` on what stayed in its candidates, so a second one before
  the next mark would move what an old memo table still names (two lazy
  sweeps adopted back to back used to set `evac_next` twice).
- **Copies are complete before they are published.** The payload and header
  are written before the release of `FORWARDED`; readers acquire it.
- **Every survivor is decided before the fix pass.** The copy jobs return
  only once every survivor of their block is `FORWARDED` or stays, so fix
  never meets a copy in progress, and a mutator's barrier during fix never
  makes a new copy.

### Termination

The copy pass visits each candidate block once; the fix pass each block below
the count at the start, and the old LOS list, once. Mutators add no work:
objects allocated meanwhile are young and healed at the end pause, which is
bounded by the remembered set, the dirty cards and the young objects. The
marker yields to a pause (`stop`: a collection or a finish is waiting) between
jobs; the pause then does the rest itself.

### Interaction with concurrent marking

Marking and evacuation never overlap: an evacuation starts only after a
concurrent mark's lazy sweep was adopted, and both run on the marker thread
under the mark lock. The SATB write barrier is unchanged: stores see only new
addresses. Start bits are the only object index the copy and fix jobs read;
the start pause runs after the sweep that rewrote them, and copies set their
own start bits in `to` blocks.

### Pinned, FFI and raw-pointer objects

`PINNED` (`bare::gc::pin`, FFI handles) and `NOMOVE` objects are skipped by
`forward` and stay. Objects pinned at the start pause get `NOEVAC` there, so
they stay after an unpin too. A pin taken while an evacuation runs is a CAS
loop on the header: it waits while the object is `COPYING`, then sets `PINNED`
and `NOEVAC` together, so `forward` never copies an object once it is pinned
(and a mutator only ever pins the address that stays). Raw pointers
(`bare::ptr`, `str::as_ptr`) and pointers handed to C point into objects a
root reaches or that are pinned, so they stay valid: the same rule STW
evacuation already relies on.

## Results

Hetzner CAX11 (aarch64 Neoverse N1, 2 cores, otherwise idle), `-O2`, best of
5. `main` is the base commit; `off` this branch without the barrier; `on` with
`-C gc-load-barrier`. `perf` is not available on the box, so user CPU time
stands in for instructions retired.

| benchmark     | user s main | off   | on    | on vs main | `.text` main | on     |
| ------------- | ----------- | ----- | ----- | ---------- | ------------ | ------ |
| binarytrees   | 1.816       | 1.806 | 1.803 | -0.7%      | 109856       | 130848 |
| gcfragment    | 0.717       | 0.684 | 0.676 | -5.7%      | 121776       | 144208 |
| wbthreads     | 1.780       | 1.772 | 1.765 | -0.8%      | 274128       | 462368 |
| gcoldheap     | 0.126       | 0.121 | 0.121 | -4.0%      | 116480       | 137632 |
| allocboxes    | 0.038       | 0.039 | 0.041 | +7.9%      | 115200       | 136416 |
| storeheavy    | 0.609       | 0.609 | 0.677 | +11.2%     | 115600       | 136880 |
| nbody         | 0.161       | 0.160 | 0.165 | +2.5%      | 164080       | 196480 |
| matchdispatch | 0.545       | 0.545 | 0.548 | +0.6%      | 119616       | 140992 |
| jsontokenizer | 0.065       | 0.063 | 0.070 | +7.7%      | 118688       | 140800 |
| sorteddict    | 0.303       | 0.300 | 0.334 | +10.2%     | 143280       | 178416 |
| wordcount     | 0.571       | 0.555 | 0.580 | +1.6%      | 136224       | 161392 |
| fannkuch      | 0.287       | 0.281 | 0.291 | +1.4%      | 118688       | 140208 |

Without the barrier the branch costs nothing measurable (the runtime adds
about 20 KiB of `.text`). With it, load-heavy code pays up to about 11%
(`storeheavy`, `sorteddict`; the sub-0.1 s rows are noisy), and code size
grows by 1-60% (`wbthreads` most: many small functions that load
references).

Pauses (`NABIR_GC_STATS=1`, one run):

| benchmark   | main max | on max  | main: full STW  | on: evacuation start / finish max |
| ----------- | -------- | ------- | --------------- | --------------------------------- |
| gcfragment  | 113.5 ms | 27.7 ms | 4, max 113.5 ms | 23.1 / 19.6 ms                    |
| binarytrees | 28.4 ms  | 28.4 ms | 1, 25.8 ms      | none (not fragmented)             |
| wbthreads   | 42.5 ms  | 43.1 ms | 1, 39.7 ms      | none (not fragmented)             |

`gcfragment` with the barrier evacuates concurrently instead of in
stop-the-world full collections: the longest pause drops from 113.5 ms to 27.7 ms, at
the price of a larger peak heap (117 MiB live, 227 MiB resident, against 58
and 127): the copies are reserved before the old blocks are released, and
the heap grows while the evacuation runs.

`bench.py --pauses` probes (median of 5; max pause ms, main / on):
`live-100` 30.1 / 29.4, `live-1000` 265.4 / 248.4, `cache-64` 40.4 / 38.1,
`frame` 52.0 / 51.8 (frame p99.9 56.9 / 56.4), `ttsp-count` 25.6 / 29.3,
`ttsp-find` 26.8 / 26.4, `ttsp-grow` 35.3 / 42.4 (STW full collections 12 / 6),
`ttsp-hand` 19.4 / 13.2 (2 / 0), `satb` 265.3 / 262.0. Time to safepoint
stays under 0.11 ms everywhere.

## Limits

- Roots never move: a candidate block that a root reaches into keeps that
  object. Precise stack maps (#173) with a "re-read after a safepoint" flag
  would let the start pause heal roots instead.
- Plugins loaded without `register_types` are not counted; a plugin built
  without the barrier must not be loaded while concurrent evacuation is on.
- The end pause grows with the remembered set, the dirty cards and the
  objects allocated during the evacuation.
- Copies take whole blocks reserved at the start; when they run out the rest
  of the survivors stay.
- The peak heap is larger while an evacuation runs (copies first, old blocks
  released at the end): about 2x for `gcfragment`.
- One evacuation per concurrent mark: a heap that fragments again quickly
  waits for the next mark.
