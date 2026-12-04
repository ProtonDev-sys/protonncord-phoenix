//! SpotifyCrack: Vencord's plugin of the same name for Phoenix. Listen Along
//! without Spotify Premium, and no pausing Spotify while you talk.

use protoncord_phoenix_api::{
    Host, PcStr, Plugin, SPOTIFY_NO_AUTO_PAUSE, SPOTIFY_PREMIUM, Settings, SettingsItem, Spotify,
    Status, export_plugin,
};
use std::{
    ffi::c_void,
    sync::{Mutex, PoisonError},
};

const NAMESPACE: &str = "settings";

/// A switch, its stored key and the host flag behind it.
struct Toggle {
    id: &'static str,
    flag: u32,
    title: &'static str,
    subtitle: &'static str,
}

const OPTIONS: [Toggle; 2] = [
    Toggle {
        id: "premium",
        flag: SPOTIFY_PREMIUM,
        title: "Listen along without Premium",
        subtitle: "Applies when Spotify next updates, such as when you play something.",
    },
    Toggle {
        id: "no-auto-pause",
        flag: SPOTIFY_NO_AUTO_PAUSE,
        title: "Keep Spotify playing while you talk",
        subtitle: "In voice channels.",
    },
];

struct SpotifyCrack {
    host: Host,
    settings: Settings,
    spotify: Spotify,
    /// The `SPOTIFY_*` flags switched on.
    flags: Mutex<u32>,
}

impl SpotifyCrack {
    fn publish(&self, flags: u32, error: &str) -> Result<(), Status> {
        let mut items: Vec<SettingsItem<'_>> = OPTIONS
            .iter()
            .map(|option| SettingsItem::Switch {
                id: option.id,
                title: option.title,
                subtitle: option.subtitle,
                checked: flags & option.flag != 0,
            })
            .collect();
        if !error.is_empty() {
            items.push(SettingsItem::Text {
                title: "SpotifyCrack",
                subtitle: error,
            });
        }
        self.settings.set_items(&items)
    }

    fn save(&self, flags: u32) -> Result<(), Status> {
        let mut tx = self.host.storage()?.begin_write(NAMESPACE)?;
        tx.put(b"flags", flags.to_le_bytes())?;
        tx.commit()
    }

    fn toggle(&self, id: &str, on: bool) {
        let Some(option) = OPTIONS.iter().find(|option| option.id == id) else {
            return;
        };
        let mut flags = self.flags.lock().unwrap_or_else(PoisonError::into_inner);
        let next = if on { *flags | option.flag } else { *flags & !option.flag };
        let result = self.spotify.configure(next).and_then(|()| self.save(next));
        if result.is_ok() {
            *flags = next;
            let _ = self.publish(next, "");
        } else {
            let _ = self.spotify.configure(*flags);
            let _ = self.publish(*flags, "Could not change this setting.");
        }
    }
}

impl Plugin for SpotifyCrack {
    fn new(host: Host) -> Result<Self, Status> {
        let stored = host.storage()?.begin_read(NAMESPACE)?.get(b"flags")?;
        // Both on by default, as in Vencord and the old client.
        let flags = stored
            .and_then(|bytes| bytes.try_into().ok().map(u32::from_le_bytes))
            .unwrap_or(SPOTIFY_PREMIUM | SPOTIFY_NO_AUTO_PAUSE);
        Ok(Self {
            host,
            settings: host.settings()?,
            spotify: host.spotify()?,
            flags: Mutex::new(flags),
        })
    }

    fn start(&mut self) -> Result<(), Status> {
        let flags = *self.flags.lock().unwrap_or_else(PoisonError::into_inner);
        self.settings.publish_page(
            "SpotifyCrack",
            "For your linked Spotify account.",
        )?;
        self.publish(flags, "")?;
        // SAFETY: the plugin instance outlives the registration; the host
        // drains events before dropping it.
        unsafe {
            self.settings
                .set_handler(Some(on_action), (self as *mut Self).cast())?;
        }
        self.spotify.configure(flags)
    }
}

unsafe extern "C" fn on_action(user: *mut c_void, id: PcStr, _: u64, value: u8) {
    let _ = std::panic::catch_unwind(|| {
        // SAFETY: the user pointer is the plugin instance.
        let plugin = unsafe { &*user.cast::<SpotifyCrack>() };
        if let Ok(id) = unsafe { id.as_str() } {
            plugin.toggle(id, value != 0);
        }
    });
}

export_plugin! {
    type: SpotifyCrack,
    id: "protonncord.spotifycrack",
    name: "SpotifyCrack",
    version: "0.1.0",
    capabilities: ["spotify", "settings", "storage"]
}
