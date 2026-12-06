//! Line starts of a buffer, for many offset-to-line lookups.

/// The byte offset of each line's start.
pub(crate) struct Lines<'t> {
    text: &'t str,
    starts: Vec<usize>,
}

impl<'t> Lines<'t> {
    pub(crate) fn new(text: &'t str) -> Self {
        let starts = std::iter::once(0)
            .chain(text.match_indices('\n').map(|(i, _)| i + 1))
            .collect();
        Self { text, starts }
    }

    /// The 0-based line of byte `off`.
    pub(crate) fn line(&self, off: usize) -> u32 {
        (self.starts.partition_point(|&s| s <= off) - 1) as u32
    }

    /// The 0-based line and UTF-16 column of byte `off`.
    pub(crate) fn line_col(&self, off: usize) -> (u32, u32) {
        let off = off.min(self.text.len());
        let line = self.line(off);
        let from = self.starts[line as usize];
        let col = self.text.get(from..off).map_or(0, utf16_len);
        (line, col)
    }

    /// Whether only blanks precede byte `off` on its line.
    pub(crate) fn leads(&self, off: usize) -> bool {
        let from = self.starts[self.line(off) as usize];
        self.text
            .get(from..off)
            .is_some_and(|s| s.trim_start().is_empty())
    }
}

/// The length of `s` in UTF-16 code units.
pub(crate) fn utf16_len(s: &str) -> u32 {
    s.chars().map(|c| c.len_utf16() as u32).sum()
}
