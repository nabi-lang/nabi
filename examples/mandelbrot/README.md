# mandelbrot

The Mandelbrot set, or a Julia set, by escape time: four pixels at a
time in `core::simd` lanes, rows spread over the cores by `core::par`,
written as a binary PPM.

- `escape` is the scalar loop; `escape4` the same arithmetic on an
  `f64x4`. A comparison gives a `Mask`; `select` freezes the lanes that
  have left the disc and stops their counts, and the loop ends when the
  step vector sums to zero.
- `par::map` over the rows returns them in order, so the parallel image
  is the single-core one.
- The four renderers (scalar, simd, and each across the cores) give the
  same counts bit for bit; the tests check it on views with ragged row
  ends and deep zooms.
- `#[bench]` functions in `src/render/benches.nabi` compare them under
  `nabi bench`.

## Run

```sh
nabi run --release                    # mandelbrot.ppm, 800x600
nabi run --release -- --julia 1600    # julia.ppm, c = -0.8 + 0.156i
```

Output:

```
800x600, 500 iterations max, 12 cores: 11.0 ms, 107815 points inside -> mandelbrot.ppm
```

In the [playground](https://playground.nabi-lang.org/#example=mandelbrot),
which has no files, it renders an 80x60 view and prints it as text, a
character a pixel on every other row (`render::text`).

## Benchmarks

```sh
nabi bench
```

On an Apple M-series machine with 12 cores, 320x240 pixels, at most 200
iterations:

```
render::benches::mandelbrot_scalar           6.63 ms +/- 155.86 us   11.6 Melem/s
render::benches::mandelbrot_simd             4.46 ms +/- 14.04 us    17.2 Melem/s
render::benches::mandelbrot_par_scalar     997.72 us +/- 53.42 us    77.0 Melem/s
render::benches::mandelbrot_par_simd       645.35 us +/- 2.04 us    119.0 Melem/s
```

An `f64x4` is two 128-bit registers on arm64, and lanes that escape
early idle until the slowest one is done, so four lanes give well
under four times the speed.

## Test

```sh
nabi test
```
