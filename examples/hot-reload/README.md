# hot-reload

A meadow of rabbits and foxes that ticks on a timer, made to be edited
while it runs under `nabi run --hot`. Rabbits breed until the meadow is
full, foxes eat them and breed on what they eat, and the two rise and
fall in turn. Each tick draws one line of bars.

- The rules are `step` and the rates in `src/world.nabi`, the drawing
  is `line` in `src/view.nabi`. Change either and save: the next tick
  runs the new code on the meadow as it is.
- The meadow lives in a `reload::State<World>`, a box a reload knows
  how to update. `main` never holds a `World` in a local, so a change
  to `World`'s fields applies at `reload::point()`, once a tick. A new
  field needs a default, which the running meadow gets.
- `main`'s own loop is old code for the whole session, so it only
  calls functions.
- `reload::before_reload` draws a last line with the old code;
  `reload::on_reload` says what changed and draws the same tick with the
  new code. While a hook that runs before is registered, every change
  waits for `point()`.
- Outside `nabi run --hot` every `reload` call does nothing:
  `nabi run` and `nabi test` run it as any other program.

## Run

```sh
nabi run --hot
```

Then, while it runs, edit and save:

- in `src/view.nabi`, the bar's `'r'` to `'o'`;
- in `src/world.nabi`, `HUNT` to `0.008`, and the foxes take over;
- in `src/world.nabi`, a field `pub hawks: f64 = 2.0;` on `World`, then
  `hawks {w.hawks}` at the end of `line`'s text.

`r` restarts, `q` quits. Output of `nabi run --hot -- --ticks 60`
with the first and the third edit:

```
    Building the host of `hot-reload`
     Running `hot-reload` (0.4s)
    Watching press `r` to restart, `q` to quit
   1  rabbits   65 rrrrrr                    foxes   6 FFF
   ...
  28  rabbits  146 rrrrrrrrrrrrrr            foxes  63 FFFFFFFFFFFFFFFFFFFFFFFFFFFFFFF
  Rebuilding `hot-reload`
     Applied hot_reload v2: code
---- before:   28  rabbits  146 rrrrrrrrrrrrrr            foxes  63 FFFFFFFFFFFFFFFFFFFFFFFFFFFFFFF
---- hot_reload v2: code
---- after:    28  rabbits  146 oooooooooooooo            foxes  63 FFFFFFFFFFFFFFFFFFFFFFFFFFFFFFF
  29  rabbits  124 oooooooooooo              foxes  67 FFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFF
   ...
  Rebuilding `hot-reload`
     Applied hot_reload v3: 1 type (World: +hawks), 1 object migrated
---- before:   47  rabbits   17 o                         foxes  27 FFFFFFFFFFFFF
---- hot_reload v3: types hot_reload::world::World
---- after:    47  rabbits   17 o                         foxes  27 FFFFFFFFFFFFF
```

Options: `--ticks N` (forever under `--hot`, 120 otherwise), `--ms N`
between ticks (100). Without `--hot`:

```sh
nabi run -- --ticks 120 --ms 0
```
