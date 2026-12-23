//! ScheduledMessages: Equicord's plugin of the same name for Phoenix.
//! `/send-later` keeps a message and sends it in the same conversation later:
//! after a while (`in: 10m`, `1h30m`, `45s`) or at a time (`at: 14:30`, or
//! `9am 24 Dec`). The settings page lists what is waiting, and there each can
//! be changed, sent another time or cancelled; `/scheduled-messages` shows
//! the list.
//!
//! What is waiting is kept in `scheduled.json` in the plugin's data folder,
//! so it is sent after a restart too: a message whose time passed while
//! Phoenix was closed is sent when it starts, unless that was more than a
//! day ago. That one, and one Discord did not take, is kept on the page as
//! not sent, for the user to send or cancel. At most three messages go to one
//! conversation in the same minute, as in the original; the rest wait.
//! Phoenix's composer cannot hold a message back, so there is no schedule
//! mode for the message box and no preview in chat.

use protoncord_phoenix_api::{
    Actions, Command, CommandOption, CommandReply, DENIED, Host, INVALID_ARGUMENT, INVALID_STATE, Invocation, LogLevel, MAX_POST_TEXT,
    PcStr, Plugin, Status, TaskHandle, export_plugin,
    options::{Options, Row},
};
use protonncord_plugin_kit::{
    clock, one_line,
    serde_json::{self, Value, json},
};
use std::{
    ffi::c_void,
    path::PathBuf,
    sync::{Arc, Mutex, PoisonError},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

const TITLE: &str = "ScheduledMessages";
const DESCRIPTION: &str = "Sends a message later with /send-later: after a while, or at a time.";
const FILE: &str = "scheduled.json";
/// The most messages waiting at once.
const MOST: usize = 50;
const SECOND: u64 = 1000;
const MINUTE: u64 = 60 * SECOND;
const DAY: u64 = 24 * 60 * MINUTE;
/// The furthest ahead a message can be.
const LONGEST: u64 = 30 * DAY;
/// How late a message is still sent by itself.
const LATEST: u64 = DAY;
/// The most messages one conversation gets in the same minute.
const PER_MINUTE: usize = 3;
/// How often a send is tried, a minute apart, before it is left to the user.
const TRIES: u32 = 3;
/// How long the plugin waits at most before it looks at the clock again,
/// which a PC that slept or was set does not keep to.
const LONGEST_WAIT: u64 = 30 * SECOND;
/// How long it waits for Discord to be signed in.
const SIGNED_OUT_WAIT: u64 = 5 * SECOND;

// The rows of a message on the page: each with its key after it.
const CANCEL: &str = "cancel";
const SEND: &str = "send";
const TEXT: &str = "text";
const TIME: &str = "time";
/// Stands for a line break in the page's field, which has one line.
const BREAK: char = '\u{21b5}';

const COMMANDS: &[Command<'static>] = &[
    Command {
        name: "send-later",
        description: "Sends a message here later",
        options: &[
            CommandOption::text("message", "What to send", true),
            CommandOption::text("in", "How long from now, such as 10m, 1h30m or 45s", false),
            CommandOption::text("at", "The time, such as 14:30 or 9am 24 Dec", false),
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
    /// Why it was not sent, once it is left to the user.
    failed: Option<String>,
}

impl Scheduled {
    fn to_json(&self) -> Value {
        json!({
            "key": self.key, "channel": self.channel.to_string(), "text": self.text, "at": self.at, "tries": self.tries,
            "failed": self.failed,
        })
    }

    fn from_json(value: &Value) -> Option<Self> {
        Some(Self {
            key: value["key"].as_u64()?,
            channel: value["channel"].as_str()?.parse().ok()?,
            text: value["text"].as_str()?.to_owned(),
            at: value["at"].as_u64()?,
            tries: value["tries"].as_u64().unwrap_or(0) as u32,
            failed: value["failed"].as_str().map(str::to_owned),
        })
    }

    /// Its rows on the page: what it says and where and when it goes, and
    /// folded under that what can be changed.
    fn rows(&self, now: u64) -> Vec<Row> {
        let when = clock::when(self.at, now);
        let button = |id: &str, title: String, subtitle: String, label: &str| Row::Button {
            id: format!("{id}:{}", self.key),
            title,
            subtitle,
            label: label.to_owned(),
        };
        let field = |id: &str, title: &str, value: String| {
            Row::Field { id: format!("{id}:{}", self.key), title: title.to_owned(), subtitle: String::new(), value, hint: String::new(), search: false }
                .under()
        };
        let text = one_line(&self.text, 60);
        // A control character would have the host refuse the page.
        let plain = |letter: char| match letter {
            '\n' => BREAK,
            letter if letter.is_control() => ' ',
            letter => letter,
        };
        let mut rows = match &self.failed {
            None => vec![button(CANCEL, text, format!("{when}, <#{}>", self.channel), "Cancel")],
            Some(why) => vec![button(SEND, text, format!("Not sent {when}, <#{}>: {why}", self.channel), "Send now")],
        };
        let message: String = self.text.chars().map(plain).collect();
        // One longer than a field holds can still go or be cancelled.
        if message.len() <= MAX_POST_TEXT {
            rows.push(field(TEXT, "Message", message));
        }
        rows.push(field(TIME, "Send at", when));
        if self.failed.is_some() {
            rows.push(button(CANCEL, "Delete it".to_owned(), String::new(), "Delete").under());
        }
        rows
    }

    /// Has it wait for another time.
    fn send_at(&mut self, at: u64) {
        (self.at, self.tries, self.failed) = (at, 0, None);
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

/// When, in milliseconds since 1970, a `/send-later` asks for.
fn asked(invocation: &Invocation, now: u64) -> Result<u64, &'static str> {
    let at = match (invocation.text("in"), invocation.text("at")) {
        (Some(_), Some(_)) => return Err("Give either in or at, not both."),
        (Some(after), None) => {
            let seconds = duration(after).ok_or("Write in as a length of time, such as 10m, 1h30m or 45s.")?;
            now.saturating_add(seconds.saturating_mul(SECOND))
        }
        (None, Some(at)) => clock::next(at, now).ok_or("Write at as a time to come, such as 14:30 or 9am 24 Dec.")?,
        (None, None) => return Err("Say when: in, such as 10m, or at, such as 14:30."),
    };
    if at - now > LONGEST { Err("A message can be scheduled at most 30 days ahead.") } else { Ok(at) }
}

/// Which of `waiting` to send at `now`: those due, at most `PER_MINUTE` a
/// conversation with what it got in the last minute, `recent`.
fn due(waiting: &[Scheduled], recent: &[(u64, u64)], now: u64) -> Vec<Scheduled> {
    let mut sorted: Vec<&Scheduled> = waiting.iter().filter(|scheduled| scheduled.failed.is_none() && scheduled.at <= now).collect();
    sorted.sort_by_key(|scheduled| (scheduled.at, scheduled.key));
    let mut got: Vec<u64> = recent.iter().filter(|&&(_, at)| at + MINUTE > now).map(|&(channel, _)| channel).collect();
    let mut ready = Vec::new();
    for scheduled in sorted {
        if got.iter().filter(|&&channel| channel == scheduled.channel).count() < PER_MINUTE {
            got.push(scheduled.channel);
            ready.push(scheduled.clone());
        }
    }
    ready
}

/// How long to wait at `now` for the next of `waiting`, or `None` when
/// nothing waits.
fn wait(waiting: &[Scheduled], now: u64) -> Option<Duration> {
    let next = waiting.iter().filter(|scheduled| scheduled.failed.is_none()).map(|scheduled| scheduled.at).min()?;
    // One that is due and still waits was held back or could not go yet.
    let left = if next > now { next - now } else { SIGNED_OUT_WAIT };
    Some(Duration::from_millis(left.min(LONGEST_WAIT)))
}

struct Shared {
    host: Host,
    actions: Actions,
    options: Options,
    path: PathBuf,
    waiting: Mutex<Vec<Scheduled>>,
    /// The conversations sent to in the last minute, and when.
    recent: Mutex<Vec<(u64, u64)>>,
    /// Runs while something waits.
    timer: Mutex<Option<TaskHandle>>,
    /// Held while messages are sent: Discord may take a while, and what is
    /// on its way is still among those waiting.
    sending: Mutex<()>,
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

    /// Those that need the user first, then in the order they go.
    fn in_order(&self) -> Vec<Scheduled> {
        let mut waiting = self.waiting.lock().unwrap_or_else(PoisonError::into_inner).clone();
        waiting.sort_by_key(|scheduled| (scheduled.failed.is_none(), scheduled.at));
        waiting
    }

    fn show(&self) {
        let now = now_millis();
        let _ = self.options.set_extra(self.in_order().iter().flat_map(|scheduled| scheduled.rows(now)).collect());
    }

    /// Changes what is waiting, saves and shows it, and waits for the next.
    fn change<T>(self: &Arc<Self>, change: impl FnOnce(&mut Vec<Scheduled>) -> T) -> T {
        let mut waiting = self.waiting.lock().unwrap_or_else(PoisonError::into_inner);
        let result = change(&mut waiting);
        self.save(&waiting);
        drop(waiting);
        self.show();
        self.wait();
        result
    }

    fn wait(self: &Arc<Self>) {
        let delay = wait(&self.waiting.lock().unwrap_or_else(PoisonError::into_inner), now_millis());
        let task = delay.and_then(|delay| {
            let shared = Arc::clone(self);
            let task = self.host.tasks().and_then(|tasks| tasks.after(delay, move || shared.send_due()));
            task.inspect_err(|status| self.host.log(LogLevel::WARN, &format!("could not wait for a message's time: status {status}"))).ok()
        });
        *self.timer.lock().unwrap_or_else(PoisonError::into_inner) = task;
    }

    fn schedule(self: &Arc<Self>, invocation: &Invocation) -> CommandReply {
        let text = invocation.text("message").unwrap_or_default().trim().to_owned();
        if text.is_empty() {
            return CommandReply::Notice("Write the message to send.".into());
        }
        if text.len() > MAX_POST_TEXT {
            return CommandReply::Notice("That message is too long to send later.".into());
        }
        let now = now_millis();
        let at = match asked(invocation, now) {
            Ok(at) => at,
            Err(problem) => return CommandReply::Notice(problem.into()),
        };
        let channel = invocation.channel;
        let added = self.change(|waiting| {
            if waiting.len() >= MOST {
                return false;
            }
            let key = waiting.iter().map(|scheduled| scheduled.key + 1).max().unwrap_or(1).max(now);
            waiting.push(Scheduled { key, channel, text, at, tries: 0, failed: None });
            true
        });
        if !added {
            return CommandReply::Notice(format!("{MOST} messages are waiting already. Cancel one on the settings page first."));
        }
        self.host.log(LogLevel::INFO, "scheduled a message");
        CommandReply::Notice(format!("Scheduled for {}.", clock::when(at, now)))
    }

    fn list(&self) -> CommandReply {
        let waiting = self.in_order();
        if waiting.is_empty() {
            return CommandReply::Notice("No messages are waiting.".into());
        }
        let now = now_millis();
        let line = |scheduled: &Scheduled| {
            let not_sent = if scheduled.failed.is_some() { "Not sent, " } else { "" };
            format!("{not_sent}{}: {}", clock::when(scheduled.at, now), one_line(&scheduled.text, 80))
        };
        CommandReply::Notice(waiting.iter().map(line).collect::<Vec<_>>().join("\n"))
    }

    /// Sends what is due.
    fn send_due(self: &Arc<Self>) {
        let _alone = self.sending.lock().unwrap_or_else(PoisonError::into_inner);
        let now = now_millis();
        let ready = {
            let mut recent = self.recent.lock().unwrap_or_else(PoisonError::into_inner);
            recent.retain(|&(_, at)| at + MINUTE > now);
            due(&self.waiting.lock().unwrap_or_else(PoisonError::into_inner), &recent, now)
        };
        if ready.is_empty() {
            self.wait();
            return;
        }
        let mut outcomes = Vec::new();
        for scheduled in ready {
            if scheduled.at + LATEST < now {
                outcomes.push((scheduled.key, Err("Discord was closed.")));
                continue;
            }
            match self.actions.post(scheduled.channel, &scheduled.text, 0, 0) {
                Ok(_) => {
                    self.host.log(LogLevel::INFO, "sent a scheduled message");
                    self.recent.lock().unwrap_or_else(PoisonError::into_inner).push((scheduled.channel, now));
                    outcomes.push((scheduled.key, Ok(true)));
                }
                // Not signed in yet: it is tried again.
                Err(INVALID_STATE) => {}
                Err(status @ (DENIED | INVALID_ARGUMENT)) => {
                    self.host.log(LogLevel::WARN, &format!("a scheduled message cannot be sent there: status {status}"));
                    outcomes.push((scheduled.key, Err("it cannot be sent there.")));
                }
                Err(status) => {
                    self.host.log(LogLevel::WARN, &format!("could not send a scheduled message: status {status}"));
                    let last = scheduled.tries + 1 >= TRIES;
                    outcomes.push((scheduled.key, if last { Err("Discord did not take it.") } else { Ok(false) }));
                }
            }
        }
        if outcomes.is_empty() {
            self.wait();
            return;
        }
        self.change(|waiting| settle(waiting, &outcomes, now));
    }

    fn setting(self: &Arc<Self>, id: &str) {
        let Some((what, Ok(key))) = id.split_once(':').map(|(what, key)| (what, key.parse::<u64>())) else { return };
        let now = now_millis();
        // What was typed in the row's field.
        let typed = || self.options.settings().input_text(id, 0).unwrap_or_default();
        match what {
            CANCEL => {
                self.change(|waiting| waiting.retain(|scheduled| scheduled.key != key));
                self.host.log(LogLevel::INFO, "cancelled a scheduled message");
            }
            SEND => {
                self.edit(key, |scheduled| scheduled.send_at(now));
                self.send_due();
            }
            TEXT => {
                let text = typed().replace(BREAK, "\n").trim().to_owned();
                // Emptied, or no time: the field goes back to what it was.
                self.edit(key, |scheduled| {
                    if !text.is_empty() {
                        scheduled.text = text;
                    }
                });
            }
            TIME => {
                let at = clock::next(&typed(), now).filter(|at| at - now <= LONGEST);
                self.edit(key, |scheduled| {
                    if let Some(at) = at {
                        scheduled.send_at(at);
                    }
                });
            }
            _ => {}
        }
    }

    fn edit(self: &Arc<Self>, key: u64, edit: impl FnOnce(&mut Scheduled)) {
        self.change(|waiting| waiting.iter_mut().find(|scheduled| scheduled.key == key).map(edit));
    }
}

/// What became of the messages tried at `now`, by key: sent or to be tried
/// again, or why not. Those not sent stay, for the user.
fn settle(waiting: &mut Vec<Scheduled>, outcomes: &[(u64, Result<bool, &str>)], now: u64) {
    waiting.retain_mut(|scheduled| {
        match outcomes.iter().find(|(key, _)| *key == scheduled.key) {
            Some((_, Ok(true))) => return false,
            Some((_, Ok(false))) => {
                scheduled.tries += 1;
                scheduled.at = now + MINUTE;
            }
            Some((_, Err(why))) => scheduled.failed = Some((*why).to_owned()),
            None => {}
        }
        true
    });
}

struct ScheduledMessages {
    shared: Arc<Shared>,
}

impl Plugin for ScheduledMessages {
    fn new(host: Host) -> Result<Self, Status> {
        let shared = Shared {
            host,
            actions: host.actions()?,
            options: Options::load(host, &[])?,
            path: host.data_dir()?.join(FILE),
            waiting: Mutex::default(),
            recent: Mutex::default(),
            timer: Mutex::default(),
            sending: Mutex::default(),
        };
        Ok(Self { shared: Arc::new(shared) })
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
        shared.wait();
        Ok(())
    }

    fn stop(&mut self) -> Result<(), Status> {
        self.shared.timer.lock().unwrap_or_else(PoisonError::into_inner).take();
        Ok(())
    }
}

unsafe extern "C" fn on_setting(user: *mut c_void, id: PcStr, _channel: u64, _value: u8) {
    let _ = std::panic::catch_unwind(|| {
        // SAFETY: the user pointer is the plugin's `Arc<Shared>`.
        let shared = unsafe { &*user.cast::<Arc<Shared>>() };
        if let Ok(id) = unsafe { id.as_str() } {
            shared.setting(id);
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
    fn a_command_says_when() {
        let now = 1_800_000_000_000;
        let asks = |options: &[(&str, &str)]| {
            let invocation = Invocation {
                channel: 1,
                name: "send-later".into(),
                options: options.iter().map(|(name, value)| ((*name).to_owned(), OptionValue::Text((*value).to_owned()))).collect(),
            };
            asked(&invocation, now)
        };
        assert_eq!(asks(&[("in", "10m")]), Ok(now + 10 * MINUTE));
        assert!(asks(&[("at", "14:30")]).is_ok_and(|at| at > now && at <= now + 25 * 60 * MINUTE));
        assert!(asks(&[("in", "10m"), ("at", "14:30")]).is_err());
        assert!(asks(&[]).is_err());
        assert!(asks(&[("in", "31d")]).is_err());
        assert!(asks(&[("in", "99999999999999999d")]).is_err());
        assert!(asks(&[("at", "whenever")]).is_err());
    }

    fn message(key: u64, channel: u64, at: u64) -> Scheduled {
        Scheduled { key, channel, text: "x".into(), at, tries: 0, failed: None }
    }

    #[test]
    fn at_most_three_go_to_a_conversation_in_a_minute() {
        let waiting = [message(1, 5, 10), message(2, 5, 11), message(3, 5, 12), message(4, 5, 13), message(5, 6, 13), message(6, 5, 99)];
        let keys = |recent: &[(u64, u64)], now: u64| due(&waiting, recent, now).iter().map(|scheduled| scheduled.key).collect::<Vec<_>>();
        assert_eq!(keys(&[], 50), [1, 2, 3, 5]);
        // The rest are not sent a moment later, but a minute.
        let sent = [(5, 50), (5, 50), (5, 50)];
        assert_eq!(keys(&sent, 5050), [5]);
        assert_eq!(keys(&sent, 50 + MINUTE), [1, 2, 3, 5]);
        let failed = Scheduled { failed: Some("why".into()), ..message(1, 5, 10) };
        assert!(due(&[failed], &[], 50).is_empty());
    }

    #[test]
    fn a_message_is_kept_as_it_was() {
        let kept = Scheduled { failed: Some("why".into()), tries: 2, ..message(7, 5, 10) };
        assert_eq!(Scheduled::from_json(&kept.to_json()), Some(kept));
        // As an earlier version kept them.
        let old = json!({"key": 7, "channel": "5", "text": "x", "at": 10, "tries": 0});
        assert_eq!(Scheduled::from_json(&old), Some(message(7, 5, 10)));
    }

    #[test]
    fn what_was_not_sent_is_left_to_the_user() {
        let mut waiting = vec![message(1, 5, 10), message(2, 5, 10), message(3, 5, 10), message(4, 5, 10)];
        settle(&mut waiting, &[(1, Ok(true)), (2, Ok(false)), (3, Err("why"))], 20);
        assert_eq!(waiting.iter().map(|scheduled| scheduled.key).collect::<Vec<_>>(), [2, 3, 4]);
        assert_eq!((waiting[0].tries, waiting[0].at), (1, 20 + MINUTE));
        assert_eq!(waiting[1].failed.as_deref(), Some("why"));
        let label = |scheduled: &Scheduled| match &scheduled.rows(0)[0] {
            Row::Button { id, label, .. } => (id.clone(), label.clone()),
            _ => panic!("a button"),
        };
        assert_eq!(label(&waiting[1]), ("send:3".into(), "Send now".into()));
        assert_eq!(label(&waiting[2]), ("cancel:4".into(), "Cancel".into()));
        // Given a new time, it waits again.
        waiting[1].send_at(30);
        assert_eq!(waiting[1], message(3, 5, 30));
    }

    #[test]
    fn the_wait_is_for_the_next_and_none_without_one() {
        assert_eq!(wait(&[], 0), None);
        assert_eq!(wait(&[Scheduled { failed: Some("why".into()), ..message(1, 5, 10) }], 0), None);
        assert_eq!(wait(&[message(1, 5, 9000), message(2, 5, 2000)], 500), Some(Duration::from_millis(1500)));
        assert_eq!(wait(&[message(1, 5, DAY)], 0), Some(Duration::from_millis(LONGEST_WAIT)));
        assert_eq!(wait(&[message(1, 5, 10)], 20), Some(Duration::from_millis(SIGNED_OUT_WAIT)));
    }
}
