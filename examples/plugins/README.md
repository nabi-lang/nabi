# plugins

A host program that loads two plugins with `std::plugin` and calls
them. The plugins are packages inside this one:

- `plugins/wordcount` counts a page's lines and words and finds its
  most used word, and hands out a closure that keeps a running tally.
- `plugins/shout` rewrites a page in capitals.
- `page` is an ordinary library both sides depend on. `page::Page` and
  `page::Note` are one type in the host and in each plugin, so values
  cross as they are; a plugin takes `page` from the program that loads
  it.

What it shows:

- A plugin is a library package with `lib: { kind: "plugin" }`. The
  host lists each one as a dependency with `plugin: true`, so
  `nabi build` builds it as a plugin beside the program (same profile,
  same target), and `plugin::beside(name)` finds it there. Nothing else
  needs building first.
- `p.get::<F>("pkg::name")` gets a `pub fn` of exactly type `F`. The
  host asks both plugins for `notes` with one signature; asking for the
  wrong type, or a function that is not there, is a `PluginError` that
  says what to do, not a crash.
- A closure made by a plugin keeps its state between calls.
- `unload` waits for what is still alive: while the host holds the
  tally closure, `wordcount` unloads later; `shout` goes at once.

## Run

```sh
nabi run
nabi run -- notes.txt
```

The first line of the file is the page's title. Output with the
built-in page:

```
loaded wordcount 0.2.0
loaded shout 0.1.0

[wordcount] 3 lines, 15 words
[wordcount] "the" 4 times
[shout] lines already shouting: 1

# A SMALL POEM!
THE CAT SAT ON THE MAT
THE MAT WAS FLAT!
AND THE CAT WAS FAT

words seen by the tally: 30
shout::apply: found
shout::apply: shout::apply is not a `fn(str) -> str`; give `get` the exact type shout::apply is declared with in its package: `fn(page::Page) -> page::Page`
shout::whisper: the plugin has no `pub fn` or static at shout::whisper (a generic function is not exported: export a concrete `pub fn` that calls it)

wordcount: unloads later: an object of one of its types is still alive; drop it, then the plugin unloads at a later collection (`plugin::wait_unloaded`)
shout: unloaded
the tally still runs: 45
```

`nabi test` builds the plugins too and loads them in its tests. A
plugin and its host must come from the same toolchain; `nabi build`
builds both with the one it runs.

Plugins load on macOS (arm64), Linux (glibc) and Windows. Building for
wasm32 or a static musl target stops with an error: there a program
cannot load code while it runs.
