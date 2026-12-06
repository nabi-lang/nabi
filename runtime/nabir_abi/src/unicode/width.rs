//! Display width: the terminal columns a text takes (UAX #11
//! `East_Asian_Width` with the wcwidth conventions).
//!
//! A char is 0 columns (controls, marks, format characters, conjoining
//! Hangul vowels and finals), 2 (`East_Asian_Width` W or F, emoji
//! presentation) or 1; an ambiguous one (`East_Asian_Width` A) is 1, or
//! 2 in an East Asian context (`cjk`). A text is measured by grapheme
//! cluster: an emoji sequence (ZWJ, skin tone, flag, keycap) is the one
//! glyph it draws, other clusters the sum of their chars.

use crate::unicode::norm::Runs;
use crate::unicode::segment::{Table, decode, grapheme_end_in};
use crate::unicode::tables as t;

type Props = Runs<u32, 8>;

const ZERO: u32 = 1;
const WIDE: u32 = 2;
const AMBIGUOUS: u32 = 3;
const EMOJI: u32 = 4;
const EMOJI_PRESENTATION: u32 = 8;

const VS15: u32 = 0xFE0E;
const VS16: u32 = 0xFE0F;

const fn class_width(v: u32, cjk: bool) -> u8 {
    match v & 3 {
        ZERO => 0,
        WIDE => 2,
        AMBIGUOUS if cjk => 2,
        _ => 1,
    }
}

fn props(c: u32, table: &mut Props) -> u32 {
    if (0x20..0x7F).contains(&c) {
        return table.get(c) & !3;
    }
    if c < 0xA0 {
        return ZERO;
    }
    table.get(c)
}

/// The columns `c` takes: 0, 1 or 2. Controls take 0.
#[must_use]
pub fn char_width(c: u32, cjk: bool) -> u32 {
    u32::from(class_width(props(c, &mut Props::new(t::WIDTH)), cjk))
}

/// The columns the cluster `b` (non-empty) takes.
fn cluster_width(b: &[u8], cjk: bool, table: &mut Props) -> usize {
    let (c, n) = decode(b, 0);
    let base = props(c, table);
    if n < b.len() && base & EMOJI != 0 {
        match decode(b, n).0 {
            VS16 => return 2,
            VS15 => return 1,
            _ => {}
        }
    }
    // An emoji sequence draws one glyph: what follows its base (skin
    // tone, ZWJ and more emoji, a second regional indicator, tags) is
    // part of it.
    if base & EMOJI_PRESENTATION != 0 {
        return 2;
    }
    let mut cols = usize::from(class_width(base, cjk));
    let mut at = n;
    while at < b.len() {
        let (c, n) = decode(b, at);
        cols += usize::from(class_width(props(c, table), cjk));
        at += n;
    }
    cols
}

/// The columns `b` takes: the sum over its grapheme clusters. Bytes
/// that are not UTF-8 are a U+FFFD each.
#[must_use]
pub fn str_width(b: &[u8], cjk: bool) -> usize {
    let mut grapheme = Table::new(t::GRAPHEME);
    let mut table = Props::new(t::WIDTH);
    let mut w = 0;
    let mut i = 0;
    while i < b.len() {
        // An ASCII char before another ASCII one (or the end) is a
        // cluster of its own, but for CR LF, which takes 0 either way.
        let x = b[i];
        if x < 0x80 && b.get(i + 1).is_none_or(|&y| y < 0x80) {
            w += usize::from((0x20..0x7F).contains(&x));
            i += 1;
            continue;
        }
        let end = grapheme_end_in(b, i, &mut grapheme);
        w += cluster_width(&b[i..end], cjk, &mut table);
        i = end;
    }
    w
}

#[cfg(test)]
mod tests {
    use super::*;

    fn w(s: &str) -> usize {
        str_width(s.as_bytes(), false)
    }

    #[test]
    fn chars() {
        let c = |c: char| char_width(c as u32, false);
        assert_eq!(c('a'), 1);
        assert_eq!(c('\n'), 0);
        assert_eq!(c('\u{7F}'), 0);
        assert_eq!(c('\u{9F}'), 0);
        assert_eq!(c('\u{AD}'), 1);
        assert_eq!(c('\u{301}'), 0);
        assert_eq!(c('\u{200B}'), 0);
        assert_eq!(c('\u{1160}'), 0);
        assert_eq!(c('한'), 2);
        assert_eq!(c('中'), 2);
        assert_eq!(c('\u{3400}'), 2);
        assert_eq!(c('\u{FF21}'), 2);
        assert_eq!(c('\u{FF71}'), 1);
        assert_eq!(c('\u{1F600}'), 2);
        assert_eq!(c('\u{2764}'), 1);
        assert_eq!(c('\u{B1}'), 1);
        assert_eq!(char_width(0xB1, true), 2);
        assert_eq!(char_width(0x301, true), 0);
    }

    #[test]
    fn strs() {
        assert_eq!(w(""), 0);
        assert_eq!(w("abc\r\n"), 3);
        assert_eq!(w("한국어"), 6);
        assert_eq!(w("e\u{301}"), 1);
        assert_eq!(w("\u{1100}\u{1161}\u{11A8}"), 2);
        assert_eq!(w("\u{1F469}\u{200D}\u{1F4BB}"), 2);
        assert_eq!(w("\u{1F44B}\u{1F3FD}"), 2);
        assert_eq!(w("\u{1F1F0}\u{1F1F7}"), 2);
        assert_eq!(w("\u{2764}\u{FE0F}"), 2);
        assert_eq!(w("\u{1F600}\u{FE0E}"), 1);
        assert_eq!(w("1\u{FE0F}\u{20E3}"), 2);
        assert_eq!(w("a\u{FE0F}"), 1);
        assert_eq!(str_width(b"a\xffb", false), 3);
        assert_eq!(str_width("±".as_bytes(), true), 2);
    }
}
