//! `nabi test --coverage`: the line counts of a run.
//!
//! Each test process writes its counters (`NABI_COVERAGE_FILE`, the
//! runtime's record), the harness's map (`nabic`'s `.covmap`) says which
//! line each counts, and the sums go out as `lcov.info`, an HTML page
//! and a summary.

use crate::junit::escape;
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

/// What the runtime's record starts with.
const MAGIC: &[u8; 8] = b"NABICOV1";

/// A harness's counters: which source line each counts.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Map {
    pub files: Vec<String>,
    /// `(file, line)` by counter, the file an index into `files`.
    pub lines: Vec<(usize, u32)>,
}

impl Map {
    /// Read a `.covmap`: `nabicov 1`, `file <path>` lines, then
    /// `line <file> <line>` lines.
    ///
    /// # Errors
    /// Not a map of this format.
    pub fn parse(text: &str) -> Result<Self, String> {
        let mut it = text.lines();
        if it.next() != Some("nabicov 1") {
            return Err("not a coverage map of this toolchain (no `nabicov 1` line)".to_owned());
        }
        let mut m = Self::default();
        for l in it {
            if let Some(path) = l.strip_prefix("file ") {
                m.files.push(path.to_owned());
            } else if let Some(rest) = l.strip_prefix("line ") {
                let bad = || format!("bad coverage map line `{l}`");
                let (f, line) = rest.split_once(' ').ok_or_else(bad)?;
                let f: usize = f.parse().map_err(|_| bad())?;
                if f >= m.files.len() {
                    return Err(bad());
                }
                m.lines.push((f, line.parse().map_err(|_| bad())?));
            }
        }
        Ok(m)
    }
}

/// A record's counters, if it is one of `len` of them.
#[must_use]
pub fn counts(record: &[u8], len: usize) -> Option<Vec<u64>> {
    let rest = record.strip_prefix(MAGIC)?;
    let n = u64::from_le_bytes(rest.get(..8)?.try_into().ok()?);
    let body = &rest[8..];
    if usize::try_from(n).ok()? != len || body.len() != len * 8 {
        return None;
    }
    Some(
        body.as_chunks::<8>()
            .0
            .iter()
            .map(|c| u64::from_le_bytes(*c))
            .collect(),
    )
}

/// The hits of every counted line, by file and line.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Report {
    pub files: BTreeMap<String, BTreeMap<u32, u64>>,
}

impl Report {
    /// Add `map`'s lines, not yet hit.
    pub fn lines(&mut self, map: &Map) {
        for &(f, line) in &map.lines {
            (self.files.entry(map.files[f].clone()).or_default())
                .entry(line)
                .or_insert(0);
        }
    }

    /// Add a run's `counts` of `map`'s counters.
    pub fn add(&mut self, map: &Map, counts: &[u64]) {
        for (&(f, line), &n) in map.lines.iter().zip(counts) {
            let hits = (self.files.entry(map.files[f].clone()).or_default())
                .entry(line)
                .or_insert(0);
            *hits = hits.saturating_add(n);
        }
    }

    /// Add `map`'s lines and every record in `dir` that fits it; how many
    /// records were read.
    pub fn read_dir(&mut self, map: &Map, dir: &Path) -> usize {
        self.lines(map);
        let Ok(entries) = std::fs::read_dir(dir) else {
            return 0;
        };
        let mut read = 0;
        for e in entries.flatten() {
            let Ok(bytes) = std::fs::read(e.path()) else {
                continue;
            };
            if let Some(c) = counts(&bytes, map.lines.len()) {
                self.add(map, &c);
                read += 1;
            }
        }
        read
    }

    /// `(hit, lines)` over every file.
    #[must_use]
    pub fn total(&self) -> (usize, usize) {
        self.files
            .values()
            .map(hit)
            .fold((0, 0), |(a, b), (c, d)| (a + c, b + d))
    }

    /// The lcov tracefile: per file `SF`, a `DA:<line>,<hits>` per line,
    /// `LF` / `LH`, `end_of_record`.
    #[must_use]
    pub fn lcov(&self) -> String {
        let mut out = String::new();
        for (file, lines) in &self.files {
            let (h, n) = hit(lines);
            let _ = writeln!(out, "TN:\nSF:{file}");
            for (line, hits) in lines {
                let _ = writeln!(out, "DA:{line},{hits}");
            }
            let _ = writeln!(out, "LF:{n}\nLH:{h}\nend_of_record");
        }
        out
    }

    /// The human summary: the total, then a row per file (its path
    /// under `base` when it is there) with the lines missed.
    #[must_use]
    pub fn summary(&self, base: &Path) -> String {
        let (h, n) = self.total();
        let mut out = format!("\ncoverage: {h} of {n} lines ({})\n", pct(h, n));
        let rows: Vec<(String, String, String)> = (self.files.iter())
            .map(|(file, lines)| {
                let (h, n) = hit(lines);
                let missed = ranges(lines.iter().filter(|(_, n)| **n == 0).map(|(l, _)| *l));
                let missed = if missed.is_empty() {
                    String::new()
                } else {
                    format!("  missed: {missed}")
                };
                (shown(file, base), format!("{h}/{n}  {}", pct(h, n)), missed)
            })
            .collect();
        let width = rows.iter().map(|r| r.0.len()).max().unwrap_or(0);
        for (file, count, missed) in rows {
            let _ = writeln!(out, "    {file:width$}  {count}{missed}");
        }
        out
    }

    /// One HTML page: the totals, then each file's source with its hit
    /// counts, lines never run marked.
    #[must_use]
    pub fn html(&self, base: &Path) -> String {
        let (h, n) = self.total();
        let mut out = String::from(
            "<!DOCTYPE html>\n<html lang=\"en\">\n<head>\n<meta charset=\"utf-8\">\n\
             <title>nabi test coverage</title>\n<style>\n\
             body{font:14px/1.4 system-ui,sans-serif;margin:2em}\n\
             table{border-collapse:collapse}td,th{padding:0 .6em;text-align:left}\n\
             pre{margin:0}.src td{font:13px/1.35 ui-monospace,monospace;white-space:pre}\n\
             .n{color:#888;text-align:right}.hit{background:#e6f4ea}.miss{background:#fde7e9}\n\
             </style>\n</head>\n<body>\n",
        );
        let _ = writeln!(
            out,
            "<h1>Coverage: {h} of {n} lines ({})</h1>\n<table>\n\
             <tr><th>File</th><th>Lines</th><th>Covered</th></tr>",
            pct(h, n)
        );
        for (i, (file, lines)) in self.files.iter().enumerate() {
            let (h, n) = hit(lines);
            let _ = writeln!(
                out,
                "<tr><td><a href=\"#f{i}\">{}</a></td><td>{h}/{n}</td><td>{}</td></tr>",
                escape(&shown(file, base)),
                pct(h, n)
            );
        }
        out.push_str("</table>\n");
        for (i, (file, lines)) in self.files.iter().enumerate() {
            let _ = writeln!(
                out,
                "<h2 id=\"f{i}\">{}</h2>\n<table class=\"src\">",
                escape(&shown(file, base))
            );
            let text = std::fs::read_to_string(file).unwrap_or_default();
            for (k, src) in text.lines().enumerate() {
                let line = u32::try_from(k + 1).unwrap_or(u32::MAX);
                let (class, hits) = match lines.get(&line) {
                    Some(0) => (" class=\"miss\"", "0".to_owned()),
                    Some(n) => (" class=\"hit\"", n.to_string()),
                    None => ("", String::new()),
                };
                let _ = writeln!(
                    out,
                    "<tr{class}><td class=\"n\">{line}</td><td class=\"n\">{hits}</td><td>{}</td></tr>",
                    escape(src)
                );
            }
            out.push_str("</table>\n");
        }
        out.push_str("</body>\n</html>\n");
        out
    }

    /// Write `lcov.info` and `index.html` into `dir`; their paths.
    ///
    /// # Errors
    /// What writing them hit.
    pub fn write(&self, dir: &Path, base: &Path) -> std::io::Result<(PathBuf, PathBuf)> {
        std::fs::create_dir_all(dir)?;
        let (lcov, html) = (dir.join("lcov.info"), dir.join("index.html"));
        std::fs::write(&lcov, self.lcov())?;
        std::fs::write(&html, self.html(base))?;
        Ok((lcov, html))
    }
}

/// `(hit, lines)` of a file.
fn hit(lines: &BTreeMap<u32, u64>) -> (usize, usize) {
    (lines.values().filter(|n| **n > 0).count(), lines.len())
}

fn pct(h: usize, n: usize) -> String {
    if n == 0 {
        return "100.00%".to_owned();
    }
    #[allow(clippy::cast_precision_loss)] // line counts
    let p = h as f64 * 100.0 / n as f64;
    format!("{p:.2}%")
}

/// `file` under `base` when it is there, else as it is.
fn shown(file: &str, base: &Path) -> String {
    Path::new(file)
        .strip_prefix(base)
        .map_or_else(|_| file.to_owned(), |p| p.display().to_string())
}

/// Ascending line numbers as `3, 7-9`.
fn ranges(lines: impl Iterator<Item = u32>) -> String {
    let mut out: Vec<(u32, u32)> = Vec::new();
    for l in lines {
        match out.last_mut() {
            Some((_, end)) if *end + 1 == l => *end = l,
            _ => out.push((l, l)),
        }
    }
    out.iter()
        .map(|&(a, b)| {
            if a == b {
                a.to_string()
            } else {
                format!("{a}-{b}")
            }
        })
        .collect::<Vec<_>>()
        .join(", ")
}

#[cfg(test)]
mod tests {
    use super::{Map, Report, counts, ranges};
    use std::path::Path;

    fn map() -> Map {
        Map::parse("nabicov 1\nfile /p/src/b.nabi\nfile /p/src/a.nabi\nline 0 2\nline 0 3\nline 1 9\nline 0 3\n")
            .unwrap()
    }

    fn record(c: &[u64]) -> Vec<u8> {
        let mut r = b"NABICOV1".to_vec();
        r.extend((c.len() as u64).to_le_bytes());
        for v in c {
            r.extend(v.to_le_bytes());
        }
        r
    }

    #[test]
    fn parses_maps() {
        let m = map();
        assert_eq!(m.files, ["/p/src/b.nabi", "/p/src/a.nabi"]);
        assert_eq!(m.lines, [(0, 2), (0, 3), (1, 9), (0, 3)]);
        assert!(Map::parse("nabicov 2\n").is_err());
        assert!(Map::parse("nabicov 1\nline 0 1\n").is_err());
    }

    #[test]
    fn reads_records() {
        assert_eq!(counts(&record(&[1, 2]), 2), Some(vec![1, 2]));
        assert_eq!(counts(&record(&[1, 2]), 3), None);
        assert_eq!(counts(b"NABICOV1\x02", 2), None);
        assert_eq!(counts(b"other", 0), None);
    }

    /// Runs sum by line (two counters of one line too); lcov lists the
    /// files and lines in order.
    #[test]
    fn sums_and_lcov() {
        let m = map();
        let mut r = Report::default();
        r.lines(&m);
        r.add(&m, &[1, 0, 0, 2]);
        r.add(&m, &[1, 0, 0, 0]);
        assert_eq!(r.total(), (2, 3));
        assert_eq!(
            r.lcov(),
            "TN:\nSF:/p/src/a.nabi\nDA:9,0\nLF:1\nLH:0\nend_of_record\n\
             TN:\nSF:/p/src/b.nabi\nDA:2,2\nDA:3,2\nLF:2\nLH:2\nend_of_record\n"
        );
        let s = r.summary(Path::new("/p"));
        assert!(s.contains("coverage: 2 of 3 lines (66.67%)"), "{s}");
        assert!(s.contains("src/a.nabi  0/1  0.00%  missed: 9"), "{s}");
        let html = r.html(Path::new("/p"));
        assert!(html.contains("<h2 id=\"f0\">src/a.nabi</h2>"), "{html}");
    }

    #[test]
    fn line_ranges() {
        assert_eq!(ranges([3, 7, 8, 9, 12].into_iter()), "3, 7-9, 12");
        assert_eq!(ranges(std::iter::empty()), "");
    }
}
