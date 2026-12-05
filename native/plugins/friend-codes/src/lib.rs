//! FriendCodes: Equicord's plugin of the same name for Phoenix. The
//! plugin's page lists your friend codes (Discord's friend invites) with
//! when each expires and how often it was used, copies one's link, makes a
//! new one and revokes them all.
//!
//! The list is read once Phoenix has signed in, after each change the
//! plugin makes, and every five minutes.

use protoncord_phoenix_api::{
    Actions, FRIEND_INVITES_CREATE, FRIEND_INVITES_LIST, FRIEND_INVITES_REVOKE, Host, INVALID_STATE, LogLevel, PcStr, Plugin, Status,
    TaskHandle, TimerAction, export_plugin,
    options::{Options, Row},
};
use serde_json::Value;
use std::{
    ffi::c_void,
    sync::{Arc, Mutex, PoisonError},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const TITLE: &str = "FriendCodes";
const DESCRIPTION: &str = "Makes, copies and revokes your friend codes, the links anyone can add you with.";
const MAKE: &str = "make";
const REVOKE: &str = "revoke";
/// The ID of the Copy button of a code, after which comes the code.
const COPY: &str = "copy.";
/// How often the list is read again.
const EVERY: Duration = Duration::from_secs(300);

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

/// How long until `time`, in words.
fn expires(time: &Value, now: i64) -> String {
    let Some(at) = time.as_str().and_then(seconds_of) else { return "Never expires".into() };
    let left = at - now;
    let plural = |count: i64, unit: &str| format!("Expires in {count} {unit}{}", if count == 1 { "" } else { "s" });
    match left {
        ..=0 => "Expired".into(),
        1..3600 => plural((left + 59) / 60, "minute"),
        3600..86_400 => plural((left + 1800) / 3600, "hour"),
        _ => plural((left + 43_200) / 86_400, "day"),
    }
}

/// A friend code as the page shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Code {
    code: String,
    about: String,
}

/// A code is letters and digits; anything else is not listed.
fn is_code(code: &str) -> bool {
    !code.is_empty() && code.len() <= 32 && code.bytes().all(|byte| byte.is_ascii_alphanumeric())
}

fn code(invite: &Value, now: i64) -> Option<Code> {
    let code = invite["code"].as_str().filter(|code| is_code(code))?;
    let uses = invite["uses"].as_u64().unwrap_or(0);
    let used = match invite["max_uses"].as_u64() {
        Some(0) | None => format!("used {uses} times"),
        Some(most) => format!("used {uses} of {most}"),
    };
    Some(Code { code: code.to_owned(), about: format!("{} · {used}", expires(&invite["expires_at"], now)) })
}

/// Discord's list of friend invites, as the page shows them.
fn codes(answer: &str, now: i64) -> Option<Vec<Code>> {
    let invites: Value = serde_json::from_str(answer).ok()?;
    Some(invites.as_array()?.iter().filter_map(|invite| code(invite, now)).collect())
}

fn rows(codes: Option<&[Code]>) -> Vec<Row> {
    let mut rows = vec![Row::Button {
        id: MAKE.into(),
        title: "Make a friend code".into(),
        subtitle: "A link anyone can add you with".into(),
        label: "Make".into(),
    }];
    match codes {
        None => rows.push(Row::Text { title: "Your codes are not read yet".into(), subtitle: String::new() }),
        Some([]) => rows.push(Row::Text { title: "None".into(), subtitle: "You have no friend codes".into() }),
        Some(codes) => {
            for code in codes {
                rows.push(Row::Button {
                    id: format!("{COPY}{}", code.code),
                    title: format!("discord.gg/{}", code.code),
                    subtitle: code.about.clone(),
                    label: "Copy".into(),
                });
            }
            rows.push(Row::Button {
                id: REVOKE.into(),
                title: "Revoke all".into(),
                subtitle: "No one can use them any more".into(),
                label: "Revoke".into(),
            });
        }
    }
    rows
}

fn now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |time| time.as_secs() as i64)
}

struct Shared {
    host: Host,
    actions: Actions,
    options: Options,
    codes: Mutex<Option<Vec<Code>>>,
    /// When the list was last read.
    read_at: Mutex<Option<Instant>>,
}

impl Shared {
    fn show(&self) {
        let codes = self.codes.lock().unwrap_or_else(PoisonError::into_inner).clone();
        let _ = self.options.set_extra(rows(codes.as_deref()));
    }

    /// Reads the list again and shows it.
    fn read(&self) {
        match self.actions.friend_invites(FRIEND_INVITES_LIST, "") {
            Ok(answer) => {
                let found = codes(&answer, now());
                let count = found.as_ref().map_or(0, Vec::len);
                *self.codes.lock().unwrap_or_else(PoisonError::into_inner) = found;
                self.options.set_notice("");
                self.host.log(LogLevel::INFO, &format!("listed your friend codes: {count}"));
            }
            // Phoenix has not signed in yet: the timer asks again.
            Err(INVALID_STATE) => return,
            Err(status) => {
                self.host.log(LogLevel::WARN, &format!("could not list your friend codes: status {status}"));
                self.options.set_notice("Could not read your friend codes. Discord did not answer as expected.");
            }
        }
        *self.read_at.lock().unwrap_or_else(PoisonError::into_inner) = Some(Instant::now());
        self.show();
    }

    /// Reads the list when it was never read or was read long ago.
    fn read_if_old(&self) {
        let old = self.read_at.lock().unwrap_or_else(PoisonError::into_inner).is_none_or(|at| at.elapsed() >= EVERY);
        if old {
            self.read();
        }
    }

    fn event(&self, id: &str) {
        match id {
            MAKE => match self.actions.friend_invites(FRIEND_INVITES_CREATE, "") {
                Ok(_) => {
                    self.host.log(LogLevel::INFO, "made a friend code");
                    self.read();
                }
                Err(status) => {
                    self.host.log(LogLevel::WARN, &format!("could not make a friend code: status {status}"));
                    self.options.set_notice("Could not make a friend code. Discord did not answer as expected.");
                }
            },
            REVOKE => match self.actions.friend_invites(FRIEND_INVITES_REVOKE, "") {
                Ok(_) => {
                    self.host.log(LogLevel::INFO, "revoked your friend codes");
                    self.read();
                }
                Err(status) => {
                    self.host.log(LogLevel::WARN, &format!("could not revoke your friend codes: status {status}"));
                    self.options.set_notice("Could not revoke your friend codes. Discord did not answer as expected.");
                }
            },
            _ => {
                let Some(code) = id.strip_prefix(COPY).filter(|code| is_code(code)) else { return };
                let copied = self.host.desktop().and_then(|desktop| desktop.set_clipboard_text(&format!("https://discord.gg/{code}")));
                match copied {
                    Ok(()) => self.host.log(LogLevel::INFO, "copied a friend code"),
                    Err(_) => self.options.set_notice("This plugin cannot copy: allow it to use the clipboard."),
                }
            }
        }
    }
}

struct FriendCodes {
    shared: Arc<Shared>,
    timer: Option<TaskHandle>,
}

impl Plugin for FriendCodes {
    fn new(host: Host) -> Result<Self, Status> {
        let shared =
            Shared { host, actions: host.actions()?, options: Options::load(host, &[])?, codes: Mutex::new(None), read_at: Mutex::new(None) };
        Ok(Self { shared: Arc::new(shared), timer: None })
    }

    fn start(&mut self) -> Result<(), Status> {
        let shared = &self.shared;
        shared.options.publish(TITLE, DESCRIPTION)?;
        shared.show();
        let user = (&raw const self.shared).cast_mut().cast();
        // SAFETY: the plugin instance, and the Arc in it, outlive the
        // registration; the host drains events before dropping it.
        unsafe { shared.options.settings().set_handler(Some(on_event), user)? };
        let reader = Arc::clone(shared);
        self.timer = Some(shared.host.tasks()?.every(Duration::from_secs(1), Duration::from_secs(5), move || {
            reader.read_if_old();
            TimerAction::Continue
        })?);
        Ok(())
    }

    fn stop(&mut self) -> Result<(), Status> {
        self.timer = None;
        Ok(())
    }
}

unsafe extern "C" fn on_event(user: *mut c_void, id: PcStr, _channel: u64, _value: u8) {
    let _ = std::panic::catch_unwind(|| {
        // SAFETY: the user pointer is the plugin's `Arc<Shared>`.
        let shared = unsafe { &*user.cast::<Arc<Shared>>() };
        if let Ok(id) = unsafe { id.as_str() } {
            shared.event(id);
        }
    });
}

export_plugin! {
    type: FriendCodes,
    id: "protonncord.friend-codes",
    name: "FriendCodes",
    version: "0.1.0",
    capabilities: ["actions", "settings", "storage", "desktop", "tasks"]
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 1_765_000_000;

    #[test]
    fn codes_are_listed_with_when_they_expire_and_their_uses() {
        let answer = r#"[{"code":"abc123","uses":1,"max_uses":5,"expires_at":"2025-12-12T05:46:40+00:00"},
            {"code":"forever","uses":0,"max_uses":0,"expires_at":null},
            {"code":"../bad","uses":0}]"#;
        let codes = codes(answer, NOW).unwrap();
        assert_eq!(codes.len(), 2);
        assert_eq!(codes[0].about, "Expires in 6 days · used 1 of 5");
        assert_eq!(codes[1].about, "Never expires · used 0 times");
        assert_eq!(super::codes("{}", NOW), None);
    }

    #[test]
    fn the_page_has_copy_buttons_and_revoke_only_with_codes() {
        let none = rows(Some(&[]));
        assert_eq!(none.len(), 2);
        let one = [Code { code: "abc".into(), about: "x".into() }];
        let shown = rows(Some(&one));
        assert!(matches!(&shown[1], Row::Button { id, title, .. } if id == "copy.abc" && title == "discord.gg/abc"));
        assert!(matches!(&shown[2], Row::Button { id, .. } if id == REVOKE));
    }

    #[test]
    fn the_manifest_matches_the_published_page() {
        let manifest: Value = serde_json::from_str(include_str!("../plugin.json")).unwrap();
        assert_eq!(manifest["description"], DESCRIPTION);
        assert_eq!(manifest["settings"]["description"], DESCRIPTION);
        let items = manifest["settings"]["items"].as_array().unwrap();
        let Row::Button { id, title, subtitle, label } = &rows(None)[0] else { panic!() };
        assert_eq!((items[0]["id"].as_str(), items[0]["title"].as_str()), (Some(id.as_str()), Some(title.as_str())));
        assert_eq!((items[0]["subtitle"].as_str(), items[0]["label"].as_str()), (Some(subtitle.as_str()), Some(label.as_str())));
        assert_eq!(manifest["capabilities"], serde_json::json!(["actions", "settings", "storage", "desktop", "tasks"]));
    }
}
