# Changelog

## 0.2.22 (2027-01-02)

<!-- begin summary -->
Summary: Ordinary programs run faster: iterator chains and sorting with a comparison of your own take about half the time they took in 0.2.21, counting in a `Dict` and `SortedDict` are faster too, and programs on x86-64 gain the most
<!-- end summary -->

<!-- begin highlights -->
### Highlights

- **A captured copy passed as `ref` is an error: update.** `|_| next(ref seed)` changed the closure's own copy of `seed` and the change was lost; capture it with `[ref seed]` (E0057, #502)
- A sieve written with iterators takes 17 ms instead of 38 on an Apple M6 and 39 ms instead of 95 on a Ryzen 7 8845HS, `sort_by` on structs 17 instead of 30 and 41 instead of 72 (#502)
- Counting `str` keys in a `Dict` takes 50 ms instead of 73 on the M6 and 147 instead of 236 on the Ryzen, integer keys 71 instead of 82 and 223 instead of 506 (#502)
- On x86-64, recursive calls take 132 ms instead of 211 (#502)
- Compiling took between 2% less and 28% more CPU time in three programs (#502)
<!-- end highlights -->

### Added

- `is_le`, `is_ge` and `is_ne` on `Ordering` (#502)

### Changed

- Iterator chains, comparisons, `sort_by`, `BinaryHeap`, `SortedDict` and counting in a `Dict` run faster (#502)
- Calls, loops and large tables run faster on x86-64 (#502)

### Fixed

- Passing a variable a closure captured by value as a `ref` argument is an error (E0057), since the change was lost (#502)

<!-- silent: #501 -->

## 0.2.21 (2027-01-02)

<!-- begin summary -->
Summary: Programs that decide on integers in a loop, as an emulator does, run about 2.5 times as fast as in 0.2.20, and loops over lists and sorting integers are faster too
<!-- end summary -->

<!-- begin highlights -->
### Highlights

- A small emulator core, one large `match` in a loop, runs 2.5 to 2.8 times as fast as in 0.2.20 on an Apple M6 and a Ryzen 7 8845HS (#496)
- A loop's index and overflow checks are made once in front of it where its bounds allow. A check that fails still fails at the same turn, with the same message (#496)
- Lists of integers sort by their digits (#496)
- Compiling takes more CPU time: 7% at `-O2`, 14% at `-O3` (#496)
<!-- end highlights -->

### Changed

- `match` on integers, and loops around it, run faster: jump tables, one arm for arms that differ in constants, constant arrays read in place (#496)
- The index and overflow checks of a loop nest are made once in front of it where its bounds allow (#496)
- Loops over neighboring elements and conversions between integers and floats use vector instructions (#496)
- Lists of integers sort faster (#496)
- Nabi-mir files are format 0.3, with `select` (#496)

### Fixed

- Builds of one source with different options at the same time could fail or mix their incremental files (#496)
- `-C gc-load-barrier`: an enum's payload read apart from its tag, where one variant holds a reference and another a number, could keep an address the collector had moved away from (#496)

<!-- silent: #495 #498 -->

## 0.2.20 (2027-01-01)

<!-- begin summary -->
Summary: Bits are part of the language, in patterns (`0b01_ddd_sss`) and in struct fields (`#[bits(0..2)]`), large values passed as `ref` are changed in place, tuples can have any length, associated types take parameters, and a `match` on integers needs no `_` when its ranges leave no gap.
<!-- end summary -->

<!-- begin highlights -->
### Highlights

- **Arguments are read in the order written: update.** `f(n, bump(ref n), n)` passed the changed `n` both times, and an index inside an assignment's target, `a[f()][i] = v`, ran `f` twice (#490, #482)
- Bit patterns: `0b01_ddd_sss` matches the fixed bits and binds `d` and `s` (#491)
- Fields of bits: `#[bits(0..2)] mode: Mode` in a struct with an unsigned `#[repr]`, with `to_bits` and `from_bits` (#493)
- A value over 256 bytes is passed by address, so a `ref` parameter or `ref self` on a struct with large arrays copies nothing (#482)
- Tuples of any length: `(H, ..T)`, `fn(..T) -> R`, and the bound `Tuple` (#492)
- Associated types with parameters: `type Of<T>;` (#488)
- Literals and ranges that leave no gap make a `match` on an integer or `char` exhaustive (#483)
- Single bits, carries and mixed signs on the fixed-width integers (#484)
- A value with a `drop` is also released when a function value does not keep it, or when its task is cancelled before it starts (#487)
- A large local variable of an `async` function is still copied when it is passed on
<!-- end highlights -->

### Added

- Literals and ranges that leave no gap make a `match` on a fixed-width integer or `char` exhaustive, and the error names the gap (`128`, `21..=29`) (#483)
- Associated types with parameters: `type Of<T>;` in a trait, used as `T::Of<i32>` (#488)
- `bit`, `with_bit`, `bits`, `with_bits` and `reverse_bits` on the fixed-width integers (#484)
- `carrying_add` and `borrowing_sub`, the `_add_signed`, `_add_unsigned` and `_sub_unsigned` families, `cast_signed` and `cast_unsigned` (#484)
- `div_ceil`, `is_multiple_of`, `next_multiple_of` and `checked_next_multiple_of` (#484)
- Bit patterns: `0b01_ddd_sss` matches the fixed bits and binds `d` and `s` (#491)
- Tuples of any length: `(H, ..T)`, `fn(..T) -> R`, a parameter `xs: ..T`, and the bound `Tuple` (#492)
- `(a, ..t, b)` puts a tuple's elements in place, and a call through a function value takes `..args` (#492)
- `()` and tuples of more than 12 elements have `Clone`, `Debug`, `PartialEq`, `Hash`, `Ord` and the other component-wise traits (#492)
- Fields of bits: `#[bits(0..2)] mode: Mode` in a struct with an unsigned `#[repr]`, with `to_bits` and `from_bits` (#493)

### Changed

- A value over 256 bytes is passed by address and changed in place, so a `ref` parameter or `ref self` method on a struct with large arrays copies nothing (#482)
- Assigning a field of a struct whose array field is indexed stores only that field, instead of building the struct again (#485)
- Fewer instructions for unsigned 8 and 16-bit `&`, `|`, `^` and `>>` on arm64 and x86-64 (#485)
- A call may pass a place as `ref` and read a number, `bool`, `char` or `str` from it in another argument (#490)

### Fixed

- An index inside an assignment's target ran twice (`a[f()][i] = v`) (#482)
- A value given to a function value is released when the function does not keep it (#487)
- What a task or a `select` candidate captured is released when it is cancelled before it starts (#487)
- `task::select` and `task::within` no longer run `Drop` on the zero value of a cancelled future (#487)
- `T::f::<A>(..)` on a type parameter no longer ignores its type arguments (#488)
- A generic method in an impl whose types differ from the trait's is an error (E0074) (#488)
- A bound that sets an associated type the trait does not have is an error (E0046) (#488)
- Operands are read in the order written: `f(n, bump(ref n), n)` passes the first `n` from before `bump` (#490)
- An associated const of an impl for a primitive type can name the consts and types of its module (#490)
- An impl for a tuple, an array or `()` can have generic methods, and primitives get a trait's generic default methods (#492)
- An impl method that returns nothing where the trait returns `Self` is an error (#492)
- Values with a `drop` in an unnamed tuple argument, or in a tuple or struct that `match` takes apart, are released (#492)
- Temporary files of a build that died are removed even when one of their directories is locked (#493)

<!-- silent: #481 #486 #489 -->

## 0.2.19 (2026-12-31)

<!-- begin summary -->
Summary: A value with a `drop` that is taken out of a container, given to a task or never named is released where its owner leaves, TLS connects to PostgreSQL 17 and older, async code is faster, and `nabi compat` shows what a new version of a package breaks.
<!-- end summary -->

<!-- begin highlights -->
### Highlights

- **Programs with `drop`: update.** Files, sockets and other values with a `drop` could leak when they were taken out of a container, given to a task, replaced or never named, and a task could find a parameter it captured already released (#477)
- Code that uses a value after it was taken out of a container and given away, or never closes one that must be closed, compiled before and is now an error (E0133, E0134) (#477)
- TLS exchanges keys on P-256 and P-384 too, which PostgreSQL 17 and older need (#473)
- Async code runs faster, and native code is smaller (#475)
- `nabi compat` lists what the public API breaks for users of a published version, and `nabi publish` stops on such a change in a compatible version (#475)
- Names in a macro or derive template no longer mix with the caller's variables and labels (#474)
- Values left in a container are still not released, nor are ones given to a function value the compiler does not know, or to a task cancelled before it starts (#477)
<!-- end highlights -->

### Added

- TLS exchanges keys on P-256 and P-384 with peers that have no X25519, such as PostgreSQL 17 and older (#473)
- `core::crypto::ecdh`, key exchange on P-256 and P-384 (#473)
- Trailing closures and `::<T>` after `?.` (#474)
- `nabi compat` lists what the public API breaks for users of a published version, and `nabi publish` stops on breaking changes in a compatible version unless `--allow-breaking` is given (#475)
- Lint `spawn_borrows`, for a task that may outlive the value it borrows (#477)

### Changed

- Messages show names in macros and pattern parameters as written (#474)
- Async code runs faster: frames are cleared and copied 64 bytes at a time, and channels, `select` and `await` do less work (#475)
- Native code is smaller and runs fewer instructions: no needless sign extension, fewer branches on `&&`, `||` and 1-or-0 choices (#475)
- Popped, received and joined values are followed like any other, so using one after it moved is E0133, and one that must be closed is E0134 when it is not (#477)

### Fixed

- A task that was woken while it waited on a channel or lock could, rarely, keep a little memory until it ended (#473)
- A name in a macro or derive template could be taken for the caller's local variable or loop label of the same name, with a wrong result and no error (#474)
- A `fn` or `use` inside a template's block was not found by the rest of the template (#474)
- A macro of another package could not read its own package's private fields, or call private methods it generates (#474)
- Using a `pub static` with a constant value from another package failed to link (#474)
- `f(1) |x| { .. } ?? 0` took `?? 0` into the closure (#474)
- A macro template's method with a type parameter `T` in the impl of a type that has a `T` too (#475)
- `@Self::f()` in a derive template for a generic type (#475)
- A `use` a macro template writes at module level starts in the template's module (#475)
- A value with a `drop` that nothing names, or that was taken out of a container, a channel, a task or a thread, is released where its owner leaves (#477)
- A parameter captured by a task or a thread is no longer released by the caller while the task runs (#477)
- `task::within` no longer loses what a future returns just as the time runs out, such as bytes read from a socket (#477)
- A variable narrowed by `if !(v is none)` can be used after the `if`, and a store through a narrowed variable releases the old value (#477)
- An `async fn` call that is not awaited at once releases the unnamed values it was given when it is done (#477)
- Named arguments written out of order are released like any other (#477)
- The value `insert`, `replace`, `d[k] = v` or `list[i] = v` takes out is released when the new one was made in the same function (#477)
- `nabi fmt` no longer panics on a `mod` written inside a `use` group (#477)

<!-- silent: #472 #479 -->

## 0.2.18 (2026-12-29)

<!-- begin summary -->
Summary: Async servers no longer slow down and leak on long connections, a rare hang of async sockets on Windows is gone, and `int` works in `match`, `for` and constants.
<!-- end summary -->

<!-- begin highlights -->
### Highlights

- **Servers: update.** A task that waited on channels or with time limits again and again, such as a kept-alive connection of an `http` server, slowed down and used more memory with every wait. A hello server on Linux answers about five times as many requests per second, in a fifth of the memory (#467)
- **Windows: update.** An async socket read or write could wait forever for data that had arrived (#470)
- `match` takes literals and ranges on `int`, `i128` and `u128`; `for i in 0..n`, constants past `i64` and `let i = 0` followed by a use as `int` work too (#468)
- A macro or derive could mix a name of its template with one of the caller's and give a wrong result without an error (#468)
- A `#[cfg]` test that can never hold, such as `target_os = "darwin"` or `unix`, is a warning that says what to write (#468)
<!-- end highlights -->

### Added

- `match` on `int`, `i128` and `u128` takes literals and ranges (#468)
- `..hi` and `..=hi` as patterns (#468)
- A `let` with a literal takes `int`, `float`, `i128`, `u128`, `f16` or `bf16` from a later use (#468)
- Ranges of `int` iterate (`for i in 0..n`) (#468)
- `int` constants of any size, and `array::from_fn` in a `const` (#468)
- The lint `unknown_cfg` warns of a `#[cfg]` test that can never hold (#468)
- `let S { x } = v else { .. }`, a pattern with named fields (#468)
- `use dep::Name;` imports a derive or attribute that has no item of its name (#468)

### Changed

- A private associated constant cannot be read outside its module (#468)
- The warning for an unknown field in `nabi.nabion` names the field that is meant (#468)

### Fixed

- A task that waits on channels or with time limits again and again, such as a server's connection, slowed down and used more memory with every wait (#467)
- On Windows, an async socket read or write could wait forever for data that had arrived (#470)
- A macro or derive could mix a name of its template with one of the caller's, and give a wrong result without an error (#468)
- A derive could not name a variant of its package's `pub(pkg)` enum when used from another package (#468)
- `int`, `str` and other type keywords were not found in a macro's template (#468)
- A macro with a trailing closure inside an f-string failed with internal errors (#468)
- A set or dict literal failed to compile when its key's `hash` is not a `const fn` (#468)
- An enum variant declared `B { }` could not be built or derived (#468)
- On 32-bit targets, a program with hundreds of blocking calls at once ran out of memory (#468)

<!-- silent: #469 -->

## 0.2.17 (2026-12-29)

<!-- begin summary -->
Summary: Garbage collection pauses on large heaps are several times shorter, a heap profiler shows what uses memory, tests can take generated inputs, and 128-bit integers are in.
<!-- end summary -->

<!-- begin highlights -->
### Highlights

- Garbage collection pauses are shorter on large heaps: with 1 GB live, the longest went from 79 to 12 ms on a machine with several cores (#460)
- `nabi run --heap-profile` records what uses the heap and what keeps it alive, and `nabi inspect` prints it (#459)
- A `#[test]` function may take parameters: `nabi test` runs it on generated inputs and shows the smallest that fails (#459)
- `i128` and `u128`, `**` on `int`, and calling a method that every term of a sum type has (#457)
- A program whose dependencies store values into `any`, such as `log` next to `http`, could fail to build depending on their order; it no longer does (#458)
<!-- end highlights -->

### Added

- `i128` and `u128`, the 128-bit integers (#457)
- `**` and `**=` on `int` (#457)
- A method that every term of a sum type has can be called on the sum value (#457)
- `nabi run --heap-profile`, `nabi build --heap-profile`, `NABIR_HEAP_PROFILE` and `bare::gc::heap_profile()` show what uses the heap and what keeps it alive; `nabi inspect` prints a profile (#459)
- A `#[test]` function may take parameters: `nabi test` runs it on generated inputs and shows the smallest that fails (`--runs`, `--seed`, `std::test::Generate`, `#[derive(Generate)]`) (#459)

### Changed

- A child started with `std::process` does not inherit `NABIR_HEAP_PROFILE` (#459)
- Nabi-mir format 0.2, so an LLVM component must be of the same version (#459)
- Shorter garbage collection pauses on large heaps: with 1 GB live, the longest went from 79 to 12 ms on a machine with several cores (#460)

### Fixed

- `a < (b >> (c))` was read as generic arguments and did not compile (#456)
- A program whose dependencies include one that stores values into `any` could fail to build, depending on their order (`log` before `http`) (#458)
- A cancelled or timed-out TLS handshake left its socket open (#458)
- `impl Trait for int` and `for float` did not compile (#458)
- A list literal holding a `freeze()` did not compile (#458)
- A false thread-safety error for a value with an optional field (#458)
- A throwing future whose value must be closed could not be handed to a task (#458)
- The error for a method missing from one term of a sum named the wrong term (#457)
- A program built with `-C gc-load-barrier` could write to a stale address while the collector moved objects (#463)
- Threads contending for a lock could overflow the stack of one of them once a task had waited for a lock (#459)

<!-- silent: #455 #461 #462 #464 #465 -->

## 0.2.16 (2026-12-27)

<!-- begin summary -->
Summary: A loop that could run once too often in an optimized build is fixed, and sorting, dict counting, text operations and `nabi check` are several times faster.
<!-- end summary -->

<!-- begin highlights -->
### Highlights

- **Wrong results fixed; rebuild release programs.** In every version since 0.1.0, a `loop` or `while true` that adds one to its counter and then tests it with `>=`, as in `loop { i += 1; if i >= n { break; } }`, could run one round too many at `-O1` and above, with no error. `for` loops, `while i < n` and `-O0` builds were right (#452)
- Sorting a list of integers is about six times faster, a matrix product up to four times, and counting words in a dict about twice (#451, #453)
- The first `nabi check` of a package that computes tables at compile time takes 0.7 s instead of 7.7 in our largest case, and checking an unchanged package takes 0.06 s instead of 0.74 (#450)
<!-- end highlights -->

### Changed

- The first `nabi check` or build of a package that computes tables at compile time is up to ten times faster (#450)
- The language server checks an edit three to ten times faster in a large package (#450)
- `nabi check`, `nabi lint` and `nabi test` do not compile an unchanged package again (#450)
- A release build after an edit takes a third less time (#450)
- `floor`, `ceil`, `round`, `trunc`, `abs`, `min`, `max` and `copysign` of floats are inline instructions on arm64, and most of them on WebAssembly (#450)
- A checked sum of an integer list takes a third fewer cycles (#450)
- Sorting a list of integers is about six times faster (#451)
- `find`, `replace`, ASCII case mapping and integer parsing of strings are faster (#451)
- `sum` at the end of an iterator chain takes less than half the time (#451)
- `nabi test` compiles doc tests incrementally (#451)
- Loops over `xs[i * n + j]`, such as a matrix product, run up to four times faster (#453)
- Counting in a dict (`d[k] += 1`, `d[k, default: 0] += 1`) looks the key up once (#453)
- `sort_by`, `sort_by_key`, `Deque`, `join`, `trim`, `reversed`, hex and base64 are two to twenty times faster (#453)
- List literals allocate less, and copying a list of numbers is one block copy (#453)
- Lookups in large dicts and sorted dicts are faster (#453)

### Fixed

- A `loop` that steps its counter before it tests it could run once too often in an optimized build (#452)
- `sort_by` on more than 16 elements works at compile time (#453)

<!-- silent: #449 -->

## 0.2.15 (2026-12-27)

<!-- begin summary -->
Summary: Release WebAssembly modules are up to 18 times smaller, and small programs compile a quarter faster.
<!-- end summary -->

<!-- begin highlights -->
### Highlights

- `nabi build --release` for WebAssembly leaves out the debug info of the runtime and the C library: a hello for the browser is 34 KB instead of 607, and one for `wasm32-wasip2` 57 KB instead of 913; `-g` keeps it (#447)
- A hello compiles at `-O2` in 51 ms instead of 68 with a warm cache, on an Apple silicon Mac (#447)
<!-- end highlights -->

### Changed

- A release build for WebAssembly leaves out the debug info of the runtime and C library: a hello for the browser is 34 KB, not 607; `-g` keeps it (#447)
- A small program compiles in a quarter less time (#447)
- The language server in the browser checks an edit about four times faster (#447)
- Allocating, growing the heap and formatting integers take fewer instructions (#447)

<!-- silent: #446 -->

## 0.2.14 (2026-12-27)

<!-- begin summary -->
Summary: Intel Macs are a supported target, and async WASI programs no longer hang after a socket is closed.
<!-- end summary -->

<!-- begin highlights -->
### Highlights

- `nabi build --target x86_64-apple-darwin` builds for Intel Macs with macOS 10.12 and later, from an Apple silicon Mac; the test corpus runs on an Intel Mac every night (#443)
- An async WASI program that closed a socket another task had waited for could hang at full CPU; it no longer does (#442)
<!-- end highlights -->

### Added

- `x86_64-apple-darwin` (Intel Macs, macOS 10.12 and later) is a supported target; build for it on an Apple silicon Mac (#443)

### Fixed

- Async WASI programs no longer hang at full CPU after a socket is closed (#442)
- C code that uses `__bf16` links into programs for Intel Macs (#443)

<!-- silent: #441 -->

## 0.2.13 (2026-12-26)

<!-- begin summary -->
Summary: Android phones and tablets and iPhones and iPads are supported targets, tested on real devices.
<!-- end summary -->

<!-- begin highlights -->
### Highlights

- `nabi build --target aarch64-linux-android` builds programs and shared libraries for Android 10 and later; before a release the test corpus runs on phones (#434)
- `nabi build --target aarch64-apple-ios` builds for iOS 13.4 and later: a static library, or an XCFramework that Swift calls, tested on an iPhone; the macOS archive ships the runtime (#437)
- A program no longer hangs at exit when C calls Nabi code after `main` returned (#436)
<!-- end highlights -->

### Added

- `aarch64-linux-android` (Android arm64 phones and tablets, API level 29 and later) is a supported target (#434)
- `aarch64-apple-ios` (iPhones and iPads, iOS 13.4 and later) is a supported target (#437)

### Fixed

- TLS clients work on iOS: `ClientConfig::new` no longer fails for want of a list of the system's roots (#436)
- A program whose `atexit` callback or C destructor calls nabi code after `main` no longer hangs at exit (#436)
- Stdout written while the process exits is no longer lost (#436)
- Linking a Nabi static library or XCFramework with Xcode no longer warns `unknown section: __LD/__nabi_lines` (#438)
- Reading deeply nested NABION takes less stack, and no longer overflows a 2 MiB thread in programs built with the LLVM backend (#438)

<!-- silent: #432 #433 -->

## 0.2.12 (2026-12-25)

<!-- begin summary -->
Summary: 64-bit RISC-V Linux is now tested on real hardware every night, not only under qemu.
<!-- end summary -->

### Changed

- `riscv64gc-unknown-linux-gnu` is tested on real hardware; a build for it no longer prints the qemu-only note (#430)

<!-- silent: #429 -->

## 0.2.11 (2026-12-25)

<!-- begin summary -->
Summary: NABION for large and untrusted data: streaming and async reading and writing, much less memory, and field renames in derive.
<!-- end summary -->

<!-- begin highlights -->
### Highlights

- `nabion::Reader` and `nabion::Writer` read and write a document a part at a time, from blocking or async streams: a 157 MB file of a million rows is read in 44 MB of memory (#425, #426)
- `#[nabion(rename = "x")]`, `alias = "x"`, `skip` and `omit_none` say how `#[derive(Nabion)]` names, leaves out and accepts fields (#427)
- `std::nabion` reads a document in about a third of the memory, and a hostile one is an error, not a crash: values nest at most 256 deep, both read and written (#423, #424, #425)
<!-- end highlights -->

### Added

- `nabion::Reader` and `nabion::Writer` read and write a NABION document a part at a time, in the memory of its largest part (#425)
- `nabion::from_reader`, `nabion::to_writer` and `NabionError::io_kind` (#425)
- The `_async` methods of `nabion::Reader` and `nabion::Writer`, `nabion::from_reader_async` and `nabion::to_writer_async` (#426)
- `#[nabion(rename = "x")]`, `alias = "x"`, `skip` and `omit_none` for `#[derive(Nabion)]` (#427)
- The meta tokens `@Self.derive_key(k)`, `@variant.has_derive_key(k)` and `@variant.derive_key(k)` (#427)

### Changed

- `std::nabion` reads a document of long strings in a third of the memory and half the time, and writes three to five times faster (#423)
- `std::nabion` reads documents of many small values in a third of the memory, and tells the first error of a document (#424)
- `nabion::to_str` refuses a value nested more than 256 deep, which would not read back (#425)
- A derive attribute's key written where the derive does not read it, such as a field's on the type, is an error (#427)
- `nabion::to_str` refuses a field, struct or variant name that would not read back (#427)

### Fixed

- `nabion::parse` and `from_str` panicked on a float with a huge exponent (`1e1234567890`); it is an out of range error now (#423)
- A deeply nested NABION document aborted the program with a stack overflow; values nest at most 256 deep now, and deeper ones are an error (#424)
- A `Dict<bool, T>` written by `nabion::to_str` could not be read back, nor a dict whose first key is `none` (#424)
- `==` on dicts with dicts in their keys took twice as long for each level (#424)
- A private function of the standard library kept the `#[must_use]` warning from a function of the same name (#424)
- A trait's default method with type parameters was not found on a type whose impl is for one instance of a generic type (`write_all_async` on `io::Cursor<List<u8>>`) (#426)

<!-- silent: #422 -->

## 0.2.10 (2026-12-24)

<!-- begin summary -->
Summary: Builds that mix the native and LLVM code generators in one program, to test that they work together.
<!-- end summary -->

<!-- begin highlights -->
### Highlights

- `-C codegen-backend-mix=llvm` compiles about half of a program's codegen units with LLVM and the rest natively, so calls, unwinding and garbage collection cross between the two; it is a testing aid, and `nabi test` takes it too (#420)
<!-- end highlights -->

### Added

- `-C codegen-backend-mix=<name>`, a testing aid that compiles about half of a build's codegen units with an installed code generator component and the rest natively (#420)

<!-- silent: #419 -->

## 0.2.9 (2026-12-24)

<!-- begin summary -->
Summary: An optional LLVM code generator, installed as a component and checked against the native one.
<!-- end summary -->

<!-- begin highlights -->
### Highlights

- `nabi component add codegen-llvm` installs an optional LLVM code generator, and `-C codegen-backend=llvm` (or `codegen_backend` in a `nabi.nabion` profile) builds with it; the native code generator stays the default (#410, #413, #414)
- `nabi test --cross-check=llvm` runs every test from both code generators and fails one whose output or exit differs (#416)
<!-- end highlights -->

### Added

- `-C codegen-backend=<name>` and `codegen_backend` in a `nabi.nabion` profile pick the code generator of a build's codegen units: `native` (default) or an installed component (#410)
- `-C codegen-backend=llvm` compiles with the optional LLVM code generator component, `nabic-codegen-llvm` (#413)
- `nabi component add codegen-llvm` installs the LLVM code generator, a separate release asset checked against the signed SHA256SUMS (#414)
- `nabi test --cross-check=<backend>` builds the tests with the native code generator and with `<backend>`, runs each from both and fails a test whose runs end or print differently (#416)

### Fixed

- `nabi run --hot` no longer applies a half-written file (emptied by a save not yet finished) and then reports the next edit against it (#412)

<!-- silent: #408 #409 #411 #417 -->

## 0.2.8 (2026-12-21)

<!-- begin summary -->
Summary: Faster vector and scalar loops on x86_64, and precise async timers on Windows.
<!-- end summary -->

<!-- begin highlights -->
### Highlights

- x86_64 vectorizes checked 32-bit products and byte dot products (SSE2, SSE4.1 and AVX2), and optimized scalar loops keep more values in registers: a byte dot product runs about 9x faster at the SSE2 baseline (#406)
- `task::sleep` and other async timers on Windows wake as precisely as `thread::sleep` instead of up to a millisecond late (#405)
<!-- end highlights -->

### Changed

- X86_64 vectorizes checked 32-bit products and byte dot products, and optimized scalar loops keep more values in registers (#406)

### Fixed

- Async task timers on Windows wake as precisely as `thread::sleep` instead of up to a millisecond late (#405)

<!-- silent: #403 #404 -->

## 0.2.7 (2026-12-21)

<!-- begin summary -->
Summary: 64-bit RISC-V, POWER and IBM Z Linux become supported targets, tested under qemu.
<!-- end summary -->

<!-- begin highlights -->
### Highlights

- `--target riscv64gc-unknown-linux-gnu`, `powerpc64le-unknown-linux-gnu` and `s390x-unknown-linux-gnu` work without the maintainer switch, and every archive ships their runtimes; they are tested under qemu only, and a build for one says so (#400)
<!-- end highlights -->

### Added

- `riscv64gc-unknown-linux-gnu`, `powerpc64le-unknown-linux-gnu` and `s390x-unknown-linux-gnu` are supported targets, tested under qemu only (not yet on real hardware) (#400)

<!-- silent: #398 #399 #401 -->

## 0.2.6 (2026-12-20)

<!-- begin summary -->
Summary: Hot loops laid out without panic paths in the middle, C sources that build for wasm32, quantity math that works alongside autodiff, and clearer errors for cfg-dropped imports.
<!-- end summary -->

<!-- begin highlights -->
### Highlights

- Optimized native code moves panic and slow paths out of hot loops, so loop speed no longer swings with code layout (#395)
- C sources and `nabi bindgen` work for wasm32-unknown-unknown, so packages like sqlite build for the browser (#393)
- `2.0 / 3.0km` works when another package also defines scalar-left operators, such as units with autodiff (#392)
<!-- end highlights -->

### Changed

- Optimized native code moves panic and slow paths to the end of each function so hot loops run contiguously, and x86_64 aligns loop heads (#395)

### Fixed

- C sources (a package's `c:` sources, `nabi cc`, `nabi bindgen`) compile for wasm32-unknown-unknown, whose wasi-libc headers need `__wasi__` (#393)
- A number on the left of a quantity (`2.0 / 3.0km`) no longer fails with E0079 when another package also has scalar-left operator impls (units with autodiff) (#392)
- Using a name that a `#[cfg]`-dropped `use` would have bound says which cfg it needs, as for dropped fns and types (#394)

<!-- silent: #389 #390 #391 #396 -->

## 0.2.5 (2026-12-19)

<!-- begin summary -->
Summary: Download progress bars, faster SIMD mask reductions, safe plugins after unload, child processes that never inherit other threads' pipes, and seven new examples.
<!-- end summary -->

<!-- begin highlights -->
### Highlights

- `nabi toolchain update`, package downloads and the installers show a download progress bar (#378)
- `Mask::any`, `all` and `count` compile to a single vector reduction (#383)
- A child process no longer inherits pipes another thread is creating, and a `process::Child` can be moved into a thread (#381)
- Plugins are safe to call after unload, and hot reload names the changed functions (#382)
<!-- end highlights -->

### Added

- Seven examples: hot-reload, plugins, vault, task-runner, curve-fit, mandelbrot, component (#379)
- `nabi toolchain update`, package downloads and the nabi.sh / install.ps1 installers show a download progress bar on a terminal (#378)

### Changed

- `Mask::any`, `all` and `count` compile to a single vector reduction, so SIMD loops that exit on a mask run faster than scalar (#383)

### Fixed

- `node nabi.mjs app.wasm | head` and `nabi run --target wasm32-unknown-unknown | head` end quietly (SIGPIPE, as native) instead of printing an EPIPE stack trace (#373)
- A const or static path used as a match pattern says to compare in a guard (`x if x == m::K`) instead of "cannot find enum variant" (#374)
- No "only available when its cfg holds" note for a module that another `#[cfg]` declaration of the same name keeps (#374)
- A tuple assignment as a match arm body says to write it in a block (`{ (a, b) = v; }`) instead of "invalid assignment target" (#374)
- `nabi test` builds README doc tests in a package with both a library and a program instead of reporting every library item as defined twice (#380)
- A child process no longer inherits pipes or sockets another thread is creating at the same moment, so its pipes reach end of file when it exits (#381)
- A `process::Child` (or another struct with its own drop) can be moved into a thread closure (#381)
- A compound assignment as a match arm body says to write it in a block instead of "expected pattern" (#381)
- Calling `name()`, `version()` or `path()` on an unloaded plugin no longer crashes, and `get` on it says to load it again (#382)
- `PluginError` implements `Error`, so plugin calls can use `try` in any throwing function (#382)
- `plugin::beside` finds `plugin: true` dependencies under `nabi test` (#382)
- Hot reload names the changed functions ("Applied game v2: 1 function") and fills `Reload.functions` (#382)
- `-q` and the other output and lock flags reach the build of `plugin: true` dependencies (#382)
- No spurious warnings or follow-on errors after an unresolved function or type (#382)

<!-- silent: #370 #372 #375 #376 #377 #385 -->

## 0.2.4 (2026-12-17)

<!-- begin summary -->
Summary: Exact `gc::Frame` pause reports, `Frame::cancel`, no offered collections inside `no_collect` regions, and REPL interrupts that land at once.
<!-- end summary -->

<!-- begin highlights -->
### Highlights

- `gc::FrameGc::max_pause_ns` counts every pause of the frame, and `gc::Frame::cancel` closes a frame without collecting (#364)
- `gc::collect_young_within` and `gc::Frame::end` no longer collect while a `gc::no_collect` region is open (#366)
- Interrupting a REPL or Jupyter cell ends it at once, also before its compile starts (#365)
<!-- end highlights -->

### Added

- `gc::Frame::cancel` closes an open frame without collecting (#364)

### Fixed

- `nabi fmt` keeps the indent of every `where` predicate (#363)
- A precision on a `?` hole applies to each number inside a collection instead of cutting its text (#363)
- `gc::FrameGc::max_pause_ns` counts every pause of the frame, not only the last 64 (#364)
- A thread that ends with a `gc::Frame` open no longer holds collections back (#364)
- `gc::Frame::new` lowers the pause goal and never raises it, so frames with different budgets keep the smallest (#364)
- `gc::FrameGc::young_used` stays within 0 to 1 (#364)
- Interrupting a long REPL or Jupyter cell before its compile starts ends it at once (#365)
- `gc::collect_young_within` and `gc::Frame::end` no longer collect while a `gc::no_collect` region is open on any thread (#366)

<!-- silent: #357 #358 #359 #360 #361 #362 #368 -->

## 0.2.3 (2026-12-14)

<!-- begin summary -->
Summary: Packages for more than one target: per-target native and C entries, bindgen that merges targets into `#[cfg]` items, js glue for wasm packages, and steadier frame-paced GC pauses.
<!-- end summary -->

<!-- begin highlights -->
### Highlights

- `target:` on `native` entries and lists of `c` blocks, so one manifest serves every target (#347)
- `nabi bindgen --target a,b,c` writes one bindings file for several targets, with what differs under `#[cfg(..)]` (#349)
- wasm32 packages can ship js glue modules that `nabi.mjs` loads with the program (#348)
- Frame-paced minor pauses are shorter and steadier: p99 under 1 ms in `pause/frame-goal` (#350)
<!-- end highlights -->

### Added

- `nabi bindgen --target a,b,c` merges the targets' bindings into one file, what differs under `#[cfg(..)]`; `--merge` merges files written one target at a time (#349)
- `target:` on `native` entries (`Dep::native`, `Dep::system`, `Dep::framework`); a build takes only the entries its target matches, the lock keeps them all (#347)
- `c` may be a list of blocks, each with an optional `target:`; a build joins the blocks its target matches (#347)
- Package js glue modules for wasm32-unknown-unknown (js: { modules } in nabi.nabion, load(wasm, { glue }) in nabi.mjs) (#348)

### Changed

- The `nabi bindgen --c-shim` file's first line names its target (#349)
- Minor collections find dirty large objects through the remembered set instead of reading every large object's cards, and unmap dead large objects after the pause (#350)
- The pause goal (`gc::set_pause_goal`, `gc::Frame`) sizes the young generation from timed fixed and per-byte costs that follow the slower recent collections, so `Frame::new(1.0)` keeps p99 under 1 ms in `pause/frame-goal` (#350)

### Fixed

- A dependency's #[export_name] function no longer fails the program's link with a duplicate symbol (#351)

<!-- silent: #346 #353 #352 #354 -->

## 0.2.2 (2026-12-13)

<!-- begin summary -->
Summary: Groundwork for games: a frame-paced collector, C bindings for SDL3 and WebGPU headers with constants and enums, `thread::sleep_until`, and clearer type errors.
<!-- end summary -->

<!-- begin highlights -->
### Highlights

- `bare::gc::Frame` runs minor collections at frame ends within a pause budget, and minor pauses no longer grow with old large objects (#338)
- `nabi bindgen` binds what SDL3 and webgpu.h need: `static const` values, `WGPU_*_INIT` initializers, filters by name or header, and shared modules (`--use`) (#337)
- `nabi bindgen` binds a named C enum as a Nabi enum; regenerated bindings that compared enum values to integers need small edits, or `--int-enum` (#343)
- `std::thread::sleep_until(deadline)` for fixed-rate loops (#342)
<!-- end highlights -->

### Added

- `bare::gc::Frame` paces the collector to a frame loop (minor collections at frame ends, within a pause budget), with `counters`, `last_pauses`, `allocated` and `thread_allocated` to watch it without a lock (#338)
- `nabi bindgen` binds `static const` scalars and macros that expand to a constant compound literal (e.g. webgpu.h's flags and `WGPU_*_INIT`) as `const`s (#337)
- `nabi bindgen --allow`, `--block`, `--allow-header`, `--block-header` and `--use <module>=<header>` choose what is bound and reuse another module's declarations (#337)
- `nabi bindgen --const-type <glob>=<type>` sets the type of macro constants (#337)
- `CPtr::cast`, `CStr::from_cptr`, `CStr::as_cptr` and `CString::as_cptr` (#337)
- `std::thread::sleep_until(deadline)` blocks until an `Instant` on the monotonic clock (#342)
- `nabi bindgen --int-enum <glob>` keeps matching enums as an integer alias and constants (#343)

### Changed

- Minor collections no longer walk every large object; their cost stays flat as old large objects pile up (#338)
- `nabi bindgen` comments function-like macros and other skipped declarations instead of dropping them, and prints a summary of what it skipped (#337)
- A type mismatch names a sum by the plain alias that names it, with a note on what it stands for (#341)
- `nabi bindgen` output opens with a `//!` module doc, so a `pub` bindings module no longer warns `plain_module_doc` (#342)
- `nabi bindgen` binds a named C enum as a `#[repr(<int>)]` Nabi enum with one variant per value; its enumerators stay `const`s of it (#343)

### Fixed

- `gc::set_pause_goal` sizes the young generation from a fitted cost model, so minor pauses stay near the goal (#338)
- `nabi bindgen --target <cross target>` reads the toolchain's own C headers when none are given (#337)
- `nabi bindgen --c-shim` includes the header by its path below the `-I` directory, not by its bare file name (#337)
- `NAN` and `INFINITY` macros bind as `f32::NAN`/`f64::INFINITY`; they were dropped before (#337)
- `pub use m::*` re-exports the `pub` functions of m's `extern` blocks (#341)
- `{}` given to a `Dict` or `Set` slot says it is an empty block and suggests `Dict::new()` / `Set::new()` (#341)
- A fieldless enum cast to an integer (`E::A as u8`) evaluates in a `const` (#343)

<!-- silent: #340 -->

## 0.2.1 (2026-12-12)

<!-- begin summary -->
Summary: API docs as one file for package sites, the language server for the browser, a compiler that runs about 3x faster under gVisor, and move-check and REPL fixes.
<!-- end summary -->

<!-- begin highlights -->
### Highlights

- `nabi doc --format nabion|json` writes a package's API as one file, and `nabi doc --sandbox` documents unvetted packages offline with includes confined to the package (#324)
- Each release ships the language server built for the browser, `nabils-<version>-wasm32.tar.gz` (#325)
- Nabic reuses at most `NABI_JOBS` worker threads per process; a small compile under gVisor runs about 3x faster (#331)
- wasm32-wasip2 programs exit with their own exit code (#328)
<!-- end highlights -->

### Added

- `nabi doc --format nabion|json` writes the package's API as one file, target/doc/<name>.api.<ext> (#324)
- `nabi doc --sandbox` for unvetted packages: includes confined to the package, offline, no toolchain handoff (#324)
- The language server for the browser, `nabils-<version>-wasm32.tar.gz` in each release: `nabils.wasm` and its host `nabils.mjs` (lsp/nabils_wasm/README.md) (#325)

### Changed

- Building Nabi from source needs Rust 1.100 (was 1.85) (#328)
- Nabic starts at most NABI_JOBS worker threads per process and reuses them, where it used to start threads for each parse and each parallel pass; on linux-gnu it grows each thread's malloc arena once, so a small compile makes about 7k syscalls instead of 28k and runs about 3x faster under gVisor (#331)

### Fixed

- An incremental build could link a function to another function's closure or `async` body after an edit, and crash (#326)
- A value made inside a loop body and sent was reported as sent on an earlier pass of the loop (E0105) when it came out of a branch, `catch` or `match` (#326)
- A fresh value from one arm of an `if` or `match` was reported as sent (E0105) when another arm sent the value it would have given (#327)
- A wasm32-wasip2 program exits with its own exit code, not only 0 or 1 (#328)
- A REPL cell that fails no longer loses a blocking job queued just before it; awaiting that job no longer hangs the session (#332)
- A REPL cell that fails while a new thread is starting, or while threads wait for the cell to begin, no longer crashes the session host later (Windows) or hangs the session (Linux) (#336)

<!-- silent: #322 #323 #330 #333 -->

## 0.2.0 (2026-12-10)

<!-- begin summary -->
Summary: Unix sockets move to `net::unix` and work on Windows, process groups are one `Command` method on every OS, and Windows ARM64 gets variadic C definitions and C ABI fixes.
<!-- end summary -->

<!-- begin highlights -->
### Highlights

- Unix domain sockets live in `net::unix` and `UnixListener` / `UnixStream` work on Windows 10 1803 and later (#302)
- `Command::process_group` works on every OS; Windows takes `process_group(0)` for a new group (#302)
- nabicc compiles variadic C function definitions for aarch64-pc-windows-msvc, and variadic calls there now match MSVC (#304, #314)
<!-- end highlights -->

<!-- begin migration -->
### Migration

- `use os::unix::net::{UnixListener, UnixStream, UnixDatagram}` becomes `use net::unix::{...}` (#302)
- `send_with_fd` / `recv_with_fd` (and `_async`) are now methods of `os::unix::net::UnixSocketExt`, which the prelude brings in on Unix: calls do not change (#302)
- `use os::unix::process::CommandExt` for `process_group` goes: call `cmd.process_group(pgid)` directly (#302)
- `os::windows::process::CommandExt::new_process_group()` becomes `process_group(0)` (#302)
<!-- end migration -->

### Added

- `net::unix::UnixListener` and `UnixStream` on Windows (AF_UNIX, Windows 10 1803+); `UnixDatagram` throws `Unsupported` there (#302)
- Variadic C function definitions (va_start, va_arg) on aarch64-pc-windows-msvc (#304)

### Changed

- `os::unix::net::{UnixListener, UnixStream, UnixDatagram}` moved to `net::unix` (#302)
- `send_with_fd`, `recv_with_fd` and their `_async` twins are the trait `os::unix::net::UnixSocketExt`, in the prelude on Unix (#302)
- `process_group(pgid)` moved from `os::unix::process::CommandExt` to `Command`; Windows takes only 0 (#302)

### Fixed

- Windows arm64 variadic calls with a 16-aligned 16-byte float struct passed later arguments one register off (#314)
- Windows arm64 variadic calls split a 9-16 byte struct starting at x7 between x7 and the stack, as MSVC does (#314)
- Nabicc on msvc targets laid out a packed struct holding a union or record with padding pieces too large (#314)
- A stack slot could share memory with one a dead store still wrote, corrupting a value at -O1 and above (#313)

### Removed

- `os::windows::process::CommandExt` and `new_process_group`; write `process_group(0)` (#302)

<!-- silent: #312 #315 #319 -->

## 0.1.15 (2026-12-09)

<!-- begin summary -->
Summary: Fixes a compiler crash at -O2 that broke release builds using the stats package, and variadic calls through function pointers.
<!-- end summary -->

### Fixed

- Nabicc passes variadic arguments correctly through a variadic function pointer (Apple arm64, wasm32) (#295)
- A dependent of a library that stores toolchain types in `any` no longer fails with E0034 on a private std path (#295)
- Tests/ and benches/ files named after a keyword (`gen.nabi`) build (#295)
- An internal compiler error at -O2 when value numbering joined an array an element read used (the stats package) (#300)

<!-- silent: #293 #297 #298 #299 #303 #308 #309 -->

## 0.1.14 (2026-12-08)

<!-- begin summary -->
Summary: A debugger, faster parallel builds, a collector that moves objects while programs run, TLS 1.2, browser programs on the JS event loop, and a much fuller language server.
<!-- end summary -->

<!-- begin highlights -->
### Highlights

- `nabi debug` is a Debug Adapter Protocol server over lldb-dap or gdb that builds before launch and stops on panics; panics print `at path:line` backtraces at every opt level (#271, #237)
- Hot reload moves to `nabi run --hot`, with `--release --hot` for optimized hot builds and `nabi run --watch` to rebuild and restart; `nabi dev` is removed (#292)
- The compiler uses `NABI_JOBS` threads for generic body checks and MIR optimization with the same output at any count, and rechecks only the generic bodies an edit touches (#284, #277)
- The optimizer gains global value numbering, heap-to-stack promotion, a new register allocator and vectorized float sums under `-C float-reassoc` (#272, #278, #281, #282)
- The collector marks on worker threads, keeps precise stack maps so roots stay in registers, and evacuates fragmented blocks concurrently behind `-C gc-load-barrier` (#279, #286, #285)
- `std::net::tls` speaks TLS 1.2 beside 1.3, picks certificates by SNI and runs over any stream, with AES and SHA-256 on hardware instructions (#274)
- Browser programs run on the JS event loop through `app.run()`, with `std::js::call` and `std::js::fetch` (#275)
- The language server finds references and renames across a package, and adds inlay hints, semantic tokens, code actions, call hierarchy and pull diagnostics (#218, #222, #224, #231, #241)
- New std: `fs::Watcher`, temp files and dirs, `std::terminal`, `Command::pty`, task groups, semaphores, `OnceCell` and `Lazy`, BLAKE3, Argon2id, base32 and percent encoding (#235, #238, #244, #225, #226, #232)
<!-- end highlights -->

### Added

- `nabi lsp` finds references and renames items across every file of the package, and across a package's library and executable (#218)
- Nabils inlay hints (inferred `let` and closure parameter types, parameter names at literal arguments), workspace symbols, go to implementation, go to type definition and call hierarchy (#222)
- `crypto::Sha1` (SHA-1, legacy, for protocols such as the WebSocket handshake) (#226)
- `hash::Crc32` and `hash::Crc32c` checksums (CRC-32 IEEE and CRC-32C Castagnoli) (#226)
- `crypto::Blake2b` (BLAKE2b, RFC 7693, keyed or not, 1 to 64 byte output) (#226)
- `crypto::Blake3` (BLAKE3 hash, keyed hash, derive_key and extendable output) (#226)
- `crypto::pbkdf2::derive` (PBKDF2-HMAC over any `HashAlgorithm`) (#226)
- `crypto::argon2` (Argon2id, RFC 9106, with checked `Params`) (#226)
- Language server semantic tokens class functions, methods, parameters, variables, types, fields and more, with declaration, readonly, static, async and modification modifiers (#231)
- Language server semantic tokens by range and as deltas (#231)
- Language server folding ranges, selection ranges, document highlights and document links (#231)
- Language server code lenses to run `fn main` and tests, for editors that run `nabi.run` / `nabi.test` (#231)
- `-Z time-passes` prints each compiler pass's wall time and peak RSS as a table on stderr (#221)
- `nabi fix` and editor quick fixes apply the compiler's suggestions for unknown names, types, fields, methods and imports, missing `try` and undeclared assignments (#223)
- `nabi test --format=junit` writes a JUnit XML report on stdout, with each test's output in `system-out` (#233)
- `nabi bench --save-baseline=NAME` and `--baseline=NAME` save results under the target directory and print each benchmark's change, with `--noise-threshold=PCT` (#233)
- Language server code actions organize imports, fill match arms, implement missing members, add derive, extract variable, extract function and inline variable (#224)
- Nabils completion docs via `completionItem/resolve`, call snippets with parameter names for clients that take snippets, and auto-import of items not in scope with the `use` line as an additional edit (#228)
- `str.display_width()` and `display_width_cjk()` (and on `char`) give terminal columns by Unicode East Asian Width, emoji sequences included (#232)
- `core::encoding::base32` with the RFC 4648 standard and base32hex alphabets, padded and unpadded, strict decoding (#232)
- `core::encoding::percent` for RFC 3986 percent encoding per URI part and form encoding with `+`, with decoding that rejects broken escapes and checks UTF-8 (#232)
- `DecodeErrorKind::InvalidUtf8` (#232)
- Core::sync Semaphore (acquire, acquire_async, try_acquire, add_permits, available) and Barrier (wait, wait_async, leader flag) (#225)
- Core::sync OnceCell (get, set, get_or_init) and Lazy for values set once and read from any thread (#225)
- Core::task TaskGroup with join_next, join_all, cancel_all and cancel on drop (#225)
- Task::within, a time limit on any future run inside the awaiting task, and task::interval, a fixed-grid ticker that skips missed ticks (#225)
- `fs::read_link` and `Dir::read_link` (#235)
- `FileTimes` and `set_times` / `set_symlink_times` on `Dir`, `File` and `fs`, plus `File::set_modified` (#235)
- `fs::TempFile` and `fs::TempDir`, removed on close or drop (#235)
- `File::mmap_mut` and `MmapMut` with `flush` (#235)
- `File::try_lock_shared` (#235)
- `fs::Watcher` and `fs::watch` (inotify, kqueue, ReadDirectoryChangesW) with debounced `WatchKind` events (#235)
- `AsyncRead` / `AsyncBufRead` for `io::Stdin` and `AsyncWrite` for `io::Stdout` / `io::Stderr`, which never block an executor thread (#238)
- `std::terminal` with `size()` and the `raw_mode()` guard, restored on drop, exit, panic and termination signals (#238)
- Panic backtraces print the source path and line of each frame (`at path:line`), at every opt level and without `-g` (#237)
- `std::backtrace` with `Backtrace::capture()` (follows `NABI_BACKTRACE`), `force_capture()` and `Frame` with name, file and line (#237)
- `TimeZone::local()` reads the system zone on Windows (CLDR name, its current rules or `$TZDIR`), Android (`persist.sys.timezone`) and in the browser (the JS host's `Intl` zone); WASI is `$TZ` or UTC (#240)
- `TimeZone::get` reads Android's packed `tzdata` file (#240)
- Language server reports diagnostics for every file of an open buffer's package, not only open buffers (#241)
- Language server serves pull diagnostics (textDocument/diagnostic, workspace/diagnostic) to clients that support them (#241)
- Language server settings checkOn, inlayHints, packageDiagnostics, cfg, features and lints via initializationOptions and workspace configuration (#241)
- Language server range formatting of the enclosing top-level items (#241)
- `net::resolve_async`, which looks names up on the blocking lane and stops the lookup when cancelled (Windows) (#242)
- `net::hostname` (#244)
- `Command::pty`, `Child::take_pty` and `process::Pty` (posix_openpt on Unix, a pseudo console on Windows) (#244)
- `Child::signal_group` and `ChildHandle::signal_group` (#244)
- `os::windows::process::CommandExt::new_process_group` (a new console process group plus a job object) (#244)
- `os::windows::process::ChildExt::send_ctrl_break` (#244)
- `CommandExt` `uid`, `gid`, `setsid`, `umask`, `rlimit` and `exec` on Unix (#244)
- `os::unix::process` `Resource`, `uid`, `euid`, `gid`, `egid`, `rlimit` and `set_rlimit` (#244)
- `send_signal(Signal::Terminate)` on Windows, as `TerminateProcess` (#244)
- Lint groups `correctness`, `suspicious`, `complexity`, `perf`, `style` and `pedantic`, usable wherever a lint name is (#248)
- Lints `needless_bool`, `identity_op` and `needless_format` (warn), `needless_return` and `too_many_params` (allow) (#248)
- REPL `:mir`, `:asm` and `:emit mir|asm|listing` print the code of a function, a type's methods or the last cell at the session's `:opt` level (#246)
- REPL `:bench [--iters=<n>] [--samples=<n>] <expr>` times an expression as `nabi bench` does, printing the median +/- MAD (#246)
- REPL Tab completion of `:` commands and their arguments, in the terminal and the Jupyter kernel (#246)
- `UdpSocket` and `Socket` join and leave IPv6 multicast groups by interface index, with `multicast_loop_v6`, `multicast_hops_v6` and `multicast_if_v6` (#239)
- `multicast_if_v4`, and getters for `multicast_loop_v4` and `multicast_ttl_v4` (#239)
- `set_tos` / `tos` on `UdpSocket`, `TcpStream` and `Socket` (`IP_TOS`, `IPV6_TCLASS` on IPv6) (#239)
- `keepalive`, `keepalive_interval` and `keepalive_retries` on `TcpStream` and `Socket` (#239)
- `peek` and `peek_from` with async twins (#239)
- `nabi tree` shows the dependency tree, with --depth, --invert and features (#250)
- `nabi outdated` lists locked registry packages with newer compatible or latest versions (#250)
- `nabi vendor` copies dependencies into vendor/ and `vendor: "<dir>"` in nabi.nabion builds from them (#250)
- `nabi owner` lists, adds and removes a package's owners and accepts invitations (#250)
- `nabi watch` reruns a command (default check) when the package's sources change (#250)
- A const may call the program's own functions that are not `const fn` when they need nothing of the run time; errors name the call chain (#251)
- `nabi search` uses the registry's search API: descriptions and keywords match, every word of the query, in the registry's order; it takes `--registry <url>` (#252)
- `nabi publish` from a package below the repository root, written as `path` in the index line (#252)
- Nabils completes nabi.nabion and nabi.lock keys, and dependency names, versions and features from the cached index (#254)
- Nabils hover on a nabi.nabion dependency shows its latest version and description (#254)
- Sparse HTTP indexes, `sparse+https://..` as an index url or mirror, fetched file by file with ETag / Last-Modified revalidation (#255)
- Nabicc compiles `__int128` and `unsigned __int128`, passed and returned across calls as clang does on x86-64 and AArch64 (#256)
- Nabicc defines thread-local variables (`_Thread_local`, `__thread`, block-scope `static _Thread_local`) with the target's TLS (#256)
- Nabicc compiles block-scope variable length arrays, freed when their block is left (#256)
- Nabicc compiles `alloca`, `__builtin_alloca` and `alloca_with_align`, freed when the function returns (#256)
- `std::notebook` in `nabi jupyter`: `show` / `update` for display ids and `update_display_data`, and comms (`open`, `send`, `recv`, `close`, `comm_info_request`) (#257)
- Interrupting a cell that is still compiling, in the Jupyter kernel (`interrupt_request`, `SIGINT`) and the terminal REPL (Ctrl-C) (#257)
- Wit resources declared by a world, imported and exported (#258)
- A clear error for wit flags with more than 32 members (#258)
- Objective-c variadic methods (`...`, objc::VarArg) (#258)
- Objective-c methods returning blocks, as closures (#258)
- `nabi test --coverage` counts the lines of the package the tests run and writes `lcov.info` and an HTML page under the target directory's `coverage/`, with a summary of the missed lines (#260)
- `nabi test --format=junit` puts a failed test's output in its `<failure>` element too (#260)
- Std::fs File async reads and writes use io_uring on Linux and IOCP on Windows for overlapped handles, with the blocking lane as fallback (#262)
- Child::wait_async waits in the I/O driver (pidfd, kqueue EVFILT_PROC, Windows thread-pool wait) instead of a lane thread (#262)
- NABIR_IO_LANE=1 forces async file I/O and child waits onto the blocking lane (#262)
- X86_64-apple-darwin (Intel Macs) as an in-progress target, built by the native backend and linked by nabild, tested under Rosetta 2 (#270)
- Objective-C messages returning a struct in memory go through objc_msgSend_stret on x86_64-apple-darwin (#270)
- Nabi debug, a Debug Adapter Protocol server over lldb-dap or gdb 14+ that builds a .nabi file or package before launch, loads the formatters and stops on panics as exceptions (#271)
- The runtime calls nabi_debug_panic on every panic, with the message in nabi_debug_panic_message, for debuggers to break on (#271)
- The lldb formatters show a T | none holding a value as the value (#271)
- `--crate-type=cdylib` and `--crate-type=plugin` for i686, armv7, riscv64gc, powerpc64le and s390x glibc Linux (#273)
- Linker error for local exec or local dynamic TLS in a shared object (#273)
- Global value numbering across joins: values every way into a block computed are reused (#272)
- Repeated calls of pure functions with the same arguments and no write between are computed once (#272)
- Method calls on `any` values whose type is known at the call call that type's method directly and may be inlined (#272)
- Wasm32-unknown-unknown programs run on the JS event loop through nabi.mjs `run()` / `app.run()` where the engine has JSPI: sleeps and idle waits no longer block or spin (#275)
- `std::js::call` awaits a JS function the page hands the host (`load(wasm, { functions })`) (#275)
- `std::js::fetch` with `Request` / `Response`, through the host's `fetch` (#275)
- Nabi.mjs `imports` option for a program's own `wasm_import_module` externs, and `canSuspend` (#275)
- A browser program whose only thread waits for nothing ends with the deadlock error instead of spinning (#275)
- TLS 1.2 client and server in std::net::tls, opt-in through `min_version: TlsVersion::Tls12`: ECDHE-ECDSA / ECDHE-RSA with AES-GCM and ChaCha20-Poly1305, X25519, extended master secret and secure renegotiation required, downgrade protection (#274)
- `ServerConfig::certificates` and `CertifiedKey`: the server picks its certificate chain by SNI (#274)
- `negotiated_version()` and `cipher_suite()` on tls::Client and tls::Server (#274)
- `Client::with_stream` / `Server::with_stream` and their async forms run TLS over any stream (#274)
- AES and SHA-256 run on AES-NI / SHA-NI and ARMv8 crypto instructions where present; `core::crypto::hardware_paths()` and `NABI_CRYPTO_SOFT=1` (#274)
- Heap objects that do not outlive their function and hold no GC reference live in the stack frame at -O2 and -O3 (#278)
- Allocations used on only some ways out of a block are made only on those ways at -O2 and -O3 (#278)
- `-v` reports how many generic body checks were reused (#277)
- `-C float-reassoc` lets vectorized loops add float sums in lanes (off by default; sums keep program order without it) (#282)
- Functions that hold a `bare::ptr` beside GC values are optimized (inlined, simplified, hoisted) (#283)
- Raw pointer reads are reused and forwarded from raw writes, dead raw writes are removed, invariant raw reads leave loops (#283)
- Concurrent evacuation of fragmented blocks while mutators run, behind `-C gc-load-barrier` (every module built with it); `NABIR_GC_CONCURRENT_EVAC=off` turns it off (#285)
- `bench.py --flags` passes extra nabic flags to the benchmarks (#285)
- `NABI_JOBS` sets how many threads the compiler uses; `1` builds on the compiling thread only, and any count builds the same output (#284)
- Precise gc stack maps on native targets: stack roots may stay in registers between safepoints, and evacuation moves objects held by exact stack roots (#286)
- NABIR_GC_EVAC=poison, which evacuates every movable object at each stress collection and poisons the old copies (#286)
- Nabi run --watch rebuilds and restarts the program on each saved change (#292)
- Nabi run --release --hot hot-reloads an optimized build under the hot-reload rules (#292)
- `nabi run --bin <name>` (#292)

### Changed

- `nabi lsp` refuses to rename an item of a dependency or the standard library from any file, saying where it is defined (#218)
- Language server text sync is incremental (#231)
- Nabils ranks completion items locals first, then items, names in scope and keywords, then auto-imports (#228)
- A cold build collects the standard library's items ~45% faster and peaks ~95 MiB lower (#229)
- `nabic` checks for uses after hand-off faster in a function over a recursive value (an `examples/interp` library rebuild's check: 0.52 s to 0.29 s) (#236)
- `Mmap::as_bytes` is `unsafe`, since the view does not keep the mapping alive (#235)
- A `$TZ` zone name that no tz database here has is the platform's zone when that has the same name, instead of UTC (#240)
- `TcpStream::connect_async` and `tcp_connect_async` resolve off the worker and connect with Happy Eyeballs (RFC 8305), closing the losing attempts (#242)
- `nabi lint --list` prints the lints by group (#248)
- `read_vectored` / `write_vectored` on `TcpStream` and `Socket` move all buffers in one call (#239)
- A heap const (`List`, `Dict`, `StrBuf`, ..) is computed once at compile time and copied at each use instead of being rebuilt by its initializer (#251)
- Module descriptors set the new flag FULL_HASH (16); NABIHIR meta carries the optional full package hash (#253)
- `nabi publish` needs only the package's own directory committed, not the whole work tree (#252)
- Range analysis runs longer to a fixed point, so more overflow checks are removed (#272)
- Generic body checks replay from the incremental store per body; an edit rechecks only the bodies that read what changed (#277)
- Const fns and trait default bodies are kept by the incremental type-check cache (#277)
- Concurrent gc marks run on the NABIR_GC_WORKERS threads beside the marker thread; the final pause marks in parallel (#279)
- Gc evacuation fixes references on the worker threads (#279)
- NABIR_GC_STATS marker cpu includes the worker threads' concurrent marking (#279)
- Values left in memory take a register's hole in a block or loop that uses them, with copies on the edges (#281)
- Generic body checks run on worker threads (#284)
- MIR optimization uses up to `NABI_JOBS` threads instead of 4 (#284)
- Hot reload is nabi run --hot; target/dev is now target/hot (#292)
- Nabic --hot accepts every -O level (#292)
- `Client::with_stream`, `Server::with_stream` and their `_async` forms take a `Send` stream (#294)

### Fixed

- In the REPL, a value printed after `print` output that did not end its line starts a new line (#145)
- `fs::sync_dir` and `Dir::sync` no longer throw on WASI targets (#147)
- `reflect::cast` of a value with a type error reports that error instead of crashing the compiler (#152)
- `set_ttl` and `ttl` on an IPv6 socket set and read its hop limit (#215)
- The runtime's CPU count (executor workers, GC markers, task::cpu_count) honours the CPU affinity mask and cgroup CPU quotas (#216)
- Every codegen error is reported at its own location, and internal codegen failures are reported as internal compiler errors (#220)
- Language server call hierarchy finds callers on Windows when the client writes the path with forward slashes (#227)
- Package archives whose links point outside the unpacked tree are refused, also for registry source archives (#234)
- A version requirement at the largest version number is refused instead of overflowing (#234)
- The language server no longer allocates a message's claimed Content-Length before it arrives (#234)
- JSON input nested deeper than 512 levels is refused instead of overflowing the stack (#234)
- The language server checks `nabi.lock` as NABION data instead of compiling it as Nabi source (#243)
- Plugin descriptors carry the full package hash, and the loader refuses a package whose full hash differs from the provided one even when the 8-digit hashes match (#253)
- Exports drop borrowed handles of imported wit resources before returning (#258)
- Imported objective-c block parameters whose result is nullable (#258)
- `nabi bench --baseline` compares a bench whose saved median is 0 instead of calling it new (#259)
- Data race in the collector's parallel mark when a phase ends (#264)
- A type registration leaked per plugin unload, and a failed hot reload's error texts (#264)
- An async wait on a sync primitive or fd that found itself ready after parking left its parking entry behind until the task finished (#267)
- A data race in the gc between a mark assist and the marker (#279)
- Targets/android/adb.sh passes PWD, the directory the program runs in on the device (#276)
- Lldb stops at the first line of a function built with `-g`, not a later one, on arm64 (#280)
- -O2 reused a value computed from an addressed local across a write through its pointer (#283)
- A macOS cdylib built at -O2, -O3 or --release exports its #[export_name] functions again (#288)
- Llvm-dwarfdump --verify no longer reports wrapped address ranges in linux executables built with -g (#289)
- Gdb before 16 prints a tuple variant of a sum as Shape::Rect(3, 4), not with 0: and 1: field names (#290)
- Lldb and gdb stopped at a panic on Linux arm64 now unwind out of the runtime to the code that panicked (#291)
- `std::net::tls::Client` and `Server` are `Send` again, so a pool task (`task::spawn`) can run a TLS handshake (#294)
- A type left without `Send` by a conditional `unsafe impl` is explained by the type argument that is not `Send` (#294)

### Removed

- Nabi dev; hot reload is nabi run --hot (#292)

<!-- silent: #144 #146 #148 #150 #217 #219 #247 #249 #261 #263 #266 #268 #287 -->

## 0.1.13 (2026-12-04)

<!-- begin summary -->
Summary: A REPL that keeps values by their public types and says why a cell crashed, and errors that state only Nabi's own rules.
<!-- end summary -->

<!-- begin highlights -->
### Highlights

- The REPL keeps values whose types come from a package's private modules, runs package functions taking `any Trait`, and names the function a crashed cell died in (#135, #136, #137, #138)
- Errors no longer special-case other languages' forms (`let mut`, `++`, `null`, `Vec`, ...); they are ordinary errors, and E0012 is no longer reported (#142)
<!-- end highlights -->

### Added

- Hints for `Map`, `ArrayList`, `Dictionary`, `++i`, `.length` in more places, `forEach`, and out of range integer literals (#139)
- Hints for `list.add(x)`, `dict.key`, a bare value in a `Result` slot, and assigning a value of another type (#140)
- Hints for `console.log`, `Math.*`, `string`, `T[]`, indexing or measuring an iterator, `join` on non-text items, and arithmetic on a whole list (#141)

### Fixed

- The REPL keeps a value whose type comes from a private module by its public path, so cells after `10g + 10.2kg` no longer fail with E0034 (#135)
- In the REPL, a package function taking `any Trait` (like `sparse::cg`) no longer crashes the cell (#136)
- In the REPL, a comment after a statement's `;` no longer turns it into a parse error (#136)
- In the REPL, a cell that crashes says how (signal or exception, address) and in which function, instead of "the cell failed" (#137)
- In the REPL, a method chain split over lines starting with `.` is one cell in piped input, `:load` and Jupyter (#137)
- A debugger's `b main` on a macOS program built with `-g` could also find the runtime's REPL entry (#138)
- In the REPL, a crash in a method names it `Type::method` (#138)
- The REPL says when a value is an iterator and how to see its items, and no longer joins `n--` with the next line (#139)
- Method-call errors number arguments from the first one after the receiver, and indexing errors say "the index" instead of naming `index` (#140)
- The REPL says when a value has no `Debug` instead of printing a bare type name (#140)
- Parse errors in an f-string hole name the token they found (#141)

### Removed

- Errors and helps that named forms from other languages (`let mut`, `++`, `? :`, `def`, `null`, `Vec`, `.length`, `unwrap`, ...); those are ordinary errors now, and E0012 is no longer reported (#142)

<!-- silent: #133 -->

## 0.1.12 (2026-12-01)

<!-- begin summary -->
Summary: A REPL that starts with the official packages, completes only what the session has in a readable list, and saves scripts `nabi run` can run.
<!-- end summary -->

<!-- begin highlights -->
### Highlights

- `nabi repl` and the Jupyter kernel start with every official package the toolchain carries: `use json;` works at once, nothing is built until a cell uses it, and `--packages` picks them (#129)
- Packages with dependencies (`table`, `stats`) link in the REPL, and `:deps`, `:remove` and `:doc json` show and manage them (#128)
- Cells need no `try`, and `:save` adds it back so the saved script runs with `nabi run` (#127, #131)
<!-- end highlights -->

### Added

- `nabi repl` in a library package loads it (#127)
- A REPL cell's throwing call needs no `try`; an error is printed (#127)
- `:doc` on a package, a module, a type or a method, before the package is added (#128)
- `:deps` and `:remove` in the REPL; `:vars` lists the packages (#128)
- `nabi deps --format json` package records have `direct` (#128)
- `nabi repl` and the Jupyter kernel start with every official package the toolchain carries, built on first use and never written to a manifest; `--packages <names>` picks them (`none`: none) (#129)
- The Jupyter kernel reports completion kinds (#129)
- `:vars` and `:deps` list the session's packages (#129)
- `nabi jupyter install --packages <names>` keeps the kernel's session packages; `--name <id>` installs several kernels side by side (#131)

### Changed

- A REPL cell or `:doc` that uses an official package the session lacks says how to add it (`:add <name>`) instead of adding it (#129)
- REPL completion lists only the session's packages (#129)
- REPL completion lists candidates in columns with their kinds, and cuts a long list with a count (#129)

### Fixed

- Install.ps1 works from Windows PowerShell started inside PowerShell 7, and the documented line forces TLS 1.2 for irm (#116)
- A REPL cell with `try` at its top level keeps its bindings (#127)
- The REPL links a package that has dependencies, and several packages at once (#128)
- A REPL cell whose package does not link fails instead of hanging (#128)
- `use json;` and `use json as j;` add an official package (#128)
- `use units::` and `units::` complete in the REPL and the Jupyter kernel (#129)
- REPL and language server path completion lists `pub use` re-exports (#129)
- REPL `:save` adds `try` to throwing calls a cell ran without it, so `nabi run` runs the script (#131)

<!-- silent: #114 #130 -->

## 0.1.11 (2026-11-29)

<!-- begin summary -->
Summary: Status output in the logo's pink, csh and tcsh in the installer, HTTPS with TLS 1.2 for every download, and a package index mirror for places where GitHub is slow.
<!-- end summary -->

### Added

- The installer sets up csh and tcsh (`~/.nabi/env.csh`) (#107)
- An install from a mirror (NABI_DIST) keeps using it for nabi toolchain update, and sets up the package index mirror on dist.nabi-lang.org (#110)

### Changed

- Status words (`Compiling`, `Finished`, ...) are the logo's pink (#109)
- The installer's status words use the logo's pink (#107)
- The installer downloads over HTTPS with TLS 1.2 or newer only (#107)
- Nabi toolchain downloads over HTTPS with TLS 1.2 or newer only (#108)

<!-- silent: #106 #111 #112 -->

## 0.1.10 (2026-11-29)

<!-- begin summary -->
Summary: Checking code with recursive types, such as trees and interpreters, is many times faster: seconds become a fraction of a second.
<!-- end summary -->

### Fixed

- Checking a function with a large match over a recursive type is several times faster (#103)
- Checking a recursive function over a recursive type (a tree, an interpreter's values) takes a fraction of a second, not several seconds (#104)

<!-- silent: #101 #102 -->

## 0.1.9 (2026-11-28)

<!-- begin summary -->
Summary: Ten example programs in `examples/`, `filter_map` and `is_terminal` in std, typed derive attribute values, and fixes found while writing them.
<!-- end summary -->

<!-- begin highlights -->
### Highlights

- A match arm after a block arm needs no comma: `0 => {}` then `-1 => ..` is two arms. An operator after a block-like arm body (`x => if c { a } else { b } + 1`) now ends the arm at its `}`.
- A field write lost on a copy (E0057) is an error in a package's library too, and a new `borrowed_ref_call` warning catches a `ref self` call on a borrowed `Drop` parameter.
- New lint `unused_fields`; `nabi fmt` now sorts the names inside `use a::{..}`, so `nabi fmt --check` may ask to reformat existing code.
- A `List<T>` passes where a `Slice<T>` is expected, as it already did for `SliceMut<T>`.
<!-- end highlights -->

### Added

- `is_terminal()` on `Stdin`, `Stdout`, `Stderr` and `File` (#92)
- ANSI escapes work in Windows consoles: the runtime turns on virtual terminal processing for console output at start (#92)
- `Iterator::filter_map` (#92)
- `join` on `[str; N]` and `Slice<str>`; `[T; N]` is `IntoIterator` (#92)
- `IoError` is in the prelude (#92)
- A `List<T>` where a `Slice<T>` is expected is passed as a view of the whole list (#92)
- `Dir::sync` is public, and `fs::sync_dir(path)` (#92)
- `nabi add` takes several packages (#90)
- `nabi build -v` shows the nabicc commands of `c.sources` (#90)
- Warning `borrowed_ref_call`: a `ref self` call on a borrowed `Drop` parameter, whose change is lost; it says to take `ref x` (#95)
- `@derive_attr(attr, key)` / `@has_derive_attr(attr, key)` read one `key = value` of a field's derive attribute, and declared keys take `key = literal` (#96)
- Lint `unused_fields` for a private struct field that is never read (#96)

### Changed

- `nabi fmt` sorts the names inside a `use a::{..}` group (#90)
- `nabi bindgen` writes C integer types as `c_int` etc. and `void *` as `CPtr<c_void>` (#90)

### Fixed

- `nabi fmt` before the first build no longer fails on a dependency's operators: it fetches the dependency first (#71)
- Stdout written to a pipe or file is no longer lost when SIGTERM, SIGINT or SIGHUP (Windows: Ctrl-C, Ctrl-Break, console close) ends the process (#88)
- `set_len` on a `File::append` handle no longer fails with access denied on Windows (#88)
- `nabi test` builds `tests/` against the library only in a package with both `src/lib.nabi` and `src/main.nabi` (#89)
- A match arm after a block arm (`0 => {}` then `-1 =>` or `("b", 1) =>`) parses as its own arm (#93)
- A tuple type pattern `(k, v): (str, str) =>` parses in a match arm, as in `if let` (#93)
- Let-else takes an or-pattern (`let A(s) | B(s) = t else { .. };`) (#93)
- `x is E::V(_)` gives a clear error that says to write `x is E::V` or `if let` / `match` (#93)
- E0100 on type patterns against `any | none` and E0102 say what to write (#93)
- `nabi fmt` lines up a multi-line `catch` chain (#90)
- An unchanged C source of a package compiles again on every Windows build (#90)
- The Windows C headers error from another host says to build on Windows (#90)
- The cannot-run message for another OS names its first option (#90)
- `reflect::cast::<T>` and `Field::get_as::<T>` read the `T` a `T | none` field holds, and `set_field` on a `T | none` field takes a `T` (#91)
- Debug builds give a large `match` a stack frame of about one arm's temporaries, not the sum of all arms (#94)
- A trait default method on a generic impl (`!=` from `PartialEq` on `impl<V> PartialEq for P<V>`) compiles in a `const` and at run time (#95)
- A field write lost on a copy (E0057) is an error when the package's library is built, as in an executable (#95)
- An error in derive-generated code points at the use (`in this #[derive(X)]`) and the field it came from (#96)
- `--emit=expansions` shows macro calls inside an expansion expanded (#96)
- `if try? f() is T` and an operator after `try .. catch` get a help that says what to write (#96)
- A type mismatch on a derive attribute's value or a macro's result no longer names the macro in its help (#96)

<!-- silent: #69 #86 #98 #100 -->

## 0.1.8 (2026-11-28)

<!-- begin summary -->
Summary: The `units` package 0.1.2 bundled, which converts with `->` (`5km -> mi`).
<!-- end summary -->

<!-- silent: #67 -->

## 0.1.7 (2026-11-28)

<!-- begin summary -->
Summary: Operators can bind `->`, so unit conversions read `bag -> g` with no Unicode arrow to type.
<!-- end summary -->

### Added

- `#[infix("->", like = "|")]` binds `->` between two values, so `bag -> g` converts; a return type keeps `->` (#65)

<!-- silent: #62 #63 #64 -->

## 0.1.6 (2026-11-27)

<!-- begin summary -->
Summary: Clearer errors for mixing units, and the `units` package 0.1.1 bundled.
<!-- end summary -->

<!-- begin highlights -->
### Highlights

- `10kg + 3m` now says that `Mass` and `Length` are two different types, instead of suggesting a `Quantity<f64, 0, 1, 0, 0, 0, 0, 0>` to write. Help notes name types by the aliases the message uses.
- The bundled `units` package is 0.1.1: converting to `g`, `cm`, `mm` or `ms` is exact where the value allows, so `10.54kg → g` is `10540 g`.
<!-- end highlights -->

### Fixed

- Adding two values whose types differ only in const parameters (`10kg + 3m`) no longer suggests changing an element type; the help says they are different types (#60)

<!-- silent: #56 #57 #59 -->

## 0.1.5 (2026-11-24)

<!-- begin summary -->
Summary: Fixes the 0.1.4 regression that stopped the `table` package from building.
<!-- end summary -->

<!-- begin highlights -->
### Highlights

- In 0.1.4, `x ?? d` inside a branch where `x is none` or `x != none` had narrowed `x` failed with E0064, which 0.1.3 accepted. The `table` package hits this, so it and every project that depends on it failed to build. It compiles again; update with `nabi toolchain update`.
<!-- end highlights -->

### Fixed

- `x ?? d` compiles again inside a branch where `x is none` or `x != none` narrowed `x`, so the `table` package builds on 0.1.5 (#54)

<!-- silent: #53 -->

## 0.1.4 (2026-11-24)

<!-- begin summary -->
Summary: Pattern and inference fixes, and errors that say what to write instead.
<!-- end summary -->

<!-- begin highlights -->
### Highlights

- An f-string or print hole whose type cannot be inferred, such as a recursive call, is now an error; it used to print nothing. Holes are also formatted left to right.
- `..` works in every tuple and tuple struct pattern (`(a, ..)`, `(h, ..rest)`, `Pair(a, ..)`) in `match`, `if let` and `let`.
- `x is none` narrows like `x == none`, and a catch-all arm after `none =>` has the remaining type.
- Errors for habits from other languages (truthiness, `for` over a `str`, tuple indexing, `'text'`, a keyword as a name, `self::f`, refutable `let`, `?` in a `()` function) say what to write instead, and a mistyped option of any `nabi` command names the closest one.
<!-- end highlights -->

### Fixed

- `nix profile install github:nabi-lang/nabi` installs the current release (#18)
- Tuple rest patterns (`(a, ..)`, `(h, ..rest)`) work in `match` and `if let`, not only `let` (#22)
- A keyword used as a name gives E0021 with the `r#name` help for every keyword (#22)
- `self::f` reports that paths start at the name and suggests `f` or `pkg::f` (#22)
- A bare type pattern (`i32 =>`) is no longer warned as an unused variable (#22)
- An f-string or print hole whose type cannot be inferred is an error instead of printing nothing (#45)
- F-string holes are formatted left to right, so a later hole that changes a value no longer changes an earlier one (#45)
- `x is none` narrows `x` like `x == none` (#45)
- A plain value passed to a `T | none` parameter infers `T` (#45)
- A catch-all binding after a `none =>` arm has the remaining type (`i32`, not `i32 | none`) (#45)
- `..` works in tuple struct patterns (`Pair(a, ..)`) in `match` and `let` (#46)
- A closure with the wrong number of parameters is one error, suggesting `|(k, v)|` when the one argument is a tuple (#46)
- A type pattern (`while let x: i32 = it.next()`) fixes the type of an unsuffixed literal (#46)
- A refutable type pattern in `for` or `let` explains that it must always match (#46)
- `ParseError::position` is the byte where parsing failed (#46)
- Inf and NaN are right-aligned under a width, like other numbers (#46)
- A malformed dynamic format spec panics with its source location (#46)
- Clearer help for ambiguous `consume`, `let _ = File::open(..)`, `Set<f64>`, `fs::read_to_str` on bad UTF-8 and `fs::copy` into a directory (#46)
- `nabi init --script` writes `nabi_version` and the toolchain pin, runs `git init` and prints the next command (#46)
- A mistyped option of any `nabi` command names the closest one, including `run`, `test`, `bench`, `check` and the global options (#47)
- `nabi version` and options before the command report unknown options instead of ignoring them (#47)
- `nabi run x.nabi arg` says how to pass the argument to the program (#47)
- In `-> some Iterator<Item = i32>`, literals of the returned value (`0..3`, `[1, 2].iter()`) are `i32` (#49)
- Errors for common habits from other languages say what to write instead (truthiness, `for` over a `str`, tuple indexing, single-quoted strings, `f"{}"`, untyped `const`, `1_u8`, a dropped last value, `if` without `else`, run-time array lengths) (#49)
- The help for a shift count of another type converts the count, not the shifted value (#49)
- Refutable `let`, chained `if let`, `?` in a function returning `()`, an empty `try`, the orphan rule, mixed value enums, a missing `await`, a wrong trait path and `[v; N]` for a `List` get help that says what to write (#49)

<!-- silent: #19 #1 #21 #23 #48 #51 -->

## 0.1.3 (2026-11-22)

<!-- begin summary -->
Summary: `nabi audit` checks the packages pinned in `nabi.lock` against the registry's security advisories.
<!-- end summary -->

<!-- begin highlights -->
### Highlights

- `nabi audit` reads `nabi.lock` and reports each pinned package that a packages.nabi-lang.org advisory affects, with the advisory ID, summary, severity and the version to update to (for example `nabi update json`). It exits 0 when nothing is affected, 1 when something is, and 2 when it cannot check, so CI can run it as a gate.
- `--json` prints machine-readable output, `--ignore <ID>` skips an advisory, and `--offline` uses only the cached advisory list. The list is cached for an hour; without a network, an older cache is used with a warning. Path and git dependencies are skipped and listed as not checked.
<!-- end highlights -->

## 0.1.2 (2026-11-22)

<!-- begin summary -->
Summary: A fix release: packages whose types go through `any`, such as `spatial` and `sparse`, build again as dependencies.
<!-- end summary -->

<!-- begin highlights -->
### Highlights

- 0.1.1 failed to build a project that depends on `spatial` ("cannot find type `spatial::euler::EulerOrder`"), or on `spatial` and `sparse` together ("cannot find trait `sparse::Preconditioner`"). The code `nabic` writes for a package's types stored in `any` now names them as that package sees them, and a package no longer carries that code for packages it does not depend on.
- `any ::dep::Trait` parses as an `any` bound again; with a renamed dependency, `any al::Trait` failed with "cannot find type `any::alpha::Trait`".
- Changing only which dependencies a package sees now rebuilds it; before, the build reused a stale result.
<!-- end highlights -->

## 0.1.1 (2026-11-22)

<!-- begin summary -->
Summary: A fix release: each package now sees only its own dependencies, and the toolchain bundles the updated official packages.
<!-- end summary -->

<!-- begin highlights -->
### Highlights

- A package sees only the packages it depends on, under the names it gives them. Before, a bare `x::` path could resolve to any package in the build graph, so `table` 0.1.0 failed to build next to the `csv` package. When a dependency and a child module share a name, `x::` is now an error that names both and says to write `::x::..` or `pkg::x::..` (#11).
- The bundled official packages: `table` 0.1.3 (builds in any graph, docs without a `plot` cycle), and `autodiff`, `linalg`, `ode`, `optimize`, `signal`, `sparse` and `stats` 0.1.1, whose tutorials moved into their API docs at docs.nabi-lang.org/packages.
<!-- end highlights -->

## 0.1.0 (2026-11-22)

<!-- begin summary -->
Summary: The first release of Nabi: the compiler, the `nabi` package tool, the language server, the runtime, the standard library and 20 official packages, with Nabi's own code generator and linker for 17 supported targets and release archives for 8 hosts.
<!-- end summary -->

<!-- begin highlights -->
### Highlights

- One toolchain with no LLVM and no system linker: `nabic` generates machine code and links it itself, and each archive ships the runtime of every supported target (the Apple ones in the macOS archive), so `--target <triple>` cross-compiles to the Linux, FreeBSD, Windows, Android and wasm32 targets from any host (Android links with the NDK).
- 17 supported build targets, and release archives for 8 hosts: macOS on Apple Silicon, Windows 11 on x86_64 and aarch64, Linux on x86_64 and aarch64 (glibc, and static musl), and FreeBSD 14 on x86_64.
- `nabi` runs the whole workflow: `new`, `build`, `run`, `test`, `bench`, `fmt`, `lint`, `doc`, `repl`, dependencies with `nabi.lock`, `publish` to the package registry at packages.nabi-lang.org, `toolchain` to install and switch versions, and `bindgen` for C headers.
- 20 official packages on packages.nabi-lang.org (`json`, `http`, `regex`, `toml`, `csv`, `markdown`, `table`, `stats`, `linalg`, `plot` and more) come with the toolchain: code that uses one gets it added to its manifest on first use, with no network.
- `nabils` (`nabi lsp`) for editors, with extensions for VS Code, Vim and Zed; a REPL and a Jupyter kernel (`nabi jupyter install`).
- A generational, moving garbage collector that works with threads; async tasks; a standard library with collections, files, processes, and networking with TLS.

### Platforms

- Supported build targets: x86_64 and aarch64 Linux (glibc, and static musl), macOS on Apple Silicon, x86_64 and aarch64 Windows, x86_64 FreeBSD, i686 Linux and Windows, armv7 Linux (glibc, and static musl), `wasm32-wasip2`, `wasm32-wasip1-threads` and `wasm32-unknown-unknown`, Android on x86_64 (`x86_64-linux-android`, the emulator) and the iOS simulator (`aarch64-apple-ios-sim`).
- Six targets are in progress and come in a later release: Android and iOS devices (`aarch64-linux-android`, `aarch64-apple-ios`), riscv64, powerpc64le and s390x Linux, and `riscv32imac-unknown-none-elf`. `--target` refuses them and names what to build for now.
- Apple targets build only on macOS, with the Xcode Command Line Tools SDK (the iOS simulator with Xcode's iOS SDK).

### Compatibility notes

- Before 1.0 the minor version is the breaking slot: 0.2.0 may break code written for 0.1, while 0.1.x releases add features and fixes without breaking it. Only the latest series gets fixes.
- Programs linked for the `-gnu` Linux targets need glibc 2.34 or newer. On an older system the installer picks the static musl archive.

### Known limits

- The TLS stack and the cryptography in `core::crypto` are Nabi's own code and have had no external audit. Treat them as experimental.
- Releases are signed: `SHA256SUMS` with minisign (key `B33E6FE61BE5314C`, `keys/release.pub`), which `nabi toolchain install` / `update` require and `install.sh` / `install.ps1` check when `minisign` is on PATH, plus GitHub build provenance and SBOM attestations. The binaries themselves are not code-signed (no macOS notarization, no Windows Authenticode): Gatekeeper and SmartScreen warn about an archive downloaded with a browser; the `curl | sh` and `irm | iex` installers are not affected.
- Only the registry's maintainers can publish packages for now; anyone can sign in and use them.
- The toolchain's build cache is capped at 5 GiB; `NABI_CACHE_MAX_SIZE` changes the cap (`off`: none).
<!-- end highlights -->

