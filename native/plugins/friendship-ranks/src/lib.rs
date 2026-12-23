//! FriendshipRanks: Equicord's plugin of the same name for Phoenix. A
//! friend's profile shows the rank of the friendship, by how long it has
//! lasted, under the bio (Equicord shows it as a badge).
//!
//! When a friendship began comes from the account's relationships
//! (`protoncord.events`' `lookup`, its `since`).

use protoncord_phoenix_api::{Host, LogLevel, NAMED_USER, Plugin, Status, export_plugin};
use protonncord_plugin_kit::serde_json::{self, Value};
use std::{
    sync::atomic::{AtomicBool, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

const NAME: &str = "FriendshipRanks";
const DESCRIPTION: &str = "Shows how long you have been friends on friends' profiles.";

/// A rank: its title, and the days a friendship must have lasted, more
/// than, to reach it. Equicord's ranks.
const RANKS: &[(&str, f64)] = &[
    ("Sprout", 0.0),
    ("Blooming", 30.0),
    ("Burning", 90.0),
    ("Fighter", 182.5),
    ("Star", 365.0),
    ("Royal", 730.0),
    ("Besties", 1826.25),
];

/// The rank of a friendship that has lasted `days` whole days.
fn rank(days: i64) -> Option<&'static str> {
    let days = days as f64;
    RANKS.iter().rev().find(|&&(_, needs)| days > needs).map(|&(title, _)| title)
}

/// `days` as people say it: `12 days`, `5 months`, `2 years and 1 month`.
fn length(days: i64) -> String {
    let count = |number: i64, what: &str| format!("{number} {what}{}", if number == 1 { "" } else { "s" });
    let (years, months) = (days / 365, (days % 365 / 30).min(11));
    match (years, months) {
        (0, 0) => count(days, "day"),
        (0, months) => count(months, "month"),
        (years, 0) => count(years, "year"),
        (years, months) => format!("{} and {}", count(years, "year"), count(months, "month")),
    }
}

/// Days since 1970-01-01 of a date.
fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    // Howard Hinnant's algorithm.
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let yoe = year - era * 400;
    let month = i64::from(month);
    let doy = (153 * (if month > 2 { month - 3 } else { month + 9 }) + 2) / 5 + i64::from(day) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Seconds since 1970 of an ISO 8601 time as Discord writes them:
/// `2020-01-02T03:04:05.678000+00:00`.
fn seconds(iso: &str) -> Option<i64> {
    let number = |text: &str| text.parse::<i64>().ok();
    let (date, rest) = iso.split_once('T')?;
    let mut parts = date.splitn(3, '-');
    let (year, month, day) = (number(parts.next()?)?, number(parts.next()?)?, number(parts.next()?)?);
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) || rest.len() < 8 {
        return None;
    }
    let (hours, minutes, secs) = (number(rest.get(0..2)?)?, number(rest.get(3..5)?)?, number(rest.get(6..8)?)?);
    // The zone: `Z`, or `+hh:mm` / `-hh:mm` at the end.
    let zone = rest.get(rest.len().saturating_sub(6)..).unwrap_or_default();
    let offset = match zone.as_bytes().first() {
        Some(sign @ (b'+' | b'-')) if zone.as_bytes().get(3) == Some(&b':') => {
            let minutes = number(zone.get(1..3)?)? * 60 + number(zone.get(4..6)?)?;
            if *sign == b'-' { -minutes } else { minutes }
        }
        _ => 0,
    };
    let days = days_from_civil(year, month as u32, day as u32);
    Some(days * 86_400 + hours * 3600 + minutes * 60 + secs - offset * 60)
}

/// What the host knows of the account's relationship with `user`: whether
/// they are friends, and since when, in seconds since 1970.
fn friendship(host: Host, user: u64) -> Option<Option<i64>> {
    let named: Value = serde_json::from_str(&host.events().ok()?.lookup(NAMED_USER, user).ok()?).ok()?;
    (named["relationship"].as_i64() == Some(1)).then(|| named["since"].as_str().and_then(seconds))
}

fn now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |since| since.as_secs() as i64)
}

/// The line under a friend's bio.
fn profile_line(since: i64, now: i64) -> Option<String> {
    let days = (now - since).div_euclid(86_400);
    Some(format!("**{}**: friends for {}", rank(days)?, length(days)))
}

struct FriendshipRanks {
    host: Host,
}

impl Plugin for FriendshipRanks {
    fn new(host: Host) -> Result<Self, Status> {
        Ok(Self { host })
    }

    fn start(&mut self) -> Result<(), Status> {
        let settings = self.host.settings()?;
        settings.publish_page(NAME, DESCRIPTION)?;
        let host = self.host;
        // Asking for the interface now has the host read the account's
        // friends now, rather than when the first profile comes.
        host.events()?;
        let ranked = AtomicBool::new(false);
        host.profiles()?.set(move |profile| {
            let line = profile_line(friendship(host, profile.user)??, now())?;
            if !ranked.swap(true, Ordering::Relaxed) {
                host.log(LogLevel::INFO, &format!("ranked a friendship \"{line}\""));
            }
            Some(serde_json::json!({ "lines": [line] }).to_string())
        })?;
        Ok(())
    }
}

export_plugin! {
    type: FriendshipRanks,
    id: "protonncord.friendship-ranks",
    name: "FriendshipRanks",
    version: "0.1.0",
    capabilities: ["events", "profiles", "settings"]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranks_need_more_than_their_days() {
        assert_eq!(rank(0), None);
        assert_eq!(rank(1), Some("Sprout"));
        assert_eq!(rank(30), Some("Sprout"));
        assert_eq!(rank(31), Some("Blooming"));
        assert_eq!(rank(182), Some("Burning"));
        assert_eq!(rank(183), Some("Fighter"));
        assert_eq!(rank(366), Some("Star"));
        assert_eq!(rank(1827), Some("Besties"));
        assert_eq!(rank(-5), None);
    }

    #[test]
    fn reads_discords_times() {
        assert_eq!(seconds("1970-01-01T00:00:00+00:00"), Some(0));
        assert_eq!(seconds("2020-01-02T03:04:05.678000+00:00"), Some(1_577_934_245));
        assert_eq!(seconds("2020-01-02T03:04:05Z"), Some(1_577_934_245));
        assert_eq!(seconds("2020-01-02T05:04:05+02:00"), Some(1_577_934_245));
        assert_eq!(seconds("2020-01-01T22:04:05-05:00"), Some(1_577_934_245));
        assert_eq!(seconds("yesterday"), None);
        assert_eq!(seconds("2020-13-01T00:00:00Z"), None);
    }

    #[test]
    fn a_profile_line_names_the_rank() {
        let day = 86_400;
        assert_eq!(profile_line(0, 400 * day).as_deref(), Some("**Star**: friends for 1 year and 1 month"));
        assert_eq!(profile_line(0, day / 2), None);
    }

    #[test]
    fn a_length_is_said_as_people_do() {
        let said = [(1, "1 day"), (29, "29 days"), (31, "1 month"), (91, "3 months"), (183, "6 months"), (364, "11 months")];
        for (days, length_said) in said.into_iter().chain([(366, "1 year"), (731, "2 years"), (800, "2 years and 2 months")]) {
            assert_eq!(length(days), length_said, "{days} days");
        }
    }
}
