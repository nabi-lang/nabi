// A scripted session with the wasm nabils under node (18+):
// initialize, a buffer with an error and its diagnostics (checked on
// the timer), hover, completion, definition and document symbols, a
// package added with addPackage, shutdown.
//
//   node lsp/nabils_wasm/smoke.mjs <nabils.wasm>

import assert from "node:assert/strict";
import { resolve } from "node:path";
import { pathToFileURL } from "node:url";
import { start } from "./nabils.mjs";

const wasm = pathToFileURL(resolve(process.argv[2] ?? "nabils.wasm"));
const got = [];
const t0 = performance.now();
const ls = await start(wasm, {
  onMessage: (m) => got.push(m),
  onError: (e) => {
    throw e;
  },
});
const started = performance.now() - t0;

let id = 0;
function request(method, params) {
  const n = ++id;
  ls.send({ jsonrpc: "2.0", id: n, method, params });
  const r = got.find((m) => m.id === n);
  assert.ok(r, `no reply to ${method}`);
  assert.ok(!r.error, `${method}: ${JSON.stringify(r.error)}`);
  return r.result;
}
const notify = (method, params) => ls.send({ jsonrpc: "2.0", method, params });
const diagnostics = (uri) =>
  got.filter((m) => m.method === "textDocument/publishDiagnostics" && m.params.uri === uri).at(-1)
    ?.params.diagnostics;
const step = (name) => console.log(`ok ${name} (${Math.round(performance.now() - t0)} ms)`);

const init = request("initialize", { processId: null, rootUri: null, capabilities: {} });
assert.equal(init.serverInfo.name, "nabils");
assert.ok(init.capabilities.hoverProvider);
assert.equal(init.capabilities.executeCommandProvider, undefined, "no `nabi.add` without processes");
notify("initialized", {});
step("initialize");

const uri = "file:///playground/main.nabi";
const bad = 'fn main() {\n    let x: i32 = "one";\n}\n';
notify("textDocument/didOpen", {
  textDocument: { uri, languageId: "nabi", version: 1, text: bad },
});
// The check runs on the timer once the edit settles.
for (let waited = 0; !diagnostics(uri) && waited < 30000; waited += 10) {
  await new Promise((r) => setTimeout(r, 10));
}
const errs = diagnostics(uri);
assert.ok(errs?.length, "a type error is reported");
assert.equal(errs[0].range.start.line, 1);
step(`diagnostics: ${errs[0].message.split("\n")[0]}`);

const src =
  "/// Doubles `n`.\nfn twice(n: i32) -> i32 {\n    n * 2\n}\n\nfn main() {\n" +
  '    let v = twice(4);\n    let s = "hi";\n    let k = s.len();\n    println(f"{v} {k}");\n}\n';
notify("textDocument/didChange", {
  textDocument: { uri, version: 2 },
  contentChanges: [{ text: src }],
});
ls.idle();
assert.deepEqual(diagnostics(uri), [], "the fixed buffer is clean");
step("clean after an edit");

const hover = request("textDocument/hover", {
  textDocument: { uri },
  position: { line: 6, character: 13 },
});
assert.match(hover.contents.value, /fn twice/);
step("hover");

const def = request("textDocument/definition", {
  textDocument: { uri },
  position: { line: 6, character: 13 },
});
assert.equal(def.uri, uri);
assert.equal(def.range.start.line, 1);
step("definition");

const lib = request("textDocument/definition", {
  textDocument: { uri },
  position: { line: 8, character: 15 },
});
assert.match(lib.uri, /^file:\/\/\/nabi\/lib\//, "into the library");
assert.ok(ls.readFile(new URL(lib.uri).pathname), "its source is readable");
step(`definition in the library: ${lib.uri}`);

const comp = request("textDocument/completion", {
  textDocument: { uri },
  position: { line: 8, character: 14 },
});
const items = Array.isArray(comp) ? comp : comp.items;
assert.ok(items.some((i) => i.label.startsWith("len")), "`s.` completes `len`");
step(`completion: ${items.length} items`);

const syms = request("textDocument/documentSymbol", { textDocument: { uri } });
assert.deepEqual(
  syms.map((s) => s.name),
  ["twice", "main"],
);
step("document symbols");

ls.addPackage("greet", {
  "src/lib.nabi": '/// Says hello.\npub fn hello() -> str {\n    "hello"\n}\n',
});
const use = "use greet::hello;\n\nfn main() {\n    let h = hello();\n    let n: i32 = h;\n}\n";
notify("textDocument/didChange", {
  textDocument: { uri, version: 3 },
  contentChanges: [{ text: use }],
});
ls.idle();
const pkg = diagnostics(uri);
assert.equal(pkg.length, 1, JSON.stringify(pkg));
assert.equal(pkg[0].range.start.line, 4, "only the mismatch, the package resolves");
const ph = request("textDocument/hover", {
  textDocument: { uri },
  position: { line: 3, character: 13 },
});
assert.match(ph.contents.value, /fn hello\(\) -> str/);
step("package");

request("shutdown", null);
notify("exit", null);
assert.equal(ls.exports.nabils_exit_code(), 0);
step(`shutdown (start ${Math.round(started)} ms)`);
ls.dispose();
