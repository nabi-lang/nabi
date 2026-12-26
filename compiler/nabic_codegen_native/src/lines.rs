//! The object's backtrace line table: each function's code offsets and
//! the source path and line there, for the linker to fold into the
//! image's function table (`nabild::trace`). Written with or without
//! `-g`, in a section the image leaves out (`.nabi_lines`; Mach-O
//! `__DWARF,__nabi_lines`; COFF `.nabilin`).
//!
//! Layout: a version byte (1); ULEB128 the file count, each a ULEB128
//! length and the path's bytes; ULEB128 the function count, each a
//! ULEB128 length and the symbol's name (no platform prefix), ULEB128
//! the row count and per row ULEB128 the code offset less the last
//! one's, ULEB128 the file and SLEB128 the line less the last one's.
//! A row holds until the next; a row naming the line before it is left
//! out.

use nabic_core::HashMap;
use nabic_core::leb::{sleb, uleb};
use nabic_diagnostic::{SourceMap, Span};

/// The line table of an object, as functions are added.
#[derive(Default)]
pub struct Lines {
    files: Vec<String>,
    by_path: HashMap<String, u32>,
    fns: Vec<u8>,
    n: u64,
    /// `(file id, line)` to `(file index, line)`, as `SourceMap::place`
    /// shows it.
    places: HashMap<(u32, u32), Option<(u32, u32)>>,
}

impl Lines {
    /// Add function `name`'s rows (`FnRange::lines`, by code offset);
    /// `files` places each scope's positions (`Func::files`).
    pub fn add(
        &mut self,
        name: &str,
        lines: &[(u32, u32, u32, u32)],
        files: &[(u32, u32, u32)],
        sources: &SourceMap,
    ) {
        let scopes: HashMap<u32, (u32, u32)> = files.iter().map(|x| (x.0, (x.1, x.2))).collect();
        let mut rows: Vec<(u32, u32, u32)> = Vec::with_capacity(lines.len());
        for &(at, line, _, scope) in lines {
            let (file, line) = match scopes.get(&scope) {
                Some(&(file, 0)) => (file, line),
                Some(&place) => place,
                None => (0, line),
            };
            let Some((file, line)) = self.place(file, line, sources) else {
                continue;
            };
            if rows.last().is_some_and(|r| r.0 == at) {
                rows.pop();
            }
            if rows.last().is_some_and(|r| (r.1, r.2) == (file, line)) {
                continue;
            }
            rows.push((at, file, line));
        }
        if rows.is_empty() {
            return;
        }
        self.n += 1;
        uleb(&mut self.fns, name.len() as u64);
        self.fns.extend_from_slice(name.as_bytes());
        uleb(&mut self.fns, rows.len() as u64);
        let (mut at, mut line) = (0u32, 0i64);
        for (a, file, l) in rows {
            uleb(&mut self.fns, u64::from(a - at));
            uleb(&mut self.fns, u64::from(file));
            sleb(&mut self.fns, i64::from(l) - line);
            (at, line) = (a, i64::from(l));
        }
    }

    fn place(&mut self, file: u32, line: u32, sources: &SourceMap) -> Option<(u32, u32)> {
        if let Some(p) = self.places.get(&(file, line)) {
            return *p;
        }
        let span = Span {
            line,
            col: 1,
            file,
            ..Span::DUMMY
        };
        let p = sources.place(span).map(|(path, l)| {
            let next = self.files.len() as u32;
            let i = *self.by_path.entry(path.clone()).or_insert(next);
            if i == next {
                self.files.push(path);
            }
            (i, l)
        });
        self.places.insert((file, line), p);
        p
    }

    /// The section's bytes; `None` without a row.
    #[must_use]
    pub fn finish(self) -> Option<Vec<u8>> {
        if self.n == 0 {
            return None;
        }
        let mut b = vec![1];
        uleb(&mut b, self.files.len() as u64);
        for f in &self.files {
            uleb(&mut b, f.len() as u64);
            b.extend_from_slice(f.as_bytes());
        }
        uleb(&mut b, self.n);
        b.extend_from_slice(&self.fns);
        Some(b)
    }
}
