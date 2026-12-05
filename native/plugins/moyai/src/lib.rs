//! Moyai: Equicord's plugin of the same name for Phoenix. Plays the 🗿
//! boom for each 🗿 in a message sent to the conversation you have open,
//! custom moyai emoji included, at most ten booms 300 ms apart.
//!
//! The boom is Equicord's own, fetched from its Equibored repository: the
//! MP3, or with HD the WAV. The original also booms for 🗿 reactions and
//! voice channel effects; events has neither yet.

use protoncord_phoenix_api::{
    EVENT_MESSAGE_CREATE, Event, Host, LogLevel, NAMED_USER, PcStr, Plugin, SOUND_FOCUSED_ONLY, Status, TaskHandle,
    event_bit,
    export_plugin,
    options::{Opt, Options},
};
use protonncord_plugin_kit::{
    Named,
    sounds::{Clips, percent},
};
use serde_json::Value;
use std::{ffi::c_void, sync::Arc, time::Duration};

const OPTIONS: &[Opt] = &[
    Opt::section("Boom", ""),
    Opt::text("volume", "Volume", "From 0 to 100", "50"),
    Opt::switch("hd", "HD", "The boom as WAV, a bigger download", false),
    Opt::switch("unfocused", "While Phoenix is behind", "Boom even when another window is in front", true),
    Opt::section("Leave out", ""),
    Opt::switch("bots", "Bots", "", true),
    Opt::switch("blocked", "Blocked users", "", true),
];

const MOYAI: &str = "🗿";
/// The most booms for one message.
const MOST: usize = 10;
const APART: Duration = Duration::from_millis(300);

/// The boom's path under Equibored's sounds.
fn boom_path(hd: bool) -> &'static str {
    if hd { "moyai/moyai.wav" } else { "moyai/moyai.mp3" }
}

/// Whether `text` starts with a custom moyai emoji, `<:moyai:id>` or
/// `<a:name_moai_x:id>`: a name holding "moyai" or "moai" and an ID of 17 to
/// 20 digits. Its length when it does.
fn custom_moyai(text: &str) -> Option<usize> {
    let rest = text.strip_prefix('<')?;
    let rest = rest.strip_prefix("a:").or_else(|| rest.strip_prefix(':'))?;
    let name_length = rest.find(|character: char| !(character.is_ascii_alphanumeric() || character == '_'))?;
    let name = rest[..name_length].to_ascii_lowercase();
    if !(name.contains("moyai") || name.contains("moai")) {
        return None;
    }
    let rest = rest[name_length..].strip_prefix(':')?;
    let digits = rest.find(|character: char| !character.is_ascii_digit())?;
    if !(17..=20).contains(&digits) || !rest[digits..].starts_with('>') {
        return None;
    }
    Some(text.len() - rest.len() + digits + 1)
}

/// How many booms a message's text makes: each 🗿 and each custom moyai,
/// at most ten.
fn booms(text: &str) -> usize {
    let mut count = text.matches(MOYAI).count();
    let mut at = 0;
    while let Some(found) = text[at..].find('<') {
        at += found;
        match custom_moyai(&text[at..]) {
            Some(length) => {
                count += 1;
                at += length;
            }
            None => at += 1,
        }
    }
    count.min(MOST)
}

struct Shared {
    host: Host,
    options: Options,
    clips: Clips,
}

impl Shared {
    fn event(self: &Arc<Self>, event: &Event<'_>) {
        let count = booms(event.text);
        if count == 0 {
            return;
        }
        // Only the conversation open now.
        let open = self.host.navigation().ok().and_then(|navigation| navigation.current().ok().flatten());
        if open != Some(event.channel) {
            return;
        }
        let message: Value = serde_json::from_str(event.json).unwrap_or(Value::Null);
        if self.options.on("bots") && message["author"]["bot"].as_bool() == Some(true) {
            return;
        }
        if self.options.on("blocked") && event.user != event.account && blocked(&self.host, event.user) {
            return;
        }
        let shared = Arc::clone(self);
        let _ = self.host.tasks().and_then(|tasks| tasks.spawn(move || shared.boom(count))).map(TaskHandle::detach);
    }

    fn boom(&self, count: usize) {
        let clip = match self.clips.get(boom_path(self.options.on("hd"))) {
            Ok(clip) => clip,
            Err(why) => {
                self.host.log(LogLevel::WARN, &format!("no boom: {why}"));
                return;
            }
        };
        let Ok(sound) = self.host.sound() else { return };
        let volume = percent(&self.options.text("volume"), 50);
        let flags = if self.options.on("unfocused") { 0 } else { SOUND_FOCUSED_ONLY };
        for at in 0..count {
            if at > 0 {
                std::thread::sleep(APART);
            }
            if let Err(status) = sound.play(&clip, volume, flags) {
                self.host.log(LogLevel::WARN, &format!("the boom did not play: status {status}"));
                return;
            }
        }
        self.host.log(LogLevel::INFO, &format!("boomed {count} time{}", if count == 1 { "" } else { "s" }));
    }
}

/// Whether the account blocked the user.
fn blocked(host: &Host, user: u64) -> bool {
    host.events()
        .ok()
        .and_then(|events| events.lookup(NAMED_USER, user).ok())
        .and_then(|json| Named::parse(&json))
        .is_some_and(|user| user.kind == 2)
}

struct Moyai {
    shared: Arc<Shared>,
}

impl Plugin for Moyai {
    fn new(host: Host) -> Result<Self, Status> {
        Ok(Self { shared: Arc::new(Shared { host, options: Options::load(host, OPTIONS)?, clips: Clips::new(host) }) })
    }

    fn start(&mut self) -> Result<(), Status> {
        let shared = &self.shared;
        shared.options.publish("Moyai", "Plays a 🗿 boom for each 🗿 sent in the conversation you have open.")?;
        let user = (&raw const self.shared).cast_mut().cast();
        // SAFETY: the plugin instance, and the Arc in it, outlive the
        // registration; the host drains events before dropping it.
        unsafe { shared.options.settings().set_handler(Some(on_setting), user)? };
        // The boom is fetched now, so the first plays at once.
        let fetch = Arc::clone(shared);
        shared
            .host
            .tasks()?
            .spawn(move || {
                if let Err(why) = fetch.clips.get(boom_path(fetch.options.on("hd"))) {
                    fetch.host.log(LogLevel::WARN, &format!("no boom yet: {why}"));
                }
            })?
            .detach();
        let events = Arc::clone(shared);
        shared.host.events()?.subscribe(event_bit(EVENT_MESSAGE_CREATE), move |event| events.event(event))
    }

    fn stop(&mut self) -> Result<(), Status> {
        if let Ok(events) = self.shared.host.events() {
            let _ = events.unsubscribe();
        }
        if let Ok(sound) = self.shared.host.sound() {
            let _ = sound.stop();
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
    type: Moyai,
    id: "protonncord.moyai",
    name: "Moyai",
    version: "0.1.0",
    capabilities: ["events", "navigation", "sound", "net", "tasks", "settings", "storage", "desktop"]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_moyai_booms_at_most_ten_times() {
        assert_eq!(booms("hello"), 0);
        assert_eq!(booms("🗿"), 1);
        assert_eq!(booms("🗿 and 🗿🗿"), 3);
        assert_eq!(booms(&"🗿".repeat(25)), MOST);
        assert_eq!(booms("<:moyai:123456789012345678> <a:Big_MOAI:12345678901234567890>"), 2);
        assert_eq!(booms("🗿<:moai:123456789012345678>"), 2);
    }

    #[test]
    fn only_moyai_emoji_with_real_ids_count() {
        assert_eq!(custom_moyai("<:moyai:123456789012345678>"), Some(27));
        assert_eq!(custom_moyai("<:moyai:123456789012345678> after"), Some(27));
        assert_eq!(custom_moyai("<:moai_happy:123456789012345678>"), Some(32));
        assert_eq!(custom_moyai("<:smile:123456789012345678>"), None);
        assert_eq!(custom_moyai("<:moyai:1234>"), None);
        assert_eq!(custom_moyai("<:moyai:123456789012345678"), None);
        assert_eq!(custom_moyai("<@123456789012345678>"), None);
        assert_eq!(custom_moyai("<b:moyai:123456789012345678>"), None);
        assert_eq!(booms("<<:moyai:123456789012345678>"), 1);
    }

    #[test]
    fn hd_takes_the_wav() {
        assert_eq!(boom_path(true), "moyai/moyai.wav");
        assert_eq!(boom_path(false), "moyai/moyai.mp3");
    }
}
