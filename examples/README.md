# Examples

Whole programs, each its own package: build one with `nabi run` in its
directory. Most use the file system, threads, sockets, C, windows or
the GPU, so they run on your machine. Five also run in the
[playground](https://playground.nabi-lang.org), opened by their *play*
link; there, with no files, orbit and curve-fit show their plot in the
page and mandelbrot draws in characters.
CI builds, formats, lints and tests every one against the current
release on Linux, macOS and Windows, and builds the wasm32 ones for the
browser too (`.github/workflows/examples.yml`).

| Example | What it is | What it shows |
|---|---|---|
| [grep](grep) | a parallel recursive search | threads and channels, `regex`, a walk over the file system, exit codes |
| [todo-api](todo-api) | a JSON REST server | `http`, `json` derives, an error sum type mapped to status codes, a shared store behind a `Mutex` |
| [chat](chat) | an async TCP chat room | `async` tasks, channels, one task owning the state, `using` and `Drop` for cleanup |
| [csv-report](csv-report) | a sales report from a CSV file | `csv`, `stats` and `table`, row validation with line numbers, `--json` |
| [kv-store](kv-store) | a crash-safe key-value store | an append-only log with checksums, recovery of a torn tail, atomic compaction, tests |
| [interp](interp) | a tiny scripting language | a generator lexer, a Pratt parser, sum types and exhaustive `match`, errors with carets |
| [args-derive](args-derive) ([play](https://playground.nabi-lang.org/#example=args-derive)) | a CLI parser from a user derive | `@derive` meta blocks, `@for_fields`, reflection, "did you mean" errors |
| [raytracer](raytracer) | a path tracer writing a PPM image | operators (`⋅`, `×`, `.*`, a postfix `°`), sum types, threads |
| [orbit](orbit) ([play](https://playground.nabi-lang.org/#example=orbit)) | the Moon's orbit, checked against Kepler | `ode`, `units` (`363300km`, `->`), dotted operators, a `plot` SVG |
| [c-interop](c-interop) | C called from Nabi and back | C sources in a package built by nabicc, `extern "C"`, a safe wrapper with `Drop` |
| [bindgen](bindgen) | a C histogram library through generated bindings | `nabi bindgen --target` for four targets merged into `#[cfg]` items, `--c-shim` for a `static inline` function, a safe wrapper with `Drop` |
| [game-loop](game-loop) ([play](https://playground.nabi-lang.org/#example=game-loop)) | a fixed-step simulation paced frame by frame | `gc::Frame` (`begin`, `end`, `cancel`), `FrameGc`, `gc::counters` and `last_pauses`, `thread::sleep_until` |
| [sdl-window](sdl-window) | a window with a square steered by keys and mouse | the `sdl` package's events, 2D drawing through `sdl::sys`, `using`, `--frames N` for headless runs |
| [webgpu-triangle](webgpu-triangle) | a WGSL triangle on the desktop and in the browser | the `webgpu` package, a host module picked by `cfg`, a dependency for some targets only, wasm32 with JS glue |
| [wasm-glue](wasm-glue) | number and plural formatting through the browser's `Intl` | a package's own JS glue (`js: { modules }`), JS objects as handles freed by `Drop`, a plain fallback on other targets |
| [hot-reload](hot-reload) | rabbits and foxes on a timer, edited while it runs | `nabi run --hot`, `reload::State` keeping state through a type change, `reload::point`, `before_reload` and `on_reload` hooks, `--ticks N` for plain runs |
| [plugins](plugins) | a host calling two plugin packages | `std::plugin`, `plugin: true` dependencies built beside the program, a type shared through a common package, checked `get`, closures from a plugin, `unload` |
| [vault](vault) | an encrypted file vault with a password | `core::crypto`: Argon2id, HKDF, ChaCha20-Poly1305 with random nonces, an Ed25519-signed file, `Secret` and `constant_time_eq`, a no-echo prompt in raw mode |
| [task-runner](task-runner) | a make-like parallel task runner | `std::process` with piped output, threads and a channel, a dependency DAG that names its cycles, `-j` and `--keep-going`, a live status area via `std::terminal` |
| [curve-fit](curve-fit) ([play](https://playground.nabi-lang.org/#example=curve-fit)) | a damped oscillation fitted to noisy data | `optimize`'s Levenberg-Marquardt with an `autodiff` Jacobian, a covariance from `linalg`, a delta-method band, a `plot` SVG with residuals |
| [mandelbrot](mandelbrot) ([play](https://playground.nabi-lang.org/#example=mandelbrot)) | a Mandelbrot and Julia renderer writing a PPM image | `core::simd` lanes and masks, `core::par` over rows, tests that the versions agree, `#[bench]` scalar against simd against parallel |
| [component](component) | a text-statistics WASI component | `ffi::wit::export` and `#[wit::export]` for `wasm32-wasip2`, `wasmtime --invoke`, the same logic as a native program through `cfg` |

```sh
cd examples/grep
nabi run -- 'fn \w+' ../../library
```
