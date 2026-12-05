//! CustomSounds: Vencord's plugin of the same name for Phoenix. Any of the
//! sounds Phoenix lists in its settings plays a file the user chose
//! instead, through `protoncord.audio`.
//!
//! A chosen file is copied into the plugin's own folder as
//! `sounds/<sound>.<kind>`, with its original name kept in `sounds.json`
//! for the settings page, and given to Phoenix again each time the plugin
//! starts. A sound also replaces its holiday and sound pack versions, so
//! the choice holds whichever pack is on.

use protoncord_phoenix_api::{
    Audio, Host, LogLevel, PcStr, Plugin, Settings, SettingsItem, Status, export_plugin, sound_kind,
};
use protonncord_plugin_kit::serde_json::{self, Map, Value};
use std::{
    ffi::c_void,
    fs,
    path::{Path, PathBuf},
    sync::{Mutex, PoisonError},
};

/// A sound as Phoenix's settings list it.
struct Sound {
    /// Phoenix's name for it, its file's name without `.mp3`.
    name: &'static str,
    title: &'static str,
    /// Its versions in sound packs and holiday sounds.
    versions: &'static [&'static str],
}

const fn sound(name: &'static str, title: &'static str, versions: &'static [&'static str]) -> Sound {
    Sound { name, title, versions }
}

/// Sections of the page, each with its sounds, as Phoenix's settings
/// order them.
const SECTIONS: &[(&str, &[Sound])] = &[
    ("Notifications", &[
        sound("message1", "New Message", &["asmr_message1", "bit_message1", "bop_message1", "ducky_message1", "lofi_message1", "halloween_message1"]),
        sound("message3", "New Message in the channel I'm reading", &[]),
        sound("call_ringing", "Incoming Ring", &["call_ringing_beat", "call_ringing_snow_halation", "halloween_call_ringing", "winter_call_ringing"]),
    ]),
    ("Voice and video", &[
        sound("deafen", "Deafen", &["halloween_deafen", "winter_deafen"]),
        sound("undeafen", "Undeafen", &["halloween_undeafen", "winter_undeafen"]),
        sound("mute", "Mute", &["halloween_mute", "winter_mute"]),
        sound("unmute", "Unmute", &["halloween_unmute", "winter_unmute"]),
        sound("camera_on", "Camera On", &[]),
        sound("camera_off", "Camera Off", &[]),
        sound("disconnect", "Voice Disconnected", &["halloween_disconnect", "winter_disconnect"]),
        sound("ptt_start", "PTT Activate", &[]),
        sound("ptt_stop", "PTT Deactivate", &[]),
        sound("user_join", "User Join", &["halloween_user_join", "winter_user_join"]),
        sound("user_leave", "User Leave", &["halloween_user_leave", "winter_user_leave"]),
        sound("user_moved", "User Moved", &[]),
        sound("call_calling", "Outgoing Ring", &["halloween_call_calling", "winter_call_calling"]),
        sound("stream_started", "Stream Started", &[]),
        sound("stream_ended", "Stream Stopped", &[]),
        sound("stream_user_joined", "Viewer Join", &[]),
        sound("stream_user_left", "Viewer Leave", &[]),
        sound("activity_launch", "Activity Start", &[]),
        sound("activity_end", "Activity End", &[]),
        sound("activity_user_join", "Activity User Join", &[]),
        sound("activity_user_left", "Activity User Leave", &[]),
        sound("reconnect", "Invited to Speak", &[]),
    ]),
];

const TITLE: &str = "CustomSounds";
const DESCRIPTION: &str = "Plays sound files of your own in place of Phoenix's sounds.";
/// The folder under the plugin's own, and the file naming what was chosen.
const FOLDER: &str = "sounds";
const NAMES: &str = "sounds.json";
const CHOOSE: &str = ".choose";
const RESET: &str = ".reset";

fn sounds() -> impl Iterator<Item = &'static Sound> {
    SECTIONS.iter().flat_map(|(_, sounds)| sounds.iter())
}

fn find(name: &str) -> Option<&'static Sound> {
    sounds().find(|sound| sound.name == name)
}

/// Every name Phoenix may load `sound` by.
fn every_name(sound: &Sound) -> impl Iterator<Item = &'static str> + '_ {
    std::iter::once(sound.name).chain(sound.versions.iter().copied())
}

/// What a settings event asks: choose a file for a sound, or reset it.
#[derive(Debug, PartialEq)]
enum Asked {
    Choose(&'static Sound),
    Reset(&'static Sound),
}

impl std::fmt::Debug for Sound {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.name)
    }
}

impl PartialEq for Sound {
    fn eq(&self, other: &Self) -> bool {
        self.name == other.name
    }
}

fn asked(id: &str) -> Option<Asked> {
    if let Some(name) = id.strip_suffix(CHOOSE) {
        return find(name).map(Asked::Choose);
    }
    id.strip_suffix(RESET).and_then(find).map(Asked::Reset)
}

/// What the first section says.
const HOW: &str = "Choose opens a sound file: MP3, WAV, Ogg, FLAC or M4A, up to 8 MB.";

/// The rows of the page, given each chosen sound's original file name:
/// ID, title, subtitle, button label, and whether it is a button.
fn rows(chosen: &Map<String, Value>) -> Vec<(String, &'static str, String, &'static str, bool)> {
    let mut rows = Vec::new();
    for (index, &(section, sounds)) in SECTIONS.iter().enumerate() {
        let subtitle = if index == 0 { HOW } else { "" };
        rows.push((String::new(), section, subtitle.to_owned(), "", false));
        for sound in sounds {
            match chosen.get(sound.name).and_then(Value::as_str) {
                Some(file) => rows.push((format!("{}{RESET}", sound.name), sound.title, file.to_owned(), "Reset", true)),
                None => rows.push((format!("{}{CHOOSE}", sound.name), sound.title, "Phoenix's".to_owned(), "Choose", true)),
            }
        }
    }
    rows
}

struct CustomSounds {
    host: Host,
    audio: Audio,
    settings: Settings,
    folder: PathBuf,
    /// Each chosen sound's original file name.
    chosen: Mutex<Map<String, Value>>,
    /// Shown at the foot of the page while set.
    notice: Mutex<String>,
}

impl CustomSounds {
    fn names_file(&self) -> PathBuf {
        self.folder.join(NAMES)
    }

    fn sound_folder(&self) -> PathBuf {
        self.folder.join(FOLDER)
    }

    /// The kept file of `sound`, of whichever kind it is.
    fn kept(&self, sound: &Sound) -> Option<PathBuf> {
        let entries = fs::read_dir(self.sound_folder()).ok()?;
        entries.flatten().map(|entry| entry.path()).find(|path| path.file_stem().and_then(|stem| stem.to_str()) == Some(sound.name))
    }

    fn save_names(&self) {
        let chosen = self.chosen.lock().unwrap_or_else(PoisonError::into_inner).clone();
        let _ = fs::write(self.names_file(), Value::Object(chosen).to_string());
    }

    /// Gives Phoenix `bytes` for every name of `sound`; empty gives it back.
    fn give(&self, sound: &Sound, bytes: &[u8]) -> Result<(), Status> {
        every_name(sound).try_for_each(|name| self.audio.set_sound(name, bytes))
    }

    fn publish(&self) {
        let chosen = self.chosen.lock().unwrap_or_else(PoisonError::into_inner).clone();
        let rows = rows(&chosen);
        let notice = self.notice.lock().unwrap_or_else(PoisonError::into_inner).clone();
        let mut items: Vec<SettingsItem<'_>> = rows
            .iter()
            .map(|(id, title, subtitle, label, button)| {
                if *button {
                    SettingsItem::Button { id, title, subtitle, label }
                } else {
                    SettingsItem::Section { title, subtitle }
                }
            })
            .collect();
        if !notice.is_empty() {
            items.push(SettingsItem::Text { title: "Could not do that", subtitle: &notice });
        }
        let _ = self.settings.set_items(&items);
    }

    fn set_notice(&self, notice: &str) {
        *self.notice.lock().unwrap_or_else(PoisonError::into_inner) = notice.to_owned();
    }

    /// Gives Phoenix every kept file, as the plugin starts.
    fn give_kept(&self) {
        let names: Vec<&Sound> = {
            let chosen = self.chosen.lock().unwrap_or_else(PoisonError::into_inner);
            sounds().filter(|sound| chosen.contains_key(sound.name)).collect()
        };
        for sound in names {
            let bytes = self.kept(sound).and_then(|path| fs::read(path).ok());
            let given = bytes.as_deref().filter(|bytes| sound_kind(bytes).is_some()).map(|bytes| self.give(sound, bytes));
            if !matches!(given, Some(Ok(()))) {
                self.host.log(LogLevel::WARN, &format!("the file chosen for {} cannot be played; Phoenix's is kept", sound.title));
                self.chosen.lock().unwrap_or_else(PoisonError::into_inner).remove(sound.name);
            }
        }
    }

    fn choose(&self, sound: &'static Sound) {
        let chosen = match self.audio.choose_file() {
            Ok(Some(chosen)) => chosen,
            Ok(None) => return,
            Err(_) => {
                self.set_notice("That is not a sound file Phoenix can play, or it is larger than 8 MB.");
                return;
            }
        };
        let Some(kind) = sound_kind(&chosen.bytes) else {
            self.set_notice("That is not a sound file Phoenix can play.");
            return;
        };
        if self.keep(sound, kind, &chosen.bytes).is_err() {
            self.set_notice("The file could not be kept in the plugin's folder.");
            return;
        }
        if self.give(sound, &chosen.bytes).is_err() {
            let _ = self.give(sound, &[]);
            self.set_notice("Phoenix did not take that file.");
            return;
        }
        self.set_notice("");
        self.chosen.lock().unwrap_or_else(PoisonError::into_inner).insert(sound.name.to_owned(), Value::from(chosen.name));
        self.save_names();
        self.host.log(LogLevel::INFO, &format!("{} plays a file of the user's now", sound.title));
    }

    /// Copies a chosen file into the plugin's folder, in place of any
    /// earlier one for the sound.
    fn keep(&self, sound: &Sound, kind: &str, bytes: &[u8]) -> std::io::Result<()> {
        fs::create_dir_all(self.sound_folder())?;
        if let Some(old) = self.kept(sound) {
            fs::remove_file(old)?;
        }
        fs::write(self.sound_folder().join(format!("{}.{kind}", sound.name)), bytes)
    }

    fn reset(&self, sound: &'static Sound) {
        let _ = self.give(sound, &[]);
        if let Some(old) = self.kept(sound) {
            let _ = fs::remove_file(old);
        }
        self.chosen.lock().unwrap_or_else(PoisonError::into_inner).remove(sound.name);
        self.save_names();
        self.set_notice("");
        self.host.log(LogLevel::INFO, &format!("{} is Phoenix's sound again", sound.title));
    }
}

/// The original file names kept in `file`, of sounds the plugin knows.
fn read_names(file: &Path) -> Map<String, Value> {
    let text = fs::read_to_string(file).unwrap_or_default();
    let Ok(Value::Object(mut names)) = serde_json::from_str::<Value>(&text) else { return Map::new() };
    names.retain(|name, file| find(name).is_some() && file.is_string());
    names
}

impl Plugin for CustomSounds {
    fn new(host: Host) -> Result<Self, Status> {
        let folder = host.data_dir()?;
        let chosen = read_names(&folder.join(NAMES));
        Ok(Self {
            host,
            audio: host.audio()?,
            settings: host.settings()?,
            folder,
            chosen: Mutex::new(chosen),
            notice: Mutex::new(String::new()),
        })
    }

    fn start(&mut self) -> Result<(), Status> {
        self.give_kept();
        self.settings.publish_page(TITLE, DESCRIPTION)?;
        self.publish();
        // SAFETY: the plugin instance outlives the registration; the host
        // drains events before dropping it.
        unsafe { self.settings.set_handler(Some(on_event), (self as *mut Self).cast())? };
        Ok(())
    }
}

unsafe extern "C" fn on_event(user: *mut c_void, id: PcStr, _channel: u64, _value: u8) {
    let _ = std::panic::catch_unwind(|| {
        // SAFETY: the user pointer is the plugin instance.
        let plugin = unsafe { &*user.cast::<CustomSounds>() };
        let Ok(id) = (unsafe { id.as_str() }) else { return };
        match asked(id) {
            Some(Asked::Choose(sound)) => plugin.choose(sound),
            Some(Asked::Reset(sound)) => plugin.reset(sound),
            None => return,
        }
        plugin.publish();
    });
}

export_plugin! {
    type: CustomSounds,
    id: "protonncord.custom-sounds",
    name: "CustomSounds",
    version: "0.1.0",
    capabilities: ["audio", "settings", "desktop"]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_name_is_a_sound_name_phoenix_has() {
        // The 66 sound files Phoenix 0.1.0.2208 and 2498 bundle.
        let bundled = "activity_end activity_launch activity_user_join activity_user_left asmr_message1 bit_message1 \
            bop_message1 call_calling call_ringing call_ringing_beat call_ringing_snow_halation camera_off camera_on \
            clip_error clip_save deafen discodo disconnect ducky_message1 halloween_call_calling \
            halloween_call_ringing halloween_deafen halloween_disconnect halloween_message1 halloween_mute \
            halloween_undeafen halloween_unmute halloween_user_join halloween_user_leave lofi_message1 mention3 \
            message1 message2 message3 mute poggermode_achievement_unlock poggermode_applause poggermode_enabled \
            ptt_start ptt_stop reconnect stage_waiting stream_ended stream_started stream_user_joined \
            stream_user_left success undeafen unmute user_join user_leave user_moved vibing_wumpus \
            winter_call_calling winter_call_ringing winter_deafen winter_disconnect winter_mute winter_undeafen \
            winter_unmute winter_user_join winter_user_leave";
        let bundled: Vec<&str> = bundled.split_whitespace().collect();
        let mut seen = Vec::new();
        for sound in sounds() {
            for name in every_name(sound) {
                assert!(bundled.contains(&name), "{name}");
                assert!(protoncord_phoenix_api::is_sound_name(name), "{name}");
                assert!(!seen.contains(&name), "{name} twice");
                seen.push(name);
            }
        }
        // Every holiday version of a listed sound is listed with it.
        for sound in sounds() {
            for holiday in [format!("halloween_{}", sound.name), format!("winter_{}", sound.name)] {
                if bundled.contains(&holiday.as_str()) {
                    assert!(sound.versions.contains(&holiday.as_str()), "{holiday}");
                }
            }
        }
    }

    #[test]
    fn events_name_the_sound_and_what_to_do() {
        assert_eq!(asked("message1.choose"), Some(Asked::Choose(find("message1").unwrap())));
        assert_eq!(asked("user_join.reset"), Some(Asked::Reset(find("user_join").unwrap())));
        assert_eq!(asked("nope.choose"), None);
        assert_eq!(asked("message1"), None);
    }

    #[test]
    fn the_page_shows_what_was_chosen() {
        let mut chosen = Map::new();
        chosen.insert("message1".into(), Value::from("ping.wav"));
        let rows = rows(&chosen);
        assert_eq!(rows.len(), SECTIONS.len() + sounds().count());
        assert!(rows.len() <= 64);
        let message = rows.iter().find(|row| row.1 == "New Message").unwrap();
        assert_eq!((message.0.as_str(), message.2.as_str(), message.3), ("message1.reset", "ping.wav", "Reset"));
        let mute = rows.iter().find(|row| row.1 == "Mute").unwrap();
        assert_eq!((mute.0.as_str(), mute.2.as_str(), mute.3), ("mute.choose", "Phoenix's", "Choose"));
    }

    #[test]
    fn only_known_sounds_are_read_back() {
        let folder = std::env::temp_dir().join(format!("custom-sounds-{}", std::process::id()));
        fs::create_dir_all(&folder).unwrap();
        let file = folder.join(NAMES);
        fs::write(&file, r#"{"message1":"ping.wav","nope":"x.wav","mute":3}"#).unwrap();
        let names = read_names(&file);
        assert_eq!(names.len(), 1);
        assert_eq!(names["message1"], "ping.wav");
        fs::write(&file, "not json").unwrap();
        assert!(read_names(&file).is_empty());
        let _ = fs::remove_dir_all(folder);
    }
}
