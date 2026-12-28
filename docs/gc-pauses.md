# GC pauses on large heaps

What a pause costs beside a large live heap, and what keeps it short
(`runtime/nabir_gc/src/parallel.rs`, `collect.rs`, `sweep.rs`,
`control.rs`). Concurrent marking and evacuation took the work on the old
generation out of the pauses ([gc-evacuation.md](gc-evacuation.md)); this
is about what is left: minor collections.

## What a minor collection costs

- the remembered set: the logged old objects and the dirty cards of the
  large ones, however few of them hold a young reference;
- the survivors: each marked and swept once;
- the blocks handed out since the last collection: about 0.1 us each for
  the line table, survivors or not.

None of it depends on the live heap by itself. But the young generation
grows with the old one (up to 512 MiB), and while a heap is being built
nearly all of it survives, held by an array that is all dirty cards. Beside
1 GB, that was one thread queueing up to 6.5 million elements of one array
(20 to 50 ms), then eight marking what it had queued (about 6 ms).

## Items

A marker that meets one of these queues it as an item (`parallel::Item`)
instead of reading it:

| item | from | a piece |
|---|---|---|
| the words of an array | 128 KiB | 32 KiB |
| the dirty cards of a LOS object | 16384 objects queued from it | 64 cards |
| the remembered set | 4096 logged objects | one log chunk |

Items stay in the markers' pool, and every marker without objects takes the
next piece of one. Under `NABIR_GC_STRESS` the thresholds are a few
objects, so the corpus shares everything.

Invariants:

- **A mark is done only when no item is left**, taken pieces included
  (`parallel::dry`): an item leaves the pool after its last piece was
  scanned, not when it was taken. A concurrent phase that ends early leaves
  its items for the next one; a worker that wakes after the end of a phase
  takes none.
- **`SCANNED` comes after every word was read.** During a concurrent mark it
  tells the write barrier that the old values of an object need no logging.
  The marker that reports the last piece of an array sets it, under the
  pool's lock, so after the reads of every other piece.
- **One marker per card.** Marking cleans cards with plain stores. An old LOS
  object is logged once between two minor collections, pieces do not
  overlap, and after a concurrent mark the walk over all LOS objects takes
  the logged ones' cards as well (`Mark::cards_all`).
- **One thread per block.** The sweep of a pause runs on the workers too. An
  object lies within its block, and the young list names a block once
  (`BlockMeta::young`), also one that a concurrent mark left young and a
  thread claimed again.

Splitting also bounds how long a pause or a mark assist waits for the mark
lock: until the marker's piece ends, not its array.

## The young generation while most of it survives

A larger young generation pays off by the objects that die in it. A
survivor is marked once whatever the size, so while most survive it only
makes the pause longer. The next young budget (`young_room`) is therefore
at most what holds 4 Mi units of work at the survival of the last
collections (`Survival`), a unit being an object or 64 bytes of it; never
less than the base budget (8 MiB per allocating thread, 32 to 128 MiB).
Survival rises at once and falls by half the way per collection.

If the remembered set takes more work than that, the budget allows the young
objects as much: fewer of them would not shorten that part, only pay it more
often.

The bound counts objects and does not time them. A timed one collects more
often on a busy machine, which makes it busier: at a load of 45 on 12 cores
it more than doubled the collections of `pause/cache-64`.

## Between the pauses

- The marker thread lets a mutator that waits for the sweep lock go first.
- A claim that finds no block after 16 steps of the lazy sweep takes a new
  one: where the heap is dense, one allocation used to sweep all of it.

## Results

Apple silicon, 12 cores, `-O2`, median of 11 runs, base and new binaries in
turn, each pair started when at least 65% of the CPU was idle (2026-12-28).
Pauses in ms, wall time in s, peak memory in MB. Base is 0.2.16 with the
probes repaired (escape analysis had removed most of their churn) and the
rebuild of the claim lists counted in the pause.

| probe | longest | minor p50 | minor p99 | wall | instructions | peak memory |
|---|---|---|---|---|---|---|
| `live-100` | 7.7 / 2.0 | 0.40 / 0.39 | 0.63 / 0.44 | 0.28 / 0.27 | +0.7% | 327 / 266 |
| `live-1000` | 79.2 / 12.1 | 2.8 / 1.1 | 44.2 / 1.4 | 0.63 / 0.47 | +5% | 1720 / 1640 |
| `live-1000`, 32 GB of churn | 78.3 / 12.8 | 2.8 / 1.3 | 46.2 / 1.8 | 2.70 / 2.34 | +2% | 1820 / 1740 |
| `live-1000`, 16 GB of churn, 4 threads | 94.8 / 17.1 | 2.4 / 1.0 | 7.3 / 12.8 | 0.72 / 0.56 | -6% | 2710 / 1680 |
| `cache-64` | 8.6 / 3.1 | 7.4 / 2.5 | 8.5 / 3.0 | 1.10 / 0.73 | -5% | 362 / 354 |
| `frame` | 5.4 / 4.0 | 1.7 / 0.8 | 2.1 / 0.8 | 0.91 / 0.88 | -0.5% | 1000 / 999 |
| `satb` | 40.9 / 14.4 | 38.2 / 14.1 | 38.2 / 14.1 | 1.02 / 0.84 | -5% | 1320 / 1320 |
| `live tree 1000 1000 1` | 165 / 129 | - | - / 129 | 0.73 / 0.70 | +15% | 2840 / 2780 |

A run has 7 to 60 steady minor collections, so its p99 is the longest of
them: in `live-1000` the last one of the build-up when it falls after the
heap first reached 90% of its size (another 11 runs gave 2.7 ms, and it was
up to 5.8 ms on a busier machine). `live-1000` has one or two concurrent
marks more, as marks start at other sizes of the heap: the extra
instructions, on other cores.

`live-1000` by helper threads (`NABIR_GC_WORKERS`), base / new, median of 5:

| helpers | longest | minor p99 | wall | peak memory |
|---|---|---|---|---|
| 0 | 76.2 / 77.5 | 47.1 / 9.3 | 0.61 / 0.61 | 1970 / 2560 |
| 1 | 65.0 / 33.0 | 45.2 / 3.8 | 0.59 / 0.51 | 1720 / 2030 |
| 3 | 65.4 / 14.2 | 47.5 / 2.3 | 0.58 / 0.46 | 1710 / 1640 |

The programs of `bench/*.nabi` retire at most 1.3% more instructions than
the base (`wbthreads` 1.2%, `gcretainsmall` 1.0%; median of 25) and peak at
most 2% higher (`gcretainsmall` 15% lower).

## Limits

- The minor collection after a concurrent mark takes everything allocated
  during it: twice the young budget, and what the mark assists granted
  beyond it. A heap of small linked objects built at full speed during a
  long mark (`live tree 1000 1000 1`) grew by 0.7 GB in one, and its pause
  is 129 ms. With no or one helper the mark takes longer still, and so
  does the heap grow: the peaks in the second table.
- Dirty cards of a large array are read whole, also when few of their
  elements are young: `pause/satb` dirties all of a 128 MB one between two
  collections, and most of its pause is that.
- With one marker the same work takes several times as long: the bound is on
  work, not on time. `bare::gc::set_pause_goal` is on time.
- The end pause of a concurrent evacuation still heals the remembered set
  and the dirty cards on one thread.
