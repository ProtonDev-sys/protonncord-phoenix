//! ScheduledMessages: Equicord's plugin of the same name for Phoenix.
//! `/send-later` keeps a message and sends it in the same conversation later:
//! after a while (`in: 10m`, `1h30m`, `45s`) or at a time of day (`at:
//! 14:30`, today, or tomorrow once it has passed). The settings page lists
//! what is waiting, each with **Cancel**, and `/scheduled-messages` shows the list.
//!
//! What is waiting is kept in `scheduled.json` in the plugin's data folder,
//! so it is sent after a restart too; a message whose time passed while
//! Phoenix was closed is sent when it starts. At most three messages go to
//! one conversation in the same minute, as in the original; the rest wait
//! for the next. Phoenix's composer cannot hold a message back, so there is
//! no schedule mode for the message box and no preview in chat.

use protoncord_phoenix_api::{
    Actions, Command, CommandOption, CommandReply, DENIED, Host, INVALID_ARGUMENT, INVALID_STATE, Invocation, LogLevel, PcStr,
    Plugin, Status, TaskHandle, TimerAction, export_plugin,
    options::{Options, Row},
};
use protonncord_plugin_kit::{
    local_clock, one_line,
    serde_json::{self, Value, json},
};
use std::{
    ffi::c_void,
    path::PathBuf,
    sync::{Arc, Mutex, PoisonError},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

const TITLE: &str = "ScheduledMessages";
const DESCRIPTION: &str = "Sends a message later, after a while or at a time.";
const FILE: &str = "scheduled.json";
/// The most messages waiting at once.
const MOST: usize = 50;
/// The furthest ahead a message can be.
const LONGEST: u64 = 30 * 24 * 3600;
/// The most messages one conversation gets in the same minute.
const PER_MINUTE: usize = 3;
/// How often a send is tried before the message is given up.
const TRIES: u32 = 3;

const COMMANDS: &[Command<'static>] = &[
    Command {
        name: "send-later",
        description: "Sends a message here later",
        options: &[
            CommandOption::text("message", "What to send", true),
            CommandOption::text("in", "How long from now, such as 10m, 1h30m or 45s", false),
            CommandOption::text("at", "The time of day, such as 14:30", false),
        ],
    },
    Command { name: "scheduled-messages", description: "Lists the messages waiting to be sent", options: &[] },
];

#[derive(Clone, Debug, PartialEq)]
struct Scheduled {
    key: u64,
    channel: u64,
    text: String,
    /// When to send it, in milliseconds since 1970.
    at: u64,
    tries: u32,
}

impl Scheduled {
    fn to_json(&self) -> Value {
        json!({"key": self.key, "channel": self.channel.to_string(), "text": self.text, "at": self.at, "tries": self.tries})
    }

    fn from_json(value: &Value) -> Option<Self> {
        Some(Self {
            key: value["key"].as_u64()?,
            channel: value["channel"].as_str()?.parse().ok()?,
            text: value["text"].as_str()?.to_owned(),
            at: value["at"].as_u64()?,
            tries: value["tries"].as_u64().unwrap_or(0) as u32,
        })
    }
}

fn now_millis() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |time| time.as_millis() as u64)
}

/// Seconds from a length of time such as `1h30m`, `10m` or `45s`.
fn duration(text: &str) -> Option<u64> {
    let text = text.trim().to_ascii_lowercase();
    let (mut total, mut number, mut any) = (0u64, String::new(), false);
    for character in text.chars().filter(|character| !character.is_whitespace()) {
        if character.is_ascii_digit() {
            number.push(character);
            continue;
        }
        let unit = match character {
            's' => 1,
            'm' => 60,
            'h' => 3600,
            'd' => 86_400,
            _ => return None,
        };
        total = total.checked_add(number.parse::<u64>().ok()?.checked_mul(unit)?)?;
        number.clear();
        any = true;
    }
    // A bare number is minutes.
    if !number.is_empty() {
        total = total.checked_add(number.parse::<u64>().ok()?.checked_mul(60)?)?;
        any = true;
    }
    (any && total > 0).then_some(total)
}

/// Seconds until the next `14:30` (or `14:30:15`) after `now`, a time of
/// day in seconds.
fn until(text: &str, now: u32) -> Option<u64> {
    let mut parts = text.trim().split(':').map(|part| part.trim().parse::<u32>().ok());
    let (hour, minute) = (parts.next()??, parts.next()??);
    let second = parts.next().map_or(Some(0), |second| second)?;
    if parts.next().is_some() || hour > 23 || minute > 59 || second > 59 {
        return None;
    }
    let target = hour * 3600 + minute * 60 + second;
    Some(u64::from(if target > now { target - now } else { target + 86_400 - now }))
}

/// When, in seconds from now, a `/send-later` asks for.
fn delay(invocation: &Invocation, now: u32) -> Result<u64, &'static str> {
    let seconds = match (invocation.text("in"), invocation.text("at")) {
        (Some(_), Some(_)) => return Err("Give either in or at, not both."),
        (Some(after), None) => duration(after).ok_or("Write in as a length of time, such as 10m, 1h30m or 45s.")?,
        (None, Some(at)) => until(at, now).ok_or("Write at as a time of day, such as 14:30.")?,
        (None, None) => return Err("Say when: in, such as 10m, or at, such as 14:30."),
    };
    if seconds > LONGEST { Err("A message can be scheduled at most 30 days ahead.") } else { Ok(seconds) }
}

/// A time of day, `14:30:05`, that many seconds from now.
fn clock_after(seconds: u64, now: u32) -> String {
    let time = (u64::from(now) + seconds) % 86_400;
    let days = (u64::from(now) + seconds) / 86_400;
    let clock = format!("{:02}:{:02}:{:02}", time / 3600, time / 60 % 60, time % 60);
    match days {
        0 => clock,
        1 => format!("{clock} tomorrow"),
        days => format!("{clock} in {days} days"),
    }
}

/// Which of `waiting` are due at `now`, at most `PER_MINUTE` a conversation.
fn due(waiting: &[Scheduled], now: u64) -> Vec<u64> {
    let mut counted: Vec<(u64, usize)> = Vec::new();
    let mut sorted: Vec<&Scheduled> = waiting.iter().filter(|scheduled| scheduled.at <= now).collect();
    sorted.sort_by_key(|scheduled| (scheduled.at, scheduled.key));
    sorted
        .into_iter()
        .filter(|scheduled| {
            match counted.iter_mut().find(|(channel, _)| *channel == scheduled.channel) {
                Some((_, count)) if *count >= PER_MINUTE => return false,
                Some((_, count)) => *count += 1,
                None => counted.push((scheduled.channel, 1)),
            }
            true
        })
        .map(|scheduled| scheduled.key)
        .collect()
}

struct Shared {
    host: Host,
    actions: Actions,
    options: Options,
    path: PathBuf,
    waiting: Mutex<Vec<Scheduled>>,
}

impl Shared {
    fn load(&self) {
        let list = std::fs::read_to_string(&self.path)
            .ok()
            .and_then(|text| serde_json::from_str::<Value>(&text).ok())
            .and_then(|value| value.as_array().map(|list| list.iter().filter_map(Scheduled::from_json).collect()))
            .unwrap_or_default();
        *self.waiting.lock().unwrap_or_else(PoisonError::into_inner) = list;
    }

    fn save(&self, waiting: &[Scheduled]) {
        let text = Value::Array(waiting.iter().map(Scheduled::to_json).collect()).to_string();
        let partial = self.path.with_extension("json.partial");
        let saved = std::fs::write(&partial, text).and_then(|()| std::fs::rename(&partial, &self.path));
        if saved.is_err() {
            self.host.log(LogLevel::WARN, "could not save the scheduled messages");
        }
    }

    fn show(&self) {
        let waiting = self.waiting.lock().unwrap_or_else(PoisonError::into_inner).clone();
        let mut rows = vec![Row::Section {
            title: "Waiting".into(),
            subtitle: if waiting.is_empty() { "Nothing yet. Use /send-later in a conversation.".into() } else { String::new() },
        }];
        let now = now_millis();
        let clock = clock_seconds();
        for scheduled in &waiting {
            let left = scheduled.at.saturating_sub(now) / 1000;
            rows.push(Row::Button {
                id: format!("cancel:{}", scheduled.key),
                title: one_line(&scheduled.text, 60),
                subtitle: format!("At {}", clock_after(left, clock)),
                label: "Cancel".into(),
            });
        }
        let _ = self.options.set_extra(rows);
    }

    fn schedule(&self, invocation: &Invocation) -> CommandReply {
        let text = invocation.text("message").unwrap_or_default().trim().to_owned();
        if text.is_empty() {
            return CommandReply::Notice("Write the message to send.".into());
        }
        let clock = clock_seconds();
        let seconds = match delay(invocation, clock) {
            Ok(seconds) => seconds,
            Err(problem) => return CommandReply::Notice(problem.into()),
        };
        let mut waiting = self.waiting.lock().unwrap_or_else(PoisonError::into_inner);
        if waiting.len() >= MOST {
            return CommandReply::Notice(format!("{MOST} messages are waiting already. Cancel one on the settings page first."));
        }
        let now = now_millis();
        let key = waiting.iter().map(|scheduled| scheduled.key + 1).max().unwrap_or(1).max(now);
        waiting.push(Scheduled { key, channel: invocation.channel, text, at: now + seconds * 1000, tries: 0 });
        self.save(&waiting);
        drop(waiting);
        self.show();
        self.host.log(LogLevel::INFO, "scheduled a message");
        CommandReply::Notice(format!("Scheduled for {}.", clock_after(seconds, clock)))
    }

    fn list(&self) -> CommandReply {
        let waiting = self.waiting.lock().unwrap_or_else(PoisonError::into_inner);
        if waiting.is_empty() {
            return CommandReply::Notice("No messages are waiting.".into());
        }
        let (now, clock) = (now_millis(), clock_seconds());
        let lines: Vec<String> = waiting
            .iter()
            .map(|scheduled| format!("{}: {}", clock_after(scheduled.at.saturating_sub(now) / 1000, clock), one_line(&scheduled.text, 80)))
            .collect();
        CommandReply::Notice(lines.join("\n"))
    }

    /// Sends what is due.
    fn tick(&self) {
        let now = now_millis();
        let ready: Vec<Scheduled> = {
            let waiting = self.waiting.lock().unwrap_or_else(PoisonError::into_inner);
            let keys = due(&waiting, now);
            waiting.iter().filter(|scheduled| keys.contains(&scheduled.key)).cloned().collect()
        };
        if ready.is_empty() {
            return;
        }
        let mut sent = Vec::new();
        let mut failed = Vec::new();
        for scheduled in &ready {
            match self.actions.post(scheduled.channel, &scheduled.text, 0, 0) {
                Ok(_) => {
                    self.host.log(LogLevel::INFO, "sent a scheduled message");
                    sent.push(scheduled.key);
                }
                // Not signed in yet: the next tick tries again.
                Err(INVALID_STATE) => {}
                Err(DENIED | INVALID_ARGUMENT) => {
                    self.host.log(LogLevel::WARN, "a scheduled message cannot be sent there and was dropped");
                    sent.push(scheduled.key);
                }
                Err(status) => {
                    self.host.log(LogLevel::WARN, &format!("could not send a scheduled message: status {status}"));
                    failed.push(scheduled.key);
                }
            }
        }
        let mut waiting = self.waiting.lock().unwrap_or_else(PoisonError::into_inner);
        waiting.retain(|scheduled| !sent.contains(&scheduled.key));
        for scheduled in waiting.iter_mut().filter(|scheduled| failed.contains(&scheduled.key)) {
            scheduled.tries += 1;
            scheduled.at = now + 60_000;
        }
        waiting.retain(|scheduled| scheduled.tries < TRIES);
        self.save(&waiting);
        drop(waiting);
        self.show();
    }

    fn setting(&self, id: &str, value: u8) {
        if let Some(key) = id.strip_prefix("cancel:").and_then(|key| key.parse::<u64>().ok()) {
            let mut waiting = self.waiting.lock().unwrap_or_else(PoisonError::into_inner);
            waiting.retain(|scheduled| scheduled.key != key);
            self.save(&waiting);
            drop(waiting);
            self.host.log(LogLevel::INFO, "cancelled a scheduled message");
            self.show();
        } else {
            let _ = self.options.handle(id, value);
        }
    }
}

fn clock_seconds() -> u32 {
    let (hour, minute, second) = local_clock();
    hour * 3600 + minute * 60 + second
}

struct ScheduledMessages {
    shared: Arc<Shared>,
    timer: Option<TaskHandle>,
}

impl Plugin for ScheduledMessages {
    fn new(host: Host) -> Result<Self, Status> {
        let shared = Shared {
            host,
            actions: host.actions()?,
            options: Options::load(host, &[])?,
            path: host.data_dir()?.join(FILE),
            waiting: Mutex::new(Vec::new()),
        };
        Ok(Self { shared: Arc::new(shared), timer: None })
    }

    fn start(&mut self) -> Result<(), Status> {
        let shared = &self.shared;
        shared.load();
        shared.options.publish(TITLE, DESCRIPTION)?;
        shared.show();
        let user = (&raw const self.shared).cast_mut().cast();
        // SAFETY: the plugin instance, and the Arc in it, outlive the
        // registration; the host drains events before dropping it.
        unsafe { shared.options.settings().set_handler(Some(on_setting), user)? };
        let commands = Arc::clone(shared);
        shared.host.commands()?.set(COMMANDS, move |invocation| match invocation.name.as_str() {
            "send-later" => commands.schedule(invocation),
            "scheduled-messages" => commands.list(),
            _ => CommandReply::Nothing,
        })?;
        let ticker = Arc::clone(shared);
        self.timer = Some(shared.host.tasks()?.every(Duration::from_secs(5), Duration::from_secs(5), move || {
            ticker.tick();
            TimerAction::Continue
        })?);
        Ok(())
    }

    fn stop(&mut self) -> Result<(), Status> {
        self.timer = None;
        Ok(())
    }
}

unsafe extern "C" fn on_setting(user: *mut c_void, id: PcStr, _channel: u64, value: u8) {
    let _ = std::panic::catch_unwind(|| {
        // SAFETY: the user pointer is the plugin's `Arc<Shared>`.
        let shared = unsafe { &*user.cast::<Arc<Shared>>() };
        if let Ok(id) = unsafe { id.as_str() } {
            shared.setting(id, value);
        }
    });
}

export_plugin! {
    type: ScheduledMessages,
    id: "protonncord.scheduled-messages",
    name: "ScheduledMessages",
    version: "0.1.0",
    capabilities: ["commands", "actions", "tasks", "settings", "storage"]
}

#[cfg(test)]
mod tests {
    use super::*;
    use protoncord_phoenix_api::OptionValue;

    #[test]
    fn lengths_of_time_are_read() {
        assert_eq!(duration("10m"), Some(600));
        assert_eq!(duration("1h 30m"), Some(5400));
        assert_eq!(duration("45s"), Some(45));
        assert_eq!(duration("2d"), Some(172_800));
        assert_eq!(duration("5"), Some(300));
        assert_eq!(duration("0m"), None);
        assert_eq!(duration("soon"), None);
        assert_eq!(duration(""), None);
    }

    #[test]
    fn times_of_day_are_today_or_tomorrow() {
        let ten = 10 * 3600;
        assert_eq!(until("14:30", ten), Some(4 * 3600 + 1800));
        assert_eq!(until("9:00", ten), Some(23 * 3600));
        assert_eq!(until("10:00", ten), Some(86_400));
        assert_eq!(until("10:00:30", ten), Some(30));
        assert_eq!(until("25:00", ten), None);
        assert_eq!(until("noon", ten), None);
        assert_eq!(clock_after(90, ten), "10:01:30");
        assert_eq!(clock_after(23 * 3600, ten), "09:00:00 tomorrow");
    }

    #[test]
    fn a_command_says_when() {
        let invocation = |options: &[(&str, &str)]| Invocation {
            channel: 1,
            name: "send-later".into(),
            options: options.iter().map(|(name, value)| ((*name).to_owned(), OptionValue::Text((*value).to_owned()))).collect(),
        };
        assert_eq!(delay(&invocation(&[("in", "10m")]), 0), Ok(600));
        assert!(delay(&invocation(&[("in", "10m"), ("at", "14:30")]), 0).is_err());
        assert!(delay(&invocation(&[]), 0).is_err());
        assert!(delay(&invocation(&[("in", "31d")]), 0).is_err());
    }

    #[test]
    fn at_most_three_go_to_a_conversation_at_once() {
        let message = |key: u64, channel: u64, at: u64| Scheduled { key, channel, text: "x".into(), at, tries: 0 };
        let waiting = [message(1, 5, 10), message(2, 5, 11), message(3, 5, 12), message(4, 5, 13), message(5, 6, 13), message(6, 5, 99)];
        assert_eq!(due(&waiting, 50), [1, 2, 3, 5]);
        let kept = message(7, 5, 10);
        assert_eq!(Scheduled::from_json(&kept.to_json()), Some(kept));
    }
}
