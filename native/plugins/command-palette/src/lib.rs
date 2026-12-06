//! CommandPalette: Equicord's plugin of the same name for Phoenix. A
//! shortcut (Ctrl+Shift+P at first) opens a palette over Phoenix's window
//! to search and run actions: move chat to its newest or first message,
//! copy the open channel's ID or link, or switch theme.

use protoncord_phoenix_api::{
    Host, LogLevel, NAMED_CHANNEL, OverlayEvent, PcStr, Plugin, Pressed, Status, export_plugin,
    options::{Opt, Options},
};
use protonncord_plugin_kit::{
    Named,
    palette::{self, Entry, Shown},
};
use serde_json::Value;
use std::{ffi::c_void, sync::Arc};

const TITLE: &str = "CommandPalette";
const DESCRIPTION: &str = "Search and run actions from a palette over Phoenix's window.";
const OPTIONS: &[Opt] = &[
    Opt::section("Palette", ""),
    Opt::text("keys", "Shortcut", "Opens the palette", "Ctrl+Shift+P"),
    Opt::switch("themes", "Themes", "To switch to", true),
];

/// The actions on the open channel, by ID, with their titles.
const ACTIONS: &[(&str, &str)] = &[
    ("newest", "Go to the newest messages"),
    ("first", "Go to the first message"),
    ("copy-id", "Copy the channel's ID"),
    ("copy-link", "Copy a link to the channel"),
];

/// A link to a channel, as Discord writes one.
fn link(guild: u64, channel: u64) -> String {
    if guild == 0 {
        format!("https://discord.com/channels/@me/{channel}")
    } else {
        format!("https://discord.com/channels/{guild}/{channel}")
    }
}

/// The themes as entries, `t:<id>` each, from `Theme::read`.
fn themes(report: &str) -> Vec<Entry> {
    let report: Value = serde_json::from_str(report).unwrap_or(Value::Null);
    let active = report["active"].as_str();
    let mut entries = vec![Entry::new("t:", "Theme: Discord's own", if active.is_none() { "In use" } else { "Theme" })];
    for theme in report["themes"].as_array().into_iter().flatten() {
        let (Some(id), Some(name)) = (theme["id"].as_str(), theme["name"].as_str()) else { continue };
        entries.push(Entry::new(format!("t:{id}"), format!("Theme: {name}"), if active == Some(id) { "In use" } else { "Theme" }));
    }
    entries
}

struct Shared {
    host: Host,
    options: Options,
    shown: Shown,
}

impl Shared {
    fn entries(&self) -> Vec<Entry> {
        let open = self.host.navigation().and_then(|navigation| navigation.current()).ok().flatten();
        let mut entries: Vec<Entry> = Vec::new();
        if open.is_some() {
            entries.extend(ACTIONS.iter().map(|(id, title)| Entry::new(*id, *title, "This channel")));
        }
        if self.options.on("themes")
            && let Ok(report) = self.host.theme().and_then(|theme| theme.read())
        {
            entries.extend(themes(&report));
        }
        entries
    }

    fn pressed(&self, pressed: &Pressed<'_>) {
        if pressed.released() {
            return;
        }
        if self.shown.is_open() {
            self.shown.close();
            return;
        }
        if let Err(status) = self.shown.open("Search for an action", self.entries()) {
            self.host.log(LogLevel::WARN, &format!("the palette could not open: status {status}"));
        }
    }

    fn on_palette(&self, event: &OverlayEvent<'_>) {
        if let Some(id) = self.shown.event(event) {
            self.run(&id);
        }
    }

    fn run(&self, id: &str) {
        let open = self.host.navigation().and_then(|navigation| navigation.current()).ok().flatten().unwrap_or(0);
        let done = match id {
            "newest" => self.host.chat().and_then(|chat| chat.jump(open, 0)).map(|()| "went to the newest messages"),
            "first" => self.host.chat().and_then(|chat| chat.jump(open, open)).map(|()| "went to the first message"),
            "copy-id" => {
                self.host.desktop().and_then(|desktop| desktop.set_clipboard_text(&open.to_string())).map(|()| "copied the channel's ID")
            }
            "copy-link" => {
                let guild = self
                    .host
                    .events()
                    .and_then(|events| events.lookup(NAMED_CHANNEL, open))
                    .ok()
                    .and_then(|json| Named::parse(&json))
                    .map_or(0, |channel| channel.guild);
                self.host.desktop().and_then(|desktop| desktop.set_clipboard_text(&link(guild, open))).map(|()| "copied a link to the channel")
            }
            _ => match id.strip_prefix("t:") {
                Some(theme) => self.host.theme().and_then(|api| api.select(theme)).map(|()| "switched theme"),
                None => return,
            },
        };
        match done {
            Ok(what) => self.host.log(LogLevel::INFO, what),
            Err(status) => self.host.log(LogLevel::WARN, &format!("an action did not run: status {status}")),
        }
    }

    /// Takes the chord the option names.
    fn chord(&self) {
        let keys = self.options.text("keys");
        let notice = palette::set_chord(self.host, "open", &keys, "Opens the palette");
        self.options.set_notice(notice.as_deref().unwrap_or(""));
    }
}

struct CommandPalette {
    shared: Arc<Shared>,
}

impl Plugin for CommandPalette {
    fn new(host: Host) -> Result<Self, Status> {
        let options = Options::load(host, OPTIONS)?;
        Ok(Self { shared: Arc::new(Shared { host, options, shown: Shown::new(host, "palette") }) })
    }

    fn start(&mut self) -> Result<(), Status> {
        let shared = &self.shared;
        shared.options.publish(TITLE, DESCRIPTION)?;
        let user = (&raw const self.shared).cast_mut().cast();
        // SAFETY: the plugin instance, and the Arc in it, outlive the
        // registration; the host drains events before dropping it.
        unsafe { shared.options.settings().set_handler(Some(on_setting), user)? };
        let palette = Arc::clone(shared);
        shared.host.overlay()?.set_handler(move |event| palette.on_palette(event))?;
        let keys = Arc::clone(shared);
        shared.host.shortcuts()?.set_handler(move |pressed| keys.pressed(pressed))?;
        palette::follow_names(shared.host)?;
        shared.chord();
        Ok(())
    }

    fn stop(&mut self) -> Result<(), Status> {
        self.shared.shown.close();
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
        let Ok(id) = (unsafe { id.as_str() }) else { return };
        if let Ok(true) = shared.options.handle(id, value)
            && id == "keys.change"
        {
            shared.chord();
        }
    });
}

export_plugin! {
    type: CommandPalette,
    id: "protonncord.command-palette",
    name: "CommandPalette",
    version: "0.1.0",
    capabilities: ["overlay", "shortcuts", "chat", "navigation", "events", "theme", "settings", "storage", "desktop"]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_name_the_server_or_dms() {
        assert_eq!(link(0, 5), "https://discord.com/channels/@me/5");
        assert_eq!(link(7, 5), "https://discord.com/channels/7/5");
    }

    #[test]
    fn themes_are_listed_with_the_one_in_use() {
        let entries = themes(r#"{"active":"orchid","themes":[{"id":"orchid","name":"Orchid"},{"id":"moss","name":"Moss"}]}"#);
        let titles: Vec<(&str, &str)> = entries.iter().map(|entry| (entry.title.as_str(), entry.detail.as_str())).collect();
        assert_eq!(titles, [("Theme: Discord's own", "Theme"), ("Theme: Orchid", "In use"), ("Theme: Moss", "Theme")]);
        assert_eq!(entries[1].id, "t:orchid");
    }
}
