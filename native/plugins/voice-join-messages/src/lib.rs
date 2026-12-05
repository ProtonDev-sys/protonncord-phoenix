//! VoiceJoinMessages: Vencord's plugin of the same name for Phoenix. When
//! a friend joins a voice channel you get a notification saying where and
//! who else is there, and another when they leave. Vencord puts it in your
//! DM with them as a message only you see; Phoenix has no such messages, so
//! it is a notification and a line on the plugin's page.
//!
//! The host knows where people are in voice from the changes it has seen.
//! Phoenix does not tell it who was in voice when Discord started, so a
//! friend already there may be announced once, at their first change.

use protoncord_phoenix_api::{
    EVENT_VOICE_STATE, Event, Events, Host, LogLevel, NAMED_CHANNEL, NAMED_GUILD, NAMED_USER, PcStr, Plugin, Status,
    event_bit, export_plugin,
    options::{Opt, Options, Row},
};
use protonncord_plugin_kit::{Named, ids, local_time};
use std::{
    collections::VecDeque,
    ffi::c_void,
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
};

const OPTIONS: &[Opt] = &[
    Opt::section("Show", ""),
    Opt::switch("members", "Who else is there", "", true),
    Opt::switch("count", "How many others", "", false),
    Opt::switch("same", "When you are there too", "", false),
    Opt::switch("leaves", "When they leave", "", true),
    Opt::section("Friends", ""),
    Opt::text("allowed", "Only these", "User IDs, separated by commas; empty for all friends", ""),
    Opt::text("ignored", "Never these", "User IDs, separated by commas", ""),
];

/// The most joins listed on the settings page.
const RECENT: usize = 20;
/// The most names written out in one notification.
const NAMED: usize = 5;

/// What a voice change is.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Change {
    /// Into a channel, from none or from one the host has not seen.
    Joined(u64),
    /// Out of the channel the host saw them in.
    Left(u64),
    /// A move between channels, or nothing the plugin tells.
    Other,
}

fn change(channel: u64, previous: Option<&str>) -> Change {
    let previous = previous.and_then(|previous| previous.parse::<u64>().ok());
    match (channel, previous) {
        (0, Some(before)) if before != 0 => Change::Left(before),
        (0, _) => Change::Other,
        (_, None | Some(0)) => Change::Joined(channel),
        _ => Change::Other,
    }
}

/// Whether the options let this friend be announced.
fn allowed(user: u64, allowed: &str, ignored: &str) -> bool {
    let allowed = ids(allowed);
    !ids(ignored).contains(&user) && (allowed.is_empty() || allowed.contains(&user))
}

/// "with Ann, Bo and 2 others", or what the options ask for.
fn with_others(others: &[String], names: bool, count: bool) -> String {
    if others.is_empty() {
        return if names || count { ", nobody else is there".to_owned() } else { String::new() };
    }
    let mut text = String::new();
    if count {
        text += &format!(" with {} other{}", others.len(), if others.len() == 1 { "" } else { "s" });
    }
    if names {
        let shown: Vec<&str> = others.iter().take(NAMED).map(String::as_str).collect();
        let mut list = match shown.as_slice() {
            [one] => (*one).to_owned(),
            [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
            [] => String::new(),
        };
        if others.len() > NAMED {
            list = format!("{}, and {} more", shown.join(", "), others.len() - NAMED);
        }
        text += if count { ": " } else { " with " };
        text += &list;
    }
    text
}

struct Shared {
    host: Host,
    options: Options,
    recent: Mutex<VecDeque<String>>,
    /// Logged once, when the first voice change arrives.
    seen: AtomicBool,
}

impl Shared {
    fn event(&self, event: &Event<'_>) {
        if !self.seen.swap(true, Ordering::AcqRel) {
            self.host.log(LogLevel::INFO, "voice changes are arriving");
        }
        let (voice, joined) = match change(event.channel, event.previous) {
            Change::Joined(channel) => (channel, true),
            Change::Left(channel) if self.options.on("leaves") => (channel, false),
            _ => return,
        };
        if event.user == event.account {
            return;
        }
        let Ok(events) = self.host.events() else { return };
        let friend = named(&events, NAMED_USER, event.user);
        if friend.as_ref().map(|friend| friend.kind) != Some(1)
            || !allowed(event.user, &self.options.text("allowed"), &self.options.text("ignored"))
        {
            return;
        }
        let channel = named(&events, NAMED_CHANNEL, voice);
        let others: Vec<u64> =
            channel.as_ref().map(|channel| channel.voice.clone()).unwrap_or_default().into_iter().filter(|&user| user != event.user).collect();
        if others.contains(&event.account) && !self.options.on("same") {
            return;
        }
        let names: Vec<String> = others
            .iter()
            .map(|&user| named(&events, NAMED_USER, user).map_or_else(|| format!("User {user}"), |user| user.shown("User")))
            .collect();
        let name = friend.map_or_else(|| event.text.to_owned(), |friend| friend.shown("User"));
        let place = match (&channel, named(&events, NAMED_GUILD, event.guild)) {
            (Some(channel), Some(guild)) if !channel.name.is_empty() => format!("{} in {}", channel.name, guild.name),
            (Some(channel), None) if !channel.name.is_empty() => channel.name.clone(),
            (_, Some(guild)) => format!("a voice channel in {}", guild.name),
            _ => "a call".to_owned(),
        };
        let (body, verb) = if joined {
            (format!("Joined {place}{}", with_others(&names, self.options.on("members"), self.options.on("count"))), "joined")
        } else {
            (format!("Left {place}"), "left")
        };
        if let Err(status) = events.notify(&format!("{name} {verb} voice"), &body, "", 0) {
            self.host.log(LogLevel::WARN, &format!("could not show a notification: status {status}"));
        }
        let mut recent = self.recent.lock().unwrap_or_else(PoisonError::into_inner);
        recent.push_back(format!("{} · {name} · {body}", local_time()));
        while recent.len() > RECENT {
            recent.pop_front();
        }
        drop(recent);
        self.show();
    }

    fn show(&self) {
        let recent = self.recent.lock().unwrap_or_else(PoisonError::into_inner);
        let mut rows = vec![Row::Section { title: "Recent".into(), subtitle: String::new() }];
        if recent.is_empty() {
            rows.push(Row::Text { title: "No friend has joined or left voice yet".into(), subtitle: String::new() });
        }
        rows.extend(recent.iter().rev().map(|line| Row::Text { title: line.clone(), subtitle: String::new() }));
        drop(recent);
        let _ = self.options.set_extra(rows);
    }
}

fn named(events: &Events, kind: u32, id: u64) -> Option<Named> {
    (id != 0).then(|| events.lookup(kind, id).ok().and_then(|json| Named::parse(&json))).flatten()
}

struct VoiceJoinMessages {
    shared: Arc<Shared>,
}

impl Plugin for VoiceJoinMessages {
    fn new(host: Host) -> Result<Self, Status> {
        let shared =
            Shared { host, options: Options::load(host, OPTIONS)?, recent: Mutex::new(VecDeque::new()), seen: AtomicBool::new(false) };
        Ok(Self { shared: Arc::new(shared) })
    }

    fn start(&mut self) -> Result<(), Status> {
        let shared = &self.shared;
        shared.options.publish("VoiceJoinMessages", "Tells you when a friend joins or leaves a voice channel.")?;
        shared.show();
        let user = (&raw const self.shared).cast_mut().cast();
        // SAFETY: the plugin instance, and the Arc in it, outlive the
        // registration; the host drains events before dropping it.
        unsafe { shared.options.settings().set_handler(Some(on_setting), user)? };
        let events = Arc::clone(shared);
        shared.host.events()?.subscribe(event_bit(EVENT_VOICE_STATE), move |event| events.event(event))
    }

    fn stop(&mut self) -> Result<(), Status> {
        if let Ok(events) = self.shared.host.events() {
            let _ = events.unsubscribe();
        }
        Ok(())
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
    type: VoiceJoinMessages,
    id: "protonncord.voice-join-messages",
    name: "VoiceJoinMessages",
    version: "0.1.0",
    capabilities: ["events", "settings", "storage", "desktop"]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn joins_and_leaves_are_told_from_moves() {
        assert_eq!(change(11, Some("0")), Change::Joined(11));
        assert_eq!(change(11, None), Change::Joined(11));
        assert_eq!(change(11, Some("12")), Change::Other);
        assert_eq!(change(11, Some("11")), Change::Other);
        assert_eq!(change(0, Some("11")), Change::Left(11));
        // A leave from where the host never saw them is not told.
        assert_eq!(change(0, None), Change::Other);
        assert_eq!(change(0, Some("0")), Change::Other);
    }

    #[test]
    fn the_friend_lists_filter() {
        assert!(allowed(40, "", ""));
        assert!(!allowed(40, "", "40"));
        assert!(allowed(40, "40, 41", ""));
        assert!(!allowed(42, "40, 41", ""));
    }

    #[test]
    fn others_are_written_out() {
        let names = |list: &[&str]| list.iter().map(|name| (*name).to_owned()).collect::<Vec<_>>();
        assert_eq!(with_others(&[], true, false), ", nobody else is there");
        assert_eq!(with_others(&[], false, false), "");
        assert_eq!(with_others(&names(&["Ann"]), true, false), " with Ann");
        assert_eq!(with_others(&names(&["Ann", "Bo", "Cy"]), true, false), " with Ann, Bo and Cy");
        assert_eq!(with_others(&names(&["Ann", "Bo"]), true, true), " with 2 others: Ann and Bo");
        assert_eq!(with_others(&names(&["Ann"]), false, true), " with 1 other");
        let many = names(&["A", "B", "C", "D", "E", "F", "G"]);
        assert_eq!(with_others(&many, true, false), " with A, B, C, D, E, and 2 more");
    }
}
