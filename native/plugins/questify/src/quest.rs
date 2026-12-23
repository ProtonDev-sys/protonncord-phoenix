//! Reading Discord's `/quests/@me` answer.

use serde_json::Value;

/// How a quest's task is completed.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Kind {
    /// `video-progress` reports.
    Video,
    /// Heartbeats naming the game.
    Play { application: String },
    /// Heartbeats naming a call, for streams and activities.
    Stream,
    /// An achievement in an embedded activity, reported through the
    /// activity's own server after authorizing the app.
    Achievement { application: String },
}

impl Kind {
    pub(crate) fn label(&self) -> &'static str {
        match self {
            Self::Video => "Video",
            Self::Play { .. } => "Play",
            Self::Stream => "Stream",
            Self::Achievement { .. } => "Achievement",
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct Quest {
    pub(crate) id: String,
    pub(crate) name: String,
    pub(crate) reward: String,
    pub(crate) kind: Kind,
    /// The task type, which keys the progress map.
    pub(crate) task: String,
    /// Seconds needed.
    pub(crate) target: f64,
    pub(crate) progress: f64,
    pub(crate) enrolled_at: Option<i64>,
    pub(crate) completed: bool,
    /// The game or activity the quest is for, when it names one.
    pub(crate) application: Option<String>,
}

/// Task types in the order one is picked when a quest offers several:
/// the most reliable way to finish first.
const TASKS: [&str; 9] = [
    "WATCH_VIDEO",
    "WATCH_VIDEO_ON_MOBILE",
    "PLAY_ON_DESKTOP",
    "PLAY_ON_DESKTOP_V2",
    "PLAY_ON_XBOX",
    "PLAY_ON_PLAYSTATION",
    "PLAY_ACTIVITY",
    "ACHIEVEMENT_IN_ACTIVITY",
    "STREAM_ON_DESKTOP",
];

/// The quests that can still be completed: unexpired, unclaimed, and with a
/// task this plugin knows. Already completed ones are kept so the page can
/// remind you to claim them.
pub(crate) fn parse_list(value: &Value, now: i64) -> Vec<Quest> {
    let list = value
        .as_array()
        .or_else(|| value["quests"].as_array())
        .map(Vec::as_slice)
        .unwrap_or_default();
    list.iter().filter_map(|quest| parse(quest, now)).collect()
}

fn parse(value: &Value, now: i64) -> Option<Quest> {
    let id = value["id"].as_str()?.to_owned();
    let config = &value["config"];
    let status = &value["user_status"];
    if status["claimed_at"].is_string() {
        return None;
    }
    if config["expires_at"]
        .as_str()
        .and_then(parse_time)
        .is_some_and(|expires| expires <= now)
    {
        return None;
    }
    let tasks = config["task_config_v2"]["tasks"]
        .as_object()
        .or_else(|| config["task_config"]["tasks"].as_object())?;
    let (task, spec) = TASKS
        .iter()
        .find_map(|name| tasks.get(*name).map(|spec| (*name, spec)))?;
    let target = spec["target"].as_f64().filter(|target| *target > 0.0)?;
    let application = spec["applications"][0]["id"]
        .as_str()
        .or_else(|| config["application"]["id"].as_str())
        .map(str::to_owned);
    let kind = match task {
        "WATCH_VIDEO" | "WATCH_VIDEO_ON_MOBILE" => Kind::Video,
        "STREAM_ON_DESKTOP" | "PLAY_ACTIVITY" => Kind::Stream,
        "ACHIEVEMENT_IN_ACTIVITY" => Kind::Achievement {
            application: application.clone()?,
        },
        _ => Kind::Play {
            application: application.clone()?,
        },
    };
    let messages = &config["messages"];
    let name = messages["quest_name"]
        .as_str()
        .or_else(|| messages["game_title"].as_str())
        .or_else(|| config["application"]["name"].as_str())
        .unwrap_or("Quest")
        .trim()
        .to_owned();
    let reward = config["rewards_config"]["rewards"][0]["messages"]["name"]
        .as_str()
        .unwrap_or_default()
        .trim()
        .to_owned();
    let progress = status["progress"][task]["value"].as_f64().unwrap_or(0.0);
    Some(Quest {
        id,
        name,
        reward,
        kind,
        task: task.to_owned(),
        target,
        progress,
        enrolled_at: status["enrolled_at"].as_str().and_then(parse_time),
        completed: status["completed_at"].is_string(),
        application,
    })
}

/// Seconds since the Unix epoch for an RFC 3339 UTC time such as
/// `2026-12-02T14:19:01.123456+00:00` (fractions and offset ignored but `Z`
/// and `+00:00` are both UTC, as Discord sends).
pub(crate) fn parse_time(text: &str) -> Option<i64> {
    let bytes = text.as_bytes();
    let number = |range: std::ops::Range<usize>| -> Option<i64> {
        std::str::from_utf8(bytes.get(range)?).ok()?.parse().ok()
    };
    if bytes.get(4) != Some(&b'-') || bytes.get(10).is_none_or(|b| !matches!(b, b'T' | b' ')) {
        return None;
    }
    let (year, month, day) = (number(0..4)?, number(5..7)?, number(8..10)?);
    let (hour, minute, second) = (number(11..13)?, number(14..16)?, number(17..19)?);
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) || hour > 23 || minute > 59 || second > 60 {
        return None;
    }
    Some(days_from_civil(year, month, day) * 86_400 + hour * 3600 + minute * 60 + second)
}

/// Days since 1970-01-01 (Howard Hinnant's algorithm).
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let year_of_era = year - era * 400;
    let month_index = (month + 9) % 12;
    let day_of_year = (153 * month_index + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

pub(crate) fn now_unix() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.as_secs() as i64)
}

/// `3:12 / 15:00`, or `15:00` before it is begun; `2 / 5` for an
/// achievement, which counts and does not take a time.
pub(crate) fn format_progress(quest: &Quest) -> String {
    let clock = |seconds: f64| {
        let seconds = seconds.max(0.0) as u64;
        format!("{}:{:02}", seconds / 60, seconds % 60)
    };
    let count = |number: f64| (number.max(0.0) as u64).to_string();
    let show: &dyn Fn(f64) -> String = if matches!(quest.kind, Kind::Achievement { .. }) { &count } else { &clock };
    if quest.progress <= 0.0 {
        return show(quest.target);
    }
    format!("{} / {}", show(quest.progress.min(quest.target)), show(quest.target))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_times_as_utc_seconds() {
        assert_eq!(parse_time("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(parse_time("2026-12-02T14:19:01.123456+00:00"), Some(1_796_221_141));
        assert_eq!(parse_time("2000-02-29T12:00:00Z"), Some(951_825_600));
        assert_eq!(parse_time("not a time"), None);
    }

    #[test]
    fn keeps_completable_quests_and_picks_their_task() {
        let now = parse_time("2026-12-01T00:00:00Z").unwrap();
        let quest = |id: &str, tasks: Value, status: Value, expires: &str| {
            json!({
                "id": id,
                "config": {
                    "expires_at": expires,
                    "application": { "id": "900000000000000001", "name": "Game" },
                    "messages": { "quest_name": format!("Quest {id}") },
                    "rewards_config": { "rewards": [{ "messages": { "name": "700 Orbs" } }] },
                    "task_config_v2": { "tasks": tasks },
                },
                "user_status": status,
            })
        };
        let list = json!({ "quests": [
            quest("1", json!({ "WATCH_VIDEO": { "target": 900 } }),
                json!({ "enrolled_at": "2026-11-30T23:00:00Z", "progress": { "WATCH_VIDEO": { "value": 120.5 } } }),
                "2027-01-01T00:00:00Z"),
            quest("2", json!({ "PLAY_ON_DESKTOP": { "target": 900, "applications": [{ "id": "900000000000000002" }] } }),
                Value::Null, "2027-01-01T00:00:00Z"),
            quest("3", json!({ "PLAY_ACTIVITY": { "target": 600 } }), Value::Null, "2027-01-01T00:00:00Z"),
            quest("4", json!({ "WATCH_VIDEO": { "target": 60 } }), Value::Null, "2026-11-01T00:00:00Z"),
            quest("5", json!({ "WATCH_VIDEO": { "target": 60 } }),
                json!({ "claimed_at": "2026-11-30T00:00:00Z" }), "2027-01-01T00:00:00Z"),
            quest("6", json!({ "ACHIEVEMENT_IN_ACTIVITY": { "target": 1 } }), Value::Null, "2027-01-01T00:00:00Z"),
            quest("7", json!({ "ACHIEVEMENT_IN_GAME": { "target": 1 } }), Value::Null, "2027-01-01T00:00:00Z"),
        ]});
        let quests = parse_list(&list, now);
        let ids: Vec<_> = quests.iter().map(|quest| quest.id.as_str()).collect();
        assert_eq!(ids, ["1", "2", "3", "6"]);
        assert_eq!(quests[3].kind, Kind::Achievement { application: "900000000000000001".into() });
        assert_eq!(quests[0].kind, Kind::Video);
        assert_eq!(quests[0].progress, 120.5);
        assert_eq!(quests[0].reward, "700 Orbs");
        assert!(quests[0].enrolled_at.is_some());
        assert_eq!(quests[1].kind, Kind::Play { application: "900000000000000002".into() });
        assert_eq!(quests[2].kind, Kind::Stream);
        assert_eq!(format_progress(&quests[0]), "2:00 / 15:00");
        let mut quest = quests[0].clone();
        quest.progress = 0.0;
        assert_eq!(format_progress(&quest), "15:00");
        quest.kind = Kind::Achievement { application: "1".into() };
        (quest.progress, quest.target) = (2.0, 5.0);
        assert_eq!(format_progress(&quest), "2 / 5");
    }
}
