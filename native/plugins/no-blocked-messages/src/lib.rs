//! NoBlockedMessages: Vencord's plugin of the same name for Phoenix.
//! Messages from people the user blocked or ignored are taken out of chat,
//! where Discord leaves a line to open them with. The host does it; the
//! plugin says for whom: everyone but some, or only some.
//!
//! What is set is kept in `settings.json` in the plugin's data folder.

use protoncord_phoenix_api::{
    BLOCKED_ACTIVE, BLOCKED_ALLOW_AUTOMOD, BLOCKED_DEFAULT_HIDE, BLOCKED_DISABLE_NOTIFICATIONS, BLOCKED_HIDE_IGNORED,
    BLOCKED_HIDE_REPLIES, BlockedMessages, Host, LogLevel, PcStr, Plugin, Settings, SettingsItem, Shape, Status,
    export_plugin, options::ids_in,
};
use serde_json::{Value, json};
use std::{
    ffi::c_void,
    fs, io,
    path::{Path, PathBuf},
    sync::{Mutex, PoisonError},
};

const TITLE: &str = "NoBlockedMessages";
const DESCRIPTION: &str = "Hides messages from people you blocked or ignored.";
const FILE: &str = "settings.json";
/// The most people the host takes.
const MOST: usize = 4096;

// The rows, and the names they are kept under: Equicord's own.
const EVERYONE: &str = "defaultHideUsers";
const IGNORED: &str = "alsoHideIgnoredUsers";
const REPLIES: &str = "hideBlockedUserReplies";
const EXCEPT: &str = "overrideUsers";
const ONLY: &str = "hiddenUsers";

#[derive(Clone, Debug, PartialEq, Eq)]
struct Config {
    /// Hide everyone but `except`, or else `only` some.
    everyone: bool,
    /// Those the user ignored too, not only blocked.
    ignored: bool,
    /// What others reply to them.
    replies: bool,
    except: Vec<u64>,
    only: Vec<u64>,
}

impl Default for Config {
    fn default() -> Self {
        Self { everyone: true, ignored: true, replies: false, except: Vec::new(), only: Vec::new() }
    }
}

impl Config {
    fn parse(text: &str) -> Option<Self> {
        let value: Value = serde_json::from_str(text.strip_prefix('\u{feff}').unwrap_or(text)).ok()?;
        let kept = value.as_object()?;
        let on = |name: &str, default: bool| kept.get(name).and_then(Value::as_bool).unwrap_or(default);
        let ids = |name: &str| ids_in(kept.get(name).and_then(Value::as_str).unwrap_or_default());
        let everyone = on(EVERYONE, true);
        let (mut except, mut only) = (ids(EXCEPT), ids(ONLY));
        // There was one list, of those to treat the other way.
        if !everyone && !kept.contains_key(ONLY) {
            only = std::mem::take(&mut except);
        }
        Some(Self { everyone, ignored: on(IGNORED, true), replies: on(REPLIES, false), except, only })
    }

    fn text(&self) -> String {
        json!({
            (EVERYONE): self.everyone,
            (IGNORED): self.ignored,
            (REPLIES): self.replies,
            (EXCEPT): joined(&self.except),
            (ONLY): joined(&self.only),
        })
        .to_string()
    }

    /// What the host is told: how, and whom to treat the other way.
    fn rules(&self) -> (u32, &[u64]) {
        // AutoMod shows moderators what a blocked person was kept from
        // saying, and nobody blocked is to notify whether hidden or not.
        let mut flags = BLOCKED_ACTIVE | BLOCKED_ALLOW_AUTOMOD | BLOCKED_DISABLE_NOTIFICATIONS;
        if self.everyone {
            flags |= BLOCKED_DEFAULT_HIDE;
        }
        // Someone picked by name is hidden, blocked or ignored.
        if self.ignored || !self.everyone {
            flags |= BLOCKED_HIDE_IGNORED;
        }
        if self.replies {
            flags |= BLOCKED_HIDE_REPLIES;
        }
        let picked = if self.everyone { &self.except } else { &self.only };
        (flags, &picked[..picked.len().min(MOST)])
    }
}

fn joined(ids: &[u64]) -> String {
    ids.iter().map(u64::to_string).collect::<Vec<_>>().join(", ")
}

/// What is kept in the file at `path`. One that cannot be read is moved
/// aside, not written over.
fn load(path: &Path) -> Result<Config, String> {
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Config::default()),
        Err(error) => return Err(error.to_string()),
    };
    Config::parse(&text).ok_or_else(|| {
        let _ = fs::rename(path, path.with_extension("broken.json"));
        "it is not JSON".to_owned()
    })
}

fn save(path: &Path, config: &Config) -> io::Result<()> {
    // Written beside and then moved over, so a crash leaves the old file.
    let partial = path.with_extension("json.partial");
    fs::write(&partial, config.text())?;
    fs::rename(&partial, path)
}

struct NoBlockedMessages {
    host: Host,
    settings: Settings,
    blocked: BlockedMessages,
    path: PathBuf,
    config: Mutex<Config>,
}

impl NoBlockedMessages {
    fn apply(&self, config: &Config) -> Result<(), Status> {
        let (flags, picked) = config.rules();
        self.blocked.configure(flags, picked)
    }

    fn show(&self, config: &Config) -> Result<(), Status> {
        let (except, only) = (joined(&config.except), joined(&config.only));
        let people = |id, title, value| SettingsItem::Shaped {
            id,
            title,
            subtitle: "",
            value,
            hint: "",
            shape: Shape::List { of: protoncord_phoenix_api::BLOCKED, menu: "" },
        };
        let whom =
            SettingsItem::Choice { id: EVERYONE, title: "Hide", subtitle: "", options: &["Only some", "Everyone"], chosen: usize::from(config.everyone) };
        let replies = SettingsItem::Switch { id: REPLIES, title: "Replies to them too", subtitle: "", checked: config.replies };
        if config.everyone {
            let ignored = SettingsItem::Switch { id: IGNORED, title: "Ignored people too", subtitle: "", checked: config.ignored };
            self.settings.set_items(&[whom, ignored, replies, people(EXCEPT, "Except", &except)])
        } else {
            self.settings.set_items(&[whom, people(ONLY, "People", &only), replies])
        }
    }

    fn setting(&self, id: &str, value: u8) {
        let mut config = self.config.lock().unwrap_or_else(PoisonError::into_inner);
        let mut changed = config.clone();
        let picked = || self.settings.input_text(id, 0).map(|text| ids_in(&text));
        match id {
            EVERYONE => changed.everyone = value != 0,
            IGNORED => changed.ignored = value != 0,
            REPLIES => changed.replies = value != 0,
            EXCEPT => changed.except = picked().unwrap_or(changed.except),
            ONLY => changed.only = picked().unwrap_or(changed.only),
            _ => return,
        }
        // What cannot be used is not kept, and the page goes back.
        let done = self.apply(&changed).map_err(|status| format!("status {status}"));
        match done.and_then(|()| save(&self.path, &changed).map_err(|error| error.to_string())) {
            Ok(()) => *config = changed,
            Err(error) => {
                self.host.log(LogLevel::WARN, &format!("could not change what is hidden: {error}"));
                let _ = self.apply(&config);
            }
        }
        let _ = self.show(&config);
    }
}

impl Plugin for NoBlockedMessages {
    fn new(host: Host) -> Result<Self, Status> {
        let path = host.data_dir()?.join(FILE);
        let config = load(&path).unwrap_or_else(|error| {
            host.log(LogLevel::WARN, &format!("could not read what is hidden, so everyone is: {error}"));
            Config::default()
        });
        Ok(Self { host, settings: host.settings()?, blocked: host.blocked_messages()?, path, config: Mutex::new(config) })
    }

    fn start(&mut self) -> Result<(), Status> {
        self.settings.publish_page(TITLE, DESCRIPTION)?;
        let config = self.config.lock().unwrap_or_else(PoisonError::into_inner).clone();
        self.show(&config)?;
        // SAFETY: the plugin instance outlives the registration; the host
        // drains events before dropping it.
        unsafe { self.settings.set_handler(Some(on_setting), (self as *mut Self).cast())? };
        // The host stops hiding them when the plugin unloads.
        self.apply(&config)
    }
}

unsafe extern "C" fn on_setting(user: *mut c_void, id: PcStr, _channel: u64, value: u8) {
    let _ = std::panic::catch_unwind(|| {
        // SAFETY: the user pointer is the plugin instance.
        let plugin = unsafe { &*user.cast::<NoBlockedMessages>() };
        if let Ok(id) = unsafe { id.as_str() } {
            plugin.setting(id, value);
        }
    });
}

export_plugin! {
    type: NoBlockedMessages,
    id: "protonncord.no-blocked-messages",
    name: "NoBlockedMessages",
    version: "0.2.0",
    capabilities: ["blocked_messages", "settings"]
}

#[cfg(test)]
mod tests {
    use super::*;

    const ONE: u64 = 123_456_789_012_345_678;
    const TWO: u64 = 223_456_789_012_345_678;

    #[test]
    fn everyone_is_hidden_to_begin_with() {
        let config = Config::default();
        let (flags, picked) = config.rules();
        assert!(picked.is_empty());
        let hidden = BLOCKED_ACTIVE | BLOCKED_DEFAULT_HIDE | BLOCKED_HIDE_IGNORED;
        assert_eq!(flags & (hidden | BLOCKED_HIDE_REPLIES), hidden);
        assert_eq!(Config::parse("{}"), Some(Config::default()));
    }

    #[test]
    fn what_is_set_is_read_back() {
        let config = Config { everyone: false, ignored: false, replies: true, except: vec![ONE], only: vec![TWO, ONE] };
        assert_eq!(Config::parse(&config.text()), Some(config));
        assert_eq!(Config::parse("not json"), None);
        assert_eq!(Config::parse("[]"), None);
    }

    #[test]
    fn a_file_of_an_earlier_version_hides_the_same_people() {
        let file = |everyone: bool| {
            format!(
                "\u{feff}{{\"alsoHideIgnoredUsers\":false,\"disableNotifications\":true,\"allowAutoModMessages\":true,\"defaultHideUsers\":{everyone},\"overrideUsers\":\"{ONE}, {TWO}\"}}"
            )
        };
        let all = Config::parse(&file(true)).unwrap();
        assert_eq!((all.everyone, all.ignored, &all.except[..], &all.only[..]), (true, false, &[ONE, TWO][..], &[][..]));
        let some = Config::parse(&file(false)).unwrap();
        assert_eq!((some.everyone, &some.except[..], &some.only[..]), (false, &[][..], &[ONE, TWO][..]));
        assert_eq!(some.rules().1, [ONE, TWO]);
        assert_eq!(some.rules().0 & BLOCKED_DEFAULT_HIDE, 0);
        // Read and kept once, the two lists stay apart.
        let turned = Config { everyone: true, ..some.clone() };
        assert_eq!(Config::parse(&turned.text()), Some(turned));
        assert_eq!(Config::parse(&some.text()), Some(some));
    }

    #[test]
    fn someone_picked_is_hidden_blocked_or_ignored() {
        let some = Config { everyone: false, ignored: false, ..Config::default() };
        assert_ne!(some.rules().0 & BLOCKED_HIDE_IGNORED, 0);
        let all = Config { ignored: false, ..Config::default() };
        assert_eq!(all.rules().0 & BLOCKED_HIDE_IGNORED, 0);
    }
}
