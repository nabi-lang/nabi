# sdl-window

A window with keyboard and mouse input, using the
[`sdl`](https://packages.nabi-lang.org) package (SDL3). A square
follows the arrow keys or WASD, a left click drops a marker joined to
the square by a line, a right click clears the markers, Space changes
the colours and the mouse wheel resizes the square. Esc or closing the
window quits.

- `sdl::init` and `sdl::Window::new` are bound with `using`, so SDL
  shuts down and the window is destroyed when the block ends.
- `sdl::poll_events()` gives each frame's events as the `sdl::Event`
  sum (`Quit`, `Key`, `MouseMotion`, `MouseButton`, `MouseWheel`, ...),
  taken apart with `match` on their types. Held keys are tracked from
  their down and up events.
- `src/canvas.nabi` draws with SDL's 2D renderer through the raw
  `sdl::sys` bindings (the safe layer covers windows and input):
  a small `Canvas` that owns the `SDL_Renderer*`, destroys it in
  `Drop`, and keeps every `unsafe` block in one file. Text is SDL's
  built-in debug font.
- Movement is scaled by the time since the last frame (`sdl::ticks_ns`),
  so speed does not depend on the frame rate. With vsync the renderer
  paces the loop; without it the loop sleeps out a 60 Hz frame.

The SDL3 shared library comes with the package and is copied next to
the executable; nothing needs installing.

## Run

```sh
nabi run
```

Each key and click prints a line. Output of `nabi run -- --frames 90`
on a Mac, left alone:

```
macOS, renderer metal, vsync true, subsystems 0x20
90 frames, 0 marks, square at 320,200
```

`--frames N` quits after N frames. With SDL's dummy video driver it
runs without a display, for a smoke test on a headless machine:

```sh
SDL_VIDEO_DRIVER=dummy nabi run -- --frames 60
```

```
macOS, renderer software, vsync true, subsystems 0x20
60 frames, 0 marks, square at 320,200
```

The first line names the platform and the renderer SDL picked: metal on
macOS, opengl or vulkan on Linux, direct3d11 or direct3d12 on Windows,
software with the dummy driver.
