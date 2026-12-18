//! A download's `Downloading` line, with a progress bar on a terminal.
//!
//! The bar is redrawn in place while curl writes the file: the bytes so
//! far, the total from the final response's `Content-Length`, and the
//! rate. Off a terminal it is the plain status line, as it always was.

use nabic_core::term::{self, Depth, Role, Stream};
use std::io::{self, IsTerminal, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Output, Stdio};
use std::thread;
use std::time::{Duration, Instant};

/// The bar is redrawn at most this often.
const TICK: Duration = Duration::from_millis(100);

/// How often the file is looked at.
const POLL: Duration = Duration::from_millis(25);

/// The widest the bar gets, brackets excluded.
const BAR_MAX: usize = 30;

/// Narrower than this, the bar is left out.
const BAR_MIN: usize = 10;

/// Whether a bar can be drawn: stderr is a terminal that moves the
/// cursor.
#[must_use]
pub fn shown() -> bool {
    io::stderr().is_terminal() && std::env::var_os("TERM").is_none_or(|t| t != "dumb")
}

/// Run `c`, a curl command writing to `to` (with `-o`, no `-D`); `what`,
/// when given, is the `Downloading` line's text. Returns curl's output
/// as `Command::output` does.
pub fn curl(c: &mut Command, to: &Path, what: Option<&str>) -> io::Result<Output> {
    let Some(what) = what else {
        return c.output();
    };
    if !shown() {
        term::status("Downloading", what);
        return c.output();
    }
    let mut head = to.as_os_str().to_owned();
    head.push(".head");
    let head = PathBuf::from(head);
    let r = watch(c.arg("-D").arg(&head), to, &head, what);
    let _ = std::fs::remove_file(&head);
    // The bar gives way to the plain line, success or not.
    let mut e = io::stderr().lock();
    let _ = write!(e, "{}", clear(columns()));
    drop(e);
    term::status("Downloading", what);
    r
}

/// Run `c`, drawing the bar from `to`'s size and `head`'s headers.
fn watch(c: &mut Command, to: &Path, head: &Path, what: &str) -> io::Result<Output> {
    let mut child = c
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    // Drained aside: a full pipe would stall curl.
    let out = drain(child.stdout.take());
    let err = drain(child.stderr.take());
    let status = poll(&mut child, to, head, what);
    let status = match status {
        Ok(s) => s,
        Err(e) => {
            let _ = child.kill();
            let _ = child.wait();
            return Err(e);
        }
    };
    Ok(Output {
        status,
        stdout: out.join().unwrap_or_default(),
        stderr: err.join().unwrap_or_default(),
    })
}

fn drain(r: Option<impl Read + Send + 'static>) -> thread::JoinHandle<Vec<u8>> {
    thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(mut r) = r {
            let _ = r.read_to_end(&mut buf);
        }
        buf
    })
}

fn poll(child: &mut Child, to: &Path, head: &Path, what: &str) -> io::Result<ExitStatus> {
    let start = Instant::now();
    let depth = term::depth(Stream::Stderr);
    let mut tick = Tick::default();
    let mut total = None;
    loop {
        if let Some(s) = child.try_wait()? {
            return Ok(s);
        }
        let now = Instant::now();
        if tick.due(now) {
            if total.is_none() {
                total = std::fs::read(head)
                    .ok()
                    .and_then(|h| length(&String::from_utf8_lossy(&h)));
            }
            let got = std::fs::metadata(to).map_or(0, |m| m.len());
            let secs = now.duration_since(start).as_secs_f64();
            let l = line(depth, what, got, total, secs, columns());
            let mut e = io::stderr().lock();
            let _ = write!(e, "\r{l}");
            let _ = e.flush();
        }
        thread::sleep(POLL);
    }
}

/// Lets a redraw through once per `TICK`.
#[derive(Default)]
struct Tick(Option<Instant>);

impl Tick {
    fn due(&mut self, now: Instant) -> bool {
        if self.0.is_some_and(|t| now.duration_since(t) < TICK) {
            return false;
        }
        self.0 = Some(now);
        true
    }
}

/// The body's length, from the last response in curl's `-D` dump (one
/// block per redirect); only once that response is a 2xx.
fn length(dump: &str) -> Option<u64> {
    let last = dump.rsplit_once("\nHTTP/").map_or(dump, |(_, b)| b);
    let code = last.trim_start_matches("HTTP/").split_whitespace().nth(1)?;
    if !code.starts_with('2') {
        return None;
    }
    last.lines().find_map(|l| {
        let (k, v) = l.split_once(':')?;
        if !k.trim().eq_ignore_ascii_case("content-length") {
            return None;
        }
        v.trim().parse().ok()
    })
}

/// `n` bytes as `12.3 MiB`.
fn size(n: u64) -> String {
    let (v, u) = scaled(n, unit(n));
    if u == "B" {
        format!("{n} B")
    } else {
        format!("{v:.1} {u}")
    }
}

/// The unit `n` reads best in: 1024 and up.
const fn unit(n: u64) -> usize {
    let mut i = 0;
    let mut v = n;
    while v >= 1024 && i < 3 {
        v /= 1024;
        i += 1;
    }
    i
}

#[allow(clippy::cast_precision_loss)]
fn scaled(n: u64, unit: usize) -> (f64, &'static str) {
    const UNITS: [&str; 4] = ["B", "KiB", "MiB", "GiB"];
    let div = (1u64 << (10 * unit)) as f64;
    (n as f64 / div, UNITS[unit])
}

/// `got` of `total` in `total`'s unit: `12.3/45.6 MiB`.
fn pair(got: u64, total: u64) -> String {
    let u = unit(total);
    let (g, name) = scaled(got, u);
    let (t, _) = scaled(total, u);
    if u == 0 {
        format!("{got}/{total} B")
    } else {
        format!("{g:.1}/{t:.1} {name}")
    }
}

/// The line for `got` bytes (of `total`) after `secs`, at most
/// `width - 1` columns so it never wraps. The rate goes first when
/// room is short, then the bar, then the numbers.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
#[allow(clippy::cast_precision_loss)]
fn line(d: Depth, what: &str, got: u64, total: Option<u64>, secs: f64, width: usize) -> String {
    let room = width.saturating_sub(1);
    let total = total.filter(|t| *t > 0);
    let got = total.map_or(got, |t| got.min(t));
    let count = total.map_or_else(|| size(got), |t| pair(got, t));
    let mut tails = vec![count.clone()];
    // Too early for a rate that means anything.
    if secs >= 0.5 {
        let rate = size((got as f64 / secs) as u64);
        tails.insert(0, format!("{count}  {rate}/s"));
    }
    // `Downloading` is right-aligned to 12 columns, then a space.
    let head = term::status_in(d, "Downloading", what);
    let head_w = 13 + what.chars().count();
    if let Some(t) = total {
        for tail in &tails {
            let fits = room.saturating_sub(head_w + 2 + 2 + 1 + tail.chars().count());
            let inner = fits.min(BAR_MAX);
            if inner >= BAR_MIN {
                let done = ((got as f64 / t as f64) * inner as f64) as usize;
                let bar = fill(d, done.min(inner), inner);
                return format!("{head}  [{bar}] {tail}");
            }
        }
    }
    for tail in &tails {
        if head_w + 2 + tail.chars().count() <= room {
            return format!("{head}  {tail}");
        }
    }
    // Narrow: the text alone, cut to fit.
    let cut: String = what.chars().take(room.saturating_sub(13)).collect();
    term::status_in(d, "Downloading", &cut)
}

/// `done` of `inner` cells: `====>     `, the filled part in the status
/// colour.
fn fill(d: Depth, done: usize, inner: usize) -> String {
    let filled = if done == 0 {
        String::new()
    } else if done == inner {
        "=".repeat(inner)
    } else {
        format!("{}>", "=".repeat(done - 1))
    };
    format!(
        "{}{}",
        term::paint_in(d, Role::Status, &filled),
        " ".repeat(inner - done)
    )
}

/// Back to column 0 of a blank line, without escape sequences (a
/// console may take none).
fn clear(width: usize) -> String {
    format!("\r{}\r", " ".repeat(width.saturating_sub(1)))
}

/// The terminal's width in columns (80 when unknown).
#[cfg(unix)]
fn columns() -> usize {
    // SAFETY: an all-zero `winsize` is plain data.
    let mut ws: libc::winsize = unsafe { std::mem::zeroed() };
    // SAFETY: `TIOCGWINSZ` fills a `winsize`.
    let ok = unsafe { libc::ioctl(2, libc::TIOCGWINSZ, &raw mut ws) } == 0;
    if ok && ws.ws_col > 0 {
        usize::from(ws.ws_col)
    } else {
        80
    }
}

/// The console window's width in columns (80 when unknown).
#[cfg(windows)]
fn columns() -> usize {
    const STD_ERROR_HANDLE: u32 = 0xFFFF_FFF4;
    unsafe extern "system" {
        fn GetStdHandle(which: u32) -> isize;
        fn GetConsoleScreenBufferInfo(h: isize, info: *mut i16) -> i32;
    }
    // `CONSOLE_SCREEN_BUFFER_INFO` as `i16`s: size, cursor, attributes,
    // window (left, top, right, bottom), maximum size.
    let mut info = [0i16; 11];
    // SAFETY: a std handle and a buffer the size of the structure.
    let ok =
        unsafe { GetConsoleScreenBufferInfo(GetStdHandle(STD_ERROR_HANDLE), info.as_mut_ptr()) };
    let width = i32::from(info[7]) - i32::from(info[5]) + 1;
    usize::try_from(width)
        .ok()
        .filter(|w| ok != 0 && *w > 0)
        .unwrap_or(80)
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIB: u64 = 1 << 20;

    #[test]
    fn sizes() {
        assert_eq!(size(0), "0 B");
        assert_eq!(size(1023), "1023 B");
        assert_eq!(size(1536), "1.5 KiB");
        assert_eq!(size(45 * MIB + MIB / 2), "45.5 MiB");
        assert_eq!(size(3 << 30), "3.0 GiB");
        assert_eq!(pair(12 * MIB, 48 * MIB), "12.0/48.0 MiB");
        assert_eq!(pair(512 * 1024, 2 * MIB), "0.5/2.0 MiB");
        assert_eq!(pair(10, 20), "10/20 B");
    }

    #[test]
    fn length_of_the_last_response() {
        let redirect = "HTTP/2 302 \r\nlocation: https://x/y\r\ncontent-length: 0\r\n\r\n";
        assert_eq!(length(redirect), None);
        let both = format!("{redirect}HTTP/2 200 \r\nContent-Length: 4242\r\n\r\n");
        assert_eq!(length(&both), Some(4242));
        // The final block, not yet at its length.
        assert_eq!(length(&format!("{redirect}HTTP/2 200 \r\n")), None);
        assert_eq!(
            length("HTTP/1.1 404 Not Found\r\nContent-Length: 9\r\n"),
            None
        );
        assert_eq!(
            length("HTTP/1.1 200 OK\r\nCONTENT-LENGTH:  7 \r\n"),
            Some(7)
        );
        assert_eq!(length(""), None);
    }

    #[test]
    fn line_layout() {
        let what = "nabi 0.2.5 (aarch64-apple-darwin)";
        let l = line(Depth::Off, what, 12 * MIB, Some(48 * MIB), 4.0, 100);
        assert_eq!(
            l,
            " Downloading nabi 0.2.5 (aarch64-apple-darwin)  [=====>                  ] \
             12.0/48.0 MiB  3.0 MiB/s"
        );
        assert!(l.chars().count() < 100);
        // Wide: the bar stops growing.
        let l = line(Depth::Off, what, 48 * MIB, Some(48 * MIB), 1.0, 200);
        assert!(l.contains(&format!("[{}]", "=".repeat(BAR_MAX))), "{l}");
        // No rate in the first half second; nothing filled at 0.
        let l = line(Depth::Off, "x", 0, Some(MIB), 0.1, 80);
        assert!(l.ends_with("] 0.0/1.0 MiB"), "{l}");
        assert!(l.contains(&format!("[{}]", " ".repeat(BAR_MAX))), "{l}");
        // Unknown total: the bytes so far.
        let l = line(Depth::Off, "x", 3 * MIB, None, 2.0, 80);
        assert_eq!(l, " Downloading x  3.0 MiB  1.5 MiB/s");
        // More than announced is shown as the total.
        let l = line(Depth::Off, "x", 2 * MIB, Some(MIB), 1.0, 80);
        assert!(l.contains("1.0/1.0 MiB"), "{l}");
    }

    #[test]
    fn line_fits_narrow_terminals() {
        let what = "nabi 0.2.5 (aarch64-apple-darwin)";
        for w in [0, 1, 20, 40, 60, 70, 80] {
            let l = line(Depth::Off, what, MIB, Some(4 * MIB), 1.0, w);
            assert!(
                l.chars().count() <= w.saturating_sub(1).max(12),
                "{w}: {l:?}"
            );
        }
        // 80 columns: the bar, without the rate.
        let l = line(Depth::Off, what, MIB, Some(4 * MIB), 1.0, 80);
        assert!(l.ends_with("[===>             ] 1.0/4.0 MiB"), "{l}");
        // No room for a bar: the numbers alone.
        let l = line(Depth::Off, what, MIB, Some(4 * MIB), 1.0, 72);
        assert!(!l.contains('['), "{l}");
        assert!(l.ends_with("1.0/4.0 MiB  1.0 MiB/s"), "{l}");
        let l = line(Depth::Off, what, MIB, Some(4 * MIB), 1.0, 60);
        assert!(l.ends_with(")  1.0/4.0 MiB"), "{l}");
    }

    #[test]
    fn bar_colour() {
        let l = line(Depth::Ansi16, "x", MIB, Some(2 * MIB), 0.0, 80);
        assert!(l.contains("[\x1b[1;95m"), "{l:?}");
        assert!(l.contains(">\x1b[0m"), "{l:?}");
        assert_eq!(fill(Depth::Ansi16, 0, 3), "   ");
        assert_eq!(fill(Depth::Off, 3, 3), "===");
        assert_eq!(fill(Depth::Off, 1, 3), ">  ");
    }

    #[test]
    fn tick_throttles() {
        let t0 = Instant::now();
        let mut t = Tick::default();
        assert!(t.due(t0));
        assert!(!t.due(t0 + Duration::from_millis(50)));
        assert!(!t.due(t0 + Duration::from_millis(99)));
        assert!(t.due(t0 + Duration::from_millis(100)));
        assert!(!t.due(t0 + Duration::from_millis(150)));
        assert!(t.due(t0 + Duration::from_millis(260)));
    }

    #[test]
    fn clear_blanks_the_line() {
        assert_eq!(clear(5), "\r    \r");
        assert_eq!(clear(0), "\r\r");
    }
}
