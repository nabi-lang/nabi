# wasm-glue

A `wasm32-unknown-unknown` program that ships its own JS glue: it
formats numbers and picks plural forms with the JS host's `Intl`, which
has every locale's rules, instead of carrying them in the module.

- `nabi.nabion` lists the glue: `js: { modules: ["js/intl.mjs"] }`. The
  file's stem, `intl`, is the import module it serves.
- `js/intl.mjs`: its default export is a factory that `nabi.mjs` calls
  with the program's context (`nabi.string`, `nabi.bytes`,
  `nabi.handles()`) and that returns the import functions.
- `src/intl.nabi`: the other side, a
  `#[link(wasm_import_module = "intl")] extern "C"` block, with the
  convention values cross by:
  - a JS object (`Intl.NumberFormat`) stays in the glue's handle table;
    Nabi holds its `u32` handle in `NumberFormat`, whose `Drop` frees
    it, and 0 stands for none (a rejected locale, thrown as
    `BadLocale`);
  - a string goes in as a pointer and a length (`nabi.string(p, n)`);
  - a string comes back written into a buffer the caller allocated,
    and the function returns its full length, so a buffer too small is
    grown and the call made again.
- A wasm32 build copies the glue to `js/intl.mjs` beside the program
  and writes `wasm-glue.glue.mjs`, which imports it:

  ```js
  import * as m0 from "./js/intl.mjs";
  export default { "intl": m0 };
  ```

  `node nabi.mjs wasm-glue.wasm` picks it up by itself; a page passes it
  to `load(wasm, { glue })` (`web/index.html`).
- Other targets have no glue, so the `extern` block and the calls are
  under `#[cfg(target_family = "wasm")]`, with a plain fallback
  (English plurals, no grouping): the package builds and runs on the
  desktop too.

## Run

Under node (`nabi run` runs a wasm32-unknown-unknown program with the
toolchain's `nabi.mjs`, so it needs `node` on the PATH):

```sh
nabi run --target wasm32-unknown-unknown
```

```
host: js Intl (Node.js/24)
en-US  1,234,567.89  -0.5
de-DE  1.234.567,89  -0,5
hi-IN  12,34,567.89  -0.5
fr-FR  1 234 567,89  -0,5
unknown locale `not a locale!`
plurals en 0:other 1:one 2:other 5:other 22:other
plurals pl 0:many 1:one 2:few 5:many 22:few
plurals ar 0:zero 1:one 2:two 5:few 22:many
```

In a browser:

```sh
web/build.sh
python3 -m http.server -d target/web
```

and open http://localhost:8000: the page prints the same lines, with
the browser's user agent on the first.

On the desktop, with the fallback:

```sh
nabi run
```

```
host: native fallback (no Intl)
en-US  1234567.89  -0.5
de-DE  1234567.89  -0.5
hi-IN  1234567.89  -0.5
fr-FR  1234567.89  -0.5
unknown locale `not a locale!`
plurals en 0:other 1:one 2:other 5:other 22:other
plurals pl 0:other 1:one 2:other 5:other 22:other
plurals ar 0:other 1:one 2:other 5:other 22:other
```
