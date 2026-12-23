//! The time zones a person can be given, by country, and by region where a
//! country has several people ask about.
//!
//! A plugin cannot read the ones Windows knows, so they are here, as the
//! time zone database had them in 2026: the hours from UTC and the rule
//! clocks change by. Older messages are read by the rules of now.

use protonncord_plugin_kit::header::{Moment, civil_from_days};

/// When clocks go forward and back: a month, the weekday (0 for Sunday),
/// the first day of the month it may be, and the minute of that day.
struct Summer {
    /// Whether the minutes are UTC's, or else the zone's own without the
    /// hour added.
    utc: bool,
    on: (u32, i64, i64, i64),
    off: (u32, i64, i64, i64),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Clocks {
    Never,
    Europe,
    America,
    Australia,
    NewZealand,
    Chile,
    Egypt,
    Israel,
    Lebanon,
}

use Clocks::{America, Australia, Chile, Egypt, Europe, Israel, Lebanon, Never, NewZealand};

impl Clocks {
    fn summer(self) -> Option<Summer> {
        let (utc, on, off) = match self {
            Never => return None,
            Europe => (true, (3, 0, 25, 60), (10, 0, 25, 60)),
            America => (false, (3, 0, 8, 120), (11, 0, 1, 60)),
            Australia => (false, (10, 0, 1, 120), (4, 0, 1, 120)),
            NewZealand => (false, (9, 0, 24, 120), (4, 0, 1, 120)),
            Chile => (false, (9, 0, 2, 0), (4, 0, 2, -60)),
            Egypt => (false, (4, 5, 24, 0), (10, 4, 25, 1380)),
            Israel => (false, (3, 5, 23, 120), (10, 0, 25, 60)),
            Lebanon => (false, (3, 0, 25, 0), (10, 0, 25, -60)),
        };
        Some(Summer { utc, on, off })
    }
}

/// Names, minutes from UTC and rules. People are kept by the name, so none
/// may be renamed, or have a comma, semicolon or equals sign.
const ZONES: &[(&str, i32, Clocks)] = &[
    ("Afghanistan", 270, Never),
    ("Albania", 60, Europe),
    ("Algeria", 60, Never),
    ("Angola", 60, Never),
    ("Argentina", -180, Never),
    ("Armenia", 240, Never),
    ("Australia: Adelaide", 570, Australia),
    ("Australia: Brisbane", 600, Never),
    ("Australia: Darwin", 570, Never),
    ("Australia: Perth", 480, Never),
    ("Australia: Sydney and Melbourne", 600, Australia),
    ("Austria", 60, Europe),
    ("Azerbaijan", 240, Never),
    ("Bahamas", -300, America),
    ("Bahrain", 180, Never),
    ("Bangladesh", 360, Never),
    ("Belarus", 180, Never),
    ("Belgium", 60, Europe),
    ("Bolivia", -240, Never),
    ("Bosnia and Herzegovina", 60, Europe),
    ("Botswana", 120, Never),
    ("Brazil: Manaus", -240, Never),
    ("Brazil: São Paulo and Rio", -180, Never),
    ("Bulgaria", 120, Europe),
    ("Cambodia", 420, Never),
    ("Cameroon", 60, Never),
    ("Canada: Alberta", -360, Never),
    ("Canada: British Columbia", -420, Never),
    ("Canada: Manitoba", -300, Never),
    ("Canada: Newfoundland", -210, America),
    ("Canada: Nova Scotia", -240, America),
    ("Canada: Ontario and Quebec", -300, America),
    ("Canada: Saskatchewan", -360, Never),
    ("Chile", -240, Chile),
    ("China", 480, Never),
    ("Colombia", -300, Never),
    ("Costa Rica", -360, Never),
    ("Croatia", 60, Europe),
    ("Cyprus", 120, Europe),
    ("Czechia", 60, Europe),
    ("Denmark", 60, Europe),
    ("Dominican Republic", -240, Never),
    ("Ecuador", -300, Never),
    ("Egypt", 120, Egypt),
    ("El Salvador", -360, Never),
    ("Estonia", 120, Europe),
    ("Ethiopia", 180, Never),
    ("Fiji", 720, Never),
    ("Finland", 120, Europe),
    ("France", 60, Europe),
    ("Georgia", 240, Never),
    ("Germany", 60, Europe),
    ("Ghana", 0, Never),
    ("Greece", 120, Europe),
    ("Greenland", -120, Europe),
    ("Guatemala", -360, Never),
    ("Honduras", -360, Never),
    ("Hong Kong", 480, Never),
    ("Hungary", 60, Europe),
    ("Iceland", 0, Never),
    ("India", 330, Never),
    ("Indonesia: Bali", 480, Never),
    ("Indonesia: Jakarta", 420, Never),
    ("Iran", 210, Never),
    ("Iraq", 180, Never),
    ("Ireland", 0, Europe),
    ("Israel", 120, Israel),
    ("Italy", 60, Europe),
    ("Ivory Coast", 0, Never),
    ("Jamaica", -300, Never),
    ("Japan", 540, Never),
    ("Jordan", 180, Never),
    ("Kazakhstan", 300, Never),
    ("Kenya", 180, Never),
    ("Kosovo", 60, Europe),
    ("Kuwait", 180, Never),
    ("Kyrgyzstan", 360, Never),
    ("Laos", 420, Never),
    ("Latvia", 120, Europe),
    ("Lebanon", 120, Lebanon),
    ("Libya", 120, Never),
    ("Lithuania", 120, Europe),
    ("Luxembourg", 60, Europe),
    ("Malaysia", 480, Never),
    ("Maldives", 300, Never),
    ("Malta", 60, Europe),
    ("Mauritius", 240, Never),
    ("Mexico: Cancún", -300, Never),
    ("Mexico: Mexico City", -360, Never),
    ("Mexico: Tijuana", -480, America),
    ("Moldova", 120, Europe),
    ("Mongolia", 480, Never),
    ("Montenegro", 60, Europe),
    ("Morocco", 0, Never),
    ("Myanmar", 390, Never),
    ("Namibia", 120, Never),
    ("Nepal", 345, Never),
    ("Netherlands", 60, Europe),
    ("New Zealand", 720, NewZealand),
    ("Nicaragua", -360, Never),
    ("Nigeria", 60, Never),
    ("North Macedonia", 60, Europe),
    ("Norway", 60, Europe),
    ("Oman", 240, Never),
    ("Pakistan", 300, Never),
    ("Panama", -300, Never),
    ("Paraguay", -180, Never),
    ("Peru", -300, Never),
    ("Philippines", 480, Never),
    ("Poland", 60, Europe),
    ("Portugal", 0, Europe),
    ("Puerto Rico", -240, Never),
    ("Qatar", 180, Never),
    ("Romania", 120, Europe),
    ("Russia: Kaliningrad", 120, Never),
    ("Russia: Krasnoyarsk", 420, Never),
    ("Russia: Moscow", 180, Never),
    ("Russia: Novosibirsk", 420, Never),
    ("Russia: Samara", 240, Never),
    ("Russia: Vladivostok", 600, Never),
    ("Russia: Yekaterinburg", 300, Never),
    ("Saudi Arabia", 180, Never),
    ("Senegal", 0, Never),
    ("Serbia", 60, Europe),
    ("Singapore", 480, Never),
    ("Slovakia", 60, Europe),
    ("Slovenia", 60, Europe),
    ("Somalia", 180, Never),
    ("South Africa", 120, Never),
    ("South Korea", 540, Never),
    ("Spain", 60, Europe),
    ("Spain: Canary Islands", 0, Europe),
    ("Sri Lanka", 330, Never),
    ("Sudan", 120, Never),
    ("Sweden", 60, Europe),
    ("Switzerland", 60, Europe),
    ("Syria", 180, Never),
    ("Taiwan", 480, Never),
    ("Tajikistan", 300, Never),
    ("Tanzania", 180, Never),
    ("Thailand", 420, Never),
    ("Trinidad and Tobago", -240, Never),
    ("Tunisia", 60, Never),
    ("Turkey", 180, Never),
    ("Turkmenistan", 300, Never),
    ("Uganda", 180, Never),
    ("Ukraine", 120, Europe),
    ("United Arab Emirates", 240, Never),
    ("United Kingdom", 0, Europe),
    ("Uruguay", -180, Never),
    ("US: Alaska", -540, America),
    ("US: Arizona", -420, Never),
    ("US: Central (Chicago)", -360, America),
    ("US: Eastern (New York)", -300, America),
    ("US: Hawaii", -600, Never),
    ("US: Mountain (Denver)", -420, America),
    ("US: Pacific (Los Angeles)", -480, America),
    ("UTC", 0, Never),
    ("Uzbekistan", 300, Never),
    ("Venezuela", -240, Never),
    ("Vietnam", 420, Never),
    ("Yemen", 180, Never),
    ("Zambia", 120, Never),
    ("Zimbabwe", 120, Never),
];

/// Days from 1970-01-01 to a date.
fn days_to(year: i64, month: u32, day: i64) -> i64 {
    // Howard Hinnant's algorithm.
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let of_era = year.rem_euclid(400);
    let of_year = (153 * i64::from((month + 9) % 12) + 2) / 5 + day - 1;
    era * 146_097 + of_era * 365 + of_era / 4 - of_era / 100 + of_year - 719_468
}

/// The minutes from UTC at `millis` where the clocks are `standard` minutes
/// from it without the hour some countries add.
fn at(standard: i32, clocks: Clocks, millis: u64) -> i32 {
    let Some(summer) = clocks.summer() else { return standard };
    let utc = millis as i64 / 60_000;
    let local = utc + i64::from(standard);
    let (year, ..) = civil_from_days(local.div_euclid(1440));
    let change = |(month, weekday, from, minute): (u32, i64, i64, i64)| {
        let first = days_to(year, month, from);
        // 1970 began on a Thursday.
        (first + (weekday - (first + 4)).rem_euclid(7)) * 1440 + minute
    };
    let now = if summer.utc { utc } else { local };
    let (on, off) = (change(summer.on), change(summer.off));
    let added = if on < off { (on..off).contains(&now) } else { now >= on || now < off };
    standard + if added { 60 } else { 0 }
}

/// An offset from UTC, `UTC+5:30`, `+05:30`, `-8` or `UTC`, in minutes: how
/// an earlier version had zones typed.
fn typed(text: &str) -> Option<i32> {
    let text = text.strip_prefix("UTC").or_else(|| text.strip_prefix("GMT")).unwrap_or(text).trim();
    let (sign, rest) = match text.chars().next() {
        None => return Some(0),
        Some('+') => (1, &text[1..]),
        Some('-') => (-1, &text[1..]),
        Some(_) => return None,
    };
    let (hours, minutes) = rest.split_once(':').unwrap_or((rest, "0"));
    let (hours, minutes): (u8, u8) = (hours.trim().parse().ok()?, minutes.trim().parse().ok()?);
    (hours <= 14 && minutes < 60).then_some(sign * (i32::from(hours) * 60 + i32::from(minutes)))
}

/// The date and time `millis` was in `zone`.
pub fn there(zone: &str, millis: u64) -> Option<Moment> {
    let offset = match ZONES.iter().find(|(name, ..)| *name == zone) {
        Some(&(_, standard, clocks)) => at(standard, clocks, millis),
        None => typed(zone)?,
    };
    Some(Moment::at(millis, offset))
}

/// What the dropdown for somebody in `zone` lists, and which of it they
/// have. An offset typed in an earlier version comes last while they have it.
pub fn listed(zone: &str) -> (Vec<String>, usize) {
    let mut names: Vec<String> = std::iter::once("Not set").chain(ZONES.iter().map(|(name, ..)| *name)).map(str::to_owned).collect();
    let chosen = match names.iter().skip(1).position(|name| name == zone) {
        Some(at) => at + 1,
        None if typed(zone).is_some() && !zone.is_empty() => {
            names.push(zone.chars().take(60).collect());
            names.len() - 1
        }
        None => 0,
    };
    (names, chosen)
}

/// The zone that is `chosen` in the dropdown, or nothing for none. `None`
/// for an offset they have already.
pub fn picked(chosen: u8) -> Option<String> {
    match usize::from(chosen) {
        0 => Some(String::new()),
        at => ZONES.get(at - 1).map(|(name, ..)| (*name).to_owned()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use protoncord_phoenix_api::MAX_CHOICES;

    /// Minutes past midnight in `zone` at `utc`, seconds since 1970.
    fn clock(zone: &str, utc: u64) -> u32 {
        let there = there(zone, utc * 1000).unwrap();
        there.hour * 60 + there.minute
    }

    #[test]
    fn clocks_change_when_they_do() {
        // 2026-03-29 and 2026-10-25, 01:00 UTC.
        assert_eq!((clock("Germany", 1_774_745_999), clock("Germany", 1_774_746_000)), (119, 180));
        assert_eq!((clock("United Kingdom", 1_792_889_999), clock("United Kingdom", 1_792_890_000)), (119, 60));
        // 2026-03-08 and 2026-11-01, 2:00 in New York.
        assert_eq!((clock("US: Eastern (New York)", 1_772_953_199), clock("US: Eastern (New York)", 1_772_953_200)), (119, 180));
        assert_eq!((clock("US: Eastern (New York)", 1_793_512_799), clock("US: Eastern (New York)", 1_793_512_800)), (119, 60));
        // Summer is at new year in the south: 2027-01-01 and 2026-07-01, 00:00 UTC.
        assert_eq!((clock("New Zealand", 1_798_761_600), clock("New Zealand", 1_782_864_000)), (780, 720));
        assert_eq!((clock("Chile", 1_798_761_600), clock("Chile", 1_782_864_000)), (1260, 1200));
        assert_eq!((clock("Japan", 1_798_761_600), clock("India", 1_782_864_000)), (540, 330));
    }

    #[test]
    fn offsets_typed_before_are_read() {
        assert_eq!(typed("UTC+5:30"), Some(330));
        assert_eq!(typed("-08:00"), Some(-480));
        assert_eq!((typed("GMT"), typed("+3"), typed("+25"), typed("soon")), (Some(0), Some(180), None, None));
        let (names, chosen) = listed("UTC+5:30");
        assert_eq!((names[chosen].as_str(), picked(chosen as u8)), ("UTC+5:30", None));
    }

    #[test]
    fn the_dropdown_picks_what_it_says() {
        let (names, chosen) = listed("Japan");
        assert_eq!(picked(chosen as u8).as_deref(), Some("Japan"));
        assert_eq!((names[0].as_str(), picked(0).as_deref(), listed("").1), ("Not set", Some(""), 0));
        // One more may be added for an offset typed before.
        assert!(names.len() < MAX_CHOICES && names.len() < usize::from(u8::MAX));
        assert!(ZONES.iter().all(|(name, ..)| name.len() <= 60 && !name.contains([',', ';', '='])));
    }
}
