//! SpotifyShareCommands: Vencord's plugin of the same name for Phoenix.
//! `/track`, `/album` and `/artist` send the Spotify link of what you are
//! listening to, its album, or its first artist.
//!
//! What is playing comes from Spotify itself, through the account Discord
//! has linked (`protoncord.actions`' `now_playing`). That takes a moment and
//! Phoenix waits on a command, so each command asks on a task and posts the
//! link when the answer comes. With nothing playing, a window says so.

use protoncord_phoenix_api::{
    Actions, Command, CommandReply, DENIED, Desktop, Dialog, Host, INVALID_STATE, Invocation, LogLevel, NOT_FOUND, PcStr, Plugin,
    Status, export_plugin,
    options::{Options, Row},
};
use protonncord_plugin_kit::serde_json::{self, Value};
use std::{ffi::c_void, sync::Arc};

const TITLE: &str = "SpotifyShareCommands";
const DESCRIPTION: &str = "Sends links to what you are listening to on Spotify.";

const COMMANDS: &[Command<'static>] = &[
    Command { name: "track", description: "Sends the Spotify link of the song you are listening to", options: &[] },
    Command { name: "album", description: "Sends the Spotify link of its album", options: &[] },
    Command { name: "artist", description: "Sends the Spotify link of its artist", options: &[] },
];

/// The link a command sends, from `now_playing`'s JSON.
fn link(command: &str, track: &str) -> Option<String> {
    let track: Value = serde_json::from_str(track).ok()?;
    let url = match command {
        "track" => &track["url"],
        "album" => &track["album"]["url"],
        "artist" => &track["artists"][0]["url"],
        _ => return None,
    };
    url.as_str().filter(|url| url.starts_with("https://open.spotify.com/")).map(str::to_owned)
}

struct Shared {
    host: Host,
    actions: Actions,
    desktop: Desktop,
    options: Options,
}

impl Shared {
    fn tell(&self, body: &str) {
        let _ = self.desktop.show(&Dialog { title: "Spotify", body, markdown: false, buttons: &[], image: None, active: None });
    }

    fn share(&self, command: &str, channel: u64) {
        let track = match self.actions.now_playing() {
            Ok(track) => track,
            Err(NOT_FOUND) => {
                self.host.log(LogLevel::INFO, "nothing is playing on Spotify");
                return self.tell("You are not listening to anything on Spotify.");
            }
            Err(INVALID_STATE) => {
                self.host.log(LogLevel::INFO, "no Spotify account is linked");
                return self.tell("No Spotify account is linked to Discord, or Discord is still starting.");
            }
            Err(status) => {
                self.host.log(LogLevel::WARN, &format!("could not ask Spotify what is playing: status {status}"));
                return self.tell("Could not ask Spotify what is playing.");
            }
        };
        let Some(link) = link(command, &track) else {
            return self.tell("Spotify did not give a link for that.");
        };
        match self.actions.post(channel, &link, 0, 0) {
            Ok(_) => self.host.log(LogLevel::INFO, &format!("sent the {command}'s link")),
            Err(DENIED) => self.tell("Secure Messaging protects this conversation, so the link was not sent."),
            Err(status) => {
                self.host.log(LogLevel::WARN, &format!("could not send the link: status {status}"));
                self.tell("Could not send the link.");
            }
        }
    }
}

struct SpotifyShareCommands {
    shared: Arc<Shared>,
}

impl Plugin for SpotifyShareCommands {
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
            let (shared, name, channel) = (Arc::clone(&commands), invocation.name.clone(), invocation.channel);
            match commands.host.tasks().and_then(|tasks| tasks.spawn(move || shared.share(&name, channel))) {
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
    type: SpotifyShareCommands,
    id: "protonncord.spotify-share-commands",
    name: "SpotifyShareCommands",
    version: "0.1.0",
    capabilities: ["commands", "actions", "desktop", "tasks", "settings", "storage"]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_command_sends_its_link() {
        let track = r#"{"name":"Song","url":"https://open.spotify.com/track/1",
            "album":{"name":"Album","url":"https://open.spotify.com/album/2"},
            "artists":[{"name":"Band","url":"https://open.spotify.com/artist/3"}],"playing":true}"#;
        assert_eq!(link("track", track).as_deref(), Some("https://open.spotify.com/track/1"));
        assert_eq!(link("album", track).as_deref(), Some("https://open.spotify.com/album/2"));
        assert_eq!(link("artist", track).as_deref(), Some("https://open.spotify.com/artist/3"));
        assert_eq!(link("artist", r#"{"artists":[]}"#), None);
        assert_eq!(link("track", r#"{"url":"https://example.com/x"}"#), None);
    }
}
