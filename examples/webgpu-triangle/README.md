# webgpu-triangle

A coloured triangle drawn with the [`webgpu`](https://packages.nabi-lang.org)
package, from one program for two hosts:

- on the desktop, into an SDL window through wgpu-native (Metal on
  macOS, Vulkan or GL on Linux, D3D12 or Vulkan on Windows);
- in a browser, built for `wasm32-unknown-unknown`, into a canvas
  through the browser's WebGPU. The `webgpu` package ships JS glue
  (`js/webgpu.mjs`) that serves webgpu.h's functions there; the build
  copies it beside the program.

What differs is the host alone, picked by `#[cfg(target_family = "wasm")]`
in `src/main.nabi`: `src/desktop.nabi` opens the SDL window, reads its
input and handles `--frames`; `src/browser.nabi` takes the canvas the
page handed `nabi.mjs`'s `load`. The dependency on `sdl` is for
non-wasm targets only (`target:` in `nabi.nabion`).

- `src/scene.nabi`: the WGSL pipeline, a uniform buffer for the angle,
  aspect and tint, and one draw a frame. It knows nothing of the host.
- A page cannot block, so the adapter and the device come through
  `request_adapter_then` and `request_device_then`. On the desktop they
  call back before they return, so the same `main` serves both.
- `webgpu::animate` runs the frames: a loop on the desktop, one call per
  animation frame in a browser (after `main` has returned).

On the desktop, Space reverses the spin and the mouse's x position
tints the triangle; Esc or closing the window quits. The browser
version just spins.

## Run on the desktop

```sh
nabi run
nabi run -- --frames 120    # quit after 120 frames
```

wgpu-native and SDL3 come with the packages as shared libraries copied
next to the executable. Linux needs a Vulkan or GL driver (in a VM or
on CI, Mesa's software ones: `apt install mesa-vulkan-drivers`).

Output of `nabi run -- --frames 120` on a Mac:

```
adapter: Apple M6 (Metal)
drawing into 1600x1200
first frame drawn
120 frames, 119 drawn
```

On Linux under Xvfb, with Mesa's software Vulkan:

```
adapter: llvmpipe (LLVM 22.1.2, 256 bits) (Vulkan)
drawing into 800x600
first frame drawn
60 frames, 60 drawn
```

A frame is not drawn while the window is hidden or covered; the first
one usually is not, before the window is on screen.

## Run in a browser

```sh
web/build.sh
python3 -m http.server -d target/web
```

and open http://localhost:8000 in a browser with WebGPU (a recent
Chrome, Edge, Safari or Firefox). `web/build.sh` runs
`nabi build --release --target wasm32-unknown-unknown` and puts what the
page serves in `target/web`:

- `webgpu-triangle.wasm`, the program;
- `js/webgpu.mjs`, the `webgpu` package's glue, and
  `webgpu-triangle.glue.mjs`, which the build writes to import it;
- `nabi.mjs`, the toolchain's JS host, copied from
  `lib/nabi/targets/wasm32-unknown-unknown/` of the toolchain;
- `index.html` (from `web/`), which sizes the canvas and starts the
  program:

  ```js
  import { load } from "./nabi.mjs";
  import glue from "./webgpu-triangle.glue.mjs";
  const app = await load(fetch("webgpu-triangle.wasm"), { glue, canvas });
  await app.run();
  ```

The program's output goes to the browser's console:

```
adapter: <vendor> <architecture> (WebGPU)
drawing into <canvas width>x<canvas height>
first frame drawn
```
