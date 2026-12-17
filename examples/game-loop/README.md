# game-loop

A fixed-step game loop with the garbage collector paced to its frames
by `bare::gc::Frame`. There is no window: 2000 bodies bounce in a box,
every bounce throws sparks that live a few frames, and each frame builds
a draw list of strings that is garbage by the next one. The loop sleeps
to each frame's deadline (`thread::sleep_until`) as it would wait for
vertical blank.

- `gc::Frame::new(1.0)` asks for pauses of about 1 ms. `begin` opens a
  frame; while it is open, a minor collection that allocation would
  start waits.
- `end(idle_ms)` gets the time left before the frame's deadline: it
  runs the held-back minor collection there when it is expected to fit,
  and returns a `FrameGc` with the frame's pauses (`pauses`,
  `max_pause_ns`), whether it collected in the idle time
  (`collected`), whether it had to though it did not fit (`forced`), a
  pause over the budget (`over_budget`), and how full the young
  generation is (`young_used`).
- Every 100th frame is a checkpoint, not a frame: `cancel` closes the
  open frame without collecting, so the save does not hold collections
  back.
- At the end, `gc::counters()` gives the pauses and bytes allocated
  since the start without taking the collector's lock, and
  `gc::last_pauses()` the kinds of the last pauses.

## Run

```sh
nabi run --release
nabi run --release -- --frames 600 --budget 0.5
```

Options: `--frames N` (240), `--fps N` (60), `--budget ms` (1.0),
`--bodies N` (2000).

Output on an M-series Mac:

```
240 frames at 60 fps, 2 cancelled for checkpoints
2000 bodies, 4966 bounces, at most 3300 sparks alive
631804 draw lines, position checksum 546493.436

wall time 4.00 s, 107 MiB allocated
pause budget 1 ms; 12 pauses, 12 inside reported frames
longest pause in a frame 0.175 ms, over budget in 0 frames
minor collections in idle time 12, forced 0, young generation at most 95% full
  Minor: 12
```

The first block is the simulation and is the same on every run. The
second is timing: the number of pauses, their lengths and how full the
young generation gets vary between runs and machines. Every minor
collection lands in the idle time at a frame's end, none in a frame's
work.
