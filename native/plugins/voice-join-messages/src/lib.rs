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
    EVENT_VOICE_STATE, Event, Events, Host, LogLevel, NAMED_CHANNEL, NAMED_USER, PcStr, Plugin, Status, event_bit,
    export_plugin,
    options::{Opt, Options, Row},
};
use protonncord_plugin_kit::{
    Named, local_time,
    voice::{Change, Place, change},
};
use std::{
    collections::VecDeque,
    ffi::c_void,
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
};

const OPTIONS: &[Opt] = &[
    Opt::switch("leaves", "When they leave too", "", true),
    Opt::switch("same", "While you are in the same channel", "", false),
    Opt::people("allowed", "Only these people", ""),
    Opt::people("ignored", "Never these people", "Ignore Voice Joins"),
];

/// The most joins listed on the settings page.
const RECENT: usize = 20;
/// The most names written out in one notification.
const NAMED: usize = 5;

/// Whether somebody is announced: anybody picked, or else every friend,
/// but for those left out.
fn announced(user: u64, only: &[u64], never: &[u64], friend: impl FnOnce() -> bool) -> bool {
    !never.contains(&user) && if only.is_empty() { friend() } else { only.contains(&user) }
}

/// " with Ann, Bo and 2 more", or nothing for nobody the host has seen
/// there.
fn with_others(others: &[String]) -> String {
    let more = others.len().saturating_sub(NAMED);
    let mut names: Vec<String> = others.iter().take(NAMED).cloned().collect();
    if more > 0 {
        names.push(format!("{more} more"));
    }
    match names.as_slice() {
        [] => String::new(),
        [one] => format!(" with {one}"),
        [rest @ .., last] => format!(" with {} and {last}", rest.join(", ")),
    }
}

/// `text` with its first letter a capital, to start a notification.
fn capitalised(text: &str) -> String {
    let mut letters = text.chars();
    letters.next().map(|first| first.to_uppercase().chain(letters).collect()).unwrap_or_default()
}

struct Shared {
    host: Host,
    options: Options,
    /// What happened, and when, newest last.
    recent: Mutex<VecDeque<(String, String)>>,
    /// Logged once, when the first voice change arrives.
    seen: AtomicBool,
}

impl Shared {
    fn event(&self, event: &Event<'_>) {
        if !self.seen.swap(true, Ordering::AcqRel) {
            self.host.log(LogLevel::INFO, "voice changes are arriving");
        }
        let (voice, joined) = match change(event) {
            Some(Change::Joined(channel)) => (channel, true),
            Some(Change::Left(channel)) if self.options.on("leaves") => (channel, false),
            _ => return,
        };
        if event.user == event.account {
            return;
        }
        let Ok(events) = self.host.events() else { return };
        let person = named(&events, NAMED_USER, event.user);
        let friend = || person.as_ref().is_some_and(|person| person.kind == 1);
        if !announced(event.user, &self.options.ids("allowed"), &self.options.ids("ignored"), friend) {
            return;
        }
        let there = named(&events, NAMED_CHANNEL, voice).map(|channel| channel.voice).unwrap_or_default();
        let others: Vec<u64> = there.into_iter().filter(|&user| user != event.user).collect();
        if others.contains(&event.account) && !self.options.on("same") {
            return;
        }
        let name_of = |user: u64, known: Option<Named>| known.map_or_else(|| format!("User {user}"), |known| known.shown("User"));
        let name = name_of(event.user, person);
        let mut place = Place::of(events, voice, event.guild).to_string();
        let verb = if joined { "joined" } else { "left" };
        if joined {
            let names: Vec<String> = others.iter().map(|&user| name_of(user, named(&events, NAMED_USER, user))).collect();
            place += &with_others(&names);
        }
        if let Err(status) = events.notify(&format!("{name} {verb} voice"), &capitalised(&place), "", 0) {
            self.host.log(LogLevel::WARN, &format!("could not show a notification: status {status}"));
        }
        let mut recent = self.recent.lock().unwrap_or_else(PoisonError::into_inner);
        recent.push_back((format!("{name} {verb} {place}"), local_time()));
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
            rows.push(Row::Text { title: "Nobody has joined or left yet".into(), subtitle: String::new() });
        }
        rows.extend(recent.iter().rev().map(|(what, time)| Row::Text { title: what.clone(), subtitle: time.clone() }));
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
    capabilities: ["events", "settings", "storage"]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn friends_or_those_picked_are_announced() {
        assert!(announced(40, &[], &[], || true));
        assert!(!announced(40, &[], &[], || false));
        assert!(!announced(40, &[], &[40], || true));
        // Somebody picked need not be a friend.
        assert!(announced(40, &[40, 41], &[], || false));
        assert!(!announced(42, &[40, 41], &[], || true));
        assert!(!announced(40, &[40], &[40], || true));
    }

    #[test]
    fn others_are_written_out() {
        let names = |list: &[&str]| list.iter().map(|name| (*name).to_owned()).collect::<Vec<_>>();
        assert_eq!(with_others(&[]), "");
        assert_eq!(with_others(&names(&["Ann"])), " with Ann");
        assert_eq!(with_others(&names(&["Ann", "Bo", "Cy"])), " with Ann, Bo and Cy");
        let many = names(&["A", "B", "C", "D", "E", "F", "G"]);
        assert_eq!(with_others(&many), " with A, B, C, D, E and 2 more");
        assert_eq!(capitalised("a call"), "A call");
        assert_eq!(capitalised(""), "");
    }
}
