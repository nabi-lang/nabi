# Changelog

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

