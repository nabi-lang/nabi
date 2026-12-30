# CI

`.github/workflows/ci.yml` and `.github/workflows/nightly.yml` (GitHub Actions). Changes to docs or Markdown alone run `lint` only; a newer run of
the same branch and event cancels the older one.

Jobs are named here by their ids; GitHub shows each job's `name:`, which puts the matrix values in
parentheses in the order host, target, level, shard: `check` is `Check and build tests (linux-x64)`, `corpus`
is `Test corpus (linux-x64, -O0, 1/4)`, `cross` is `Test corpus (linux-x64, x86_64-unknown-linux-musl, -O0)`,
`ci-gate` is `CI gate`. `scripts/release/jobs.sh` writes the same names.

## Tiers

| Event                                       | Hosts                                                           | Jobs                                                                                   |
| ------------------------------------------- | --------------------------------------------------------------- | -------------------------------------------------------------------------------------- |
| pull request                                | linux-x64, windows-x64                                          | `check`, `test`, `corpus` at `-O0`                                                     |
| merge queue (`merge_group`), push to `main` | linux-x64, linux-arm64, macos-arm64, windows-x64, windows-arm64 | `check`, `test`, `corpus` at `-O0`                                                     |
| nightly (`schedule`, 21:00 UTC), manual run | every host                                                      | `check`, `test`, `corpus` at `-O0` and `-O2`, `cross-link`, `cross`, `bindgen`, `dist` |

A push to `main` that the merge queue already passed runs `lint` only.

A manual run (`workflow_dispatch`) takes `hosts` (all, or some of `linux-x64 linux-arm64 macos-arm64
windows-x64 windows-arm64`), `jobs` (all, or some of `gate cross bindgen dist`; `none`: plan only) and `filter`
(`NABI_TEST_FILTER`: the integration cases to run; the differential suites always run). Hosts: `ubuntu-24.04` x86_64, `ubuntu-24.04-arm` aarch64, `macos-26`
arm64, `windows-2022` x86_64, `windows-11-arm` aarch64. Intel macOS is not a target.

## Jobs

- Every build job starts with `.github/actions/setup-host-env`: on Windows the MSVC environment (`vswhere`) for the
  runner's architecture (`vcvars64.bat` or `vcvarsarm64.bat`; `arch: x64` picks the x64 tools on arm64), on a
  self-hosted runner `CARGO_TARGET_DIR` under `NABI_CI_HOME`. Building needs only the pinned Rust toolchain:
  no LLVM, no prebuilt prefix.
- `check`, per host: fmt, the layout rules (`just check-layout`), clippy, every test binary built and archived (`cargo nextest archive --workspace`,
  with the `nabicc` and `nabils` it builds first, `.config/nextest.toml`; uploaded as `tests-<host>`), doctests, `nabi fmt --check library`, and the compiler / runtime crate
  isolation check (`nabir_abi`, shared by both, aside); every step runs even after one fails. On Linux after
  `targets/build.sh <host>`.
- `test`, per host and part: every test but the two corpora from that archive, `nextest --partition
  hash:i/3`, with no build but `libnabir.a` (`NABI_TEST_PREBUILT=1`). Seven tests build C with `clang`:
  windows-2022 has it on PATH; on windows-11-arm, when the image's clang is missing or not an arm64 one, the
  job installs LLVM 23.1.6's `woa64` MSI (SHA-256 pinned). On Linux the job puts `llvm-dwarfdump` on PATH (the
  image's LLVM, else apt's `llvm`): `native::debug` runs `llvm-dwarfdump --verify` and skips without it.
- `corpus`, per host, level and shard: the `integration::` and `differential::` tests of nabic's `main` binary
  from the same archive with `NABI_TEST_SHARD=i/4`. A shard takes every fourth integration case of the sorted
  list (and every fourth differential suite); unset, the tests run everything. `NABI_TEST_FILTER` comes from
  the plan: empty (the whole corpus) except in a manual run that sets `filter`. A filter that selects no case
  fails the job. Without a filter, fewer than `MIN_CASES / n` cases run in shard `i/n` (`MIN_CASES / 1`
  unsharded; a case skipped on the target does not count) fail it too, so a lost corpus or an over-eager skip
  cannot pass.
- `nabils-wasm` (with the linux-x64 gate): clippy on `lsp/nabils_wasm` for `wasm32-wasip1`, then
  `scripts/dist/nabils-wasm.sh`: the browser language server built as a release builds it (apt's `wasm-opt`),
  its size raw, gzip and brotli, and `lsp/nabils_wasm/smoke.mjs` under node: initialize, a type error's
  diagnostics, hover, definition (into the library too), completion, document symbols, a package added with
  `addPackage`, shutdown.
- rustc runs through sccache (`.github/actions/setup-sccache`), cached in the `nabi-lang-artifacts` bucket under
  `sccache/<os>-<arch>/` (expired after 14 days). Pull requests read it; other events write it through the
  role whose ARN is the repository variable `NABI_SCCACHE_ROLE`. Unset, every event only reads it. A cache
  error builds without it.
- A test name filter runs through `scripts/test/filter.sh` (`cargo test` that fails when a filter matches no
  test), and every `nextest run` passes `--no-tests=fail`, so a renamed test cannot drop out of CI.
- Each build and run of an `integration` case, and each run of a `differential` suite, has its own limit:
  600 s to build and 300 s to run, `NABI_TEST_CASE_TIMEOUT=<seconds>` for both, or a case's `// timeout: N`.
  Past it the process is killed and that case fails as `<case>: timed out after Ns`; the other cases go on.
- nextest (`.config/nextest.toml`) kills a test that runs past 8 minutes (15 for the `integration::` corpus shards). The archive's baked paths assume
  every job checks out at the same path, true on GitHub-hosted runners.
- `cross-link` (linux-x64): `targets/build.sh` for the x86_64 and aarch64 Linux targets (glibc and musl),
  then the sysroot link test (`cli::targets::cross_targets_link_from_the_sysroot`).
- `cross`, per target and level: the corpora for `NABI_TEST_TARGET` on a host that runs it:
  `x86_64-unknown-linux-musl` (static) on linux-x64, `aarch64-unknown-linux-musl` (static) on
  linux-arm64, `aarch64-pc-windows-msvc` on windows-arm64 with the x64 build of nabic under emulation (the
  `check`, `test` and `corpus` of windows-arm64 run its native arm64 build).
  The other targets' corpora run in `nightly.yml` (below).
- `bindgen` (linux-x64 and windows-x64, nightly and manual runs only): the `nabi bindgen` tests (`tools::bindgen::`
  of `nabi`'s `main` test binary) against the runner's own system headers (glibc's; the Windows SDK and
  MSVC's). The compiler reads C headers itself; the `test` job runs the same tests.
- `dist` (linux-x64, windows-x64 and windows-arm64, nightly and manual runs only): the release archive.
  linux-x64 builds it with `scripts/dist/gnu.sh` (in a container, as `release.yml` does). Windows builds it with
  `scripts/dist/native.sh` (Git Bash with the MSVC environment of
  `host-env`; `targets/build.sh` falls back to the image's `python`), then `install.ps1 -NoModifyPath` into a scratch `NABI_HOME` and, with only
  its `bin\` on PATH, `nabi run` of a file and a `nabi new --lib --bin` package's build / run / `--release`
  build / test. Both then update the release named by the repository variable `NABI_UPDATE_FROM` (unset until
  there is one; the step is skipped) to that archive, served over a local http server (`scripts/test/update.sh`,
  `scripts/test/update.ps1`; docs/releasing.md "Installer contract"), signed with a throwaway minisign key that
  the update trusts with `--key` / `-Key`.
- `lint` also runs `scripts/test/release.sh`: `release/publish.sh --publish` against a stubbed `gh`, an `-rc.N`
  version a prerelease, a draft made public only once it holds every planned asset, and a moved tag, a
  missing archive or one that breaks the installer contract refused, and a set whose `SHA256SUMS` is missing,
  altered or signed with another key refused (with throwaway minisign keys; `.github/actions/setup-minisign` puts a
  pinned, checksum-verified minisign on PATH).
- `lint` also runs `cargo deny --locked check` (`deny.toml`: licenses, advisories, bans, sources) with a pinned,
  checksum-verified cargo-deny.
- `lint` checks the workflows twice: actionlint, and zizmor's offline security audits (`just audit-actions`,
  `.github/zizmor.yml` holds each ignore with its reason). just, shfmt, actionlint and zizmor are release
  binaries at a pinned version with a pinned SHA-256, not actions.
- `dco`: every commit of a pull request carries a `Signed-off-by` line (the org's `reusable-dco.yml`).
- `lint` also runs `scripts/test/prep.sh`: `release/prep.sh`, `changelog/lint.sh` and `changelog/pr.sh`
  against a fake history and stubbed `gh` and `cargo`, and `release/ready.sh ci` against fake runs and their
  `expected-jobs` artifacts, then `scripts/test/fanout.sh`: `release/fanout.sh`'s news drafts, site
  versions and pull requests against fixtures and a stubbed `gh`.
- `plan` uploads the artifact `expected-jobs` (`expected-jobs.json`, from `scripts/release/jobs.sh`): every
  job name the run must pass and whether it is a full run (every host and job, no filter). `release-ready`
  requires a full run that passed all of them.
- `lint` runs `scripts/check/tree.sh` too: a gitlink that `.gitmodules` does not list, or any tracked path
  under `.claude/`, fails it.
- `queue-head` (merge queue only): each commit of the queue group must have the tree its PR's current head
  merges to. A PR pushed again after it was queued fails here and has to be queued again with the new head.
- `nightly-report` (nightly only): when a job of the nightly failed, it opens the issue "Nightly CI is
  failing" (label `type: bug`) with the failed jobs and the run link, or comments on it while it is open;
  the next passing nightly closes it.
- `ci-gate` (check name `CI gate`): the one required status check. It passes when `lint`, `dco`, `plan`, `check`, `test`,
  `corpus` and `queue-head` passed or were skipped, and fails if any failed or was cancelled. A release tag
  needs it green on `main` (docs/releasing.md).

## Self-hosted runners

linux-x64 and windows-x64 run on a self-hosted runner when the repository variable `NABI_LINUX_RUNNER` /
`NABI_WINDOWS_RUNNER` is `self-hosted` (Settings -> Secrets and variables -> Actions -> Variables); otherwise on
GitHub's.

- Labels: `self-hosted, linux, x64` / `self-hosted, windows, x64` (the runner's defaults on that OS and
  architecture).
- Service: configure with `./config.sh` (`config.cmd`), then install it as a service: `sudo ./svc.sh install
  && sudo ./svc.sh start` on Linux; on Windows answer yes to "run as service" in `config.cmd`.
- Persistent directory: set `NABI_CI_HOME` in the runner's `.env` file (next to `config.sh`; restart the
  service), e.g. `NABI_CI_HOME=/var/lib/nabi-ci` or `NABI_CI_HOME=D:\nabi-ci`. It holds one cargo target
  directory per runner (`target/<runner name>`), outside the workspace; give each runner on a machine its own
  name.
- Prerequisites: Linux: rustup, a C compiler (`cc`, Rust's linker), curl, xz, python3. Windows: rustup, Git
  for Windows (bash), Visual Studio or its Build Tools with `VC.Tools.x86.x64` (the MSVC environment comes
  from `vswhere`), python3.
- Security: a self-hosted runner runs whatever a workflow gives it. Pull requests from forks never get one:
  the plan job forces GitHub-hosted runners when `github.event.pull_request.head.repo.full_name !=
  github.repository`. On a public repository also keep
  "Require approval for all outside collaborators" (Settings -> Actions -> General) and put the runners in a
  runner group limited to this repository.

## Workflow hardening

- Every action, third-party and the org's own (`nabi-lang/.github`), is pinned to a full commit SHA with its
  tag in a comment; Dependabot (`.github/dependabot.yml`) bumps the pins a week after a release at the
  earliest.
- Each workflow's default token is `contents: read` or none; a job that needs more asks for it itself.
- A checkout keeps no credentials (`persist-credentials: false`) unless the job pushes; `queue-head` fetches
  a PR head through `gh auth git-credential` instead. `release-ready.yml` keeps them for `git ls-remote
  origin`.
- Event data reaches a `run:` script through `env:`, never as `${{ }}` in the script.
- `scorecard.yml`: OpenSSF Scorecard, weekly and on a push to `main`, into code scanning.

## Fuzzing

`compiler/nabic/tests/main/fuzz.rs` and `fuzz/` hold seeded mutation fuzzers, one test per target
(`cargo test -p nabic --test main -- fuzz::`, five seconds each; `just fuzz [secs]` runs them all, the ignored ones
too, for longer):

| target              | what it feeds                                                                                                                                                      | the bug                                                                                                |
| ------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------ | ------------------------------------------------------------------------------------------------------ |
| `parse`             | mutated corpus cases and generated programs to the lexer, parser and formatter                                                                                     | a panic, a hang, a format that does not round-trip                                                     |
| `check`             | the same to `nabic check -`                                                                                                                                        | an internal error, a signal, a hang                                                                    |
| `nabihir`, `nabion` | library interfaces and NABION text                                                                                                                                 | a panic, an encode / print that does not read back                                                     |
| `object` (ignored)  | the linker's ELF, Mach-O, COFF, wasm and archive readers                                                                                                           | a panic                                                                                                |
| `archive`           | downloaded package archives (`nabi_resolve::native::extract`, as `nabi` unpacks registry and native packages)                                                      | a panic, a file beside the unpack directory, a link resolving out of it, a hard link to a file outside |
| `manifest`          | `nabi.nabion` text: packages, workspaces, `target` predicates                                                                                                      | a panic                                                                                                |
| `lock`              | `nabi.lock` and registry and native index lines                                                                                                                    | a panic, a written value that does not read back                                                       |
| `semver`            | versions, requirements, toolchain pins                                                                                                                             | a panic, a version that does not print back, an order that is not antisymmetric                        |
| `jsonrpc`           | bytes to the language server's `Content-Length` framing and JSON parser                                                                                            | a panic, a message that does not read back framed again                                                |
| `nabils` (ignored)  | mutated sessions (a message a line) through `nabils::serve`                                                                                                        | a panic, a hang                                                                                        |
| `tls` (ignored)     | the standard library's DER / PEM certificate and key parsers and its TLS handshake, both sides, through a driver program (`fuzz/tls.nabi`) built once              | a panic, a signal, a hang                                                                              |
| `diff` (ignored)    | random well-typed programs (`fuzz/program.rs`) at `-O0`, `-O2` and one of `-O1`, `-O3`, `-Os`, `-O2 -g` in turn; `NABI_FUZZ_OPTS` sets the levels, comma separated | different output or exit, a build that fails at one level, over one program in ten that does not check |

A crash is minimized and recorded as `tests/crashes/<target>_<hash>.nabi` (`.hex` for byte targets) with its
signature; a recorded signature is a known open bug, a new one fails the run. `known_crashes` replays the
recorded ones and names those that are fixed.

The fuzzers are not coverage-guided: `cargo fuzz` / libFuzzer and the SanitizerCoverage flags
(`-Z sanitizer-coverage-*`, `-Z sanitizer`) need nightly Rust, and the toolchain is pinned to stable in
`rust-toolchain.toml`; stable's `-C instrument-coverage` writes its counters at exit, too late to steer a run.
Feedback comes from the targets instead: a passing input notes what it did (`check` the diagnostic codes it got,
the decoders and package readers the kind of their rejection, `jsonrpc` the shapes of the messages it framed,
`tls` how the parser or handshake ended). An input that does what no earlier one did joins the inputs later
ones are mutated from, and is kept in the target's corpus, one input per behaviour, the smallest seen:
`NABI_FUZZ_CORPUS/<target>/` (default `target/fuzz-corpus/`), read back as seeds by the next run. Delete a
target's directory to start it over. With a corpus the input sequence of a seed is no longer reproducible
by itself; the recorded crash input is.

## Nightly schedule

The cron schedule runs only where the repository variable `NABI_NIGHTLY` is `on`, so a private copy pays for nightly runs (macOS included) only when it opts in. nabi-lang/nabi has it on: `-O2` runs there, not in the merge queue.

## nightly.yml

What ci.yml's nightly leaves out, on the same `NABI_NIGHTLY` switch (cron 22:00 UTC; a manual run takes `jobs`
and `filter`). Each job runs the `integration::` and `differential::` corpora unless it says otherwise.

- `wasm` (linux-x64), per shard (4): `scripts/test/wasm.sh`: the three wasm32 targets at `-O0` and `-O2` under
  wasmtime and node, then (shard 1 only) the CLI tests that run wasm modules.
- `qemu` (linux-x64), per target, level (`-O0`, `-O2`) and shard (2): `i686-unknown-linux-gnu` natively with
  the 32-bit loader (`libc6-i386`); `armv7-unknown-linux-gnueabihf`, `riscv64gc-unknown-linux-gnu`,
  `powerpc64le-unknown-linux-gnu` and `s390x-unknown-linux-gnu` under qemu-user (`NABI_TEST_RUNNER=qemu-<arch>
  -L /usr/<triple>`, binfmt for the programs a case starts). All five are supported. powerpc64le and s390x are
  tested here and nowhere else: under qemu only, not yet on real hardware (nabic notes it on a build for them,
  `nabic_target::qemu_only`). The lane stays nightly, not in pull requests or the merge queue: each
  target takes four jobs (two levels, two shards), each with a five-hour limit. armv7 also runs natively
  before a release: its corpora, and those of `armv7-unknown-linux-musleabihf`, on an arm64 machine whose CPU
  runs AArch32 code (Neoverse N1), with no runner.
- `riscv64` (ubuntu-24.04-riscv), per level (`-O0`, `-O2`) and shard (2): `riscv64gc-unknown-linux-gnu` on real
  hardware, a Scaleway EM-RV1 (T-Head C910, no standard vector extension) that RISE lends open source projects
  through its GitHub App (installed for this repository only). `riscv64-build` cross-builds nabic and its test
  binary on linux-x64 (`scripts/test/hardware.sh pack`); the machine builds and runs the cases with them
  (`hardware.sh run`), and the C ABI and plugin tests. The machines are a third party's: the job has no secret
  and nothing built there is shipped.
- `i686-windows` (windows-2022), per level and shard (2): `i686-pc-windows-msvc` natively (WOW64) at `-O0`,
  `-O2` and `-O2 -g`.
- `freebsd` (linux-x64): `x86_64-unknown-freebsd` at `-O2` in a FreeBSD 14.4 VM under KVM
  (`scripts/test/freebsd.sh`: `up` boots it, `run` is `NABI_TEST_RUNNER` and copies each executable in over ssh).
- `freebsd-dist` (linux-x64): the FreeBSD host archive, as `release-build.yml` builds it: `scripts/dist/freebsd.sh`
  runs `dist/native.sh` in the VM, installs the archive there and builds and runs a `nabi new` project. No
  corpus runs in it.
- `android` (linux-x64), per level (`-O0`, `-O2`): `x86_64-linux-android` on a headless API 29 emulator under
  KVM, with the runner image's SDK and NDK (`scripts/test/android.sh`: `up` installs the emulator and the
  system image and boots it, `down` stops it). `NABI_TEST_RUNNER` is `targets/android/adb.sh emulator-5560`:
  each executable is pushed to `/data/local/tmp`, run in the device's shell and removed.
- `ios-sim` (macos-arm64), per level (`-O0`, `-O2`): `aarch64-apple-ios-sim` on an iPhone simulator of the
  newest iOS runtime of the runner's Xcode (`scripts/test/ios-sim.sh`: `up` creates and boots the device and
  prints its UDID, `down` deletes it). `NABI_TEST_RUNNER` is `targets/ios/simrun.sh <udid>`: `xcrun simctl
  spawn` runs each executable in the simulator, with the harness's environment.
- `intel-mac` (macos-x64), per level (`-O0`, `-O2`): `x86_64-apple-darwin` natively on GitHub's Intel Macs
  (`macos-26-intel`). On an Apple silicon Mac the corpora run under Rosetta 2: `targets/build.sh
  x86_64-apple-darwin`, then `NABI_TEST_TARGET=x86_64-apple-darwin NABI_TEST_RUNNER="arch -x86_64"`.
- `opts` (linux-x64, macos-arm64), per level and shard (2): `-O1`, `-O3`, `-Os` and `-O2 -g`.
- `gc-stress` (linux-x64, linux-arm64), per shard (4): the `integration::` corpus at `-O2` with
  `NABIR_GC_STRESS=50 NABIR_GC_EVAC=always`; on linux-arm64 built with `-C gc-load-barrier`, so its
  concurrent runs evacuate concurrently ([gc-evacuation.md](gc-evacuation.md)).
- `fuzz` (linux-x64, macos-arm64): every fuzz target for ten minutes, `NABI_FUZZ_SEED` the run number (see
  Fuzzing below). A new crash fails the job and its minimized repro is the `fuzz-crashes-<host>` artifact; the
  corpus carries over from night to night in the Actions cache (`fuzz-corpus-<host>-*`).
- `incr-verify` (linux-x64), per shard (4): the `integration::` corpus twice through one incremental store
  (`NABI_INCREMENTAL`) under `NABI_INCREMENTAL_VERIFY=1`; the warm run fails on a reused parse or body that
  differs from a fresh lowering. Both runs of a job take its shard.
- `sanitizers` (linux-x64), per sanitizer: the tests on the nightly Rust pinned in `NABI_NIGHTLY_RUST`, with
  `-Zsanitizer` and std rebuilt instrumented (`-Zbuild-std --target x86_64-unknown-linux-gnu`). ASan: every
  runtime crate's tests (`nabir_abi`, `nabir_common`, `nabir_gc`, `nabir`) and the `nabic*` crates' unit tests,
  with leak detection. TSan: the crates that start threads: `nabir_gc` and `nabir`, and the compiler crates
  with parallel passes. Not the corpora: the programs they build link a plain `libnabir.a`. Instrumented
  frames are larger: test threads get 64 MiB (`RUST_MIN_STACK`), and the two parser tests that nest to the
  depth cap (sized for the parser thread's fixed 16 MiB) are skipped. Suppressions, each with its reason, are
  in `.github/sanitizers/` (`lsan.supp`; TSan has none). They match symbolized frames only, so the job points
  `ASAN_SYMBOLIZER_PATH` at the runner's newest `llvm-symbolizer` and fails without one.
- `miri` (linux-x64): `nabir_gc`'s tests under Miri on the same nightly (`just miri` locally), with
  `-Zmiri-permissive-provenance` (the collector works in integer addresses) and `-Zmiri-ignore-leaks` (the
  marker thread is detached). Under `cfg(miri)` the runtime's TLS block is a Rust thread local, the block
  reservation is mapped readable from the start (Miri maps nothing `PROT_NONE`), prefetches are no-ops and
  the CPU count skips the cgroup quota (Miri's isolation opens no files).
- `coverage-build`, `coverage` (per part, 3) and `coverage-report` (linux-x64): line and region coverage with
  cargo-llvm-cov 0.9.2 (pinned, checksum-verified). `coverage-build` archives the instrumented workspace tests;
  `coverage` runs `nextest --partition hash:i/3` of them as ci.yml's `test` does (not the corpora), against a
  plain `libnabir.a`; `coverage-report` merges the parts' profiles and uploads the `coverage` artifact (the
  HTML report and `lcov.info`), its total in the run summary. No upload service.
- `report`: as ci.yml's `nightly-report`, with the issue "Nightly target matrix is failing".

The sharded jobs split the corpora with `NABI_TEST_SHARD=i/n`, as ci.yml's `corpus` does: each corpus is
one test, which nextest's `--partition` cannot split.

Not in CI: `riscv32imac-unknown-none-elf` (in progress; 29 of its cases are expected to fail: they need a C library;
the cases marked `// needs: os` (a clock, time zones, environment variables, an entropy source) are skipped),
the workspace tests on the FreeBSD host (`cargo test --workspace` in the FreeBSD VM: GitHub has no FreeBSD runner, and
a VM build of every test binary does not fit a nightly job), the `-O0` byte-identity and `-O2` / `-O2 -g` code-identity checks against a baseline
compiler, and the benchmarks. These run on the maintainers' test machines before a release.

So does `wasm32-unknown-unknown` in real browsers: its corpora at `-O0` and `-O2` in Chromium, Firefox and
WebKit, through Playwright 1.64.1 (Chromium 156, Firefox 157, WebKit 27.2). `NABI_TEST_WASM_BROWSER` makes the
harness run each module through `scripts/test/browser.mjs` instead of node: one browser per test binary, each
run in a fresh dedicated Worker of a page served from 127.0.0.1 (not cross-origin isolated), stdout, stderr
and the exit code passed back to the harness. Install Playwright into a scratch prefix (git-ignored under
`target/`); `npx playwright install` fetches its browsers when they are not cached yet:

```sh
PLAYWRIGHT_SKIP_BROWSER_DOWNLOAD=1 npm install --prefix target/playwright playwright@1.64.1
targets/build.sh wasm32-unknown-unknown
for b in chromium firefox webkit; do
  for o in "" -O2; do
    NABI_TEST_TARGET=wasm32-unknown-unknown NABI_TEST_WASM_BROWSER=$b NABI_TEST_OPT=$o \
      NABI_TEST_PLAYWRIGHT=$PWD/target/playwright scripts/test/filter.sh -p nabic --test main -- \
      integration:: differential:: native::abi:: native::ffi::
  done
done
```

The cases marked `// needs: deep-stack` (recursion a native 8 MB stack holds and a browser's engine stack
does not) are skipped there.

Also before a release: `aarch64-linux-android` on a phone in AWS Device Farm, the `integration::` corpus at
`-O0` and `-O2` (`targets/devfarm/`: `stage.sh`, `android/apk.sh`, `run.sh android`; about two device-minutes a
level). It is tested nowhere else, and needs a maintainer's AWS session. The cases an app cannot run are in
`targets/android/skip.txt`, with the reason.

`aarch64-apple-ios` the same way, on an iPhone (`targets/ios/xctest.sh stage` and `device` on a Mac with Xcode,
then `run.sh ios`; about 30 device-minutes a level, no signing needed). Its skip list is `targets/ios/skip.txt`.

Also before a release: `scripts/test/wasi.sh`, the WASI corpora at `-O0` and `-O2` under runtimes other
than wasmtime, through the `targets/wasi/` wrappers as `NABI_TEST_WASM_RUNNER`: `wasm32-wasip2` under jco
1.42.0 (transpiled to JS, on node 24), `wasm32-wasip1-threads` under WAMR 2.4.6's iwasm (its LLVM JIT) and
wasmer 7.5.0, on Linux x86_64. A case a runtime cannot run says so with `// skip-wasm-runner:` and the
reason; `// wasm-invoke:` calls the export under jco too (`jco.sh --invoke`, typed by the
component's WIT from wasm-tools 1.263.0). WasmEdge (no WASI preview 2 host, no wasi-threads) and
wazero (no wasi-threads) run neither target; wasmer runs no components.

## llvm.yml

The static LLVM the `codegen-llvm` component (`nabic-codegen-llvm`) links: the version pinned in `llvm-version`,
built by `scripts/dist/llvm.sh` with only the libraries of the instruction sets nabic targets, their headers and
`llvm-config`. One build per host of `release-targets.json`, where that host's release archive is built
(`--in gnu`, `--in musl`: `scripts/dist/llvm-{gnu,musl}.Containerfile`; `--in freebsd`: the VM), so what links it
runs where the toolchain does. Each lands in the Actions cache under `dist/llvm.sh --key` (the version and a hash
of the build's definition); the `setup-llvm` action restores it, builds it on a miss (an hour or more) and
exports `NABI_LLVM_PREFIX`. The workflow runs when the pin or the build changes, in a pull request too, and
twice a week on main, so main's caches, which every branch reads, are never idle for the seven days that evict
them. Locally, `scripts/dist/llvm.sh` builds it under `target/llvm/<version>`.

## codegen-llvm.yml

The integration corpus cross-checked against the native code generator (`NABI_TEST_CROSS=llvm`): each case is
built with every unit but the glue compiled by `nabic-codegen-llvm` and checked as usual, then built natively,
and each run of the two (its `gc-stress:` runs too) must exit alike and print the same stdout and stderr. Each
job then does the same mixed (`NABI_TEST_MIX=llvm`): every case built with `-C codegen-backend-mix=llvm`, about
half its units by `nabic-codegen-llvm` and the rest native, so calls, unwinding and GC roots cross between the two
code generators. At `-O0` and `-O2`, four shards each, on linux-x64, linux-arm64 (the `gnu` LLVM), macos-arm64, windows-x64 and
windows-arm64, and at `-O2` under GC stress (`NABIR_GC_STRESS=50 NABIR_GC_EVAC=always`) on linux-x64 and
linux-arm64. It is not part of the CI gate: it runs nightly (cron 23:00 UTC, with
`NABI_NIGHTLY` on), by hand (`filter` selects cases) and on a pull request that changes the component, the LIR
it reads (`nabic_codegen_native/src/foreign.rs`), the LLVM pin or its build, the unit split
(`nabic_driver/src/units.rs`) or the cross-check. The first `-O2` shard of each host then builds random programs
(`fuzz/program.rs`, ten minutes) natively at `-O0` and `-O2` and with LLVM at both, and compares them. A first job
per host restores or builds that host's LLVM, so the shards find it in the cache. Locally:
`NABI_TEST_CROSS=llvm cargo test -p nabic --test main integration::` (or `NABI_TEST_MIX=llvm`) with
`nabic-codegen-llvm` built beside `nabic` (`NABI_LLVM_PREFIX`, or `target/llvm/<version>`).
