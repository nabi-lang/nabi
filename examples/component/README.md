# component

`textstats`: line, word and character counts and the most frequent
words of a text, as a WASI preview 2 component that exports them
through a WIT world, and as a plain program everywhere else.

- `src/wit/textstats.wit` declares the world: two records in an
  interface `types`, and two functions the world exports, `summarize`
  and `top-words`.
- `src/component.nabi` implements them: `ffi::wit::export` reads the
  WIT, generates the records as Nabi structs (`Summary`, `Frequency`),
  and `#[wit::export]` marks the functions that serve the exports.
- `ffi::wit` builds a component, so any other target stops the build.
  `main.nabi` declares that module under
  `#[cfg(target_os = "wasi")]`; the counting itself is in `stats.nabi`,
  plain Nabi that both builds share and `nabi test` checks.
- The package has a `main`, so the component is also a command:
  `wasmtime run` runs `main`, `wasmtime run --invoke` calls an export
  without it.

## Run

On the host, as a program:

```sh
printf 'The cat and the hat.\nThe end\n' | nabi run
```

```
stdin: 2 lines, 7 words, 29 chars, 29 bytes, longest "The"
  top: the 3, and 1, cat 1, end 1, hat 1
```

As a component, under [wasmtime](https://wasmtime.dev) (46 or later):

```sh
nabi build --release --target wasm32-wasip2
wasm=target/wasm32-wasip2/release/textstats.wasm

printf 'The cat and the hat.\nThe end\n' | wasmtime run $wasm
wasmtime run --dir . $wasm README.md

wasmtime run --invoke 'summarize("The cat and the hat.\nThe end\n")' $wasm
wasmtime run --invoke 'top-words("the cat and the hat. The end", 3)' $wasm
```

The two `--invoke` calls print WIT values:

```
{lines: 2, words: 7, chars: 29, bytes: 29, longest: "The"}
[{word: "the", count: 3}, {word: "and", count: 1}, {word: "cat", count: 1}]
```

`--dir .` grants the component the current directory; without it the
file cannot be opened.

## Test

```sh
nabi test
nabi test --target wasm32-wasip2    # the same tests under wasmtime
```
