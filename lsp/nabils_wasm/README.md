# nabils for the browser

`nabils.wasm` is the Nabi language server built for `wasm32-wasip1`, and
`nabils.mjs` runs it in a browser (or node 18+). Each release carries
both as `nabils-<version>-wasm32.tar.gz`, with a `.sha256` file.

The module holds the standard library sources (`bare`, `core`, `std`).
`nabils.mjs` gives it a file system in memory with them under `/nabi/lib`.
Checks run on the calling thread, after edits settle (on a timer), and no
process runs.

## Use

```js
import { start } from "./nabils.mjs";

const ls = await start(new URL("./nabils.wasm", import.meta.url), {
  onMessage: (msg) => client.receive(msg), // every reply and notification
  onError: (err) => console.error(err), // the server stopped
});

// Packages the program may `use`: their sources, then mount them.
ls.addPackage("json", { "src/lib.nabi": jsonLib, "src/value.nabi": jsonValue });

ls.send({ jsonrpc: "2.0", id: 1, method: "initialize", params: { capabilities: {} } });
ls.send({ jsonrpc: "2.0", method: "initialized", params: {} });
ls.send({
  jsonrpc: "2.0",
  method: "textDocument/didOpen",
  params: {
    textDocument: { uri: "file:///play/main.nabi", languageId: "nabi", version: 1, text },
  },
});
```

Messages are JSON-RPC objects (or their JSON text) without the
`Content-Length` framing of stdio.

| API                                              |                                                                                                                                                                                                                               |
| ------------------------------------------------ | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `start(wasm, options)`                           | Compiles and starts the module. `wasm` is a URL, a path (node), a `Response`, bytes or a `WebAssembly.Module`. Options: `onMessage(msg)`, `onError(err)`, `onStderr(line)` (default `console.warn`), `files` (as `addFiles`). |
| `send(msg)`                                      | Handles one message. Replies come through `onMessage` before `send` returns; diagnostics come when the check runs.                                                                                                            |
| `idle()`                                         | Runs the checks that wait for edits to settle now, instead of on the timer.                                                                                                                                                   |
| `addFiles({ path: text })`                       | Writes files (absolute paths). A check reads them when it reaches them: a module of the program, a manifest.                                                                                                                  |
| `addPackage(name, files, root = "src/lib.nabi")` | Writes `files` under `/nabi/packages/<name>/` and mounts the package as `name` for every check. Returns its directory.                                                                                                        |
| `addExtern(name, root)`                          | Mounts the package whose root file is `root` as `name`.                                                                                                                                                                       |
| `readFile(path)`                                 | The text of a file in memory, such as the target of a definition in the library (`file:///nabi/lib/...`).                                                                                                                     |
| `dispose()`                                      | Stops the timer.                                                                                                                                                                                                              |

Hover, definition, completion, diagnostics, document symbols, formatting,
semantic tokens, rename and the other requests of `nabi lsp` work as
there. The server cannot run `nabi`: it offers no `nabi.add` command or
quick fix, and checks with the `wasm32-unknown-unknown` target's `cfg`.

A panic in the server traps the module: `onError` gets the error and the
server is dead. Start another one and send `initialize` and the open
documents again.

The module runs on the thread that calls it; for a responsive page, run
it in a Web Worker and pass messages through.

## Build

```sh
scripts/dist/nabils-wasm.sh --out dist   # dist/nabils-<version>-wasm32.tar.gz
```

`lsp/nabils_wasm/smoke.mjs <nabils.wasm>` runs a scripted session under
node; the build runs it too.
