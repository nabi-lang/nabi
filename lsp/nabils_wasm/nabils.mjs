// nabils in the browser (or node 18+): the language server as a
// wasm32-wasip1 module, on a file system in memory.
//
//   import { start } from "./nabils.mjs";
//   const ls = await start(new URL("./nabils.wasm", import.meta.url), {
//     onMessage: (msg) => client.receive(msg),
//   });
//   ls.addPackage("json", { "src/lib.nabi": "..." });
//   ls.send({ jsonrpc: "2.0", id: 1, method: "initialize", params: {} });
//
// Messages are JSON-RPC objects (no Content-Length framing). Replies and
// notifications come through onMessage, during send() and later, when
// a check waiting for edits to settle runs (on a timer). The module
// carries the library sources (under /nabi/lib); everything else is
// added with addFiles / addPackage. No process runs: the `nabi.add`
// command is not offered. A panic of the server traps: onError gets it
// and the server is dead; start another and initialize it again.

const ERRNO = {
  SUCCESS: 0,
  BADF: 8,
  EXIST: 20,
  INVAL: 28,
  ISDIR: 31,
  NOENT: 44,
  NOSYS: 52,
  NOTDIR: 54,
  NOTEMPTY: 55,
};
const FILETYPE = { CHAR: 2, DIR: 3, FILE: 4 };
const OFLAGS = { CREAT: 1, DIRECTORY: 2, EXCL: 4, TRUNC: 8 };
const FDFLAGS = { APPEND: 1 };

/** Where addPackage puts a package. */
export const PACKAGES = "/nabi/packages";

class Exit extends Error {
  constructor(code) {
    super(`nabils exited with ${code}`);
    this.code = code;
  }
}

const dir = () => ({ kind: FILETYPE.DIR, entries: new Map() });
const file = (data) => ({ kind: FILETYPE.FILE, data, size: data.length });

/** The file system in memory, and the WASI preview 1 calls on it. */
class Fs {
  constructor(stderr) {
    this.root = dir();
    this.inodes = new WeakMap();
    this.ino = 1n;
    // 0-2: stdio; 3: the preopened root.
    this.fds = new Map([[3, { node: this.root, pos: 0 }]]);
    this.next = 4;
    this.stderr = stderr;
    this.line = "";
    this.dec = new TextDecoder();
    this.enc = new TextEncoder();
    this.memory = null;
  }

  inode(node) {
    let n = this.inodes.get(node);
    if (n === undefined) {
      n = this.ino++;
      this.inodes.set(node, n);
    }
    return n;
  }

  /** The node at absolute `path` and its parent and name; `make`
   * creates missing directories. */
  walk(path, from = this.root, make = false) {
    const parts = path.split("/").filter((p) => p && p !== ".");
    const stack = [from];
    for (let i = 0; i < parts.length; i++) {
      const p = parts[i];
      const at = stack[stack.length - 1];
      if (p === "..") {
        if (stack.length > 1) stack.pop();
        continue;
      }
      if (at.kind !== FILETYPE.DIR) return { err: ERRNO.NOTDIR };
      let next = at.entries.get(p);
      if (next === undefined) {
        if (i < parts.length - 1 && make) {
          next = dir();
          at.entries.set(p, next);
        } else if (i === parts.length - 1) {
          return { parent: at, name: p };
        } else {
          return { err: ERRNO.NOENT };
        }
      }
      stack.push(next);
    }
    const node = stack[stack.length - 1];
    return { node, parent: stack[stack.length - 2] ?? node, name: parts[parts.length - 1] ?? "" };
  }

  writeFile(path, text) {
    const data = typeof text === "string" ? this.enc.encode(text) : text;
    const w = this.walk(path, this.root, true);
    if (w.err) throw new Error(`nabils: cannot write ${path}`);
    if (w.node?.kind === FILETYPE.DIR) throw new Error(`nabils: ${path} is a directory`);
    w.parent.entries.set(w.name, file(data));
  }

  readFile(path) {
    const w = this.walk(path);
    if (w.node?.kind !== FILETYPE.FILE) return undefined;
    return this.dec.decode(w.node.data.subarray(0, w.node.size));
  }

  view() {
    return new DataView(this.memory.buffer);
  }

  bytes(ptr, len) {
    return new Uint8Array(this.memory.buffer, ptr, len);
  }

  str(ptr, len) {
    return this.dec.decode(this.bytes(ptr, len).slice());
  }

  /** The node `path` names from directory fd `fd`. */
  at(fd, ptr, len) {
    const d = this.fds.get(fd);
    if (!d) return { err: ERRNO.BADF };
    if (d.node.kind !== FILETYPE.DIR) return { err: ERRNO.NOTDIR };
    return this.walk(this.str(ptr, len), d.node);
  }

  stat(node, buf) {
    const v = this.view();
    for (let i = 0; i < 64; i += 8) v.setBigUint64(buf + i, 0n, true);
    v.setBigUint64(buf + 8, this.inode(node), true);
    v.setUint8(buf + 16, node.kind);
    v.setBigUint64(buf + 24, 1n, true);
    v.setBigUint64(buf + 32, BigInt(node.kind === FILETYPE.FILE ? node.size : 0), true);
  }

  imports() {
    const fs = this;
    const ok = ERRNO.SUCCESS;
    return {
      args_get: () => ok,
      args_sizes_get(argc, size) {
        fs.view().setUint32(argc, 0, true);
        fs.view().setUint32(size, 0, true);
        return ok;
      },
      environ_get: () => ok,
      environ_sizes_get(count, size) {
        fs.view().setUint32(count, 0, true);
        fs.view().setUint32(size, 0, true);
        return ok;
      },
      clock_time_get(id, _precision, out) {
        const ms = id === 0 ? Date.now() : performance.now();
        fs.view().setBigUint64(out, BigInt(Math.round(ms * 1e6)), true);
        return ok;
      },
      random_get(buf, len) {
        crypto.getRandomValues(fs.bytes(buf, len));
        return ok;
      },
      sched_yield: () => ok,
      proc_exit(code) {
        throw new Exit(code);
      },
      fd_prestat_get(fd, buf) {
        if (fd !== 3) return ERRNO.BADF;
        fs.view().setUint8(buf, 0);
        fs.view().setUint32(buf + 4, 1, true);
        return ok;
      },
      fd_prestat_dir_name(fd, ptr, len) {
        if (fd !== 3) return ERRNO.BADF;
        if (len > 0) fs.bytes(ptr, 1)[0] = 0x2f;
        return ok;
      },
      fd_fdstat_get(fd, buf) {
        const v = fs.view();
        let kind = FILETYPE.CHAR;
        if (fd > 2) {
          const d = fs.fds.get(fd);
          if (!d) return ERRNO.BADF;
          kind = d.node.kind;
        }
        v.setUint8(buf, kind);
        v.setUint16(buf + 2, 0, true);
        v.setBigUint64(buf + 8, 0xffffffffn, true);
        v.setBigUint64(buf + 16, 0xffffffffn, true);
        return ok;
      },
      fd_filestat_get(fd, buf) {
        const d = fs.fds.get(fd);
        if (!d) return ERRNO.BADF;
        fs.stat(d.node, buf);
        return ok;
      },
      fd_filestat_set_times: () => ok,
      path_filestat_get(fd, _flags, ptr, len, buf) {
        const w = fs.at(fd, ptr, len);
        if (w.err) return w.err;
        if (!w.node) return ERRNO.NOENT;
        fs.stat(w.node, buf);
        return ok;
      },
      path_open(fd, _dirflags, ptr, len, oflags, _rb, _ri, fdflags, out) {
        const w = fs.at(fd, ptr, len);
        if (w.err) return w.err;
        let node = w.node;
        if (node && oflags & OFLAGS.EXCL && oflags & OFLAGS.CREAT) return ERRNO.EXIST;
        if (!node) {
          if (!(oflags & OFLAGS.CREAT)) return ERRNO.NOENT;
          node = file(new Uint8Array(0));
          w.parent.entries.set(w.name, node);
        }
        if (oflags & OFLAGS.DIRECTORY && node.kind !== FILETYPE.DIR) return ERRNO.NOTDIR;
        if (oflags & OFLAGS.TRUNC) {
          if (node.kind === FILETYPE.DIR) return ERRNO.ISDIR;
          node.data = new Uint8Array(0);
          node.size = 0;
        }
        const n = fs.next++;
        fs.fds.set(n, { node, pos: 0, append: (fdflags & FDFLAGS.APPEND) !== 0 });
        fs.view().setUint32(out, n, true);
        return ok;
      },
      fd_close(fd) {
        if (fd === 3 || !fs.fds.delete(fd)) return fd === 3 ? ok : ERRNO.BADF;
        return ok;
      },
      fd_read(fd, iovs, count, nread) {
        const d = fs.fds.get(fd);
        if (fd === 0) {
          fs.view().setUint32(nread, 0, true);
          return ok;
        }
        if (!d) return ERRNO.BADF;
        if (d.node.kind !== FILETYPE.FILE) return ERRNO.ISDIR;
        let total = 0;
        const v = fs.view();
        for (let i = 0; i < count; i++) {
          const ptr = v.getUint32(iovs + i * 8, true);
          const len = v.getUint32(iovs + i * 8 + 4, true);
          const n = Math.min(len, d.node.size - d.pos);
          if (n <= 0) break;
          fs.bytes(ptr, n).set(d.node.data.subarray(d.pos, d.pos + n));
          d.pos += n;
          total += n;
        }
        v.setUint32(nread, total, true);
        return ok;
      },
      fd_write(fd, iovs, count, nwritten) {
        const v = fs.view();
        let total = 0;
        const chunks = [];
        for (let i = 0; i < count; i++) {
          const ptr = v.getUint32(iovs + i * 8, true);
          const len = v.getUint32(iovs + i * 8 + 4, true);
          chunks.push(fs.bytes(ptr, len).slice());
          total += len;
        }
        if (fd === 1 || fd === 2) {
          for (const c of chunks) fs.line += fs.dec.decode(c, { stream: true });
          let nl;
          while ((nl = fs.line.indexOf("\n")) >= 0) {
            fs.stderr(fs.line.slice(0, nl));
            fs.line = fs.line.slice(nl + 1);
          }
        } else {
          const d = fs.fds.get(fd);
          if (!d) return ERRNO.BADF;
          if (d.node.kind !== FILETYPE.FILE) return ERRNO.ISDIR;
          const f = d.node;
          if (d.append) d.pos = f.size;
          const end = d.pos + total;
          if (end > f.data.length) {
            const grown = new Uint8Array(Math.max(end, f.data.length * 2));
            grown.set(f.data.subarray(0, f.size));
            f.data = grown;
          }
          for (const c of chunks) {
            f.data.set(c, d.pos);
            d.pos += c.length;
          }
          f.size = Math.max(f.size, d.pos);
        }
        v.setUint32(nwritten, total, true);
        return ok;
      },
      fd_readdir(fd, buf, len, cookie, used) {
        const d = fs.fds.get(fd);
        if (!d) return ERRNO.BADF;
        if (d.node.kind !== FILETYPE.DIR) return ERRNO.NOTDIR;
        const names = [...d.node.entries.keys()].sort();
        const v = fs.view();
        let at = 0;
        for (let i = Number(cookie); i < names.length && at < len; i++) {
          const name = fs.enc.encode(names[i]);
          const head = new Uint8Array(24);
          const h = new DataView(head.buffer);
          h.setBigUint64(0, BigInt(i + 1), true);
          h.setBigUint64(8, fs.inode(d.node.entries.get(names[i])), true);
          h.setUint32(16, name.length, true);
          h.setUint8(20, d.node.entries.get(names[i]).kind);
          const entry = new Uint8Array(24 + name.length);
          entry.set(head);
          entry.set(name, 24);
          const n = Math.min(entry.length, len - at);
          fs.bytes(buf + at, n).set(entry.subarray(0, n));
          at += n;
        }
        v.setUint32(used, at, true);
        return ok;
      },
      path_create_directory(fd, ptr, len) {
        const w = fs.at(fd, ptr, len);
        if (w.err) return w.err;
        if (w.node) return ERRNO.EXIST;
        w.parent.entries.set(w.name, dir());
        return ok;
      },
      path_unlink_file(fd, ptr, len) {
        const w = fs.at(fd, ptr, len);
        if (w.err) return w.err;
        if (!w.node) return ERRNO.NOENT;
        if (w.node.kind === FILETYPE.DIR) return ERRNO.ISDIR;
        w.parent.entries.delete(w.name);
        return ok;
      },
      path_rename(fd, ptr, len, newFd, newPtr, newLen) {
        const from = fs.at(fd, ptr, len);
        const to = fs.at(newFd, newPtr, newLen);
        if (from.err || to.err) return from.err || to.err;
        if (!from.node) return ERRNO.NOENT;
        if (to.node === from.node) return ok;
        // Files only: nothing here renames a directory.
        if (from.node.kind === FILETYPE.DIR || to.node?.kind === FILETYPE.DIR) return ERRNO.ISDIR;
        from.parent.entries.delete(from.name);
        to.parent.entries.set(to.name, from.node);
        return ok;
      },
      path_remove_directory(fd, ptr, len) {
        const w = fs.at(fd, ptr, len);
        if (w.err) return w.err;
        if (!w.node) return ERRNO.NOENT;
        if (w.node.kind !== FILETYPE.DIR) return ERRNO.NOTDIR;
        if (w.node.entries.size) return ERRNO.NOTEMPTY;
        w.parent.entries.delete(w.name);
        return ok;
      },
      path_readlink: () => ERRNO.INVAL,
    };
  }
}

/** A running nabils. */
export class Server {
  constructor(instance, fs, options) {
    this.exports = instance.exports;
    this.fs = fs;
    this.onMessage = options.onMessage ?? (() => {});
    this.onError = options.onError ?? ((e) => console.error(e));
    this.timer = null;
    this.dead = false;
  }

  /** Call export `name`; a trap kills the server. */
  call(name, ...args) {
    if (this.dead) throw new Error("nabils is not running (it stopped after an error)");
    try {
      return this.exports[name](...args);
    } catch (e) {
      this.dead = true;
      clearTimeout(this.timer);
      this.onError(e instanceof Exit ? e : new Error(`nabils crashed: ${e.message}`, { cause: e }));
      return undefined;
    }
  }

  /** Copy `text` into the module: [ptr, len]; free with `free`. */
  put(text) {
    const data = this.fs.enc.encode(text);
    const ptr = this.call("nabils_alloc", data.length);
    if (ptr === undefined) return undefined;
    this.fs.bytes(ptr, data.length).set(data);
    return [ptr, data.length];
  }

  free(s) {
    if (s) this.call("nabils_free", s[0], s[1]);
  }

  /** Deliver the answer `len` bytes long, then plan the next idle. */
  deliver(len) {
    if (len === undefined) return;
    const ptr = this.exports.nabils_output();
    const msgs = JSON.parse(this.fs.dec.decode(this.fs.bytes(ptr, len).slice()));
    for (const m of msgs) this.onMessage(m);
    this.plan();
  }

  plan() {
    clearTimeout(this.timer);
    this.timer = null;
    const due = this.dead ? -1 : this.exports.nabils_due();
    if (due >= 0) this.timer = setTimeout(() => this.idle(), due);
  }

  /** Send a JSON-RPC message (an object or its JSON text). */
  send(message) {
    const text = typeof message === "string" ? message : JSON.stringify(message);
    const s = this.put(text);
    if (!s) return;
    const len = this.call("nabils_message", s[0], s[1]);
    this.free(s);
    this.deliver(len);
  }

  /** Run now the checks waiting for edits to settle. */
  idle() {
    this.deliver(this.call("nabils_idle"));
  }

  /** Add files: `{ "/abs/path": "text" }`. Open documents come with
   * didOpen; these are the files around them, read when a check
   * reaches them. */
  addFiles(files) {
    for (const [path, text] of Object.entries(files)) this.fs.writeFile(path, text);
  }

  /** Mount package `name` from its root file `root` for every check. */
  addExtern(name, root) {
    const n = this.put(name);
    const r = this.put(root);
    if (n && r) this.call("nabils_extern", n[0], n[1], r[0], r[1]);
    this.free(n);
    this.free(r);
    this.plan();
  }

  /** Add package `name` from `files` (paths in it, e.g. `src/lib.nabi`)
   * under PACKAGES/<name>, and mount it; its root directory. */
  addPackage(name, files, root = "src/lib.nabi") {
    const dir = `${PACKAGES}/${name}`;
    for (const [path, text] of Object.entries(files)) this.fs.writeFile(`${dir}/${path}`, text);
    this.addExtern(name, `${dir}/${root}`);
    return dir;
  }

  /** The text of a file in memory (a library or package source, for
   * a definition there), or undefined. */
  readFile(path) {
    return this.fs.readFile(path);
  }

  /** Stop the timer; the server is not used again. */
  dispose() {
    clearTimeout(this.timer);
    this.dead = true;
  }
}

async function compile(wasm) {
  if (wasm instanceof WebAssembly.Module) return wasm;
  if (typeof wasm === "string" || wasm instanceof URL) {
    const url = new URL(wasm, import.meta.url);
    if (url.protocol === "file:") {
      const { readFile } = await import("node:fs/promises");
      return WebAssembly.compile(await readFile(url));
    }
    wasm = fetch(url);
  }
  wasm = await wasm;
  if (typeof Response !== "undefined" && wasm instanceof Response) {
    if (WebAssembly.compileStreaming && wasm.headers.get("content-type") === "application/wasm") {
      return WebAssembly.compileStreaming(wasm);
    }
    return WebAssembly.compile(await wasm.arrayBuffer());
  }
  return WebAssembly.compile(wasm);
}

/** Start nabils from `wasm` (a URL, path, Response, bytes or module).
 *
 * options.onMessage(msg): each message the server sends.
 * options.onError(err): the server stopped (a panic traps).
 * options.onStderr(line): its log lines (default console.warn).
 * options.files: files to add first (addFiles). */
export async function start(wasm, options = {}) {
  const module = await compile(wasm);
  const fs = new Fs(options.onStderr ?? ((l) => console.warn(l)));
  const wasi = fs.imports();
  const imports = { wasi_snapshot_preview1: {} };
  for (const i of WebAssembly.Module.imports(module)) {
    if (i.module !== "wasi_snapshot_preview1") continue;
    imports.wasi_snapshot_preview1[i.name] = wasi[i.name] ?? (() => ERRNO.NOSYS);
  }
  const instance = await WebAssembly.instantiate(module, imports);
  fs.memory = instance.exports.memory;
  if (instance.exports._initialize) instance.exports._initialize();
  const server = new Server(instance, fs, options);
  if (options.files) server.addFiles(options.files);
  if (server.call("nabils_start") !== 0) throw new Error("nabils: cannot start");
  return server;
}
