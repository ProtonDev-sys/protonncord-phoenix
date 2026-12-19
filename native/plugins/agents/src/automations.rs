//! Automations: standing rules an agent sets up when it is asked for
//! something to happen from now on, such as "react to every message Ann
//! sends with 🔥". The plugin keeps them and runs them on each new message:
//! a reaction or a fixed reply without asking the agent again, or the agent
//! itself, for a rule that needs judgment.

use serde_json::{Value, json};

/// The most automations kept.
pub const MOST: usize = 20;
/// What an agent writes one between, and what it stops one with.
pub const TAG: (&str, &str) = ("<automation>", "</automation>");
pub const STOP_TAG: (&str, &str) = ("<stop-automation>", "</stop-automation>");
const NAME_CHARS: usize = 80;
const TEXT_CHARS: usize = 2000;
const MOST_IDS: usize = 20;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    /// Reacts with an emoji: a standard one, or a server's as `name:id`.
    React(String),
    /// Replies with this text, as the user.
    Reply(String),
    /// Asks the agent that made it, with this instruction, about the message.
    Ask(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Automation {
    pub id: u32,
    pub name: String,
    pub on: bool,
    /// The keyword whose agent made it, and answers an [`Action::Ask`].
    pub keyword: String,
    /// The authors and conversations it is for: empty for any, but never
    /// both empty.
    pub from: Vec<u64>,
    pub channels: Vec<u64>,
    /// Text a message must contain, lowercase; empty for any.
    pub says: String,
    pub action: Action,
    /// When it ends, in Unix milliseconds; 0 for never.
    pub until: u64,
    /// How many more times it runs; `None` for no limit.
    pub left: Option<u32>,
}

/// A new message, as an automation is matched against it.
pub struct Message<'a> {
    pub channel: u64,
    pub author: u64,
    pub text: &'a str,
}

impl Automation {
    /// Whether it runs for `message` at `now_ms`, for the account `me`. A
    /// reply or a question is never run for the account's own messages,
    /// which its own answers are.
    pub fn matches(&self, message: &Message<'_>, me: u64, now_ms: u64) -> bool {
        self.on
            && (self.until == 0 || now_ms < self.until)
            && self.left != Some(0)
            && (self.from.is_empty() || self.from.contains(&message.author))
            && (self.channels.is_empty() || self.channels.contains(&message.channel))
            && (message.author != me || (matches!(self.action, Action::React(_)) && self.from.contains(&me)))
            && (self.says.is_empty() || message.text.to_lowercase().contains(&self.says))
    }

    fn json(&self) -> Value {
        let (kind, text) = match &self.action {
            Action::React(emoji) => ("react", emoji),
            Action::Reply(text) => ("reply", text),
            Action::Ask(text) => ("ask", text),
        };
        json!({
            "id": self.id, "name": self.name, "on": self.on, "keyword": self.keyword,
            "from": self.from.iter().map(u64::to_string).collect::<Vec<_>>(),
            "in": self.channels.iter().map(u64::to_string).collect::<Vec<_>>(),
            "says": self.says, kind: text, "until": self.until, "left": self.left,
        })
    }

    /// One as an agent wrote it, or as it was kept.
    fn from_json(value: &Value, keyword: &str, id: u32, now_ms: u64) -> Result<Self, String> {
        let ids = |key: &str| -> Vec<u64> {
            let list = match &value[key] {
                Value::Array(list) => list.clone(),
                Value::Null => Vec::new(),
                one => vec![one.clone()],
            };
            list.iter().filter_map(id_of).take(MOST_IDS).collect()
        };
        let (from, channels) = (ids("from"), ids("in"));
        if from.is_empty() && channels.is_empty() {
            return Err("it says neither whose messages nor which conversation it is for".into());
        }
        let text = |key: &str| value[key].as_str().map(str::trim).filter(|text| !text.is_empty());
        let action = match (text("react"), text("reply"), text("ask")) {
            (Some(emoji), None, None) if emoji.chars().count() <= 64 && !emoji.contains(char::is_whitespace) => {
                Action::React(emoji.trim_matches(':').to_owned())
            }
            (None, Some(reply), None) => Action::Reply(clipped(reply, TEXT_CHARS)),
            (None, None, Some(ask)) => Action::Ask(clipped(ask, TEXT_CHARS)),
            _ => return Err("it needs one of react (an emoji), reply or ask".into()),
        };
        let until = match &value["until"] {
            Value::Number(ms) => ms.as_u64().unwrap_or(0),
            Value::String(time) if !time.trim().is_empty() => utc_ms(time).ok_or_else(|| format!("its end, {time:?}, is not a time"))?,
            _ => 0,
        };
        if until != 0 && until <= now_ms {
            return Err("its end has passed".into());
        }
        let left = value["left"].as_u64().or_else(|| value["times"].as_u64()).map(|times| times.min(u64::from(u32::MAX)) as u32);
        let name = text("name").map_or_else(|| describe_action(&action), |name| clipped(name, NAME_CHARS));
        Ok(Self {
            id: value["id"].as_u64().map_or(id, |kept| kept as u32),
            name,
            on: value["on"].as_bool().unwrap_or(true),
            keyword: value["keyword"].as_str().unwrap_or(keyword).to_owned(),
            from,
            channels,
            says: text("says").map(str::to_lowercase).unwrap_or_default(),
            action,
            until,
            left,
        })
    }
}

fn id_of(value: &Value) -> Option<u64> {
    match value {
        Value::String(text) => text.trim().trim_start_matches("<@").trim_start_matches("<#").trim_end_matches('>').parse().ok(),
        Value::Number(number) => number.as_u64(),
        _ => None,
    }
    .filter(|&id| id != 0)
}

fn clipped(text: &str, most: usize) -> String {
    text.chars().take(most).collect()
}

fn describe_action(action: &Action) -> String {
    match action {
        Action::React(emoji) => format!("React with {emoji}"),
        Action::Reply(_) => "Reply".to_owned(),
        Action::Ask(_) => "Ask".to_owned(),
    }
}

/// `2026-12-19 04:16 UTC`, `2026-12-19T04:16:00Z` or `2026-12-19` as Unix
/// milliseconds.
pub fn utc_ms(text: &str) -> Option<u64> {
    let text = text.trim().trim_end_matches("UTC").trim_end_matches('Z').trim();
    let (date, time) = text.split_once([' ', 'T']).unwrap_or((text, "00:00"));
    let mut date = date.split('-').map(|part| part.parse::<i64>().ok());
    let (year, month, day) = (date.next()??, date.next()??, date.next()??);
    let mut time = time.trim().split(':').map(|part| part.parse::<i64>().ok());
    let (hour, minute) = (time.next()??, time.next().flatten().unwrap_or(0));
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) || !(0..24).contains(&hour) || !(0..60).contains(&minute) {
        return None;
    }
    // Howard Hinnant's `days_from_civil`.
    let shifted_year = if month <= 2 { year - 1 } else { year };
    let era = shifted_year.div_euclid(400);
    let of_era = shifted_year - era * 400;
    let of_year = (153 * (if month > 2 { month - 3 } else { month + 9 }) + 2) / 5 + day - 1;
    let of_era_days = of_era * 365 + of_era / 4 - of_era / 100 + of_year;
    let days = era * 146_097 + of_era_days - 719_468;
    u64::try_from((days * 1440 + hour * 60 + minute) * 60_000).ok()
}

/// What an agent wrote of automations: those it set up, each as it wrote
/// it or why it could not be kept, and the IDs of those it stopped.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Asked {
    pub made: Vec<Result<Automation, String>>,
    pub stopped: Vec<u32>,
}

/// Reads the automations an agent set up and stopped. New ones are given
/// IDs from `next` on.
pub fn asked(said: &str, keyword: &str, next: u32, now_ms: u64) -> Asked {
    let mut found = Asked::default();
    for inside in all_tagged(said, TAG) {
        let made = serde_json::from_str::<Value>(inside.trim())
            .map_err(|_| "it was not written as JSON".to_owned())
            .and_then(|value| {
                let mut value = value;
                // An agent does not choose its ID, its switch or its keyword.
                if let Some(object) = value.as_object_mut() {
                    for key in ["id", "on", "keyword"] {
                        object.remove(key);
                    }
                }
                Automation::from_json(&value, keyword, next + found.made.len() as u32, now_ms)
            });
        found.made.push(made);
    }
    for inside in all_tagged(said, STOP_TAG) {
        found.stopped.extend(inside.split([',', ' ']).filter_map(|id| id.trim().parse::<u32>().ok()));
    }
    found
}

/// Everything between each `open` and the `close` after it.
fn all_tagged<'a>(text: &'a str, (open, close): (&str, &str)) -> Vec<&'a str> {
    let mut found = Vec::new();
    let mut rest = text;
    while let Some(at) = rest.find(open) {
        let inside = &rest[at + open.len()..];
        match inside.find(close) {
            Some(end) => {
                found.push(&inside[..end]);
                rest = &inside[end + close.len()..];
            }
            None => break,
        }
    }
    found
}

pub fn read(text: &[u8]) -> Vec<Automation> {
    let Ok(Value::Array(list)) = serde_json::from_slice::<Value>(text) else { return Vec::new() };
    list.iter().filter_map(|value| Automation::from_json(value, "", 0, 0).ok()).filter(|kept| kept.id != 0).take(MOST).collect()
}

pub fn write(automations: &[Automation]) -> String {
    Value::Array(automations.iter().map(Automation::json).collect()).to_string()
}

/// The automations, as an agent is told of them, with `name` naming
/// people and conversations.
pub fn listed(automations: &[Automation], name: impl Fn(u64) -> String) -> String {
    automations.iter().map(|automation| format!("- ID {}: {}: {}\n", automation.id, automation.name, about(automation, &name))).collect()
}

/// What an automation does, in a line, its name aside.
pub fn about(automation: &Automation, name: impl Fn(u64) -> String) -> String {
    let names = |ids: &[u64]| ids.iter().map(|&id| name(id)).collect::<Vec<_>>().join(", ");
    let mut parts = Vec::new();
    let mut whose = String::from("messages");
    if !automation.from.is_empty() {
        whose.push_str(&format!(" from {}", names(&automation.from)));
    }
    if !automation.channels.is_empty() {
        whose.push_str(&format!(" in {}", names(&automation.channels)));
    }
    if !automation.says.is_empty() {
        whose.push_str(&format!(" saying \"{}\"", automation.says));
    }
    parts.push(whose);
    parts.push(match &automation.action {
        Action::React(emoji) => format!("reacts {emoji}"),
        Action::Reply(text) => format!("replies \"{}\"", clipped(text, 60)),
        Action::Ask(text) => format!("asks {}: {}", automation.keyword, clipped(text, 60)),
    });
    if let Some(left) = automation.left {
        parts.push(format!("{left} more times"));
    }
    if automation.until != 0 {
        parts.push(format!("until {}", crate::utc(automation.until)));
    }
    parts.join(" · ")
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: u64 = 1_797_654_960_000;

    fn made(said: &str) -> Vec<Result<Automation, String>> {
        asked(said, "@claude", 7, NOW).made
    }

    #[test]
    fn an_agent_sets_up_and_stops_automations_with_tags() {
        let said = r#"done <automation>{"name": "Fire for Ann", "from": ["40"], "react": ":🔥:", "id": 99, "on": false}</automation>
            <automation>{"in": "<#20>", "says": "Help", "ask": "answer their question", "times": 3, "until": "2026-12-20 10:00 UTC"}</automation>
            <stop-automation>2, 5</stop-automation>"#;
        let found = asked(said, "@claude", 7, NOW);
        let fire = found.made[0].clone().unwrap();
        assert_eq!((fire.id, fire.on, fire.keyword.as_str()), (7, true, "@claude"), "an agent chooses none of these");
        assert_eq!((fire.from.as_slice(), fire.action.clone()), (&[40][..], Action::React("🔥".into())));
        let help = found.made[1].clone().unwrap();
        assert_eq!((help.id, help.channels.as_slice(), help.says.as_str(), help.left), (8, &[20][..], "help", Some(3)));
        assert_eq!(help.until, NOW + (29 * 60 + 24) * 60_000);
        assert_eq!(found.stopped, [2, 5]);
        // Kept and read back as it was.
        let kept = read(write(&[fire.clone(), help.clone()]).as_bytes());
        assert_eq!(kept, [fire, help]);
    }

    #[test]
    fn an_automation_that_cannot_be_kept_says_why() {
        assert!(made(r#"<automation>{"react": "🔥"}</automation>"#)[0].as_ref().unwrap_err().contains("neither"));
        assert!(made(r#"<automation>{"from": "1", "react": "🔥", "reply": "hi"}</automation>"#)[0].is_err());
        assert!(made(r#"<automation>{"from": "1", "react": "a b"}</automation>"#)[0].is_err());
        assert!(made(r#"<automation>{"from": "1", "react": "🔥", "until": "2020-01-01"}</automation>"#)[0].as_ref().unwrap_err().contains("passed"));
        assert!(made("<automation>react to ann</automation>")[0].as_ref().unwrap_err().contains("JSON"));
        assert!(made("<automation>{\"from\": \"1\"").is_empty(), "an unclosed one is not read");
    }

    #[test]
    fn an_automation_runs_for_the_messages_it_is_for() {
        let mut fire = made(r#"<automation>{"from": "40", "react": "🔥"}</automation>"#).remove(0).unwrap();
        let message = |channel, author, text| Message { channel, author, text };
        assert!(fire.matches(&message(20, 40, "hi"), 1, NOW));
        assert!(!fire.matches(&message(20, 41, "hi"), 1, NOW));
        fire.left = Some(0);
        assert!(!fire.matches(&message(20, 40, "hi"), 1, NOW));
        fire.left = None;
        fire.until = NOW;
        assert!(!fire.matches(&message(20, 40, "hi"), 1, NOW));
        let help = made(r#"<automation>{"in": "20", "says": "HELP", "reply": "on it"}</automation>"#).remove(0).unwrap();
        assert!(help.matches(&message(20, 40, "I need help!"), 1, NOW));
        assert!(!help.matches(&message(21, 40, "help"), 1, NOW));
        assert!(!help.matches(&message(20, 1, "help"), 1, NOW), "never a reply to the account's own message");
        let mine = made(r#"<automation>{"from": "1", "react": "✅"}</automation>"#).remove(0).unwrap();
        assert!(mine.matches(&message(20, 1, "x"), 1, NOW), "a reaction to its own messages, when asked for");
    }

    #[test]
    fn times_are_read_in_utc() {
        assert_eq!(utc_ms("1970-01-01"), Some(0));
        assert_eq!(utc_ms("2026-12-19 04:36 UTC"), Some(NOW));
        assert_eq!(utc_ms("2026-12-19T04:36:00Z"), Some(NOW));
        assert_eq!(utc_ms("2000-02-29 00:00"), Some(951_782_400_000));
        assert_eq!(utc_ms("tomorrow"), None);
        assert_eq!(utc_ms("2026-13-01"), None);
    }
}
