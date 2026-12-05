//! FriendInvites: Vencord's plugin of the same name for Phoenix. Three
//! commands make, list and revoke friend invite links:
//! `/create-friend-invite`, `/view-friend-invites` and
//! `/revoke-friend-invites`, which revokes them all, or one when given its
//! code. The answers show in a window of their own, as Vencord shows them
//! to you alone; a new invite's window copies its link.
//!
//! Discord's answer takes a moment, and Phoenix waits on a command, so each
//! command asks on a task of the plugin's and shows the window when the
//! answer comes.

use protoncord_phoenix_api::{
    Actions, Command, CommandOption, CommandReply, Desktop, Dialog, DialogOutcome, FRIEND_INVITES_CREATE, FRIEND_INVITES_LIST,
    FRIEND_INVITES_REVOKE, Host, Invocation, LogLevel, PcStr, Plugin, Status, export_plugin,
    options::{Options, Row},
};
use protonncord_plugin_kit::serde_json::{self, Value};
use std::{
    ffi::c_void,
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};

const TITLE: &str = "FriendInvites";
const DESCRIPTION: &str = "Makes, lists and revokes friend invite links with slash commands.";
const WINDOW: &str = "Friend invites";

const COMMANDS: &[Command<'static>] = &[
    Command { name: "create-friend-invite", description: "Makes a friend invite link", options: &[] },
    Command { name: "view-friend-invites", description: "Lists your friend invite links", options: &[] },
    Command {
        name: "revoke-friend-invites",
        description: "Revokes your friend invite links",
        options: &[CommandOption::text("code", "Revoke only this one", false)],
    },
];

/// Seconds since 1970 of an ISO 8601 time such as
/// `2026-12-12T10:00:00.000000+00:00`, read as UTC.
fn seconds_of(time: &str) -> Option<i64> {
    let number = |range: std::ops::Range<usize>| time.get(range)?.parse::<i64>().ok();
    let (year, month, day) = (number(0..4)?, number(5..7)?, number(8..10)?);
    let (hour, minute, second) = (number(11..13)?, number(14..16)?, number(17..19)?);
    // Howard Hinnant's days-from-civil.
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let yoe = year - era * 400;
    let doy = (153 * (month + if month > 2 { -3 } else { 9 }) + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Some(days * 86_400 + hour * 3600 + minute * 60 + second)
}

/// How long until `time`, in words: `in 6 days`, `in 3 hours`, `expired`.
fn expires(time: &Value, now: i64) -> String {
    let Some(at) = time.as_str().and_then(seconds_of) else { return "never expires".into() };
    let left = at - now;
    let plural = |count: i64, unit: &str| format!("expires in {count} {unit}{}", if count == 1 { "" } else { "s" });
    match left {
        ..=0 => "expired".into(),
        1..3600 => plural((left + 59) / 60, "minute"),
        3600..86_400 => plural(left / 3600, "hour"),
        _ => plural(left / 86_400, "day"),
    }
}

fn invite_line(invite: &Value, now: i64) -> Option<String> {
    let code = invite["code"].as_str()?;
    let uses = invite["uses"].as_u64().unwrap_or(0);
    let most = match invite["max_uses"].as_u64() {
        Some(0) | None => "no limit".to_owned(),
        Some(most) => most.to_string(),
    };
    Some(format!("discord.gg/{code} · {} · used {uses} of {most}", expires(&invite["expires_at"], now)))
}

fn now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |time| time.as_secs() as i64)
}

/// The window's text for Discord's list of invites.
fn listed(answer: &str, now: i64) -> (usize, String) {
    let invites: Vec<String> = serde_json::from_str::<Value>(answer)
        .ok()
        .and_then(|value| value.as_array().map(|invites| invites.iter().filter_map(|invite| invite_line(invite, now)).collect()))
        .unwrap_or_default();
    match invites.len() {
        0 => (0, "You have no friend invites.".into()),
        count => (count, invites.join("\n")),
    }
}

struct Shared {
    host: Host,
    actions: Actions,
    desktop: Desktop,
    options: Options,
}

impl Shared {
    fn show(&self, body: &str, link: Option<&str>) {
        let buttons: &[&str] = if link.is_some() { &["Copy link"] } else { &[] };
        let outcome = self.desktop.show(&Dialog { title: WINDOW, body, markdown: false, buttons, image: None, active: None });
        if let (Ok(DialogOutcome::Button(0)), Some(link)) = (outcome, link)
            && self.desktop.set_clipboard_text(link).is_ok()
        {
            self.host.log(LogLevel::INFO, "copied a friend invite link");
        }
    }

    fn failed(&self, what: &str, status: Status) {
        self.host.log(LogLevel::WARN, &format!("could not {what}: status {status}"));
        self.show(&format!("Could not {what}. Discord did not answer as expected."), None);
    }

    fn run(&self, name: &str, code: &str) {
        match name {
            "create-friend-invite" => match self.actions.friend_invites(FRIEND_INVITES_CREATE, "") {
                Ok(answer) => {
                    let invite = serde_json::from_str::<Value>(&answer).unwrap_or(Value::Null);
                    let Some(line) = invite_line(&invite, now()) else {
                        return self.failed("make a friend invite", protoncord_phoenix_api::ERROR);
                    };
                    self.host.log(LogLevel::INFO, "created a friend invite");
                    let link = format!("https://discord.gg/{}", invite["code"].as_str().unwrap_or_default());
                    self.show(&line, Some(&link));
                }
                Err(status) => self.failed("make a friend invite", status),
            },
            "view-friend-invites" => match self.actions.friend_invites(FRIEND_INVITES_LIST, "") {
                Ok(answer) => {
                    let (count, text) = listed(&answer, now());
                    self.host.log(LogLevel::INFO, &format!("listed your friend invites: {count}"));
                    self.show(&text, None);
                }
                Err(status) => self.failed("list your friend invites", status),
            },
            "revoke-friend-invites" => {
                let code = code.trim().trim_start_matches("https://").trim_start_matches("discord.gg/");
                match self.actions.friend_invites(FRIEND_INVITES_REVOKE, code) {
                    Ok(_) => {
                        self.host.log(LogLevel::INFO, "revoked friend invites");
                        let text = if code.is_empty() { "Revoked all your friend invites.".to_owned() } else { format!("Revoked discord.gg/{code}.") };
                        self.show(&text, None);
                    }
                    Err(status) => self.failed("revoke friend invites", status),
                }
            }
            _ => {}
        }
    }
}

struct FriendInvites {
    shared: Arc<Shared>,
}

impl Plugin for FriendInvites {
    fn new(host: Host) -> Result<Self, Status> {
        let shared = Shared { host, actions: host.actions()?, desktop: host.desktop()?, options: Options::load(host, &[])? };
        Ok(Self { shared: Arc::new(shared) })
    }

    fn start(&mut self) -> Result<(), Status> {
        let shared = &self.shared;
        shared.options.publish(TITLE, DESCRIPTION)?;
        let mut rows = vec![Row::Section { title: "Commands".into(), subtitle: String::new() }];
        rows.extend(COMMANDS.iter().map(|command| Row::Text { title: format!("/{}", command.name), subtitle: command.description.to_owned() }));
        shared.options.set_extra(rows)?;
        let user = (&raw const self.shared).cast_mut().cast();
        // SAFETY: the plugin instance, and the Arc in it, outlive the
        // registration; the host drains events before dropping it.
        unsafe { shared.options.settings().set_handler(Some(on_setting), user)? };
        let commands = Arc::clone(shared);
        shared.host.commands()?.set(COMMANDS, move |invocation: &Invocation| {
            let (shared, name, code) = (Arc::clone(&commands), invocation.name.clone(), invocation.text("code").unwrap_or_default().to_owned());
            match commands.host.tasks().and_then(|tasks| tasks.spawn(move || shared.run(&name, &code))) {
                Ok(task) => task.detach(),
                Err(status) => commands.host.log(LogLevel::WARN, &format!("could not start /{}: status {status}", invocation.name)),
            }
            CommandReply::Nothing
        })
    }
}

unsafe extern "C" fn on_setting(user: *mut c_void, id: PcStr, _channel: u64, value: u8) {
    let _ = std::panic::catch_unwind(|| {
        // SAFETY: the user pointer is the plugin's `Arc<Shared>`.
        let shared = unsafe { &*user.cast::<Arc<Shared>>() };
        if let Ok(id) = unsafe { id.as_str() } {
            let _ = shared.options.handle(id, value);
        }
    });
}

export_plugin! {
    type: FriendInvites,
    id: "protonncord.friend-invites",
    name: "FriendInvites",
    version: "0.1.0",
    capabilities: ["commands", "actions", "desktop", "tasks", "settings", "storage"]
}

#[cfg(test)]
mod tests {
    use super::*;
    use protonncord_plugin_kit::serde_json::json;

    #[test]
    fn times_are_read_as_utc() {
        assert_eq!(seconds_of("1970-01-01T00:00:00+00:00"), Some(0));
        assert_eq!(seconds_of("2026-12-05T12:30:15.123456+00:00"), Some(1_796_473_815));
        assert_eq!(seconds_of("soon"), None);
    }

    #[test]
    fn invites_read_as_lines() {
        let now = seconds_of("2026-12-05T12:00:00+00:00").unwrap();
        let invite = json!({"code": "AbC", "uses": 1, "max_uses": 5, "expires_at": "2026-12-12T12:00:00+00:00"});
        assert_eq!(invite_line(&invite, now).as_deref(), Some("discord.gg/AbC · expires in 7 days · used 1 of 5"));
        let open = json!({"code": "x", "uses": 0, "max_uses": 0, "expires_at": "2026-12-05T12:30:00+00:00"});
        assert_eq!(invite_line(&open, now).as_deref(), Some("discord.gg/x · expires in 30 minutes · used 0 of no limit"));
        assert_eq!(listed("[]", now), (0, "You have no friend invites.".into()));
        assert_eq!(listed(&json!([invite, open]).to_string(), now).0, 2);
    }
}
