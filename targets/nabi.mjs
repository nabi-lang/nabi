// The JS host of a nabi program built for wasm32-unknown-unknown:
// a browser or node gives it the few WASI preview 1 imports its
// runtime uses. stdout / stderr go to `write` (default: the console, a
// line at a time; an error it throws with code "EPIPE" fails the write
// with EPIPE, a reader gone), stdin reads `stdin` (bytes or text; default: none,
// so at its end at once), clocks to `Date.now` / `performance.now`, randomness
// to `crypto.getRandomValues`; every other import fails with ENOSYS, so
// files, sockets and the rest are `IoErrorKind::Unsupported`. The
// runtime's own `nabi` imports give `TimeZone::local()` the zone `Intl`
// and `Date` report, and `std::js` its calls: the JS functions given as
// `functions` (a name to a function of one string that returns a value
// or a promise of one) and `fetch`.
//
// `run` and `app.run()` drive the program on the event loop where the
// engine has JSPI (`WebAssembly.Suspending`): a sleep, an executor with
// nothing to run until a timer, and an await on a JS call give the
// thread back to the page, and the program resumes from the timer or
// the promise. Without JSPI, and in `app.main()`, the program runs to
// its end in one call: a sleep blocks (`Atomics.wait` where the thread
// may block, a busy wait on a browser's main thread), and `std::js`
// calls fail with `Unsupported`.
//
// The module is a reactor: the runtime stays up after the program for
// the module's other exports, its `#[export_name("x")] extern "C" fn`s
// (numbers in and out, 64-bit integers as BigInt; other values through
// linear memory), which run synchronously. `imports` adds import
// modules for the program's `#[link(wasm_import_module = "m")]` externs.
//
// `glue` adds packages' JS glue: the `js` modules of their nabi.nabion,
// which `nabi build` copies beside the program with `<stem>.glue.mjs`,
// the table this takes (a module's file stem names its import module).
// A glue module exports the import functions, or a default factory that
// gets the program's `GlueContext` and returns them (or a promise of
// them). Its values cross as numbers: JS objects as `Handles` (u32
// indices, 0 for none), structs and strings as pointers (and lengths)
// into linear memory, callbacks as the program's exports.
//
//   import { run, load } from "./nabi.mjs";
//   const code = await run(fetch("app.wasm"), { args: ["app"] });
//
//   const app = await load(fetch("app.wasm"), {
//     functions: { title: (s) => (document.title = s) },
//   });
//   const code = await app.run();
//   app.exports.add(2, 3);
//
//   import glue from "./app.glue.mjs";
//   await run(fetch("app.wasm"), { glue });
//
//   node nabi.mjs app.wasm [args..]     (the environment is node's;
//                                        app.glue.mjs beside it is loaded)

const ENOSYS = 52;
const EBADF = 8;
const EPIPE = 64;

class Exit {
  constructor(code) {
    this.code = code;
  }
}

function consoleWriter() {
  const dec = [new TextDecoder(), new TextDecoder()];
  const line = ["", ""];
  return (fd, bytes) => {
    const i = fd === 1 ? 0 : 1;
    line[i] += dec[i].decode(bytes, { stream: true });
    const parts = line[i].split("\n");
    line[i] = parts.pop();
    for (const p of parts) (i === 0 ? console.log : console.error)(p);
  };
}

/// Whether the engine can suspend a wasm call on a promise (JSPI), so
/// `run` gives the event loop the thread while the program waits.
export const canSuspend =
  typeof WebAssembly.Suspending === "function" && typeof WebAssembly.promising === "function";

// A rejection or a thrown value as one line of text.
function message(e) {
  return e instanceof Error ? `${e.name}: ${e.message}` : String(e);
}

// A timer's delay in ms for `ns` (setTimeout takes at most 2^31 - 1).
const delay = (ns) => Math.min(2147483647, Math.max(0, Math.ceil(ns / 1e6)));

// An import wrapped in `WebAssembly.Suspending` traps when called
// outside `WebAssembly.promising`, even to return a plain value. The
// gate, a small module, calls `poll` / `wait` through the wrapper while
// its global `live` is set (in `run()`), else directly (`main()`, the
// other exports). Its sections are each under 128 bytes.
//
//   (import "h" "a" (func $sp (param i32 i32 i32 i32) (result i32)))
//   (import "h" "b" (func $pp (param i32 i32 i32 i32) (result i32)))
//   (import "h" "c" (func $sw (param i64 i32 i32) (result i32)))
//   (import "h" "d" (func $pw (param i64 i32 i32) (result i32)))
//   (import "h" "g" (global $live (mut i32)))
//   (func (export "p") (param i32 i32 i32 i32) (result i32)
//     (if (result i32) (global.get $live)
//       (then (call $sp (local.get 0) .. (local.get 3)))
//       (else (call $pp (local.get 0) .. (local.get 3)))))
//   (func (export "w") (param i64 i32 i32) (result i32) ...)
function suspendGate(poll, wait) {
  const sec = (id, ...b) => [id, b.length, ...b];
  const imp = (name, kind, ...rest) => [1, 0x68, 1, name.charCodeAt(0), kind, ...rest];
  const body = (n, f) => {
    const args = Array.from({ length: n }, (_, i) => [0x20, i]).flat();
    const b = [0, 0x23, 0, 0x04, 0x7f, ...args, 0x10, f, 0x05, ...args, 0x10, f + 1, 0x0b, 0x0b];
    return [b.length, ...b];
  };
  const bytes = new Uint8Array([
    0, 0x61, 0x73, 0x6d, 1, 0, 0, 0,
    ...sec(1, 2, 0x60, 4, 0x7f, 0x7f, 0x7f, 0x7f, 1, 0x7f, 0x60, 3, 0x7e, 0x7f, 0x7f, 1, 0x7f),
    ...sec(2, 5, ...imp("a", 0, 0), ...imp("b", 0, 0), ...imp("c", 0, 1), ...imp("d", 0, 1), ...imp("g", 3, 0x7f, 1)),
    ...sec(3, 2, 0, 1),
    ...sec(7, 2, 1, 0x70, 0, 4, 1, 0x77, 0, 5),
    ...sec(10, 2, ...body(4, 0), ...body(3, 2)),
  ]);
  const live = new WebAssembly.Global({ value: "i32", mutable: true }, 0);
  const h = { a: new WebAssembly.Suspending(poll), b: poll, c: new WebAssembly.Suspending(wait), d: wait, g: live };
  const { exports } = new WebAssembly.Instance(new WebAssembly.Module(bytes), { h });
  return { poll: exports.p, wait: exports.w, live };
}

// Block for `ms`: `Atomics.wait` where the thread may block (node, a
// worker), else spin (a browser's main thread cannot block).
function sleep(ms) {
  if (ms <= 0) return;
  try {
    Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0, ms);
  } catch {
    const end = performance.now() + ms;
    while (performance.now() < end);
  }
}

// `<+09>`, `<-0330>`: a numeric abbreviation of `east` seconds.
function abbr(east) {
  const m = Math.round(Math.abs(east) / 60);
  const hh = String(Math.floor(m / 60)).padStart(2, "0");
  return `<${east < 0 ? "-" : "+"}${hh}${m % 60 ? String(m % 60).padStart(2, "0") : ""}>`;
}

// `[-]h[:mm[:ss]]` of `secs`.
function hms(secs) {
  const s = Math.abs(secs);
  let t = `${secs < 0 ? "-" : ""}${Math.floor(s / 3600)}`;
  if (s % 3600) t += `:${String(Math.floor(s / 60) % 60).padStart(2, "0")}`;
  if (s % 60) t += `:${String(s % 60).padStart(2, "0")}`;
  return t;
}

// `Mm.w.d/time` of the wall-clock reading `ms` (as UTC fields).
function ruleDay(ms) {
  const d = new Date(ms);
  const day = d.getUTCDate();
  const days = new Date(Date.UTC(d.getUTCFullYear(), d.getUTCMonth() + 1, 0)).getUTCDate();
  const week = day + 7 > days ? 5 : Math.ceil(day / 7);
  const secs = Math.round((((ms % 86400000) + 86400000) % 86400000) / 1000);
  return `M${d.getUTCMonth() + 1}.${week}.${d.getUTCDay()}/${hms(secs)}`;
}

/// The local zone as `name\nrule`: the tz database name `Intl` reports
/// and a POSIX `TZ` rule of the offsets and transitions `Date` gives for
/// the year of `now` (one rule for every year: no history).
export function localZone(now = Date.now()) {
  let name = "";
  try {
    name = Intl.DateTimeFormat().resolvedOptions().timeZone ?? "";
  } catch {}
  // ICU's name for a zone it could not tell.
  if (name === "Etc/Unknown") name = "";
  const DAY = 86400000;
  const off = (ms) => -new Date(ms).getTimezoneOffset() * 60;
  const year = new Date(now).getUTCFullYear();
  const end = Date.UTC(year + 1, 0, 1);
  const changes = [];
  let prev = off(Date.UTC(year, 0, 1));
  for (let t = Date.UTC(year, 0, 1) + DAY; t <= end; t += DAY) {
    const o = off(t);
    if (o === prev) continue;
    // The first second with the new offset.
    let [lo, hi] = [t - DAY, t];
    while (hi - lo > 1000) {
      const mid = lo + Math.floor((hi - lo) / 2000) * 1000;
      if (off(mid) === prev) lo = mid;
      else hi = mid;
    }
    changes.push({ at: hi, after: o });
    prev = o;
  }
  if (changes.length !== 2 || changes[0].after === changes[1].after) {
    const o = off(now);
    return `${name}\n${abbr(o)}${hms(-o)}`;
  }
  const dst = Math.max(changes[0].after, changes[1].after);
  const std = Math.min(changes[0].after, changes[1].after);
  const start = changes.find((c) => c.after === dst);
  const stop = changes.find((c) => c.after === std);
  // POSIX: daylight time starts at a standard-time reading and ends at
  // a daylight-time one.
  return (
    `${name}\n${abbr(std)}${hms(-std)}${abbr(dst)}${hms(-dst)}` +
    `,${ruleDay(start.at + std * 1000)},${ruleDay(stop.at + dst * 1000)}`
  );
}

/// JS values a glue module hands the program: a handle is a u32 index,
/// 0 never one (a null handle).
export class Handles {
  #values = [undefined];
  #free = [];

  /// A new handle to `value`.
  add(value) {
    const h = this.#free.pop() ?? this.#values.length;
    this.#values[h] = value;
    return h;
  }

  /// The value of handle `h`; throws for 0 or a dropped handle.
  get(h) {
    if (h === 0 || !(h > 0 && h < this.#values.length) || this.#free.includes(h)) {
      throw new TypeError(`nabi.mjs: ${h} is not a live handle`);
    }
    return this.#values[h];
  }

  /// Drop handle `h`: its value, and its index free for reuse.
  drop(h) {
    const v = this.get(h);
    this.#values[h] = undefined;
    this.#free.push(h);
    return v;
  }
}

/// What a glue module's factory gets: the program's memory and exports
/// (set once it is instantiated, so for import calls, not the factory's
/// own body), readers of linear memory, `Handles` tables and `load`'s
/// options (a page's canvas, say).
class GlueContext {
  #get;
  constructor(get, options) {
    this.#get = get;
    this.options = options;
  }

  /// The program's `WebAssembly.Memory`.
  get memory() {
    return this.#get().memory;
  }

  /// The program's exports, as `load` returns them: its
  /// `#[export_name("x")] extern "C" fn`s, to call back into it.
  get exports() {
    return this.#get().exports;
  }

  /// A view of linear memory (anew after each call: memory may grow).
  view() {
    return new DataView(this.memory.buffer);
  }

  /// `n` bytes of linear memory at `p`, not copied.
  bytes(p, n) {
    return new Uint8Array(this.memory.buffer, p, n);
  }

  /// The UTF-8 text of `n` bytes at `p`.
  string(p, n) {
    return new TextDecoder().decode(this.bytes(p, n));
  }

  /// A new, empty handle table.
  handles() {
    return new Handles();
  }
}

// `glue`'s import modules: a module's default factory called on `ctx`,
// else its exported functions.
async function glueImports(glue, ctx) {
  const out = {};
  for (const [name, m] of Object.entries(glue)) {
    const factory = typeof m === "function" ? m : m?.default;
    out[name] =
      typeof factory === "function"
        ? await factory(ctx)
        : Object.fromEntries(Object.entries(m ?? {}).filter(([, v]) => typeof v === "function"));
  }
  return out;
}

/// Instantiate `wasm` (bytes, a `WebAssembly.Module`, or a `Response` /
/// promise of one) and run its program on the event loop: the exit code.
export async function run(wasm, opts) {
  return (await load(wasm, opts)).run();
}

/// Instantiate `wasm` and initialize it: `{ exports, main, run }`.
/// `run()` runs the program on the event loop (where the engine has
/// JSPI): a promise of its exit code (an exit or a failure included).
/// `main()` runs it in one call: its exit code. One run at a time. An
/// export that exits or traps throws.
export async function load(wasm, options = {}) {
  const {
    args = ["main"],
    env = {},
    write = consoleWriter(),
    stdin = new Uint8Array(0),
    functions = {},
    imports = {},
    glue = {},
  } = options;
  const enc = new TextEncoder();
  const dec = new TextDecoder();
  const input = typeof stdin === "string" ? enc.encode(stdin) : stdin;
  let inputAt = 0;
  const argv = args.map((a) => enc.encode(a + "\0"));
  const envv = Object.entries(env).map(([k, v]) => enc.encode(`${k}=${v}\0`));
  let memory;
  let exports;
  const view = () => new DataView(memory.buffer);
  const bytes = (p, n) => new Uint8Array(memory.buffer, p, n);
  const strings = (list) => ({
    sizes(countPtr, sizePtr) {
      view().setUint32(countPtr, list.length, true);
      view().setUint32(sizePtr, list.reduce((n, s) => n + s.length, 0), true);
      return 0;
    },
    get(ptrs, buf) {
      for (const s of list) {
        view().setUint32(ptrs, buf, true);
        bytes(buf, s.length).set(s);
        ptrs += 4;
        buf += s.length;
      }
      return 0;
    },
  });
  const a = strings(argv);
  const e = strings(envv);
  const now = (id) =>
    id === 0 ? BigInt(Date.now()) * 1000000n : BigInt(Math.round(performance.now() * 1e6));
  const wasi = {
    args_sizes_get: a.sizes,
    args_get: a.get,
    environ_sizes_get: e.sizes,
    environ_get: e.get,
    clock_res_get(_id, out) {
      view().setBigUint64(out, 1000n, true);
      return 0;
    },
    clock_time_get(id, _precision, out) {
      view().setBigUint64(out, now(id), true);
      return 0;
    },
    random_get(buf, len) {
      for (let off = 0; off < len; off += 65536) {
        crypto.getRandomValues(bytes(buf + off, Math.min(65536, len - off)));
      }
      return 0;
    },
    fd_write(fd, iovs, n, written) {
      if (fd !== 1 && fd !== 2) return EBADF;
      let total = 0;
      for (let i = 0; i < n; i++) {
        const p = view().getUint32(iovs + 8 * i, true);
        const len = view().getUint32(iovs + 8 * i + 4, true);
        try {
          write(fd, bytes(p, len).slice());
        } catch (err) {
          if (err?.code === "EPIPE") return EPIPE;
          throw err;
        }
        total += len;
      }
      view().setUint32(written, total, true);
      return 0;
    },
    // stdin: `input`, then at its end.
    fd_read(fd, iovs, n, read) {
      if (fd !== 0) return EBADF;
      let total = 0;
      for (let i = 0; i < n && inputAt < input.length; i++) {
        const p = view().getUint32(iovs + 8 * i, true);
        const len = view().getUint32(iovs + 8 * i + 4, true);
        const k = Math.min(len, input.length - inputAt);
        bytes(p, k).set(input.subarray(inputAt, inputAt + k));
        inputAt += k;
        total += k;
      }
      view().setUint32(read, total, true);
      return 0;
    },
    // stdin / stdout / stderr are terminals (a character device without
    // seek or tell), so wasi-libc's isatty holds and the runtime flushes
    // stdout at each newline: a page shows a line as it is printed, and a
    // program stopped from outside keeps what it printed.
    fd_fdstat_get(fd, buf) {
      if (fd > 2) return ENOSYS;
      const v = view();
      v.setUint8(buf, 2);
      v.setUint16(buf + 2, 0, true);
      v.setBigUint64(buf + 8, 0n, true);
      v.setBigUint64(buf + 16, 0n, true);
      return 0;
    },
    // One pre-opened directory, `/`, whose every call fails with ENOSYS:
    // file system calls report Unsupported rather than "no such file".
    fd_prestat_get(fd, buf) {
      if (fd !== 3) return EBADF;
      view().setUint8(buf, 0);
      view().setUint32(buf + 4, 1, true);
      return 0;
    },
    fd_prestat_dir_name(fd, path, len) {
      if (fd !== 3 || len < 1) return EBADF;
      view().setUint8(path, 0x2f);
      return 0;
    },
    proc_exit(code) {
      throw new Exit(code);
    },
    sched_yield: () => 0,
    // Clock subscriptions only: sleep to the earliest, report it.
    poll_oneoff(subs, events, n, nevents) {
      let best = -1;
      let wake = Infinity;
      const t = Number(now(1)) / 1e6;
      for (let i = 0; i < n; i++) {
        const s = subs + 48 * i;
        if (view().getUint8(s + 8) !== 0) return ENOSYS;
        const id = view().getUint32(s + 16, true);
        const timeout = Number(view().getBigUint64(s + 24, true)) / 1e6;
        const abs = view().getUint16(s + 40, true) & 1;
        const at = abs ? timeout - (Number(now(id)) / 1e6 - t) : t + timeout;
        if (at < wake) [best, wake] = [i, at];
      }
      if (best < 0) return ENOSYS;
      const fired = () => {
        const ev = new Uint8Array(memory.buffer, events, 32);
        ev.fill(0);
        view().setBigUint64(events, view().getBigUint64(subs + 48 * best, true), true);
        view().setUint32(nevents, 1, true);
        return 0;
      };
      if (!live || wake <= t) {
        sleep(wake - t);
        return fired();
      }
      return suspend((resume) => setTimeout(() => resume(fired()), delay((wake - t) * 1e6)));
    },
  };

  // `std::js`'s calls, each a promise the host numbers. `live`: in
  // `run()` with JSPI and not suspended, where an import may return a
  // promise to suspend the program on; `settled`: the ids settled since
  // the program last looked; `onSettle`: ends the program's current wait.
  let live = false;
  const setLive = (v) => {
    live = v;
    if (gate) gate.live.value = v ? 1 : 0;
  };
  let running = false;
  const ops = new Map();
  let nextOp = 1;
  let settled = [];
  let onSettle = null;
  const finish = (id, state, text, data = new Uint8Array(0)) => {
    const op = ops.get(id);
    if (op?.state !== 0) return;
    Object.assign(op, { state, text: enc.encode(text), data, abort: null });
    settled.push(id);
    onSettle?.();
  };
  // Give the event loop the thread until `start(resume)` resumes the
  // program; what it printed so far shows first.
  const suspend = (start) => {
    instance.exports.nabi_stdio_flush?.();
    instance.exports.fflush?.(0);
    setLive(false);
    return new Promise((ok) =>
      start((v) => {
        setLive(true);
        ok(v);
      }),
    );
  };
  // `head`: the method, the URL and a `name: value` line per header.
  const startFetch = (id, head, body) => {
    const [method, url, ...lines] = head.split("\n");
    const headers = lines.map((l) => {
      const i = l.indexOf(":");
      return [l.slice(0, i), l.slice(i + 1).trimStart()];
    });
    const ac = new AbortController();
    ops.get(id).abort = () => ac.abort();
    const init = { method, headers, signal: ac.signal };
    if (method !== "GET" && method !== "HEAD") init.body = body;
    fetch(url, init)
      .then(async (res) => {
        const data = new Uint8Array(await res.arrayBuffer());
        const hs = [...res.headers].map(([k, v]) => `\n${k}: ${v}`).join("");
        finish(id, 1, `${res.status}\n${res.statusText}\n${res.url}${hs}`, data);
      })
      .catch((e) => finish(id, 2, message(e)));
  };
  const web = {
    // Start call `kind` (0: `functions[text]` on the bytes as text; 1: a
    // fetch of the request head `text` with the bytes as its body): its
    // id; -1 where nothing can wait for it, -2 without such a function.
    web_start(kind, tp, tl, bp, bl) {
      if (!live) return -1;
      const text = dec.decode(bytes(tp, tl));
      const body = bytes(bp, bl).slice();
      const f = kind === 0 && Object.hasOwn(functions, text) ? functions[text] : undefined;
      if (kind === 0 && typeof f !== "function") return -2;
      const id = nextOp++;
      ops.set(id, { state: 0 });
      if (kind === 1) {
        startFetch(id, text, body);
      } else {
        new Promise((ok) => ok(f(dec.decode(body)))).then(
          (v) => finish(id, 1, v == null ? "" : String(v)),
          (e) => finish(id, 2, message(e)),
        );
      }
      return id;
    },
    // 0 while call `id` runs, 1 once it resolved, 2 once it failed.
    web_state: (id) => ops.get(id)?.state ?? 2,
    // Part `part` (0 the text, 1 the bytes) of a settled call into
    // `buf`: its full length.
    web_part(id, part, buf, len) {
      const op = ops.get(id);
      const src = (part === 0 ? op?.text : op?.data) ?? new Uint8Array(0);
      bytes(buf, Math.min(len, src.length)).set(src.subarray(0, len));
      return src.length;
    },
    web_drop(id) {
      ops.get(id)?.abort?.();
      ops.delete(id);
    },
    // Until a call settles or `timeout` ns pass (< 0: no limit): the ids
    // settled meanwhile into `out`, their count; -1 for a wait nothing
    // can end.
    web_wait(timeout, out, max) {
      const take = () => {
        const k = Math.min(max, settled.length);
        for (let i = 0; i < k; i++) view().setInt32(out + 4 * i, settled[i], true);
        settled = settled.slice(k);
        return k;
      };
      if (settled.length > 0) return take();
      const pending = [...ops.values()].some((op) => op.state === 0);
      if (timeout < 0n && !(live && pending)) return -1;
      if (!live) {
        // Nothing settles while the thread is held.
        sleep(Number(timeout) / 1e6);
        return 0;
      }
      if (timeout === 0n) return 0;
      return suspend((resume) => {
        const timer = timeout > 0n ? setTimeout(() => onSettle(), delay(Number(timeout))) : undefined;
        onSettle = () => {
          clearTimeout(timer);
          onSettle = null;
          resume(take());
        };
      });
    },
  };
  let zone;
  // The waits that may suspend, through the gate where there is JSPI.
  const gate = canSuspend ? suspendGate(wasi.poll_oneoff, web.web_wait) : null;
  const ctx = new GlueContext(() => ({ memory, exports }), options);
  const all = {
    ...(await glueImports(glue, ctx)),
    ...imports,
    wasi_snapshot_preview1: new Proxy(
      { ...wasi, poll_oneoff: gate?.poll ?? wasi.poll_oneoff },
      { get: (target, name) => target[name] ?? (() => ENOSYS) },
    ),
    nabi: {
      // `TimeZone::local()`'s zone: up to `len` bytes at `buf`, its
      // full length.
      time_zone(buf, len) {
        zone ??= enc.encode(localZone());
        bytes(buf, Math.min(len, zone.length)).set(zone.subarray(0, len));
        return zone.length;
      },
      ...web,
      web_wait: gate?.wait ?? web.web_wait,
    },
  };
  const source = await wasm;
  const module =
    source instanceof WebAssembly.Module
      ? source
      : typeof Response !== "undefined" && source instanceof Response
        ? await WebAssembly.compileStreaming(source)
        : await WebAssembly.compile(source);
  const instance = await WebAssembly.instantiate(module, all);
  memory = instance.exports.memory;
  const fail = (msg) => {
    write(2, enc.encode(msg));
    return 134;
  };
  // stdout is the runtime's buffer (and C's, when the program uses
  // it), flushed after each call into the module.
  const flushed =
    (f) =>
    (...args) => {
      try {
        return f(...args);
      } finally {
        instance.exports.nabi_stdio_flush?.();
        instance.exports.fflush?.(0);
      }
    };
  exports = {};
  for (const [name, v] of Object.entries(instance.exports)) {
    exports[name] = typeof v === "function" ? flushed(v) : v;
  }
  // The exit code of a program that ended by throwing `err`.
  const ended = (err) => {
    if (err instanceof Exit) return err.code;
    // The engine's call stack (runtime error: stack overflow): a
    // RangeError in V8 and JavaScriptCore, SpiderMonkey's InternalError
    // "too much recursion".
    if (err instanceof RangeError || (err?.name === "InternalError" && /recursion/.test(err.message))) {
      return fail("\nthread 'main' has overflowed its stack\nfatal runtime error: stack overflow, aborting\n");
    }
    if (err instanceof WebAssembly.RuntimeError) return fail(`wasm trap: ${err.message}\n`);
    throw err;
  };
  const begin = () => {
    if (running) throw new Error("nabi.mjs: the program is already running");
    running = true;
  };
  const main = () => {
    begin();
    try {
      return exports.main();
    } catch (err) {
      return ended(err);
    } finally {
      running = false;
    }
  };
  const go = canSuspend ? WebAssembly.promising(instance.exports.main) : null;
  const runAsync = async () => {
    if (!go) return main();
    begin();
    setLive(true);
    try {
      return await go();
    } catch (err) {
      return ended(err);
    } finally {
      setLive(false);
      running = false;
      instance.exports.nabi_stdio_flush?.();
      instance.exports.fflush?.(0);
      // Calls the program left running.
      for (const id of [...ops.keys()]) web.web_drop(id);
      settled = [];
    }
  };
  instance.exports._initialize();
  return { exports, main, run: runAsync };
}

if (typeof process !== "undefined" && process.argv?.[1]) {
  const { fileURLToPath } = await import("node:url");
  const { resolve } = await import("node:path");
  if (fileURLToPath(import.meta.url) === resolve(process.argv[1])) {
    const { existsSync, readFileSync, writeSync } = await import("node:fs");
    const { pathToFileURL } = await import("node:url");
    const [file, ...rest] = process.argv.slice(2);
    // `nabi build`'s JS glue for `app.wasm`: `app.glue.mjs`.
    const index = file.replace(/(\.wasm)?$/, ".glue.mjs");
    const glue = existsSync(index) ? (await import(pathToFileURL(resolve(index)).href)).default : {};
    const env = Object.fromEntries(Object.entries(process.env));
    // `run` runs on a JSPI stack of its own: as deep as node's
    // `--stack-size` lets the main one go.
    const deep = process.execArgv.map((a) => a.match(/^--stack[-_]size=(\d+)$/)?.[1]).find(Boolean);
    if (canSuspend && deep) {
      const v8 = await import("node:v8");
      v8.setFlagsFromString(`--wasm-stack-switching-stack-size=${deep}`);
    }
    // stdout or stderr closed under the program (`| head`): it dies of
    // SIGPIPE like a native one. Windows has no SIGPIPE: the write
    // fails with EPIPE, as a native write does there.
    const closed = () => {
      if (process.platform === "win32") return;
      // libuv sets SIGPIPE back to its default (node ignores it) when
      // the last listener goes.
      const none = () => {};
      process.on("SIGPIPE", none);
      process.off("SIGPIPE", none);
      process.kill(process.pid, "SIGPIPE");
      process.exit(128 + 13);
    };
    for (const s of [process.stdout, process.stderr]) {
      s.on("error", (err) => {
        if (err?.code !== "EPIPE") throw err;
        closed();
      });
    }
    const write = (fd, b) => {
      try {
        for (let off = 0; off < b.length; ) off += writeSync(fd, b, off);
      } catch (err) {
        if (err?.code === "EPIPE") closed();
        throw err;
      }
    };
    process.exitCode = await run(readFileSync(file), { args: [file, ...rest], env, write, glue });
  }
}
