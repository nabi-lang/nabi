# GC stack maps

How compiled code tells the collector which words of a frame hold
references at each safepoint, and which of those the collector may
rewrite. Compiler side: `compiler/nabic_codegen_native/src/maps.rs`
(the maps) and `regalloc/spill.rs` (`cache_roots`, the write-back of
cached roots). Runtime side: `runtime/nabir_gc/src/world.rs`
(`for_each_root_word`), `mark.rs` (`push_exact_root`) and `evacuate.rs`
(`fix_roots`). Constants: `runtime/nabir_abi/src/gc.rs`.

## Targets

| target                                                                                                                          | roots                 |
| ------------------------------------------------------------------------------------------------------------------------------- | --------------------- |
| x86_64, i686, aarch64, armv7, riscv64 (and riscv32), ppc64le, s390x; Linux, macOS, iOS, Android, FreeBSD, Windows x64 and arm64 | stack maps            |
| wasm32                                                                                                                          | the root list (below) |
| any target, `--hot` builds                                                                                                      | the root list         |

The switch is `maps::on` (by target) and lowering's `FnLower::maps`
(off for hot builds and for a frame whose roots are not all in its own
slots). Stack maps need nothing of the target beyond what the root list
needs: the frame is still linked through `nabi_tls_shadow_stack_top`,
so no unwinder, frame pointer or return-address lookup is involved, and
the Windows unwind data is unchanged.

## Frame

A function that holds references across a safepoint links a frame into
the thread's shadow stack, as before:

```text
word 0  prev    the caller's frame
word 1  count   !site: the complement of the safepoint the function is
                stopped at (top bit set: STACK_MAP; all ones at site 0)
word 2  map     the function's map (read-only data)
```

The site changes only when the map has more than one list. Each
safepoint stores its number's complement in the count word first,
unless the word already holds it on every path from the frame's setup
(most calls store nothing). The safepoints of a loop (a cycle of
blocks) share one list, exact where each of theirs is, and its number
is stored where the loop is entered, so a loop body stores none. The
frame is as large as a descriptor frame, and its setup as cheap.

The older forms stay valid and are what wasm32 and hot builds emit:
`count` > 0 with that many root word addresses (or runs), and `count`
0 with a `u16` descriptor. Every word they name pins its object.

## Map

A map is an array of `u16`, 2-aligned, shared between functions when
equal (`nabi.gcmap.<hash>`, weak and hidden):

```text
[0]              MAP_VERSION (1)
[1]              nsites, at least 1
[2 .. 2+nsites]  at[i]: where list i starts, in u16s from the map
lists            count, then count entries of two u16s:
                   offset  the first word, in words from the frame (i16)
                   flags   MAP_MOVE | MAP_RELOAD, run length - 1 in the
                           high byte (the words after the first, same flags)
```

Flags:

- `MAP_MOVE` (bit 0): the word is exact: it holds an object's start or
  null, and nothing derived from it outlives the safepoint. The
  collector may move the object and rewrite the word. Without it the
  word pins whatever it points into (an interior pointer, `str` bytes,
  an `any` payload, a union's word, anything a C call or the runtime
  holds).
- `MAP_RELOAD` (bit 1): compiled code reads the word again after the
  safepoint before any use: whatever the collector writes there is what
  the code sees. Every word carries it today.
- Bits 2..7 are reserved; a reader stops on any it does not know.
  A later format may name a register (with a frame or unwind record to
  find it) for words that stay in registers across a safepoint.

A list names every root word of the frame, as the root list did: a
word whose variable is dead holds null once lowering clears it, and
until then keeps what it held (a `str` whose `as_ptr` is still in use
while its variable is in scope). The lists of a function differ only in
which words are exact.

A word is `MAP_MOVE` when its type says it holds a `GcRef`
(`Target::root_kinds`), the safepoint is not inside a C call's native
window, and the function's code shows no stale copy of it: no live
temporary holds its value or a pointer computed from it, no argument
passes a pointer computed from it, no runtime call (`nabi_*`) is passed
it, and the function never stores it, or a pointer computed from it,
where the frame cannot see (through a pointer that may point into a
stack, any address-taken slot; through any pointer when derived). The
analysis (`maps::taint`) is flow-insensitive and errs towards pinning.

A safepoint is a call, except inside a C call's native window
(`native_edge`: the store of `PARKED` to `nabi_tls_mutator_state` up to
the store of `RUNNING`), where the collector may scan the frame at any
moment: there the window's start is the safepoint, its list taken where
the window opens, and no word is exact.

## Roots in registers

A root's value may live in a register between safepoints
(`cache_roots`). With a map its root word need only be current at a
safepoint, so the register is written back before each safepoint where
it may have changed since the last write-back, reload or clear
(`write_back`), and reloaded after each call where it is still live. A
loop whose only safepoint is the cold path of its poll writes its roots
back on that path only. Under `-C gc-load-barrier` the barrier's TLS read
is such an instruction, so a dirty cached root is written back before
each barriered load. Without a map (wasm32) the register is written
through to the root on every write, as before.

## Collector

`for_each_root_word` walks every frame and hands each root word over
with its address when it is exact. In a stop-the-world collection that
evacuates (`mark_sweep`), `push_exact_root` marks an exact word's
object without pinning it when the word holds its start, and records the
word; after the copies and `fix_references`, `fix_roots` points each
recorded word at its object's copy. Any other root word pins as before.
Concurrent marking (#279) reads the same words and moves nothing. The
start pause of a concurrent evacuation (#285, `docs/gc-evacuation.md`)
marks `NOEVAC` whatever any root word reaches, exact or not.

`NABIR_GC_EVAC=poison` makes every stress collection full and
evacuating and fills the old copies' bytes in lines left free with
`0xa5`: a stale pointer then reads garbage. With `NABIR_GC_STRESS=N` it
moves every movable object at every collection.

## For concurrent evacuation

Concurrent evacuation (#201, done in #285) keeps every object a stack
root reaches in place. The map gives what it needs to move them too:

- A `MAP_MOVE` word may be rewritten while its thread is stopped at a
  safepoint: compiled code re-reads every listed word after one
  (`MAP_RELOAD`). The start pause could forward the object of each
  exact root word and rewrite the word, instead of marking it
  `NOEVAC`. Between safepoints compiled code holds raw copies, so stack
  roots can be healed at a pause or handshake only, never while the
  thread runs.
- Words without `MAP_MOVE` must keep their objects in place while the
  thread is stopped at that site: they stay `NOEVAC`.
- A thread parked in C lists only pinned words, and may be scanned at
  any time; its frame does not change meanwhile.
- A word compiled code does not re-read would carry no `MAP_RELOAD`;
  a reader must then not move its object.
