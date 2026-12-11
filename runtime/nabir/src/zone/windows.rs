//! The Windows zone: its tz database name (CLDR's table) and a POSIX
//! `TZ` rule from its bias and its yearly transition dates, which apply
//! to every year (Windows keeps no history the rule could carry).

use crate::zone::Text;
use crate::zone::names::WINDOWS;
use core::fmt::Write as _;
#[cfg(windows)]
use nabir_common::win;

/// A `SYSTEMTIME` transition date: with `year` 0 the `day`-th (5: last)
/// `wday` of `month`, else that calendar date.
#[derive(Clone, Copy, Default)]
pub(crate) struct When {
    pub year: u16,
    pub month: u16,
    pub wday: u16,
    pub day: u16,
    pub hour: u16,
    pub minute: u16,
    pub second: u16,
    pub ms: u16,
}

/// The tz database name of Windows zone key `key` (UTF-16).
pub(crate) fn tz_name(key: &[u16]) -> Option<&'static str> {
    WINDOWS
        .binary_search_by(|(k, _)| k.bytes().map(u16::from).cmp(key.iter().copied()))
        .ok()
        .map(|i| WINDOWS[i].1)
}

/// The tz database name of Windows zone key `key`.
#[cfg(test)]
fn tz_name_of(key: &str) -> Option<&'static str> {
    let w: Vec<u16> = key.encode_utf16().collect();
    tz_name(&w)
}

/// `<+09>`, `<-0330>`: the numeric abbreviation of `east` minutes.
fn abbr(t: &mut Text, east: i32) {
    let sign = if east < 0 { '-' } else { '+' };
    let (h, m) = (east.unsigned_abs() / 60, east.unsigned_abs() % 60);
    _ = if m == 0 {
        write!(t, "<{sign}{h:02}>")
    } else {
        write!(t, "<{sign}{h:02}{m:02}>")
    };
}

/// `[-]h[:mm[:ss]]` of `secs`.
fn hms(t: &mut Text, secs: i32) {
    if secs < 0 {
        t.push(b"-");
    }
    let s = secs.unsigned_abs();
    _ = write!(t, "{}", s / 3600);
    if !s.is_multiple_of(3600) {
        _ = write!(t, ":{:02}", s / 60 % 60);
        if !s.is_multiple_of(60) {
            _ = write!(t, ":{:02}", s % 60);
        }
    }
}

const fn valid(w: When) -> bool {
    w.month >= 1
        && w.month <= 12
        && w.hour < 24
        && w.minute < 60
        && w.second < 60
        && if w.year == 0 {
            w.day >= 1 && w.day <= 5 && w.wday <= 6
        } else {
            w.day >= 1 && w.day <= 31
        }
}

/// `,Mm.w.d/time` (or `,Jn/time` for a calendar date) of `w`. A time of
/// 23:59:59.999, Windows' end of the day, is 24:00.
fn day(t: &mut Text, w: When) {
    if w.year == 0 {
        _ = write!(t, ",M{}.{}.{}/", w.month, w.day, w.wday);
    } else {
        const BEFORE: [u16; 12] = [0, 31, 59, 90, 120, 151, 181, 212, 243, 273, 304, 334];
        _ = write!(t, ",J{}/", BEFORE[usize::from(w.month - 1)] + w.day);
    }
    let ms = i32::from(w.ms == 999);
    hms(
        t,
        i32::from(w.hour) * 3600 + i32::from(w.minute) * 60 + i32::from(w.second) + ms,
    );
}

/// The POSIX rule of a zone `bias` minutes behind UTC (`UTC = local +
/// bias`), with `std_bias` / `dst_bias` added in standard / daylight
/// time, daylight time starting at `dst_date` (standard time) and ending
/// at `std_date` (daylight time). No daylight time when `no_dst`, or
/// when a date is unset (month 0) or out of range.
pub(crate) fn rule(
    t: &mut Text,
    bias: i32,
    std_bias: i32,
    std_date: When,
    dst_bias: i32,
    dst_date: When,
    no_dst: bool,
) {
    let std = bias + std_bias;
    abbr(t, -std);
    hms(t, std * 60);
    if no_dst || !valid(std_date) || !valid(dst_date) {
        return;
    }
    let dst = bias + dst_bias;
    abbr(t, -dst);
    hms(t, dst * 60);
    day(t, dst_date);
    day(t, std_date);
}

#[cfg(windows)]
const fn when(s: win::SYSTEMTIME) -> When {
    When {
        year: s.wYear,
        month: s.wMonth,
        wday: s.wDayOfWeek,
        day: s.wDay,
        hour: s.wHour,
        minute: s.wMinute,
        second: s.wSecond,
        ms: s.wMilliseconds,
    }
}

/// `name\nrule` of the zone the system settings chose. The name is the
/// tz database's (else the Windows key); none when the user turned off
/// daylight saving adjustments, which the database would not know.
#[cfg(windows)]
pub(crate) fn local(t: &mut Text) {
    // SAFETY: plain data, filled by the call.
    let mut z: win::DYNAMIC_TIME_ZONE_INFORMATION = unsafe { core::mem::zeroed() };
    // SAFETY: `z` is writable.
    if unsafe { win::GetDynamicTimeZoneInformation(&raw mut z) } == win::TIME_ZONE_ID_INVALID {
        return;
    }
    let k = &z.TimeZoneKeyName;
    let key = &k[..k.iter().position(|&c| c == 0).unwrap_or(k.len())];
    let no_dst = z.DynamicDaylightTimeDisabled != 0;
    if !no_dst {
        if let Some(n) = tz_name(key) {
            t.push(n.as_bytes());
        } else if key.iter().all(|c| (0x20..0x7F).contains(c)) {
            for &c in key {
                t.push(&[c as u8]);
            }
        }
    }
    t.push(b"\n");
    rule(
        t,
        z.Bias,
        z.StandardBias,
        when(z.StandardDate),
        z.DaylightBias,
        when(z.DaylightDate),
        no_dst,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rule_of(bias: i32, std_bias: i32, std_date: When, dst_bias: i32, dst_date: When) -> String {
        let mut t = Text::new();
        rule(&mut t, bias, std_bias, std_date, dst_bias, dst_date, false);
        String::from_utf8(t.bytes().to_vec()).unwrap()
    }

    const fn nth(month: u16, day: u16, wday: u16, hour: u16) -> When {
        When {
            year: 0,
            month,
            wday,
            day,
            hour,
            minute: 0,
            second: 0,
            ms: 0,
        }
    }

    #[test]
    fn table_round_trips() {
        assert!(
            WINDOWS
                .windows(2)
                .all(|w| w[0].0.as_bytes() < w[1].0.as_bytes()),
            "sorted, unique"
        );
        for (key, tz) in WINDOWS {
            assert_eq!(tz_name_of(key), Some(*tz), "{key}");
            let back: Vec<_> = WINDOWS.iter().filter(|e| e.1 == *tz).map(|e| e.0).collect();
            assert_eq!(back, [*key], "{tz} maps back to one key");
            assert!(!tz.contains(' ') && !tz.is_empty(), "{tz}");
        }
        assert_eq!(tz_name_of("Korea Standard Time"), Some("Asia/Seoul"));
        assert_eq!(
            tz_name_of("Pacific Standard Time"),
            Some("America/Los_Angeles")
        );
        assert_eq!(tz_name_of("UTC"), Some("Etc/UTC"));
        assert_eq!(tz_name_of("Korea Standard Tim"), None);
        assert_eq!(tz_name_of(""), None);
    }

    #[test]
    fn rules() {
        let none = When::default();
        assert_eq!(rule_of(-540, 0, none, -60, none), "<+09>-9");
        assert_eq!(rule_of(-330, 0, none, -60, none), "<+0530>-5:30");
        assert_eq!(rule_of(0, 0, none, -60, none), "<+00>0");
        assert_eq!(
            rule_of(480, 0, nth(11, 1, 0, 2), -60, nth(3, 2, 0, 2)),
            "<-08>8<-07>7,M3.2.0/2,M11.1.0/2"
        );
        // Europe: the last Sunday, at 01:00 UTC.
        assert_eq!(
            rule_of(-60, 0, nth(10, 5, 0, 3), -60, nth(3, 5, 0, 2)),
            "<+01>-1<+02>-2,M3.5.0/2,M10.5.0/3"
        );
        // Southern hemisphere: daylight time spans the new year.
        assert_eq!(
            rule_of(-600, 0, nth(4, 1, 0, 3), -60, nth(10, 1, 0, 2)),
            "<+10>-10<+11>-11,M10.1.0/2,M4.1.0/3"
        );
        // 23:59:59.999 is the day's end; a calendar date is `Jn`.
        let end = When {
            ms: 999,
            minute: 59,
            second: 59,
            ..nth(9, 5, 6, 23)
        };
        let date = When {
            year: 2024,
            ..nth(3, 10, 0, 0)
        };
        assert_eq!(
            rule_of(-120, 0, end, -60, date),
            "<+02>-2<+03>-3,J69/0,M9.5.6/24"
        );
        // An out-of-range date: standard time only.
        assert_eq!(
            rule_of(300, 0, nth(13, 1, 0, 2), -60, nth(3, 2, 0, 2)),
            "<-05>5"
        );
        let mut t = Text::new();
        rule(&mut t, 300, 0, nth(11, 1, 0, 2), -60, nth(3, 2, 0, 2), true);
        assert_eq!(t.bytes(), b"<-05>5");
    }
}
