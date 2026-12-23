//! FriendCodes: Equicord's plugin of the same name for Phoenix. The
//! plugin's page lists your friend codes (Discord's friend invites) with
//! when each expires and how often it was used, copies one's link, makes a
//! new one and revokes one or all of them.
//!
//! The list is read once Phoenix has signed in, whenever a button of the
//! page is pressed, and every quarter of an hour for what changed elsewhere.

use protoncord_phoenix_api::{
    Actions, ERROR, FRIEND_INVITES_CREATE, FRIEND_INVITES_LIST, FRIEND_INVITES_REVOKE, Host, INVALID_STATE, LogLevel, NOT_FOUND, PcStr,
    Plugin, Status, TaskHandle, TimerAction, export_plugin,
    options::{Options, Row},
};
use protonncord_plugin_kit::invites::{self, Invite};
use std::{
    ffi::c_void,
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};

const TITLE: &str = "FriendCodes";
const DESCRIPTION: &str = "Makes, copies and revokes your friend codes, the links anyone can add you with.";
const MAKE: &str = "make";
const REVOKE: &str = "revoke";
/// The ID of the button that revokes one code, after which comes the code.
const REVOKE_ONE: &str = "revoke.";
/// The ID of the Copy button of a code, after which comes the code.
const COPY: &str = "copy.";
/// How often to try until the list was read, and to read it again then.
const UNTIL_READ: Duration = Duration::from_secs(5);
const EVERY: Duration = Duration::from_secs(900);
/// How many tries to sit out after one Discord refused.
const SIT_OUT: u32 = 11;

fn rows(codes: Option<&[Invite]>) -> Vec<Row> {
    let mut rows = vec![Row::Button {
        id: MAKE.into(),
        title: "Make a friend code".into(),
        subtitle: String::new(),
        label: "Make".into(),
    }];
    match codes {
        None => rows.push(Row::Text { title: "Your codes are not read yet".into(), subtitle: String::new() }),
        Some([]) => rows.push(Row::Text { title: "No friend codes".into(), subtitle: String::new() }),
        Some(codes) => {
            for code in codes {
                rows.push(Row::Button {
                    id: format!("{COPY}{}", code.code),
                    title: format!("discord.gg/{}", code.code),
                    subtitle: code.about.clone(),
                    label: "Copy".into(),
                });
                rows.push(
                    Row::Button {
                        id: format!("{REVOKE_ONE}{}", code.code),
                        title: "Revoke this code".into(),
                        subtitle: String::new(),
                        label: "Revoke".into(),
                    }
                    .under(),
                );
            }
            rows.push(Row::Button {
                id: REVOKE.into(),
                title: "Revoke all".into(),
                subtitle: String::new(),
                label: "Revoke".into(),
            });
        }
    }
    rows
}

/// How reading the list went.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Read {
    Done,
    /// Phoenix has not signed in.
    TooEarly,
    Refused,
}

struct Shared {
    host: Host,
    actions: Actions,
    options: Options,
    codes: Mutex<Option<Vec<Invite>>>,
}

impl Shared {
    fn show(&self) {
        let codes = self.codes.lock().unwrap_or_else(PoisonError::into_inner).clone();
        let _ = self.options.set_extra(rows(codes.as_deref()));
    }

    /// Says at the foot of the page that `what` could not be done.
    fn failed(&self, what: &str, status: Status) {
        self.host.log(LogLevel::WARN, &format!("could not {what}: status {status}"));
        self.options.set_notice(&format!("Discord did not {what}. Try again in a moment."));
    }

    /// Reads the list again and shows it. Codes read before stay when it
    /// cannot be.
    fn read(&self) -> Read {
        let answer = match self.actions.friend_invites(FRIEND_INVITES_LIST, "") {
            Ok(answer) => answer,
            Err(INVALID_STATE) => return Read::TooEarly,
            Err(status) => {
                self.failed("list your friend codes", status);
                return Read::Refused;
            }
        };
        let Some(found) = invites::list(&answer, invites::now()) else {
            self.failed("list your friend codes", ERROR);
            return Read::Refused;
        };
        self.host.log(LogLevel::INFO, &format!("listed your friend codes: {}", found.len()));
        *self.codes.lock().unwrap_or_else(PoisonError::into_inner) = Some(found);
        self.options.set_notice("");
        self.show();
        Read::Done
    }

    /// Makes or revokes codes, and lists what there is then.
    fn change(&self, action: u32, code: &str, what: &str, done: &str) {
        match self.actions.friend_invites(action, code) {
            Ok(_) => {
                self.host.log(LogLevel::INFO, done);
                self.read();
            }
            // It expired, or was revoked elsewhere: the list shows so.
            Err(NOT_FOUND) if !code.is_empty() => {
                self.read();
            }
            Err(status) => self.failed(what, status),
        }
    }

    fn event(&self, id: &str) {
        if id == MAKE {
            self.change(FRIEND_INVITES_CREATE, "", "make a friend code", "made a friend code");
        } else if id == REVOKE {
            self.change(FRIEND_INVITES_REVOKE, "", "revoke your friend codes", "revoked your friend codes");
        } else if let Some(code) = id.strip_prefix(REVOKE_ONE).filter(|code| invites::is_code(code)) {
            self.change(FRIEND_INVITES_REVOKE, code, "revoke that code", "revoked a friend code");
        } else if let Some(code) = id.strip_prefix(COPY) {
            let codes = self.codes.lock().unwrap_or_else(PoisonError::into_inner);
            let Some(link) = codes.iter().flatten().find(|own| own.code == code).map(Invite::link) else { return };
            drop(codes);
            match self.host.desktop().and_then(|desktop| desktop.set_clipboard_text(&link)) {
                Ok(()) => {
                    self.host.log(LogLevel::INFO, "copied a friend code");
                    self.read();
                }
                Err(_) => self.options.set_notice("This plugin cannot copy: allow it to use the clipboard."),
            }
        }
    }
}

struct FriendCodes {
    shared: Arc<Shared>,
    /// What reads the list at first, and what reads it again.
    timers: Vec<TaskHandle>,
}

impl Plugin for FriendCodes {
    fn new(host: Host) -> Result<Self, Status> {
        let shared = Shared { host, actions: host.actions()?, options: Options::load(host, &[])?, codes: Mutex::new(None) };
        Ok(Self { shared: Arc::new(shared), timers: Vec::new() })
    }

    fn start(&mut self) -> Result<(), Status> {
        let shared = &self.shared;
        shared.options.publish(TITLE, DESCRIPTION)?;
        shared.show();
        let user = (&raw const self.shared).cast_mut().cast();
        // SAFETY: the plugin instance, and the Arc in it, outlive the
        // registration; the host drains events before dropping it.
        unsafe { shared.options.settings().set_handler(Some(on_event), user)? };
        let tasks = shared.host.tasks()?;
        let reader = Arc::clone(shared);
        let mut sit_out = 0;
        self.timers.push(tasks.every(Duration::from_secs(1), UNTIL_READ, move || {
            if sit_out > 0 {
                sit_out -= 1;
                return TimerAction::Continue;
            }
            match reader.read() {
                Read::Done => return TimerAction::Stop,
                Read::TooEarly => {}
                Read::Refused => sit_out = SIT_OUT,
            }
            TimerAction::Continue
        })?);
        let reader = Arc::clone(shared);
        self.timers.push(tasks.every(EVERY, EVERY, move || {
            reader.read();
            TimerAction::Continue
        })?);
        Ok(())
    }

    fn stop(&mut self) -> Result<(), Status> {
        self.timers.clear();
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
    use protonncord_plugin_kit::serde_json::{self, Value};

    #[test]
    fn the_page_has_copy_buttons_and_revoke_only_with_codes() {
        let none = rows(Some(&[]));
        assert_eq!(none.len(), 2);
        let one = [Invite { code: "abc".into(), about: "x".into() }];
        let shown = rows(Some(&one));
        assert!(matches!(&shown[1], Row::Button { id, title, .. } if id == "copy.abc" && title == "discord.gg/abc"));
        // One code is revoked from a row folded under it.
        let Row::Under(under) = &shown[2] else { panic!() };
        assert!(matches!(&**under, Row::Button { id, .. } if id == "revoke.abc"));
        assert!(matches!(&shown[3], Row::Button { id, .. } if id == REVOKE));
    }

    #[test]
    fn the_manifest_matches_the_published_page() {
        let manifest: Value = serde_json::from_str(include_str!("../plugin.json")).unwrap();
        assert_eq!(manifest["description"], DESCRIPTION);
        assert_eq!(manifest["settings"]["description"], DESCRIPTION);
        let items = manifest["settings"]["items"].as_array().unwrap();
        let Row::Button { id, title, subtitle, label } = &rows(None)[0] else { panic!() };
        assert_eq!((items[0]["id"].as_str(), items[0]["title"].as_str()), (Some(id.as_str()), Some(title.as_str())));
        assert_eq!((items[0]["subtitle"].as_str().unwrap_or(""), items[0]["label"].as_str()), (subtitle.as_str(), Some(label.as_str())));
        assert_eq!(manifest["capabilities"], serde_json::json!(["actions", "settings", "storage", "desktop", "tasks"]));
    }
}
