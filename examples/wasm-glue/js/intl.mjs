// The JS side of src/intl.nabi: import module "intl" (this file's stem).
// A wasm32-unknown-unknown build copies it to js/intl.mjs beside the
// program, and wasm-glue.glue.mjs hands it to nabi.mjs's `load`.
//
// The default export is a factory: `load` calls it once with the
// program's context, before it instantiates the module.

export default function (nabi) {
  // Intl objects live here; the program holds their u32 handles.
  const formats = nabi.handles();
  const enc = new TextEncoder();

  // Write `text` as UTF-8 to the `cap` bytes at `p`; its full length,
  // so the caller can retry with more room.
  const put = (text, p, cap) => {
    const bytes = enc.encode(text);
    if (bytes.length <= cap) nabi.bytes(p, bytes.length).set(bytes);
    return bytes.length;
  };

  return {
    // A number format for a locale with at most `digits` fraction
    // digits; 0 (none) for a locale Intl rejects.
    number_format_new(p, n, digits) {
      try {
        const f = new Intl.NumberFormat(nabi.string(p, n), { maximumFractionDigits: digits });
        return formats.add(f);
      } catch {
        return 0;
      }
    },
    number_format(h, x, p, cap) {
      return put(formats.get(h).format(x), p, cap);
    },
    number_format_drop(h) {
      formats.drop(h);
    },
    // The plural category of `x` in a locale: "one", "few", "other", ...
    plural(lp, ln, x, p, cap) {
      return put(new Intl.PluralRules(nabi.string(lp, ln)).select(x), p, cap);
    },
    // Where the program runs: the browser's or node's user agent.
    agent(p, cap) {
      return put(globalThis.navigator?.userAgent ?? "unknown", p, cap);
    },
  };
}
