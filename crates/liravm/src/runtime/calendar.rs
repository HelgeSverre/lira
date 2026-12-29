//! Portable `#![no_std]` Gregorian calendar and timestamp formatting/parsing.
//!
//! Uses Howard Hinnant's civil-from-days / days-from-civil algorithms with the
//! same year bounds (`-262143..=262142`) as `chrono::NaiveDate` so `std` and
//! `no_std` builds agree on valid dates, pre-1970 negative timestamps, leap
//! years, and fail-closed out-of-range inputs.

use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::fmt::Write as _;

const MIN_YEAR: i64 = -262_143;
const MAX_YEAR: i64 = 262_142;

const WEEKDAY_ABBR: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
const WEEKDAY_FULL: [&str; 7] = [
    "Sunday",
    "Monday",
    "Tuesday",
    "Wednesday",
    "Thursday",
    "Friday",
    "Saturday",
];
const MONTH_ABBR: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];
const MONTH_FULL: [&str; 12] = [
    "January",
    "February",
    "March",
    "April",
    "May",
    "June",
    "July",
    "August",
    "September",
    "October",
    "November",
    "December",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct DateTimeParts {
    pub year: i64,
    pub month: u32,
    pub day: u32,
    pub hour: u32,
    pub minute: u32,
    pub second: u32,
    pub millis: u32,
    pub days: i64,
    pub total_secs: i64,
}

#[inline]
fn is_leap_year(year: i64) -> bool {
    (year % 4 == 0 && year % 100 != 0) || year % 400 == 0
}

#[inline]
fn days_in_month(year: i64, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if is_leap_year(year) => 29,
        2 => 28,
        _ => 0,
    }
}

/// Days since 1970-01-01 from a proleptic Gregorian civil date.
pub(crate) fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let y = year - i64::from(month <= 2);
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let m = i64::from(month);
    let d = i64::from(day);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Proleptic Gregorian civil date `(year, month, day)` from days since 1970-01-01.
pub(crate) fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = y + i64::from(m <= 2);
    (y, m as u32, d as u32)
}

pub(crate) fn decompose_millis(timestamp_ms: i64) -> Option<DateTimeParts> {
    let total_secs = timestamp_ms.div_euclid(1_000);
    let millis = timestamp_ms.rem_euclid(1_000) as u32;
    let days = total_secs.div_euclid(86_400);
    let secs_of_day = total_secs.rem_euclid(86_400) as u32;
    let (year, month, day) = civil_from_days(days);
    if !(MIN_YEAR..=MAX_YEAR).contains(&year) {
        return None;
    }
    let hour = secs_of_day / 3_600;
    let minute = (secs_of_day % 3_600) / 60;
    let second = secs_of_day % 60;
    Some(DateTimeParts {
        year,
        month,
        day,
        hour,
        minute,
        second,
        millis,
        days,
        total_secs,
    })
}

fn write_year(out: &mut String, year: i64) {
    if year < 0 {
        let _ = write!(out, "-{:04}", year.unsigned_abs());
    } else if year > 9_999 {
        let _ = write!(out, "+{:04}", year);
    } else {
        let _ = write!(out, "{:04}", year);
    }
}

/// Format a millisecond Unix timestamp as an RFC 3339 UTC string.
#[cfg_attr(feature = "std", allow(dead_code))]
pub(crate) fn format_iso(timestamp_ms: i64) -> String {
    let Some(parts) = decompose_millis(timestamp_ms) else {
        return String::new();
    };
    let mut out = String::with_capacity(32);
    write_year(&mut out, parts.year);
    if parts.millis == 0 {
        let _ = write!(
            out,
            "-{:02}-{:02}T{:02}:{:02}:{:02}+00:00",
            parts.month, parts.day, parts.hour, parts.minute, parts.second
        );
    } else {
        let _ = write!(
            out,
            "-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}+00:00",
            parts.month, parts.day, parts.hour, parts.minute, parts.second, parts.millis
        );
    }
    out
}

/// Format a millisecond Unix timestamp using common `strftime` specifiers.
///
/// Returns an empty string if the timestamp is out of range or if the format
/// string contains an unknown or truncated specifier.
#[cfg_attr(feature = "std", allow(dead_code))]
pub(crate) fn format_strftime(timestamp_ms: i64, format: &str) -> String {
    let Some(parts) = decompose_millis(timestamp_ms) else {
        return String::new();
    };
    let mut out = String::with_capacity(format.len().saturating_add(16));
    let mut chars = format.chars().peekable();
    let dow = (parts.days + 4).rem_euclid(7) as usize; // 0 = Sunday
    let iso_dow = if dow == 0 { 7 } else { dow };
    let doy = parts.days - days_from_civil(parts.year, 1, 1) + 1;
    let hour12 = match parts.hour % 12 {
        0 => 12,
        h => h,
    };

    while let Some(ch) = chars.next() {
        if ch != '%' {
            out.push(ch);
            continue;
        }
        let Some(spec) = chars.next() else {
            return String::new();
        };
        match spec {
            '%' => out.push('%'),
            'Y' => write_year(&mut out, parts.year),
            'y' => {
                let _ = write!(out, "{:02}", parts.year.rem_euclid(100));
            }
            'm' => {
                let _ = write!(out, "{:02}", parts.month);
            }
            'd' => {
                let _ = write!(out, "{:02}", parts.day);
            }
            'e' => {
                let _ = write!(out, "{:2}", parts.day);
            }
            'H' => {
                let _ = write!(out, "{:02}", parts.hour);
            }
            'k' => {
                let _ = write!(out, "{:2}", parts.hour);
            }
            'I' => {
                let _ = write!(out, "{:02}", hour12);
            }
            'l' => {
                let _ = write!(out, "{:2}", hour12);
            }
            'M' => {
                let _ = write!(out, "{:02}", parts.minute);
            }
            'S' => {
                let _ = write!(out, "{:02}", parts.second);
            }
            'p' => out.push_str(if parts.hour < 12 { "AM" } else { "PM" }),
            'P' => out.push_str(if parts.hour < 12 { "am" } else { "pm" }),
            'f' => {
                let _ = write!(out, "{:03}000000", parts.millis);
            }
            '3' => {
                if chars.next() == Some('f') {
                    let _ = write!(out, "{:03}", parts.millis);
                } else {
                    return String::new();
                }
            }
            'j' => {
                let _ = write!(out, "{:03}", doy);
            }
            'w' => {
                let _ = write!(out, "{}", dow);
            }
            'u' => {
                let _ = write!(out, "{}", iso_dow);
            }
            'a' => out.push_str(WEEKDAY_ABBR[dow]),
            'A' => out.push_str(WEEKDAY_FULL[dow]),
            'b' | 'h' => out.push_str(MONTH_ABBR[(parts.month - 1) as usize]),
            'B' => out.push_str(MONTH_FULL[(parts.month - 1) as usize]),
            'F' => {
                write_year(&mut out, parts.year);
                let _ = write!(out, "-{:02}-{:02}", parts.month, parts.day);
            }
            'T' => {
                let _ = write!(
                    out,
                    "{:02}:{:02}:{:02}",
                    parts.hour, parts.minute, parts.second
                );
            }
            'R' => {
                let _ = write!(out, "{:02}:{:02}", parts.hour, parts.minute);
            }
            'D' => {
                let _ = write!(
                    out,
                    "{:02}/{:02}/{:02}",
                    parts.month,
                    parts.day,
                    parts.year.rem_euclid(100)
                );
            }
            's' => {
                let _ = write!(out, "{}", parts.total_secs);
            }
            'Z' => out.push_str("UTC"),
            'z' => out.push_str("+0000"),
            ':' => {
                if chars.next() == Some('z') {
                    out.push_str("+00:00");
                } else {
                    return String::new();
                }
            }
            'n' => out.push('\n'),
            't' => out.push('\t'),
            _ => return String::new(),
        }
    }

    out
}

fn parse_digits(bytes: &[u8]) -> Option<u32> {
    if bytes.is_empty() {
        return None;
    }
    let mut val = 0u32;
    for &b in bytes {
        if !b.is_ascii_digit() {
            return None;
        }
        val = val.checked_mul(10)?.checked_add(u32::from(b - b'0'))?;
    }
    Some(val)
}

/// Parse an RFC 3339 / ISO 8601 timestamp string into Unix milliseconds.
///
/// Returns `0` on invalid or out-of-range input.
#[cfg_attr(feature = "std", allow(dead_code))]
pub(crate) fn parse_iso(s: &str) -> i64 {
    parse_iso_checked(s).unwrap_or(0)
}

fn parse_iso_checked(s: &str) -> Option<i64> {
    let bytes = s.as_bytes();
    let mut i = 0usize;

    let year_sign: i64 = match bytes.get(i) {
        Some(b'-') => {
            i += 1;
            -1
        }
        Some(b'+') => {
            i += 1;
            1
        }
        _ => 1,
    };

    let year_start = i;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        i += 1;
    }
    if i - year_start < 4 {
        return None;
    }
    let year = year_sign * i64::from(parse_digits(&bytes[year_start..i])?);
    if !(MIN_YEAR..=MAX_YEAR).contains(&year) {
        return None;
    }

    if bytes.get(i) != Some(&b'-') {
        return None;
    }
    i += 1;
    let month = parse_digits(bytes.get(i..i + 2)?)?;
    i += 2;
    if bytes.get(i) != Some(&b'-') {
        return None;
    }
    i += 1;
    let day = parse_digits(bytes.get(i..i + 2)?)?;
    i += 2;

    if !matches!(bytes.get(i), Some(b'T' | b't' | b' ')) {
        return None;
    }
    i += 1;

    let hour = parse_digits(bytes.get(i..i + 2)?)?;
    i += 2;
    if bytes.get(i) != Some(&b':') {
        return None;
    }
    i += 1;
    let minute = parse_digits(bytes.get(i..i + 2)?)?;
    i += 2;
    if bytes.get(i) != Some(&b':') {
        return None;
    }
    i += 1;
    let second = parse_digits(bytes.get(i..i + 2)?)?;
    i += 2;

    if !(1..=12).contains(&month)
        || day < 1
        || day > days_in_month(year, month)
        || hour > 23
        || minute > 59
        || second > 59
    {
        return None;
    }

    let mut millis = 0i64;
    if bytes.get(i) == Some(&b'.') {
        i += 1;
        let frac_start = i;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            i += 1;
        }
        if i == frac_start {
            return None;
        }
        let frac = &bytes[frac_start..i];
        let d0 = i64::from(frac[0] - b'0');
        let d1 = i64::from(frac.get(1).copied().unwrap_or(b'0') - b'0');
        let d2 = i64::from(frac.get(2).copied().unwrap_or(b'0') - b'0');
        millis = d0 * 100 + d1 * 10 + d2;
    }

    let tz_offset_secs: i64 = match bytes.get(i) {
        Some(b'Z' | b'z') => {
            i += 1;
            0
        }
        Some(b'+' | b'-') => {
            let sign: i64 = if bytes[i] == b'+' { 1 } else { -1 };
            i += 1;
            let tz_h = parse_digits(bytes.get(i..i + 2)?)?;
            i += 2;
            if bytes.get(i) == Some(&b':') {
                i += 1;
            }
            let tz_m = parse_digits(bytes.get(i..i + 2)?)?;
            i += 2;
            if tz_h > 23 || tz_m > 59 {
                return None;
            }
            sign * (i64::from(tz_h) * 3_600 + i64::from(tz_m) * 60)
        }
        _ => return None,
    };

    if i != bytes.len() {
        return None;
    }

    let days = days_from_civil(year, month, day);
    let secs = days
        .checked_mul(86_400)?
        .checked_add(i64::from(hour) * 3_600 + i64::from(minute) * 60 + i64::from(second))?
        .checked_sub(tz_offset_secs)?;
    secs.checked_mul(1_000)?.checked_add(millis)
}

/// Extract `[year, month, day, hour, minute, second]` from a millisecond timestamp.
#[cfg_attr(feature = "std", allow(dead_code))]
pub(crate) fn components(timestamp_ms: i64) -> Vec<i64> {
    decompose_millis(timestamp_ms)
        .map(|p| {
            vec![
                p.year,
                i64::from(p.month),
                i64::from(p.day),
                i64::from(p.hour),
                i64::from(p.minute),
                i64::from(p.second),
            ]
        })
        .unwrap_or_else(|| vec![0; 6])
}

/// Construct a UTC millisecond timestamp from `(year, month, day, hour, min, sec)`.
///
/// Fails closed (returns `0`) on out-of-range or invalid dates.
#[cfg_attr(feature = "std", allow(dead_code))]
pub(crate) fn from_components(
    year: i64,
    month: i64,
    day: i64,
    hour: i64,
    min: i64,
    sec: i64,
) -> i64 {
    if !(MIN_YEAR..=MAX_YEAR).contains(&year) {
        return 0;
    }
    let Ok(month) = u32::try_from(month) else {
        return 0;
    };
    let Ok(day) = u32::try_from(day) else {
        return 0;
    };
    let Ok(hour) = u32::try_from(hour) else {
        return 0;
    };
    let Ok(min) = u32::try_from(min) else {
        return 0;
    };
    let Ok(sec) = u32::try_from(sec) else {
        return 0;
    };
    if !(1..=12).contains(&month)
        || day < 1
        || day > days_in_month(year, month)
        || hour > 23
        || min > 59
        || sec > 59
    {
        return 0;
    }
    let days = days_from_civil(year, month, day);
    let secs = days.checked_mul(86_400).and_then(|d| {
        d.checked_add(i64::from(hour) * 3_600 + i64::from(min) * 60 + i64::from(sec))
    });
    secs.and_then(|s| s.checked_mul(1_000)).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn components_and_from_components_handle_epoch_leap_and_bounds() {
        assert_eq!(components(0), vec![1970, 1, 1, 0, 0, 0]);
        assert_eq!(components(-1_500), vec![1969, 12, 31, 23, 59, 58]);
        assert_eq!(components(-86_400_000), vec![1969, 12, 31, 0, 0, 0]);

        assert_eq!(from_components(2020, 1, 2, 3, 4, 5), 1_577_934_245_000);
        assert_eq!(from_components(2020, 2, 29, 0, 0, 0), 1_582_934_400_000);
        assert_eq!(from_components(2021, 2, 29, 0, 0, 0), 0);
        assert_eq!(
            from_components(262_142, 1, 1, 0, 0, 0),
            8_210_235_340_800_000
        );
        assert_eq!(from_components(262_143, 1, 1, 0, 0, 0), 0);
        assert_eq!(
            from_components(-262_143, 1, 1, 0, 0, 0),
            -8_334_601_228_800_000
        );
        assert_eq!(from_components(-262_144, 1, 1, 0, 0, 0), 0);
        assert_eq!(from_components(i64::MIN, 1, 1, 0, 0, 0), 0);
    }

    #[test]
    fn iso_format_parse_and_strftime_agree_on_edge_cases() {
        assert_eq!(format_iso(0), "1970-01-01T00:00:00+00:00");
        assert_eq!(format_iso(-1_500), "1969-12-31T23:59:58.500+00:00");
        assert_eq!(parse_iso("1970-01-01T00:00:00Z"), 0);
        assert_eq!(parse_iso("1969-12-31T23:59:58.500+00:00"), -1_500);
        assert_eq!(parse_iso("2020-01-02T05:04:05+02:00"), 1_577_934_245_000);
        assert_eq!(parse_iso("2021-02-29T00:00:00Z"), 0);
        assert_eq!(parse_iso("not-a-date"), 0);

        assert_eq!(format_strftime(0, "%Y-%m-%d"), "1970-01-01");
        assert_eq!(
            format_strftime(-1_500, "%Y-%m-%d %H:%M:%S"),
            "1969-12-31 23:59:58"
        );
        assert_eq!(
            format_strftime(0, "%a %b %d %T %Z"),
            "Thu Jan 01 00:00:00 UTC"
        );
        assert_eq!(format_strftime(0, "%Q"), "");
        assert_eq!(format_strftime(0, "%"), "");
    }

    #[cfg(feature = "std")]
    #[test]
    fn portable_calendar_matches_chrono_across_samples() {
        use chrono::{DateTime, Datelike, Timelike};

        let samples = [
            -8_334_601_228_800_000_i64,
            -86_400_000,
            -1_500,
            -1,
            0,
            1_000,
            1_577_934_245_000,
            1_582_934_400_000,
            1_700_000_000_123,
            8_210_235_340_800_000,
        ];
        for ts in samples {
            let dt = DateTime::from_timestamp_millis(ts).expect("valid chrono timestamp");
            assert_eq!(
                components(ts),
                vec![
                    i64::from(dt.year()),
                    i64::from(dt.month()),
                    i64::from(dt.day()),
                    i64::from(dt.hour()),
                    i64::from(dt.minute()),
                    i64::from(dt.second()),
                ],
                "components mismatch for {ts}"
            );
            assert_eq!(
                format_iso(ts),
                dt.to_rfc3339(),
                "format_iso mismatch for {ts}"
            );
            assert_eq!(
                parse_iso(&dt.to_rfc3339()),
                ts,
                "parse_iso mismatch for {ts}"
            );
            assert_eq!(
                format_strftime(ts, "%Y-%m-%d %H:%M:%S %a %b %j %w %u"),
                alloc::format!("{}", dt.format("%Y-%m-%d %H:%M:%S %a %b %j %w %u")),
                "strftime mismatch for {ts}"
            );
        }
    }
}
