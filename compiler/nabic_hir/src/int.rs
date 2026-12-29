//! Integers of any size, for the literals of patterns on `int`, `i128`
//! and `u128`.

use std::cmp::Ordering;
use std::fmt::Write as _;

/// Sign and magnitude: little-endian base-2^32 limbs without a leading
/// zero, and no negative zero.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BigInt {
    neg: bool,
    mag: Vec<u32>,
}

nabic_core::codec_struct!(BigInt { neg, mag });

impl BigInt {
    /// An unsuffixed literal's value: an optional `-`, then digits with
    /// `_` between them, `0x` / `0o` / `0b` first.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        let (neg, digits) = text.strip_prefix('-').map_or((false, text), |t| (true, t));
        let lower = digits.replace('_', "").to_ascii_lowercase();
        let (radix, body) = [("0x", 16), ("0o", 8), ("0b", 2)]
            .into_iter()
            .find_map(|(p, r)| lower.strip_prefix(p).map(|b| (r, b)))
            .unwrap_or((10, &lower));
        if body.is_empty() {
            return None;
        }
        let mut mag: Vec<u32> = Vec::new();
        for c in body.chars() {
            let mut carry = u64::from(c.to_digit(radix)?);
            for limb in &mut mag {
                let v = u64::from(*limb) * u64::from(radix) + carry;
                *limb = low(v);
                carry = v >> 32;
            }
            if carry > 0 {
                mag.push(low(carry));
            }
        }
        Some(Self {
            neg: neg && !mag.is_empty(),
            mag,
        })
    }

    #[must_use]
    pub const fn is_negative(&self) -> bool {
        self.neg
    }

    /// The value plus one.
    #[must_use]
    pub fn succ(&self) -> Self {
        if self.neg { self.shrink() } else { self.grow() }
    }

    /// The value minus one.
    #[must_use]
    pub fn pred(&self) -> Self {
        if self.neg || self.mag.is_empty() {
            Self {
                neg: true,
                ..self.grow()
            }
        } else {
            self.shrink()
        }
    }

    /// The magnitude plus one.
    fn grow(&self) -> Self {
        let mut out = self.clone();
        for limb in &mut out.mag {
            let (v, over) = limb.overflowing_add(1);
            *limb = v;
            if !over {
                return out;
            }
        }
        out.mag.push(1);
        out
    }

    /// The magnitude, not zero, minus one.
    fn shrink(&self) -> Self {
        let mut out = self.clone();
        for limb in &mut out.mag {
            let (v, under) = limb.overflowing_sub(1);
            *limb = v;
            if !under {
                break;
            }
        }
        if out.mag.last() == Some(&0) {
            out.mag.pop();
        }
        out.neg &= !out.mag.is_empty();
        out
    }

    /// The value, when an `i64` holds it.
    #[must_use]
    pub fn to_i64(&self) -> Option<i64> {
        let limb = |i: usize| i128::from(self.mag.get(i).copied().unwrap_or(0));
        let m = limb(1) << 32 | limb(0);
        i64::try_from(if self.neg { -m } else { m })
            .ok()
            .filter(|_| self.mag.len() <= 2)
    }

    /// The low 128 bits, in two's complement.
    #[must_use]
    pub fn low_bits(&self) -> u128 {
        let limbs = self.mag.iter().take(4).rev();
        let m = limbs.fold(0, |m, limb| m << 32 | u128::from(*limb));
        if self.neg { m.wrapping_neg() } else { m }
    }

    /// The magnitude in lower-case hexadecimal, without leading zeros.
    #[must_use]
    pub fn hex(&self) -> String {
        let mut out = String::new();
        for limb in self.mag.iter().rev() {
            let _ = if out.is_empty() {
                write!(out, "{limb:x}")
            } else {
                write!(out, "{limb:08x}")
            };
        }
        if out.is_empty() {
            out.push('0');
        }
        out
    }
}

#[allow(clippy::cast_possible_truncation)] // the low half is meant
const fn low(v: u64) -> u32 {
    v as u32
}

impl Ord for BigInt {
    fn cmp(&self, o: &Self) -> Ordering {
        let mag = || {
            (self.mag.len().cmp(&o.mag.len()))
                .then_with(|| self.mag.iter().rev().cmp(o.mag.iter().rev()))
        };
        match (self.neg, o.neg) {
            (false, false) => mag(),
            (true, true) => mag().reverse(),
            (neg, _) => {
                if neg {
                    Ordering::Less
                } else {
                    Ordering::Greater
                }
            }
        }
    }
}

impl PartialOrd for BigInt {
    fn partial_cmp(&self, o: &Self) -> Option<Ordering> {
        Some(self.cmp(o))
    }
}

impl std::fmt::Display for BigInt {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.to_i64() {
            Some(v) => write!(f, "{v}"),
            None => write!(f, "{}0x{}", if self.neg { "-" } else { "" }, self.hex()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn big(t: &str) -> BigInt {
        BigInt::parse(t).unwrap()
    }

    #[test]
    fn literals() {
        assert_eq!(big("1_000").to_i64(), Some(1000));
        assert_eq!(big("-0"), big("0"));
        assert_eq!(big("0b101"), big("5"));
        assert_eq!(big("-0x8000_0000_0000_0000").to_i64(), Some(i64::MIN));
        assert_eq!(big("0x8000000000000000").to_i64(), None);
        assert_eq!(big("18446744073709551616").hex(), "10000000000000000");
        assert_eq!(big("0XFF").hex(), "ff");
        assert_eq!(BigInt::parse("0x"), None);
        assert_eq!(BigInt::parse("12a"), None);
    }

    #[test]
    fn low_bits() {
        assert_eq!(big("0").low_bits(), 0);
        assert_eq!(big("-1").low_bits(), u128::MAX);
        assert_eq!(big("0x1_0000_0000_0000_0002").low_bits(), (1 << 64) + 2);
        assert_eq!(
            big("-170141183460469231731687303715884105728").low_bits(),
            1 << 127
        );
        assert_eq!(
            big("0x1_0000_0000_0000_0000_0000_0000_0000_0003").low_bits(),
            3
        );
    }

    #[test]
    fn neighbours() {
        for (a, b) in [
            ("-1", "0"),
            ("0", "1"),
            ("-4294967296", "-4294967295"),
            ("18446744073709551615", "18446744073709551616"),
            ("-0x1_0000_0000_0000_0000", "-0xffff_ffff_ffff_ffff"),
        ] {
            assert_eq!(big(a).succ(), big(b), "{a}");
            assert_eq!(big(b).pred(), big(a), "{b}");
            assert!(big(a) < big(b));
        }
    }

    #[test]
    fn order() {
        let sorted = [
            "-99999999999999999999",
            "-5",
            "0",
            "7",
            "0x1_0000_0000",
            "1_0000000000_0000000000",
        ];
        assert!(sorted.windows(2).all(|w| big(w[0]) < big(w[1])));
    }
}
