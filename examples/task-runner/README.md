# task-runner

A make-like task runner: tasks and their dependencies in a NABION file,
run in dependency order, as many at once as `-j` allows.

It shows:

- `src/lib.nabi`: the task file as `#[derive(Nabion)]` structs with
  defaults, read by `std::nabion::from_str`;
- `src/graph.nabi`: the dependency graph, a depth-first search that names
  a cycle (`dependency cycle: a -> b -> c -> a`), and `Schedule`, which
  only decides what starts next: the `-j` limit, stop at the first
  failure, or with `-k` skip just what depends on it. No processes, so
  `nabi test` checks it directly (`tests/graph.nabi`);
- `src/run.nabi`: `std::process::Command` with piped stdout and stderr,
  one thread per running task and one more per stderr pipe, so neither
  pipe can fill and stall the child, and a channel of events to the
  main thread, which alone owns the schedule and the screen;
- `src/screen.nabi`: on a terminal (`io::stdout().is_terminal()`), a
  status area under the scrolling output, one line per running task
  and a count, erased and redrawn with ANSI escapes and cut to
  `terminal::size()`; otherwise plain lines, task stderr to stderr;
- `src/helper.nabi`: `task-runner --helper ...`, the stand-in jobs of
  the example task file.

## Task file

```nabion
TaskFile {
    default: ["all"],
    tasks: {
        "fetch": Task { run: ["{self}", "--helper", "work", "fetch", "3", "300"] },
        "core": Task { run: ["nabi", "build"], deps: ["fetch"] },
        "all": Task { deps: ["core"] },
    },
}
```

`run` is a program and its arguments, run directly, not through a shell:
`sh -c` and `cmd /c` differ, and the same file has to work on Linux,
macOS and Windows. `{self}` is the runner's own executable, whose
`--helper` mode (`work <label> <steps> <ms>`, `fail <code> <message>`)
stands in for real work. A task without `run` groups its dependencies.

## Run

```sh
nabi run                  # the default tasks of tasks.nabion
nabi run -- --list        # the tasks and what they need
nabi run -- -j 2 test     # `test` and what it needs, two at a time
nabi run -- release       # `sign` fails: exit code 3, nothing new starts
nabi run -- -k release    # the same, but the rest of the tasks still run
```

A task's output lines are prefixed with its name. When a task fails, no
new task starts and the running ones finish (`-k`: only the tasks that
need the failed one are skipped). The exit code is 0 when every task
passed, else the first failed task's exit code (1 if it had none), and
2 for a bad command line or task file. Colors stay off with `NO_COLOR`
set; the status area needs a terminal.

## Notes

Children are spawned one at a time, behind a lock, though each runs on
its own thread: the 0.2.4 runtime creates a child's pipes with `pipe`
and then marks them close-on-exec, so a child spawned by another thread
in between inherits them, and the first child's EOF then waits for the
second to exit.
