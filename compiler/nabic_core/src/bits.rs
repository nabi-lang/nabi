//! Bit patterns: `0b01_ddd_sss`.

/// One field of a bit pattern: a letter and the bits it names.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BitField {
    pub name: char,
    /// Its runs of bits, highest first: the lowest bit and the length.
    pub runs: Vec<(u32, u32)>,
    /// Where its first letter is in the text.
    pub at: usize,
}

/// What a bit pattern says of each bit.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Bits {
    pub width: u32,
    /// The bits written `0` or `1`, and their values; past 64 bits lost.
    pub mask: u64,
    pub value: u64,
    /// By first letter.
    pub fields: Vec<BitField>,
}

/// Is the literal-like word `text` a bit pattern: `0b`, then `0`, `1`,
/// lowercase letters and `?`, with one of the last two?
#[must_use]
pub fn is_bits(text: &str) -> bool {
    let Some(body) = text.strip_prefix("0b") else {
        return false;
    };
    let digits = body.trim_start_matches(['0', '1', '_']);
    !matches!(digits, "" | "usize" | "isize")
        && body
            .bytes()
            .all(|b| matches!(b, b'0' | b'1' | b'_' | b'?' | b'a'..=b'z'))
}

/// The length of the bit pattern `src` starts with.
#[must_use]
pub fn len(src: &str) -> Option<usize> {
    let end = src
        .find(|c: char| !(c.is_alphanumeric() || c == '_' || c == '?'))
        .unwrap_or(src.len());
    is_bits(&src[..end]).then_some(end)
}

/// The bit pattern in `src` that has the byte at `at`, and its start.
#[must_use]
pub fn around(src: &str, at: usize) -> Option<(usize, &str)> {
    let part = |c: char| c.is_alphanumeric() || c == '_' || c == '?';
    let head = src.get(..at)?;
    let start = head.trim_end_matches(part).len();
    let n = len(&src[start..])?;
    (at < start + n).then(|| (start, &src[start..start + n]))
}

/// The bit pattern that binds `name`, for a binding declared at byte
/// `at`: in the pattern, or at its `let`.
#[must_use]
pub fn binder<'a>(src: &'a str, at: usize, name: &str) -> Option<(usize, &'a str)> {
    let rest = src.get(at..)?;
    let at = rest
        .strip_prefix("let ")
        .map_or(at, |r| src.len() - r.trim_start().len());
    around(src, at).filter(|(_, t)| name.len() == 1 && t[2..].contains(name))
}

impl Bits {
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        if !is_bits(text) {
            return None;
        }
        let mut out = Self::default();
        let mut last = None;
        for (at, c) in text.char_indices().skip(2) {
            if c == '_' {
                continue;
            }
            out.width += 1;
            let run = last == Some(c);
            last = Some(c);
            out.mask = out.mask << 1 | u64::from(matches!(c, '0' | '1'));
            out.value = out.value << 1 | u64::from(c == '1');
            // Every earlier run is one bit higher.
            for r in out.fields.iter_mut().flat_map(|f| &mut f.runs) {
                r.0 += 1;
            }
            if c.is_ascii_lowercase() {
                match out.fields.iter_mut().find(|f| f.name == c) {
                    Some(f) if run => {
                        if let Some(r) = f.runs.last_mut() {
                            *r = (0, r.1 + 1);
                        }
                    }
                    Some(f) => f.runs.push((0, 1)),
                    None => out.fields.push(BitField {
                        name: c,
                        runs: vec![(0, 1)],
                        at,
                    }),
                }
            }
        }
        Some(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fields_and_runs() {
        let b = Bits::parse("0b01_ddd_ss?").expect("bits");
        assert_eq!((b.width, b.mask, b.value), (8, 0b1100_0000, 0b0100_0000));
        let runs: Vec<_> = b.fields.iter().map(|f| (f.name, f.runs.clone())).collect();
        assert_eq!(runs, [('d', vec![(3, 3)]), ('s', vec![(1, 2)])]);
        let b = Bits::parse("0bii_0_iii").expect("bits");
        assert_eq!(b.fields[0].runs, [(4, 2), (0, 3)]);
    }

    #[test]
    fn numbers_are_none() {
        for t in [
            "0b101",
            "0b1u8",
            "0b1usize",
            "0b0_1isize",
            "0x1f",
            "0b1D",
            "0b",
        ] {
            assert!(!is_bits(t), "{t}");
        }
    }
}
