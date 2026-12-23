//! Times as people write them, `18:30`, `tomorrow 9:00` or `25 Dec`, on the
//! user's own clock.

use protonncord_plugin_kit::header::Moment;
use regex::Regex;
use std::sync::LazyLock;
use windows_sys::Win32::{
    Foundation::SYSTEMTIME,
    System::Time::{SystemTimeToTzSpecificLocalTime, TzSpecificLocalTimeToSystemTime},
};

const DAY: i64 = 86_400;
/// The latest year taken. Discord shows none much later.
const LAST_YEAR: i64 = 9999;

/// A time on the user's clock.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Local {
    /// Days since 1970 began.
    pub day: i64,
    /// Minutes since the day did.
    pub minute: i64,
}

/// A time that was written.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum When {
    At(Local),
    /// This many seconds from now.
    In(i64),
}

/// `18:30`, `6:30 pm` or `6pm`.
static CLOCK: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\b(\d{1,2}):(\d{2}) ?([ap]m)?\b|\b(\d{1,2}) ?([ap]m)\b").expect("the clock pattern is valid")
});
static AHEAD: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^in (\d{1,4}|an?) ?(m|h|d|w|mins?|minutes?|hours?|days?|weeks?)$").expect("the pattern is valid")
});

/// The minute of the day a written time stands for, if it is one.
pub fn minute(hour: &str, minute: &str, half: Option<&str>) -> Option<i64> {
    let (hour, minute): (i64, i64) = (hour.parse().ok()?, minute.parse().ok()?);
    if minute > 59 {
        return None;
    }
    let hour = match half.map(str::to_ascii_lowercase).as_deref() {
        None if hour < 24 => hour,
        Some("am") if (1..=12).contains(&hour) => hour % 12,
        Some("pm") if (1..=12).contains(&hour) => hour % 12 + 12,
        _ => return None,
    };
    Some(hour * 60 + minute)
}

/// The next time after `now` the clock shows `minute`.
pub fn next(minute: i64, now: Local) -> Local {
    let today = Local { day: now.day, minute };
    if today > now { today } else { Local { day: now.day + 1, minute } }
}

/// The time `text` says, at `now`. A day without a time is its noon, so it
/// is the same day nearly everywhere, and one without a year the next there
/// is.
pub fn read(text: &str, now: Local) -> Option<When> {
    let text = text.trim().to_lowercase();
    if text.is_empty() || text == "now" {
        return Some(When::In(0));
    }
    if let Some(found) = AHEAD.captures(&text) {
        let count = found[1].parse::<i64>().unwrap_or(1);
        let unit = match found[2].as_bytes()[0] {
            b'm' => 60,
            b'h' => 3600,
            b'd' => DAY,
            _ => 7 * DAY,
        };
        return Some(When::In(count * unit));
    }
    let (clock, day) = match CLOCK.captures(&text) {
        Some(found) => {
            let part = |at: usize| found.get(at).map(|part| part.as_str());
            let clock = match part(1) {
                Some(hour) => minute(hour, &found[2], part(3))?,
                None => minute(&found[4], "0", part(5))?,
            };
            (Some(clock), CLOCK.replace(&text, " ").into_owned())
        }
        None => (None, text),
    };
    let words: Vec<&str> =
        day.split(|letter: char| letter.is_whitespace() || letter == ',').filter(|word| !word.is_empty() && *word != "at").collect();
    let days = match (&words[..], clock) {
        ([], Some(minute)) => return Some(When::At(next(minute, now))),
        ([], None) => return None,
        (words, _) => days(words, now.day)?,
    };
    // The first of them still to come: "today 9:00" stays today.
    let to_come = |day: &&i64| clock.map_or(**day >= now.day, |minute| Local { day: **day, minute } > now);
    let day = *days.iter().find(to_come).or(days.last())?;
    Some(When::At(Local { day, minute: clock.unwrap_or(12 * 60) }))
}

const WEEKDAYS: [&str; 7] = ["sunday", "monday", "tuesday", "wednesday", "thursday", "friday", "saturday"];
const MONTHS: [&str; 12] =
    ["january", "february", "march", "april", "may", "june", "july", "august", "september", "october", "november", "december"];

/// The days `words` may mean, soonest first.
fn days(words: &[&str], today: i64) -> Option<Vec<i64>> {
    // A name, or its first letters.
    let named = |names: &[&str], word: &str| names.iter().position(|name| word.len() >= 3 && name.starts_with(word.trim_end_matches('.')));
    if let [word] = words {
        match *word {
            "today" => return Some(vec![today]),
            "tomorrow" => return Some(vec![today + 1]),
            _ => {}
        }
        if let Some(weekday) = named(&WEEKDAYS, word) {
            // 1970 began on a Thursday.
            let ahead = (weekday as i64 - (today + 4)).rem_euclid(7);
            return Some(vec![today + ahead, today + ahead + 7]);
        }
        let parts: Vec<i64> = word.split('-').map(|part| part.parse().ok()).collect::<Option<_>>()?;
        let [year, month, day] = parts[..] else { return None };
        return Some(vec![number_of(year, month, day)?]);
    }
    let (mut year, mut month, mut day) = (None, None, None);
    for word in words {
        let number = ["st", "nd", "rd", "th"].iter().find_map(|end| word.strip_suffix(end)).unwrap_or(word).parse::<i64>();
        let place = match (number, named(&MONTHS, word)) {
            (_, Some(at)) => {
                if month.replace(at as i64 + 1).is_some() {
                    return None;
                }
                continue;
            }
            (Ok(number), None) if number > 31 => (&mut year, number),
            (Ok(number), None) => (&mut day, number),
            _ => return None,
        };
        if place.0.replace(place.1).is_some() {
            return None;
        }
    }
    let (month, day) = (month?, day?);
    match year {
        Some(year) => Some(vec![number_of(year, month, day)?]),
        None => {
            let this = parts_of(Local { day: today, minute: 0 }).year;
            let days: Vec<i64> = (this..=this + 4).filter_map(|year| number_of(year, month, day)).take(2).collect();
            (!days.is_empty()).then_some(days)
        }
    }
}

/// The days from 1970 to a date, if there is one such.
fn number_of(year: i64, month: i64, day: i64) -> Option<i64> {
    if !(1970..=LAST_YEAR).contains(&year) || !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    // Years counted from March, so a leap day is the last of one.
    let years = if month > 2 { year } else { year - 1 };
    let (era, in_era) = (years.div_euclid(400), years.rem_euclid(400));
    let in_year = (153 * ((month + 9) % 12) + 2) / 5 + day - 1;
    let number = era * 146_097 + in_era * 365 + in_era / 4 - in_era / 100 + in_year - 719_468;
    // The 30th of February is a day of March.
    let date = parts_of(Local { day: number, minute: 0 });
    ((i64::from(date.month), i64::from(date.day)) == (month, day)).then_some(number)
}

fn parts_of(local: Local) -> Moment {
    Moment::at(u64::try_from((local.day * DAY + local.minute * 60) * 1000).unwrap_or(0), 0)
}

/// `local` written out.
pub fn written(local: Local) -> String {
    let at = parts_of(local);
    let day = &WEEKDAYS[at.weekday as usize % 7][..3];
    let month = &MONTHS[(at.month as usize).clamp(1, 12) - 1][..3];
    let capital = |name: &str| format!("{}{}", name[..1].to_uppercase(), &name[1..]);
    format!("{} {} {} {}, {:02}:{:02}", capital(day), at.day, capital(month), at.year, at.hour, at.minute)
}

fn system(moment: &Moment) -> SYSTEMTIME {
    SYSTEMTIME {
        wYear: moment.year as u16,
        wMonth: moment.month as u16,
        wDayOfWeek: moment.weekday as u16,
        wDay: moment.day as u16,
        wHour: moment.hour as u16,
        wMinute: moment.minute as u16,
        wSecond: moment.second as u16,
        wMilliseconds: 0,
    }
}

fn local(time: &SYSTEMTIME) -> Option<Local> {
    let day = number_of(time.wYear.into(), time.wMonth.into(), time.wDay.into())?;
    Some(Local { day, minute: i64::from(time.wHour) * 60 + i64::from(time.wMinute) })
}

/// The Unix time at which the user's clock shows `at`.
pub fn unix(at: Local) -> Option<i64> {
    let from = system(&parts_of(at));
    // SAFETY: SYSTEMTIME is plain data and every pointer is live; a null
    // zone is the user's own.
    let mut utc: SYSTEMTIME = unsafe { std::mem::zeroed() };
    if unsafe { TzSpecificLocalTimeToSystemTime(std::ptr::null(), &from, &mut utc) } == 0 {
        return None;
    }
    let utc = local(&utc)?;
    Some(utc.day * DAY + utc.minute * 60)
}

/// What the user's clock shows at `unix`.
pub fn on_the_clock(unix: i64) -> Option<Local> {
    let from = system(&Moment::at(u64::try_from(unix).ok()? * 1000, 0));
    // SAFETY: as above.
    let mut shown: SYSTEMTIME = unsafe { std::mem::zeroed() };
    if unsafe { SystemTimeToTzSpecificLocalTime(std::ptr::null(), &from, &mut shown) } == 0 {
        return None;
    }
    local(&shown)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 2026-12-23 18:30, a Wednesday.
    const NOW: Local = Local { day: 20_810, minute: 18 * 60 + 30 };

    fn says(text: &str) -> Option<String> {
        match read(text, NOW)? {
            When::At(local) => Some(written(local)),
            When::In(seconds) => Some(format!("in {seconds}")),
        }
    }

    #[test]
    fn times_are_read_as_people_write_them() {
        assert_eq!(written(NOW), "Wed 23 Dec 2026, 18:30");
        for (text, time) in [
            ("", "in 0"),
            (" Now ", "in 0"),
            ("in 20 minutes", "in 1200"),
            ("in 2h", "in 7200"),
            ("in an hour", "in 3600"),
            ("in 3 days", "in 259200"),
            ("19:05", "Wed 23 Dec 2026, 19:05"),
            // Passed, or this minute: tomorrow's.
            ("18:30", "Thu 24 Dec 2026, 18:30"),
            ("9:00", "Thu 24 Dec 2026, 09:00"),
            ("7 pm", "Wed 23 Dec 2026, 19:00"),
            ("12:15 AM", "Thu 24 Dec 2026, 00:15"),
            ("today 9:00", "Wed 23 Dec 2026, 09:00"),
            ("tomorrow", "Thu 24 Dec 2026, 12:00"),
            ("tomorrow at 9am", "Thu 24 Dec 2026, 09:00"),
            ("20:00 tomorrow", "Thu 24 Dec 2026, 20:00"),
            ("friday 18:00", "Fri 25 Dec 2026, 18:00"),
            ("wed 19:00", "Wed 23 Dec 2026, 19:00"),
            ("Wednesday 18:00", "Wed 30 Dec 2026, 18:00"),
            ("25 Dec", "Fri 25 Dec 2026, 12:00"),
            ("23 dec", "Wed 23 Dec 2026, 12:00"),
            ("December 25th, 18:30", "Fri 25 Dec 2026, 18:30"),
            ("1 jan 0:00", "Fri 1 Jan 2027, 00:00"),
            ("29 feb", "Tue 29 Feb 2028, 12:00"),
            ("4 July 2030 6:30 pm", "Thu 4 Jul 2030, 18:30"),
            ("2027-02-03 04:05", "Wed 3 Feb 2027, 04:05"),
        ] {
            assert_eq!(says(text).as_deref(), Some(time), "{text:?}");
        }
        for text in ["soon", "25:00", "9", "18:75", "30 feb", "2026-13-01", "25", "dec", "25 dec dec", "tomorrow today", "13 pm", "de 25"] {
            assert_eq!(says(text), None, "{text:?}");
        }
    }

    #[test]
    fn the_clock_is_the_users() {
        for unix_time in [1_800_000_000, 1_815_000_000] {
            let shown = on_the_clock(unix_time).unwrap();
            assert_eq!(unix(shown), Some(unix_time));
        }
    }
}
