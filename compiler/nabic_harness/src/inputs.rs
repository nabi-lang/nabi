//! `#[test]` fns with parameters: many inputs in one process, and for one
//! that fails, a smaller input that fails the same way.
//!
//! `std::test` makes an input from a list of numbers it draws, so an
//! input is that list: a shorter list, or one with lower numbers, makes a
//! smaller input, whatever its types. The executable is given
//! `<name> <seed> <first> <count>` (the inputs `first..first + count` of
//! `seed`) or `<name> =<draws>`, and prints before each input reaches the
//! test, each on a line of its own that starts `#nabitest `:
//!
//! - `run <i>`: input `i`;
//! - for a single input also `input <draws>`, then `arg <name> = <value>`
//!   per parameter.
//!
//! Every try is a process of its own, as every test is: a panic, a stack
//! overflow or a locked lock of one is nothing to the next.

use crate::test::{Case, End, Options, command_on, run_case};
use std::path::Path;
use std::time::{Duration, Instant};

/// Inputs per test (`--runs`).
pub const RUNS: u64 = 100;

/// Tries for a smaller input, and how long they may take together: longer
/// where a process is slow to start (wasm), so that some are made.
const TRIES: usize = 2000;
const TIME: Duration = Duration::from_secs(10);
const SLOW_TIME: Duration = Duration::from_secs(40);
const SLOW_TRIES: usize = 200;

/// The most bytes of draws an argument may have (Windows takes 32767 for
/// the whole command line).
const MAX_ARG: usize = 30000;

const MARK: &str = "#nabitest ";

/// The executable's arguments after the name for every input.
pub(crate) fn all(opts: &Options<'_>) -> Vec<String> {
    let runs = if opts.runs == 0 { RUNS } else { opts.runs };
    vec![opts.seed.to_string(), "0".to_owned(), runs.to_string()]
}

/// A process's output without the lines for this runner, and those lines.
pub(crate) fn split(output: &[u8]) -> (Vec<u8>, Vec<String>) {
    let mark = MARK.as_bytes();
    let (mut text, mut marks) = (Vec::with_capacity(output.len()), Vec::new());
    let mut rest = output;
    // The test's own output may leave a line open before one.
    while let Some(i) = rest.windows(mark.len()).position(|w| w == mark) {
        text.extend_from_slice(&rest[..i]);
        let line = &rest[i + mark.len()..];
        let end = line.iter().position(|&b| b == b'\n').unwrap_or(line.len());
        marks.push(String::from_utf8_lossy(&line[..end]).into_owned());
        rest = &line[(end + 1).min(line.len())..];
    }
    text.extend_from_slice(rest);
    (text, marks)
}

/// [`split`] of a run on every input, for `--cross-check`: the failing
/// one is named, not made smaller, as two builds are to be compared.
pub(crate) fn plain(output: &[u8], failed: bool, opts: &Options<'_>) -> Vec<u8> {
    let (mut text, marks) = split(output);
    if let Some(at) = marks
        .last()
        .and_then(|m| m.strip_prefix("run "))
        .filter(|_| failed)
    {
        let line = format!("(run {at} of --seed={} failed)\n", opts.seed);
        text.extend_from_slice(line.as_bytes());
    }
    text
}

/// One input as it ran: how the test ended, its output and what it was.
struct Try {
    end: End,
    output: Vec<u8>,
    draws: Vec<u64>,
    /// `<name> = <value>` each.
    args: Vec<String>,
}

fn try_input(exe: &Path, case: &Case, opts: &Options<'_>, args: &[String]) -> Option<Try> {
    let mut c = command_on(exe, case, opts);
    c.args(args);
    let (end, output, _) = run_case(c, exe, case, opts, false);
    let (output, marks) = split(&output);
    let mut draws = None;
    let mut args = Vec::new();
    for m in &marks {
        if let Some(d) = m.strip_prefix("input ") {
            let ds: Result<Vec<u64>, _> = d
                .split(',')
                .filter(|d| !d.is_empty())
                .map(str::parse)
                .collect();
            draws = ds.ok();
        } else if let Some(a) = m.strip_prefix("arg ") {
            args.push(crate::unescape(a));
        }
    }
    Some(Try {
        end,
        output,
        draws: draws?,
        args,
    })
}

/// What tells one failure from another: how the test ended, and where it
/// panicked.
fn failure(end: &End, output: &[u8]) -> (End, Option<String>) {
    let text = String::from_utf8_lossy(output);
    let at = text
        .lines()
        .filter_map(|l| l.split_once(" panicked at "))
        .map(|(_, at)| at.to_owned())
        .next_back();
    (end.clone(), at)
}

/// `case` ended with `end` and printed `output` over all its inputs:
/// what to report. For a failure the output is that of the smallest
/// failing input found, and says what it is and how to run it again.
pub(crate) fn settle(
    exe: &Path,
    case: &Case,
    opts: &Options<'_>,
    end: End,
    output: &[u8],
) -> (End, Vec<u8>) {
    let (text, marks) = split(output);
    let failed = matches!(end, End::Failed(_) | End::TimedOut(_));
    let last = marks
        .iter()
        .rev()
        .find_map(|m| m.strip_prefix("run ")?.parse::<u64>().ok());
    let (true, Some(at)) = (failed, last) else {
        return (end, text);
    };
    // Past the default count, only as many reach it.
    let more = if at < RUNS {
        String::new()
    } else {
        format!(" --runs={}", at + 1)
    };
    let again = format!(
        "run it again: nabi test {} --seed={}{more}",
        case.name, opts.seed
    );
    let note = |mut out: Vec<u8>, lines: &[String]| {
        if !out.is_empty() && !out.ends_with(b"\n") {
            out.push(b'\n');
        }
        for l in lines {
            out.extend_from_slice(l.as_bytes());
            out.push(b'\n');
        }
        out
    };
    // Its coverage is counted; a try's is not. Trying a hang again would
    // only hang again.
    let opts = Options {
        coverage: None,
        ..*opts
    };
    let started = Instant::now();
    let first = if matches!(end, End::TimedOut(_)) {
        None
    } else {
        let one = [opts.seed.to_string(), at.to_string(), "1".to_owned()];
        try_input(exe, case, &opts, &one)
    };
    let runs = if opts.runs == 0 { RUNS } else { opts.runs };
    let nth = format!("input {} of {runs} failed", at + 1);
    let Some(mut best) = first else {
        return (end, note(text, &[nth, again]));
    };
    let want = failure(&end, &text);
    if failure(&best.end, &best.output) != want {
        let why = format!(
            "{nth}, but not when run alone: the test depends on more than its input, such as a \
             static an input before it changed"
        );
        return (end, note(text, &[why, again]));
    }
    // One that takes far longer than the first is another failure.
    let limit = (started.elapsed() * 10).max(Duration::from_secs(1));
    let opts = Options {
        timeout: Some(opts.timeout.map_or(limit, |t| t.min(limit))),
        ..opts
    };
    let mut tries = 0;
    let mut steps = 0;
    let draws = best.draws.clone();
    smaller(draws, &mut |ds| {
        let time = if tries < SLOW_TRIES { SLOW_TIME } else { TIME };
        if tries == TRIES || started.elapsed() > time {
            return Tried::Stop;
        }
        tries += 1;
        let ds: Vec<String> = ds.iter().map(u64::to_string).collect();
        let arg = format!("={}", ds.join(","));
        if arg.len() > MAX_ARG {
            return Tried::Passed;
        }
        match try_input(exe, case, &opts, &[arg]) {
            Some(t) if failure(&t.end, &t.output) == want && less(&t.draws, &best.draws) => {
                best = t;
                steps += 1;
                Tried::Failed(best.draws.clone())
            }
            _ => Tried::Passed,
        }
    });
    let how = match steps {
        0 => format!("{nth}:"),
        _ => format!("{nth}; the smallest found that fails the same way:"),
    };
    let mut lines = vec![how];
    lines.extend(best.args.iter().map(|a| format!("    {a}")));
    lines.push(again);
    (end, note(best.output, &lines))
}

/// `a` is a smaller input than `b`: fewer draws, else lower ones first.
fn less(a: &[u64], b: &[u64]) -> bool {
    (a.len(), a) < (b.len(), b)
}

/// What became of an input tried.
enum Tried {
    /// The test failed on it as it did: the draws it used.
    Failed(Vec<u64>),
    /// It passed, or failed in another way.
    Passed,
    /// Enough tries.
    Stop,
}

/// Lower `draws`, which fail, as long as `tried` says the result does.
fn smaller(mut draws: Vec<u64>, tried: &mut dyn FnMut(&[u64]) -> Tried) -> Vec<u64> {
    // Whether `next` fails too, and is now `draws`; `None`: stop.
    let mut test = |draws: &mut Vec<u64>, next: Vec<u64>| -> Option<bool> {
        if !less(&next, draws) {
            return Some(false);
        }
        match tried(&next) {
            Tried::Failed(used) => {
                *draws = used;
                Some(true)
            }
            Tried::Passed => Some(false),
            Tried::Stop => None,
        }
    };
    let mut passes = || -> Option<()> {
        loop {
            let before = draws.clone();
            // Leave out a run of draws: an element of a list, a half.
            let mut len = draws.len();
            while len > 0 {
                let mut end = draws.len();
                while end >= len {
                    let mut next = draws.clone();
                    next.drain(end - len..end);
                    end = if test(&mut draws, next)? {
                        end.saturating_sub(len).min(draws.len())
                    } else {
                        end - if len > 8 { len.div_ceil(2) } else { 1 }
                    };
                }
                len = if len > 8 { len / 2 } else { len - 1 };
            }
            // Lower each one: 0, else by ever smaller steps. Even steps
            // keep a number's sign (`std::test`), so they come first.
            for i in 0..draws.len() {
                lower(
                    &mut draws,
                    &mut test,
                    &|ds, v| {
                        let mut next = ds.to_vec();
                        *next.get_mut(i)? = v;
                        Some(next)
                    },
                    |ds| ds.get(i).copied(),
                )?;
            }
            // One lower and a later one as much higher: two that must add
            // up to something.
            for i in 0..draws.len() {
                for j in i + 1..=i + 2 {
                    lower(
                        &mut draws,
                        &mut test,
                        &|ds, v| {
                            let mut next = ds.to_vec();
                            let by = next.get(i)?.checked_sub(v)?;
                            let to = next.get_mut(j)?;
                            *to = to.checked_add(by)?;
                            next[i] = v;
                            Some(next)
                        },
                        |ds| ds.get(i).copied(),
                    )?;
                }
            }
            // Equal ones together: two elements that must be the same.
            let mut values = draws.clone();
            values.sort_unstable();
            values.dedup();
            for v in values.into_iter().filter(|&v| v > 1) {
                let at: Vec<usize> = (0..draws.len()).filter(|&i| draws[i] == v).collect();
                if at.len() < 2 {
                    continue;
                }
                lower(
                    &mut draws,
                    &mut test,
                    &|ds, v| {
                        let mut next = ds.to_vec();
                        for &i in &at {
                            *next.get_mut(i)? = v;
                        }
                        Some(next)
                    },
                    |ds| ds.get(at[0]).copied(),
                )?;
            }
            // A count and what it counts: one less, and a run of draws
            // after it out.
            if draws.len() <= 64 {
                let mut i = 0;
                while i < draws.len() {
                    let mut again = false;
                    'found: for from in i + 1..draws.len() {
                        for len in 1..=4.min(draws.len() - from) {
                            if draws[i] == 0 {
                                break 'found;
                            }
                            let mut next = draws.clone();
                            next[i] -= 1;
                            next.drain(from..from + len);
                            if test(&mut draws, next)? {
                                again = true;
                                break 'found;
                            }
                        }
                    }
                    i += usize::from(!again);
                }
            }
            if draws == before {
                return Some(());
            }
        }
    };
    let _ = passes();
    draws
}

/// Whether other draws fail too, and have taken the place of the first;
/// `None`: stop.
type Test<'a> = dyn FnMut(&mut Vec<u64>, Vec<u64>) -> Option<bool> + 'a;

/// Draws with a value put in; `None`: they have no place for it.
type Put<'a> = dyn Fn(&[u64], u64) -> Option<Vec<u64>> + 'a;

/// Lower the value `get` reads of `draws`, put back by `put`, to the least
/// one that still fails `test`, as far as steps that halve find it.
fn lower(
    draws: &mut Vec<u64>,
    test: &mut Test<'_>,
    put: &Put<'_>,
    get: impl Fn(&[u64]) -> Option<u64>,
) -> Option<()> {
    let Some(v) = get(draws).filter(|&v| v > 0) else {
        return Some(());
    };
    if let Some(next) = put(draws, 0)
        && test(draws, next)?
    {
        return Some(());
    }
    let mut step = v / 2;
    loop {
        // Even while it can be.
        let by = if step > 1 { step & !1 } else { step };
        while let Some(v) = get(draws).filter(|&v| by > 0 && v > by) {
            let Some(next) = put(draws, v - by) else {
                break;
            };
            if !test(draws, next)? {
                break;
            }
        }
        if step <= 1 {
            return Some(());
        }
        step /= 2;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The smallest draws that `fails`, from `from`; the tries it took.
    fn find(from: &[u64], fails: impl Fn(&[u64]) -> bool) -> (Vec<u64>, usize) {
        assert!(fails(from));
        let mut n = 0;
        let found = smaller(from.to_vec(), &mut |ds| {
            n += 1;
            if n > TRIES {
                Tried::Stop
            } else if fails(ds) {
                Tried::Failed(ds.to_vec())
            } else {
                Tried::Passed
            }
        });
        (found, n)
    }

    /// `[more, x]*, 0`: a list as `std::test` draws it.
    fn list(ds: &[u64]) -> Vec<u64> {
        ds.chunks(2)
            .take_while(|c| c[0] == 1)
            .map(|c| c.get(1).copied().unwrap_or(0))
            .collect()
    }

    #[test]
    fn a_threshold_is_found_exactly() {
        let (d, n) = find(&[9_876_543_210], |d| d.first().is_some_and(|&v| v >= 1999));
        assert_eq!(d, [1999]);
        assert!(n < 150, "{n} tries");
        // Odd draws only: positive numbers.
        let (d, _) = find(&[987_654_321], |d| {
            d.first().is_some_and(|&v| v % 2 == 1 && v >= 1999)
        });
        assert_eq!(d, [1999]);
    }

    #[test]
    fn a_list_keeps_what_matters() {
        let from = [1, 7, 1, 900, 1, 3, 1, 12, 1, 55, 1, 4, 0];
        let (d, _) = find(&from, |d| list(d).iter().any(|&x| x > 50));
        assert_eq!(d, [1, 51]);
        // Two equal elements, wherever they are.
        let from = [1, 7, 1, 900, 1, 3, 1, 12, 1, 900, 1, 4, 0];
        let (d, _) = find(&from, |d| {
            let mut l = list(d);
            l.retain(|&x| x > 5);
            l.sort_unstable();
            l.windows(2).any(|w| w[0] == w[1])
        });
        assert_eq!(d, [1, 6, 1, 6]);
    }

    #[test]
    fn a_sum_moves_to_the_last() {
        let (d, _) = find(&[70_000, 80_000], |d| {
            d.len() == 2 && d[0] > 0 && d[1] < 200_000 && d[0] + d[1] >= 150_000
        });
        assert_eq!(d, [1, 149_999]);
    }

    #[test]
    fn a_count_goes_down_with_its_elements() {
        // `n`, then `n` elements: fails while one of them is over 10.
        let of = |d: &[u64]| -> Vec<u64> {
            let n = d.first().map_or(0, |&n| n as usize);
            (0..n).map(|i| d.get(i + 1).copied().unwrap_or(0)).collect()
        };
        let (d, _) = find(&[5, 1, 2, 80, 4, 5], |d| of(d).iter().any(|&x| x > 10));
        assert_eq!(d, [1, 11]);
    }

    #[test]
    fn it_stops_when_told() {
        let mut n = 0;
        let d = smaller(vec![100; 100], &mut |ds| {
            n += 1;
            assert!(ds.len() < 100);
            if n > 3 { Tried::Stop } else { Tried::Passed }
        });
        assert_eq!((d.len(), n), (100, 4));
    }

    #[test]
    fn marks_come_out_of_the_output() {
        let (text, marks) = split(b"#nabitest run 0\nhi #nabitest run 1\nthere\n#nabitest run 2");
        assert_eq!(text, b"hi there\n");
        assert_eq!(marks, ["run 0", "run 1", "run 2"]);
        assert_eq!(split(b"plain\n"), (b"plain\n".to_vec(), Vec::new()));
    }

    #[test]
    fn failures_differ_by_place() {
        let end = End::Failed("panicked (exit 101)".to_owned());
        let at = |l: &str| {
            failure(
                &end,
                format!("x\nthread 'main' panicked at {l}:\nboom\n").as_bytes(),
            )
        };
        assert_eq!(at("a.nabi:1:2"), at("a.nabi:1:2"));
        assert_ne!(at("a.nabi:1:2"), at("a.nabi:3:2"));
    }
}
