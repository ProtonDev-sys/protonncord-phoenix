//! KeyboardSounds: Equicord's plugin of the same name for Phoenix. Plays
//! Opera GX or osu! sounds as you type in Phoenix's window.
//!
//! The plugin hands the pack's clips to the host as key sounds, and the
//! host plays one for each key pressed: the plugin is never told of keys.
//! The packs are Equicord's own, fetched once from its Equibored repository.

use protoncord_phoenix_api::{
    Host, LogLevel, PcStr, Plugin, SOUND_KEY_ARROW, SOUND_KEY_BACKSPACE, SOUND_KEY_CAPS_LOCK, SOUND_KEY_ENTER,
    SOUND_KEY_OTHER, Status, TaskHandle, export_plugin,
    options::{Opt, Options},
};
use protonncord_plugin_kit::{
    soon::Soon,
    sounds::{Clips, percent},
};
use std::{
    ffi::c_void,
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};

const OPTIONS: &[Opt] = &[
    // The ID is from when it was a switch.
    Opt::choice("osu", "Sounds", "", &["Opera GX", "osu!"], "Opera GX"),
    Opt::slider("volume", "Volume", (0.0, 100.0, 1.0), "%", "100"),
];

/// How long after a pack could not be fetched it is tried again.
const AGAIN: Duration = Duration::from_secs(60);

/// Each pack's clips under Equibored's sounds, by the keys they play for.
/// Opera GX has none for Caps Lock or the arrows, so those keys are silent
/// with it, as in the original.
const OPERA_GX: &[(u32, &str)] = &[
    (SOUND_KEY_OTHER, "keyboardSounds/operagx/click1.wav"),
    (SOUND_KEY_OTHER, "keyboardSounds/operagx/click2.wav"),
    (SOUND_KEY_OTHER, "keyboardSounds/operagx/click3.wav"),
    (SOUND_KEY_BACKSPACE, "keyboardSounds/operagx/backspace.wav"),
];
const OSU: &[(u32, &str)] = &[
    (SOUND_KEY_OTHER, "keyboardSounds/osu/key-press-1.mp3"),
    (SOUND_KEY_OTHER, "keyboardSounds/osu/key-press-2.mp3"),
    (SOUND_KEY_OTHER, "keyboardSounds/osu/key-press-3.mp3"),
    (SOUND_KEY_OTHER, "keyboardSounds/osu/key-press-4.mp3"),
    (SOUND_KEY_BACKSPACE, "keyboardSounds/osu/key-delete.mp3"),
    (SOUND_KEY_CAPS_LOCK, "keyboardSounds/osu/key-caps.mp3"),
    (SOUND_KEY_ENTER, "keyboardSounds/osu/key-confirm.mp3"),
    (SOUND_KEY_ARROW, "keyboardSounds/osu/key-movement.mp3"),
];

fn pack(osu: bool) -> &'static [(u32, &'static str)] {
    if osu { OSU } else { OPERA_GX }
}

struct Shared {
    host: Host,
    options: Options,
    clips: Clips,
    /// Keeps two loads from adding their sounds at once. Whether the page
    /// says that the last could not fetch its pack.
    loading: Mutex<bool>,
    again: Soon,
}

impl Shared {
    /// Gives the host the chosen pack's sounds at the chosen volume, in
    /// place of any it had. With `heard`, one plays, to say how it is.
    fn load(self: &Arc<Self>, heard: bool) {
        let mut told = self.loading.lock().unwrap_or_else(PoisonError::into_inner);
        let Ok(sound) = self.host.sound() else { return };
        let osu = self.options.text("osu") == "osu!";
        let volume = percent(&self.options.text("volume"), 100);
        let mut fetched = Vec::new();
        for (kind, path) in pack(osu) {
            match self.clips.get(path) {
                Ok(clip) => fetched.push((*kind, clip)),
                Err(why) => {
                    self.host.log(LogLevel::WARN, &format!("the pack is not complete: {why}"));
                    *told = true;
                    self.options.set_notice("The sounds could not be downloaded. Trying again every minute.");
                    let shared = Arc::clone(self);
                    self.again.ask(move || shared.load(false));
                    return;
                }
            }
        }
        if std::mem::take(&mut *told) {
            self.options.set_notice("");
        }
        let _ = sound.clear_key_sounds();
        for (kind, clip) in &fetched {
            if let Err(status) = sound.add_key_sound(*kind, clip, volume) {
                self.host.log(LogLevel::WARN, &format!("a key sound was not taken: status {status}"));
            }
        }
        if heard && let Some((_, clip)) = fetched.first() {
            let _ = sound.play(clip, volume, 0);
        }
        let name = if osu { "osu!" } else { "Opera GX" };
        self.host.log(LogLevel::INFO, &format!("{name} key sounds are on at {volume}%"));
    }

    fn reload(self: &Arc<Self>, heard: bool) {
        let shared = Arc::clone(self);
        let _ = self.host.tasks().and_then(|tasks| tasks.spawn(move || shared.load(heard))).map(TaskHandle::detach);
    }
}

struct KeyboardSounds {
    shared: Arc<Shared>,
}

impl Plugin for KeyboardSounds {
    fn new(host: Host) -> Result<Self, Status> {
        Ok(Self {
            shared: Arc::new(Shared {
                host,
                options: Options::load(host, OPTIONS)?,
                clips: Clips::new(host),
                loading: Mutex::new(false),
                again: Soon::new(host, AGAIN),
            }),
        })
    }

    fn start(&mut self) -> Result<(), Status> {
        let shared = &self.shared;
        shared.options.publish("KeyboardSounds", "Plays Opera GX or osu! sounds as you type.")?;
        let user = (&raw const self.shared).cast_mut().cast();
        // SAFETY: the plugin instance, and the Arc in it, outlive the
        // registration; the host drains settings events before dropping it.
        unsafe { shared.options.settings().set_handler(Some(on_setting), user)? };
        shared.reload(false);
        Ok(())
    }

    fn stop(&mut self) -> Result<(), Status> {
        if let Ok(sound) = self.shared.host.sound() {
            let _ = sound.clear_key_sounds();
            let _ = sound.stop();
        }
        Ok(())
    }
}

unsafe extern "C" fn on_setting(user: *mut c_void, id: PcStr, _channel: u64, value: u8) {
    let _ = std::panic::catch_unwind(|| {
        // SAFETY: the user pointer is the plugin's `Arc<Shared>`.
        let shared = unsafe { &*user.cast::<Arc<Shared>>() };
        if let Ok(id) = unsafe { id.as_str() }
            && shared.options.handle(id, value).unwrap_or(false)
        {
            shared.reload(true);
        }
    });
}

export_plugin! {
    type: KeyboardSounds,
    id: "protonncord.keyboard-sounds",
    name: "KeyboardSounds",
    version: "0.1.0",
    capabilities: ["sound", "net", "tasks", "settings", "storage"]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packs_are_equicords() {
        assert_eq!(pack(false).len(), 4);
        assert_eq!(pack(true).len(), 8);
        // Every key kind has an osu! sound; Opera GX has typing and Backspace.
        for kind in [SOUND_KEY_OTHER, SOUND_KEY_BACKSPACE, SOUND_KEY_CAPS_LOCK, SOUND_KEY_ENTER, SOUND_KEY_ARROW] {
            assert!(OSU.iter().any(|(each, _)| *each == kind));
        }
        assert!(OPERA_GX.iter().all(|(kind, path)| matches!(*kind, SOUND_KEY_OTHER | SOUND_KEY_BACKSPACE)
            && path.ends_with(".wav")));
        assert!(OSU.iter().all(|(_, path)| path.starts_with("keyboardSounds/osu/") && path.ends_with(".mp3")));
    }
}
