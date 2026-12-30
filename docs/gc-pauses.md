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

| item                            | from                         | a piece       |
| ------------------------------- | ---------------------------- | ------------- |
| the words of an array           | 128 KiB                      | 32 KiB        |
| the dirty cards of a LOS object | 16384 objects queued from it | 64 cards      |
| the remembered set              | 4096 logged objects          | one log chunk |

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

A new block must never be one the running sweep has yet to visit: its
objects are younger than the mark, unmarked, and would be freed. Where the
block heap is one reservation, new blocks lie past the sweep's end.

## When the next mark starts, and how fast allocation may outrun it

A full collection is due once the old generation doubled since the last
concurrent mark. What that mark found leaves out what was allocated while
it ran, so a heap that doubled meanwhile was due again at once: a mark for
nothing, during which it grew further. After a mark that found at most an
eighth of the heap dead, the next one waits until the old generation grew by
half once the objects allocated during the mark are in it
(`grown_since_mark`). Where a mark finds garbage, what is promoted replaces
what died, and nothing changes.

A mark assist earns a share of the young budget by the objects left to
mark. It expects as many as the heap holds at the start of the mark, of the
size the last mark saw (`objects_in`), not as many as the last mark marked:
in a heap that had tripled, each assist earned 16 MiB for 4096 objects.

## Results

Apple silicon, 12 cores, `-O2`, median of 11 runs, base and new binaries in
turn, each pair started when at least 65% of the CPU was idle (2026-12-28).
Pauses in ms, wall time in s, peak memory in MB. Base is 0.2.16 with the
probes repaired (escape analysis had removed most of their churn) and the
rebuild of the claim lists counted in the pause.

| probe                                  | longest     | minor p50   | minor p99   | wall        | instructions | peak memory |
| -------------------------------------- | ----------- | ----------- | ----------- | ----------- | ------------ | ----------- |
| `live-100`                             | 7.2 / 2.0   | 0.38 / 0.38 | 0.58 / 0.42 | 0.27 / 0.26 | +0.4%        | 315 / 266   |
| `live-1000`                            | 75.0 / 11.7 | 2.3 / 1.0   | 47.0 / 5.1  | 0.62 / 0.42 | -16%         | 1720 / 1780 |
| `live-1000`, 32 GB of churn            | 74.2 / 10.4 | 2.4 / 1.1   | 45.5 / 1.2  | 2.43 / 2.21 | +2%          | 1820 / 1780 |
| `live-1000`, 16 GB of churn, 4 threads | 89.9 / 17.0 | 2.3 / 1.0   | 6.5 / 13.7  | 0.70 / 0.59 | -6%          | 2710 / 1720 |
| `cache-64`                             | 8.2 / 2.8   | 7.1 / 2.3   | 7.8 / 2.7   | 1.03 / 0.70 | -4%          | 360 / 354   |
| `frame`                                | 8.0 / 4.6   | 1.7 / 0.8   | 2.0 / 0.9   | 0.93 / 0.90 | 0%           | 1000 / 1000 |
| `satb`                                 | 36.1 / 13.9 | 35.2 / 13.8 | 35.2 / 13.8 | 0.92 / 0.81 | -5%          | 1320 / 1240 |
| `live tree 1000 1000 1`                | 150 / 90    | - / 17      | - / 17      | 0.66 / 0.67 | +8%          | 2840 / 2930 |

A run has 7 to 60 steady minor collections, so its p99 is about the longest
of them: often one that belongs to the build-up, but falls after the heap
first reached 90% of its size.

The tree probe starts two concurrent marks, as before, and ends during the
second. That one started when the heap was built, and starts at 1.5 GB now:
more of it is done, partly by the mutator, before the program ends. Those
are the extra instructions.

By helper threads (`NABIR_GC_WORKERS`; one less than the CPUs, at most 7),
base / new:

| probe                   | helpers | longest     | minor p99   | wall        | peak memory |
| ----------------------- | ------- | ----------- | ----------- | ----------- | ----------- |
| `live-1000`             | 0       | 75.5 / 67.1 | 44.5 / 67.1 | 0.61 / 0.56 | 1980 / 1780 |
|                         | 1       | 66.5 / 31.0 | 42.9 / 12.6 | 0.58 / 0.48 | 1720 / 1780 |
|                         | 3       | 68.3 / 14.1 | 49.3 / 6.3  | 0.60 / 0.43 | 1720 / 1770 |
| `live-100`              | 0       | 7.9 / 7.2   | 0.63 / 0.55 | 0.27 / 0.27 | 354 / 322   |
|                         | 1       | 7.0 / 4.0   | 0.54 / 0.42 | 0.27 / 0.26 | 332 / 270   |
|                         | 3       | 6.7 / 2.3   | 0.54 / 0.40 | 0.27 / 0.26 | 310 / 266   |
| `live tree 1000 1000 1` | 0       | 153 / 112   | - / 21      | 0.67 / 0.74 | 2830 / 2930 |
|                         | 1       | 151 / 97    | - / 18      | 0.67 / 0.70 | 2830 / 2930 |
|                         | 3       | 156 / 93    | - / 18      | 0.69 / 0.70 | 2850 / 2930 |
| `live-1000`, 4 threads  | 0       | 115 / 121   | 14.9 / 11.1 | 0.83 / 0.80 | 3740 / 3130 |
|                         | 1       | 103 / 64    | 9.7 / 6.0   | 0.77 / 0.69 | 3270 / 2440 |
|                         | 3       | 110 / 34    | 7.4 / 10.9  | 0.75 / 0.67 | 2800 / 1850 |

The programs of `bench/*.nabi` retire at most 1.8% more instructions than
the base (`wbthreads`; `gcretainsmall` 1.0%), with 0, 1 and 7 helpers, and
peak at most 2% higher. `gcfragment` varies by more than that from run to
run (-6% to +3% over the three, median of 31).

## 32-bit targets

The thresholds, the pieces and the young budgets are the same as on 64-bit
targets. i686 and armv7 differ in nothing here. wasm32 does:

- It takes blocks from `malloc` a chunk at a time, and those of the last
  chunk not handed out yet lie among the blocks a lazy sweep visits. So a
  claim there sweeps until it finds a block or the sweep is done, as
  before: one allocation after a concurrent mark may sweep the whole heap.
- It has no helper threads. A pause does all of its marking and sweeping on
  one thread: the rows with 0 helpers above, not the first table.
- Only `wasm32-wasip1-threads` marks concurrently. The others stop the
  world for a full collection.

## Limits

- The minor collection after a concurrent mark takes everything allocated
  during it: twice the young budget, and what the mark assists granted
  beyond it. It is the longest pause of every `live` probe above: 90 ms for
  a heap of small linked objects built at full speed, and with no helper
  about what it was.
- Dirty cards of a large array are read whole, also when few of their
  elements are young: `pause/satb` dirties all of a 128 MB one between two
  collections, and most of its pause is that.
- With one marker the same work takes several times as long: the bound is on
  work, not on time. `bare::gc::set_pause_goal` is on time.
- The end pause of a concurrent evacuation still heals the remembered set
  and the dirty cards on one thread.
