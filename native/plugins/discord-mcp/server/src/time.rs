//! Dates as Discord writes them, the times its IDs hold, and the little
//! randomness a request's name and a message's nonce need.

use std::{
    collections::hash_map::RandomState,
    hash::{BuildHasher, Hasher},
    sync::atomic::{AtomicU64, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

/// When Discord's IDs start counting, in milliseconds since 1970.
const EPOCH: i64 = 1_420_070_400_000;
const DAY: i64 = 86_400_000;

/// Now, in milliseconds since 1970.
pub fn now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |since| since.as_millis() as i64)
}

/// The days from 1970-01-01 to a date of the Gregorian calendar.
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let of_era = year.rem_euclid(400);
    let of_year = (153 * (if month > 2 { month - 3 } else { month + 9 }) + 2) / 5 + day - 1;
    era * 146_097 + of_era * 365 + of_era / 4 - of_era / 100 + of_year - 719_468
}

/// The year, month and day that many days after 1970-01-01.
fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let days = days + 719_468;
    let era = days.div_euclid(146_097);
    let of_era = days.rem_euclid(146_097);
    let year_of_era = (of_era - of_era / 1460 + of_era / 36_524 - of_era / 146_096) / 365;
    let of_year = of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted = (5 * of_year + 2) / 153;
    let day = of_year - (153 * shifted + 2) / 5 + 1;
    let month = if shifted < 10 { shifted + 3 } else { shifted - 9 };
    (year_of_era + era * 400 + i64::from(month <= 2), month, day)
}

/// A time in milliseconds since 1970 as `2025-01-31T12:00:00.000Z`.
pub fn iso(at: i64) -> String {
    let (days, of_day) = (at.div_euclid(DAY), at.rem_euclid(DAY));
    let (year, month, day) = civil_from_days(days);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{:03}Z",
        of_day / 3_600_000,
        of_day / 60_000 % 60,
        of_day / 1000 % 60,
        of_day % 1000
    )
}

/// The digits at the start of `text`, as many as `digits` allows, as a
/// number, and what follows them.
fn number(text: &str, digits: std::ops::RangeInclusive<usize>) -> Option<(i64, &str)> {
    let length = text.bytes().take_while(u8::is_ascii_digit).count().min(*digits.end());
    if !digits.contains(&length) {
        return None;
    }
    Some((text[..length].parse().ok()?, &text[length..]))
}

/// A date as milliseconds since 1970: `2025-01-31`, or with a time as
/// `2025-01-31T12:00`, `2025-01-31 12:00:30.5`, ending in `Z` or an offset
/// such as `+02:00`. Without either the time is UTC.
pub fn parse_date(text: &str) -> Option<i64> {
    let text = text.trim();
    let (year, rest) = number(text, 4..=4)?;
    let (month, rest) = number(rest.strip_prefix('-')?, 2..=2)?;
    let (day, rest) = number(rest.strip_prefix('-')?, 2..=2)?;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    let midnight = days_from_civil(year, month, day) * DAY;
    if rest.is_empty() {
        return Some(midnight);
    }
    let rest = rest.strip_prefix(['T', 't', ' '])?;
    let (hour, rest) = number(rest, 2..=2)?;
    let (minute, mut rest) = number(rest.strip_prefix(':')?, 2..=2)?;
    let mut millis = 0;
    if let Some(seconds) = rest.strip_prefix(':') {
        let (second, after) = number(seconds, 2..=2)?;
        millis = second * 1000;
        rest = after;
        if let Some(fraction) = rest.strip_prefix('.') {
            let length = fraction.bytes().take_while(u8::is_ascii_digit).count();
            let digits: String = fraction[..length].chars().chain("000".chars()).take(3).collect();
            millis += digits.parse::<i64>().ok()?;
            rest = &fraction[length..];
        }
        if second > 60 {
            return None;
        }
    }
    if hour > 23 || minute > 59 {
        return None;
    }
    let offset = match rest {
        "" | "Z" | "z" => 0,
        zone => {
            let sign = if zone.starts_with('+') { 1 } else { -1 };
            let (hours, after) = number(zone.strip_prefix(['+', '-'])?, 2..=2)?;
            let (minutes, after) = number(after.strip_prefix(':').unwrap_or(after), 2..=2)?;
            if !after.is_empty() {
                return None;
            }
            sign * (hours * 60 + minutes) * 60_000
        }
    };
    Some(midnight + hour * 3_600_000 + minute * 60_000 + millis - offset)
}

/// When the thing with this ID was made.
pub fn snowflake_time(id: &str) -> Option<String> {
    let id: u64 = id.parse().ok()?;
    Some(iso((id >> 22) as i64 + EPOCH))
}

/// The smallest ID a thing made at `date` can have.
pub fn snowflake_at(date: &str) -> Result<String, String> {
    let at = parse_date(date).ok_or_else(|| format!("\"{date}\" is not a date; write it as 2025-01-31 or 2025-01-31T12:00:00Z"))?;
    // Nothing is older than Discord.
    Ok((((at - EPOCH).max(0) as u64) << 22).to_string())
}

/// A number nobody can guess the next of from the last: for names that
/// must not collide, not for secrets.
pub fn random() -> u64 {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    // Each `RandomState` is keyed from the system's randomness.
    let mut hasher = RandomState::new().build_hasher();
    hasher.write_u64(COUNTER.fetch_add(1, Ordering::Relaxed));
    hasher.write_i64(now());
    hasher.finish()
}

/// A name for one request: random, in the form of a UUID.
pub fn request_id() -> String {
    let (high, low) = (random(), random());
    format!(
        "{:08x}-{:04x}-4{:03x}-{:04x}-{:012x}",
        high >> 32,
        high >> 16 & 0xffff,
        high & 0xfff,
        low >> 48 & 0x3fff | 0x8000,
        low & 0xffff_ffff_ffff
    )
}

/// A message's nonce: an ID of now, as Discord's own client makes them.
pub fn nonce() -> String {
    ((((now() - EPOCH).max(0) as u64) << 22) | (random() & 0xffff)).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates_are_read_and_written() {
        assert_eq!(iso(0), "1970-01-01T00:00:00.000Z");
        assert_eq!(iso(1_462_015_105_796), "2016-04-30T11:18:25.796Z");
        assert_eq!(iso(-1), "1969-12-31T23:59:59.999Z");
        assert_eq!(parse_date("1970-01-01"), Some(0));
        assert_eq!(parse_date("2016-04-30T11:18:25.796Z"), Some(1_462_015_105_796));
        assert_eq!(parse_date("2016-04-30 11:18:25"), Some(1_462_015_105_000));
        assert_eq!(parse_date("2016-04-30T11:18"), Some(1_462_015_080_000));
        assert_eq!(parse_date("2016-04-30T13:18:25+02:00"), Some(1_462_015_105_000));
        assert_eq!(parse_date("2016-04-30T06:18:25.7-0500"), Some(1_462_015_105_700));
        assert_eq!(parse_date("2024-02-29"), Some(1_709_164_800_000));
        for wrong in ["soon", "2016", "2016-13-01", "2016-04-30T25:00", "2016-04-30T11:18:25X", "16-04-30", ""] {
            assert_eq!(parse_date(wrong), None, "{wrong}");
        }
        // Every day of a few centuries goes there and back.
        for days in (-200_000..200_000).step_by(97) {
            let (year, month, day) = civil_from_days(days);
            assert_eq!(days_from_civil(year, month, day), days);
        }
    }

    #[test]
    fn ids_hold_their_time() {
        assert_eq!(snowflake_time("175928847299117063").as_deref(), Some("2016-04-30T11:18:25.796Z"));
        assert_eq!(snowflake_time("nope"), None);
        let at: u64 = snowflake_at("2016-04-30T11:18:25.796Z").unwrap().parse().unwrap();
        assert_eq!(at >> 22, 175_928_847_299_117_063 >> 22);
        assert!(snowflake_at("soon").unwrap_err().contains("not a date"));
        assert_eq!(snowflake_at("2001-01-01").as_deref(), Ok("0"));
    }

    #[test]
    fn request_names_differ_and_are_shaped_like_uuids() {
        let (one, two) = (request_id(), request_id());
        assert_ne!(one, two);
        for id in [one, two] {
            assert_eq!(id.len(), 36);
            assert!(id.bytes().all(|byte| byte.is_ascii_hexdigit() || byte == b'-'), "{id}");
            assert_eq!(id.split('-').map(str::len).collect::<Vec<_>>(), [8, 4, 4, 4, 12]);
        }
        let nonce: u64 = nonce().parse().unwrap();
        assert!((nonce >> 22) as i64 + EPOCH <= now());
    }
}
