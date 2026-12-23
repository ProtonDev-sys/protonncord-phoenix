//! Moments in the PC's time zone, by the summer time that holds at each of
//! them, and moments as people write them.

use crate::header::Moment;
use windows_sys::Win32::{
    Foundation::SYSTEMTIME,
    System::Time::{SystemTimeToTzSpecificLocalTime, TzSpecificLocalTimeToSystemTime},
};

const DAY: u64 = 86_400_000;
const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];

fn to_system(moment: &Moment) -> SYSTEMTIME {
    SYSTEMTIME {
        wYear: moment.year as u16,
        wMonth: moment.month as u16,
        wDayOfWeek: moment.weekday as u16,
        wDay: moment.day as u16,
        wHour: moment.hour as u16,
        wMinute: moment.minute as u16,
        wSecond: moment.second as u16,
        wMilliseconds: moment.millisecond as u16,
    }
}

fn from_system(time: &SYSTEMTIME) -> Moment {
    Moment {
        year: i64::from(time.wYear),
        month: u32::from(time.wMonth),
        day: u32::from(time.wDay),
        hour: u32::from(time.wHour),
        minute: u32::from(time.wMinute),
        second: u32::from(time.wSecond),
        millisecond: u32::from(time.wMilliseconds),
        weekday: u32::from(time.wDayOfWeek),
    }
}

/// The milliseconds since 1970 of a moment read as UTC.
fn millis(moment: &Moment) -> Option<u64> {
    // Howard Hinnant's days-from-civil.
    let year = moment.year - i64::from(moment.month <= 2);
    let era = year.div_euclid(400);
    let of_era = year.rem_euclid(400);
    let month = (i64::from(moment.month) + 9) % 12;
    let of_year = (153 * month + 2) / 5 + i64::from(moment.day) - 1;
    let days = era * 146_097 + of_era * 365 + of_era / 4 - of_era / 100 + of_year - 719_468;
    let seconds = days * 86_400 + i64::from(moment.hour * 3600 + moment.minute * 60 + moment.second);
    u64::try_from(seconds * 1000 + i64::from(moment.millisecond)).ok()
}

/// `millis` since 1970 on the clock and calendar of this PC.
pub fn local(millis: u64) -> Moment {
    let utc = Moment::at(millis, 0);
    let mut local = to_system(&utc);
    // SAFETY: both are valid for the call; no time zone is the PC's own.
    let known = unsafe { SystemTimeToTzSpecificLocalTime(std::ptr::null(), &to_system(&utc), &mut local) } != 0;
    if known { from_system(&local) } else { utc }
}

/// When this PC's clock and calendar show `local`, in milliseconds since
/// 1970. `None` for a day there is not, such as 31 February.
pub fn from_local(local: &Moment) -> Option<u64> {
    let local = to_system(local);
    let mut utc = local;
    // SAFETY: both are valid for the call; no time zone is the PC's own.
    let known = unsafe { TzSpecificLocalTimeToSystemTime(std::ptr::null(), &local, &mut utc) } != 0;
    if known { millis(&from_system(&utc)) } else { None }
}

/// A moment for the user: `14:30` when it is today, else with its day,
/// `14:30, 23 Dec`, and its year when it is not this one.
pub fn when(millis: u64, now: u64) -> String {
    let (moment, today) = (local(millis), local(now));
    let clock = format!("{:02}:{:02}", moment.hour, moment.minute);
    if (moment.year, moment.month, moment.day) == (today.year, today.month, today.day) {
        return clock;
    }
    let month = MONTHS.get(moment.month.wrapping_sub(1) as usize).copied().unwrap_or_default();
    let year = if moment.year == today.year { String::new() } else { format!(" {}", moment.year) };
    format!("{clock}, {} {month}{year}", moment.day)
}

/// The hour and minute of `14:30`, `2:30pm` or `9am`, and the second of
/// `14:30:15`.
fn time_of_day(word: &str) -> Option<(u32, u32, u32)> {
    let (digits, half) = match (word.strip_suffix("am"), word.strip_suffix("pm")) {
        (Some(digits), _) => (digits, Some(0)),
        (_, Some(digits)) => (digits, Some(12)),
        _ => (word, None),
    };
    let mut parts = digits.split(':').map(|part| part.parse::<u32>().ok());
    let hour = parts.next()??;
    let minute = match parts.next() {
        Some(minute) => minute?,
        // Only `9am` says it is a time without its minutes.
        None => half.map(|_| 0)?,
    };
    let second = parts.next().unwrap_or(Some(0))?;
    let hour = match half {
        Some(half) if (1..=12).contains(&hour) => hour % 12 + half,
        Some(_) => return None,
        None => hour,
    };
    (parts.next().is_none() && hour < 24 && minute < 60 && second < 60).then_some((hour, minute, second))
}

/// The next moment after `now` that `text` means: a time of day, `14:30` or
/// `2:30pm`, and if it says so its day, `23 Dec`, `23 Dec 2027`,
/// `2027-12-23` or `tomorrow`, in any order. `None` for what is no time, and
/// for one that has passed.
pub fn next(text: &str, now: u64) -> Option<u64> {
    let text = text.to_lowercase().replace(" am", "am").replace(" pm", "pm");
    let (mut time, mut day, mut month, mut year, mut tomorrow) = (None, None, None, None, false);
    for word in text.split([' ', ',']).filter(|word| !word.is_empty()) {
        if let Some(found) = time_of_day(word) {
            time = Some(found);
        } else if let [Ok(of), Ok(months), Ok(days)] = word.split('-').map(str::parse::<u32>).collect::<Vec<_>>()[..] {
            (year, month, day) = (Some(of), Some(months), Some(days));
        } else if let Some(at) = MONTHS.iter().position(|month| word.starts_with(&month.to_lowercase())) {
            month = Some(at as u32 + 1);
        } else if let Ok(number) = ["st", "nd", "rd", "th"].iter().find_map(|end| word.strip_suffix(end)).unwrap_or(word).parse::<u32>() {
            if number > 31 { year = Some(number) } else { day = Some(number) }
        } else {
            match word {
                "tomorrow" => tomorrow = true,
                "today" | "at" | "on" => {}
                _ => return None,
            }
        }
    }
    let (hour, minute, second) = time?;
    let today = local(now);
    let at = Moment { hour, minute, second, millisecond: 0, ..today };
    let found = match (day, month) {
        (Some(day), Some(month)) if !tomorrow => {
            let in_year = |year| from_local(&Moment { year, month, day, ..at });
            match year {
                Some(year) => in_year(i64::from(year))?,
                None => in_year(today.year).filter(|&at| at > now).or_else(|| in_year(today.year + 1))?,
            }
        }
        (None, None) if year.is_none() => {
            // The day after, whatever the month: counted as if the clock were
            // UTC, so the day a clock changes is not an hour short.
            let next_day = || from_local(&Moment::at(millis(&at)? + DAY, 0));
            if tomorrow { next_day()? } else { from_local(&at).filter(|&at| at > now).or_else(next_day)? }
        }
        _ => return None,
    };
    (found > now).then_some(found)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 10:00 on 23 December 2026, wherever the tests run.
    fn now() -> u64 {
        from_local(&Moment { year: 2026, month: 12, day: 23, hour: 10, minute: 0, second: 0, millisecond: 0, weekday: 3 }).unwrap()
    }

    fn shown(text: &str) -> Option<String> {
        next(text, now()).map(|at| when(at, now()))
    }

    #[test]
    fn a_moment_is_the_same_there_and_back() {
        for month in 1..=12 {
            let moment = Moment { year: 2026, month, day: 15, hour: 14, minute: 30, second: 5, millisecond: 7, weekday: 0 };
            let back = local(from_local(&moment).unwrap());
            assert_eq!(Moment { weekday: 0, ..back }, moment);
        }
        let none = Moment { year: 2026, month: 2, day: 31, hour: 1, minute: 0, second: 0, millisecond: 0, weekday: 0 };
        assert_eq!(from_local(&none), None);
    }

    #[test]
    fn a_time_of_day_is_the_next_one() {
        assert_eq!(shown("14:30").as_deref(), Some("14:30"));
        assert_eq!(shown("2:30 PM").as_deref(), Some("14:30"));
        assert_eq!(shown("9am").as_deref(), Some("09:00, 24 Dec"));
        assert_eq!(shown("10:00").as_deref(), Some("10:00, 24 Dec"));
        assert_eq!(shown("tomorrow 14:30").as_deref(), Some("14:30, 24 Dec"));
        assert_eq!(next("10:00:30", now()), Some(now() + 30_000));
        assert_eq!(shown("12am").as_deref(), Some("00:00, 24 Dec"));
    }

    #[test]
    fn a_day_is_read_as_it_is_shown() {
        for text in ["14:30, 24 Dec", "09:05, 2 Jan 2027", "00:00, 31 Dec"] {
            assert_eq!(shown(text).as_deref(), Some(text));
        }
        assert_eq!(shown("2 January 14:30").as_deref(), Some("14:30, 2 Jan 2027"));
        assert_eq!(shown("2026-12-31 14:30").as_deref(), Some("14:30, 31 Dec"));
        assert_eq!(shown("on Dec 24th at 2pm").as_deref(), Some("14:00, 24 Dec"));
    }

    #[test]
    fn what_is_no_time_to_come_is_none() {
        for text in ["", "noon", "25:00", "14:60", "14", "13pm", "24 Dec", "14:30 24", "14:30, 22 Dec 2026", "14:30 31 Feb", "1:2:3:4"] {
            assert_eq!(shown(text), None, "{text}");
        }
    }
}
