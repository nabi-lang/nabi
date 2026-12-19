# curve-fit

A damped oscillation `A e^(-t/tau) cos(omega t + phi)` fitted to 80
noisy samples, with standard errors, correlations and a confidence band,
drawn by `plot` to `fit.svg`.

- The model is one function generic over `autodiff::Smooth`: plain
  `f64` to evaluate, `Dual` for the residuals, `Var` for gradients.
- `optimize::least_squares` runs Levenberg-Marquardt; the residuals are
  written over `Dual`, so its Jacobian is exact (forward mode, one pass
  per parameter), not a finite difference.
- The covariance is `s² (JᵀJ)⁻¹` at the solution, inverted through
  `linalg::cholesky`; `linalg::cond` reports how well the parameters are
  determined.
- The band around the fit is the delta method, `sqrt(gᵀ C g)`, with `g`
  the gradient of the model in the parameters from one reverse-mode
  sweep at each point.
- The data comes from `std::random` seeded with 42, so every run and
  every platform sees the same samples.

## Run

```sh
nabi run --release
```

Output:

```
80 samples, noise sigma 0.08, seed 42
Levenberg-Marquardt: 9 iterations, 11 evaluations, cond(J) 14.9
  param      true       fit    stderr   (fit-true)/stderr
  A         2.5000    2.4951    0.0485      -0.10
  tau       3.0000    2.9698    0.0808      -0.37
  omega     2.2000    2.2128    0.0092      +1.40
  phi       0.4000    0.3723    0.0185      -1.50
  residual sigma 0.0798
correlation
  A       +1.00  -0.72  -0.22  +0.30
  tau     -0.72  +1.00  +0.16  -0.22
  omega   -0.22  +0.16  +1.00  -0.72
  phi     +0.30  -0.22  -0.72  +1.00
wrote fit.svg
```

`fit.svg` has the data, the fit with its 2-sigma band and the true
curve above, and the residuals with error bars of the residual sigma
below.

In the [playground](https://playground.nabi-lang.org/#example=curve-fit),
which has no files, the drawing is shown in the page instead.

## Test

```sh
nabi test
```

The tests fit noise-free data back to the true parameters, check that
the noisy fit lands within three standard errors, compare the
covariance with `optimize::curve_fit`'s, and check the forward- and
reverse-mode gradients against each other and by hand.
