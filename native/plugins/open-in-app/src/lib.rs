//! OpenInApp: Vencord's plugin of the same name for Phoenix. Links to
//! Spotify, Steam, the Epic Games Store, TIDAL, Apple Music, VRChat and
//! Telegram open in their apps instead of the browser. The host makes the
//! app links; the plugin chooses the apps.

use protoncord_phoenix_api::{
    Client, Host, PcStr, Plugin, Status, TWEAK_OPEN_IN_APP, UNSUPPORTED, export_plugin,
    options::{Opt, Options},
};
use std::ffi::c_void;

/// Each app: its switch, and the name the host knows it by.
const APPS: &[(&str, &str)] = &[
    ("spotify", "spotify"),
    ("steam", "steam"),
    ("epic", "epic"),
    ("tidal", "tidal"),
    ("apple-music", "itunes"),
    ("vrchat", "vrcx"),
    ("telegram", "telegram"),
];

const OPTIONS: &[Opt] = &[
    Opt::section("Apps", "Their links open in the app"),
    Opt::switch("spotify", "Spotify", "open.spotify.com", true),
    Opt::switch("steam", "Steam", "Steam store and community", true),
    Opt::switch("epic", "Epic Games Launcher", "store.epicgames.com", true),
    Opt::switch("tidal", "TIDAL", "tidal.com", true),
    Opt::switch("apple-music", "iTunes", "music.apple.com", true),
    Opt::switch("vrchat", "VRCX", "vrchat.com", true),
    Opt::switch("telegram", "Telegram", "t.me", true),
];

/// The value for the host: the chosen apps, or `None` for none.
fn value(on: impl Fn(&str) -> bool) -> Option<String> {
    let apps: Vec<&str> = APPS.iter().filter(|(switch, _)| on(switch)).map(|(_, app)| *app).collect();
    (!apps.is_empty()).then(|| apps.join(","))
}

struct OpenInApp {
    client: Client,
    options: Options,
}

impl OpenInApp {
    fn apply(&self) -> Result<(), Status> {
        let result = match value(|id| self.options.on(id)) {
            Some(apps) => self.client.set(TWEAK_OPEN_IN_APP, &apps),
            None => self.client.clear(TWEAK_OPEN_IN_APP),
        };
        self.options.set_notice(match result {
            Err(UNSUPPORTED) => "This Phoenix build cannot open links in apps.",
            Err(_) => "Could not change how links open.",
            Ok(()) => "",
        });
        result
    }
}

impl Plugin for OpenInApp {
    fn new(host: Host) -> Result<Self, Status> {
        Ok(Self { client: host.client()?, options: Options::load(host, OPTIONS)? })
    }

    fn start(&mut self) -> Result<(), Status> {
        self.options.publish("OpenInApp", "Links to music, games and chats open in their apps instead of the browser.")?;
        // SAFETY: the plugin instance outlives the registration; the host
        // drains events before dropping it.
        unsafe { self.options.settings().set_handler(Some(on_event), (self as *mut Self).cast())? };
        match self.apply() {
            // Said on the page; the plugin stays on.
            Err(UNSUPPORTED) => Ok(()),
            result => result,
        }
    }
}

unsafe extern "C" fn on_event(user: *mut c_void, id: PcStr, _channel: u64, value: u8) {
    let _ = std::panic::catch_unwind(|| {
        // SAFETY: the user pointer is the plugin instance.
        let plugin = unsafe { &*user.cast::<OpenInApp>() };
        if let Ok(id) = unsafe { id.as_str() }
            && plugin.options.handle(id, value) == Ok(true)
        {
            let _ = plugin.apply();
        }
    });
}

export_plugin! {
    type: OpenInApp,
    id: "protonncord.open-in-app",
    name: "OpenInApp",
    version: "0.1.0",
    capabilities: ["client", "settings", "storage"]
}

#[cfg(test)]
mod tests {
    use super::value;

    #[test]
    fn the_value_names_the_chosen_apps() {
        assert_eq!(value(|_| true).as_deref(), Some("spotify,steam,epic,tidal,itunes,vrcx,telegram"));
        assert_eq!(value(|id| id == "apple-music" || id == "steam").as_deref(), Some("steam,itunes"));
        assert_eq!(value(|_| false), None);
    }
}
