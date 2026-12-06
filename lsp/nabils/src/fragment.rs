//! `textDocument/rangeFormatting`: the top-level items and statements
//! the range touches, formatted by the file formatter. An item takes
//! the comment lines right above it; the text between items is left.

#[allow(clippy::wildcard_imports)]
use crate::*;

/// The edits formatting `from..to` of `text` (file `path`): one
/// replacing the enclosing items, none when they are formatted already;
/// `None` when the file does not format (a lexical error).
pub(crate) fn format_range(
    path: &Path,
    text: &str,
    from: usize,
    to: usize,
    ops: &[String],
) -> Option<Vec<Json>> {
    nabic_tools::fmt::format_file_with(path, text, ops).ok()?;
    let Some((s, e)) = enclosing(text, &path.display().to_string(), from, to) else {
        return Some(Vec::new());
    };
    let piece = &text[s..e];
    let mut new = nabic_tools::fmt::format_file_with(path, piece, ops).ok()?;
    while new.ends_with('\n') && !piece.ends_with('\n') {
        new.pop();
    }
    if new == piece {
        return Some(Vec::new());
    }
    Some(vec![Json::obj([
        ("range", range(text, s, e)),
        ("newText", Json::Str(new)),
    ])])
}

/// The byte range of the top-level items and statements `from..to`
/// touches: from the first one's comment lines to the last one's end.
fn enclosing(text: &str, key: &str, from: usize, to: usize) -> Option<(usize, usize)> {
    let program = parse_doc(text, key);
    let mut starts: Vec<usize> = program
        .tops
        .iter()
        .map(|&(s, _)| leading(text, s as usize))
        .collect();
    starts.sort_unstable();
    starts.dedup();
    // Each top runs to the next one's start, less the space between.
    let tops: Vec<(usize, usize)> = starts
        .iter()
        .enumerate()
        .map(|(i, &s)| {
            let next = starts.get(i + 1).copied().unwrap_or(text.len());
            (s, s + text[s..next].trim_end().len())
        })
        .collect();
    let touched: Vec<&(usize, usize)> = tops
        .iter()
        .filter(|&&(s, e)| s <= to && from <= e)
        .collect();
    Some((touched.first()?.0, touched.last()?.1))
}

/// The start of the line of `at`, up over the comment lines right above.
fn leading(text: &str, at: usize) -> usize {
    let mut start = text[..at].rfind('\n').map_or(0, |i| i + 1);
    while start > 0 {
        let above = text[..start - 1].rfind('\n').map_or(0, |i| i + 1);
        if !text[above..start].trim_start().starts_with("//") {
            break;
        }
        start = above;
    }
    start
}
