#![cfg(windows)]

use protoncord_phoenix_api::{
    BLOCKED_ACTIVE, BLOCKED_ALLOW_AUTOMOD, BLOCKED_DEFAULT_HIDE, BLOCKED_DISABLE_NOTIFICATIONS,
    BLOCKED_HIDE_IGNORED, BLOCKED_HIDE_REPLIES, BlockedMessages, Desktop, ERROR, Host, LogLevel,
    PcStr, Plugin, Settings, SettingsItem, Status, TaskHandle, TimerAction, export_plugin,
};
use serde::{Deserialize, Serialize};
use std::{
    ffi::c_void,
    fs::{self, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, PoisonError},
    time::{Duration, SystemTime},
};

/// The settings file, by its name in the plugin's data folder.
const CONFIG: &str = "settings.json";
const CONFIG_LIMIT: u64 = 128 * 1024;
const MAX_CLIPBOARD: usize = 128 * 1024;
const MAX_OVERRIDE_USERS: usize = 4096;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Config {
    #[serde(rename = "alsoHideIgnoredUsers")]
    also_hide_ignored_users: bool,
    #[serde(rename = "disableNotifications")]
    disable_notifications: bool,
    #[serde(rename = "allowAutoModMessages")]
    allow_automod_messages: bool,
    #[serde(rename = "hideBlockedUserReplies")]
    hide_blocked_user_replies: bool,
    #[serde(rename = "defaultHideUsers")]
    default_hide_users: bool,
    #[serde(rename = "overrideUsers")]
    override_users: String,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            also_hide_ignored_users: true,
            disable_notifications: false,
            allow_automod_messages: true,
            hide_blocked_user_replies: false,
            default_hide_users: true,
            override_users: String::new(),
        }
    }
}

impl Config {
    fn flags(&self) -> u32 {
        let mut flags = BLOCKED_ACTIVE;
        if self.also_hide_ignored_users {
            flags |= BLOCKED_HIDE_IGNORED;
        }
        if self.disable_notifications {
            flags |= BLOCKED_DISABLE_NOTIFICATIONS;
        }
        if self.allow_automod_messages {
            flags |= BLOCKED_ALLOW_AUTOMOD;
        }
        if self.hide_blocked_user_replies {
            flags |= BLOCKED_HIDE_REPLIES;
        }
        if self.default_hide_users {
            flags |= BLOCKED_DEFAULT_HIDE;
        }
        flags
    }
}

fn parse_override_users(raw: &str) -> Result<Vec<u64>, String> {
    let mut ids = Vec::new();
    for token in raw.split(|c: char| c == ',' || c == ';' || c.is_ascii_whitespace()) {
        if token.is_empty() {
            continue;
        }
        if !token.bytes().all(|b| b.is_ascii_digit()) {
            return Err(format!("Invalid user ID \"{token}\" in overrideUsers."));
        }
        let id = token
            .parse::<u64>()
            .ok()
            .filter(|&id| id != 0)
            .ok_or_else(|| format!("Invalid user ID \"{token}\" in overrideUsers."))?;
        ids.push(id);
    }
    ids.sort_unstable();
    ids.dedup();
    if ids.len() > MAX_OVERRIDE_USERS {
        return Err(format!(
            "Too many override users ({}, maximum {MAX_OVERRIDE_USERS}).",
            ids.len()
        ));
    }
    Ok(ids)
}

fn format_override_summary(ids: &[u64], default_hide: bool) -> String {
    let role = if default_hide {
        "shown collapsed"
    } else {
        "hidden completely"
    };
    if ids.is_empty() {
        return format!("None configured ({role} overrides).");
    }
    let preview: Vec<String> = ids.iter().take(3).map(u64::to_string).collect();
    let suffix = if ids.len() > 3 {
        format!(", +{} more", ids.len() - 3)
    } else {
        String::new()
    };
    let noun = if ids.len() == 1 { "user" } else { "users" };
    format!(
        "{} {noun} {role}: {}{suffix}",
        ids.len(),
        preview.join(", ")
    )
}

fn format_override_csv(ids: &[u64]) -> String {
    ids.iter()
        .map(u64::to_string)
        .collect::<Vec<_>>()
        .join(", ")
}

struct State {
    host: Host,
    settings: Settings,
    blocked: BlockedMessages,
    desktop: Desktop,
    config: PathBuf,
    status: Mutex<String>,
    shown: Mutex<String>,
    applied: Mutex<Option<(u32, Vec<u64>)>>,
    /// The settings file's size and time when the timer last looked.
    seen: Mutex<Option<Stamp>>,
}

struct NoBlockedMessages(Arc<State>, Option<TaskHandle>);

impl Plugin for NoBlockedMessages {
    fn new(host: Host) -> Result<Self, Status> {
        Ok(Self(
            Arc::new(State {
                host,
                settings: host.settings()?,
                blocked: host.blocked_messages()?,
                desktop: host.desktop()?,
                config: host.data_dir()?.join(CONFIG),
                status: Mutex::new(String::new()),
                shown: Mutex::new(String::new()),
                applied: Mutex::new(None),
                seen: Mutex::new(None),
            }),
            None,
        ))
    }

    fn start(&mut self) -> Result<(), Status> {
        if ensure_config(&self.0.config).is_err() {
            return Err(ERROR);
        }
        self.0.settings.publish_page(
            "NoBlockedMessages",
            "Hide messages from blocked and ignored users completely.",
        )?;
        self.0.sync_and_refresh()?;
        let user = (&raw const self.0).cast_mut().cast();
        // SAFETY: the plugin instance owns this Arc until stop() completes and
        // the host drains settings callbacks before unloading.
        unsafe {
            self.0.settings.set_handler(Some(on_settings), user)?;
        }
        let state = Arc::clone(&self.0);
        self.1 = Some(self.0.host.tasks()?.every(
            Duration::from_secs(2),
            Duration::from_secs(2),
            move || {
                if state.config_changed() && state.sync_and_refresh().is_err() {
                    state.forget_config();
                }
                TimerAction::Continue
            },
        )?);
        Ok(())
    }

    fn stop(&mut self) -> Result<(), Status> {
        self.1 = None;
        let _ = self.0.blocked.configure(0, &[]);
        Ok(())
    }
}

fn ensure_config(path: &Path) -> io::Result<()> {
    match OpenOptions::new().create_new(true).write(true).open(path) {
        Ok(mut file) => file.write_all(&serde_json::to_vec_pretty(&Config::default())?),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => Ok(()),
        Err(error) => Err(error),
    }
}

/// A file's size and time, or `None` while there is no such file.
type Stamp = Option<(u64, Option<SystemTime>)>;

/// Whether the file at `path` is another than when `seen` was last asked
/// about, which the first asking always is.
fn file_changed(path: &Path, seen: &Mutex<Option<Stamp>>) -> bool {
    let stamp = fs::metadata(path)
        .ok()
        .map(|meta| (meta.len(), meta.modified().ok()));
    let mut seen = seen.lock().unwrap_or_else(PoisonError::into_inner);
    seen.replace(stamp) != Some(stamp)
}

impl State {
    /// Whether the settings file is another than when this was last asked,
    /// by its size and time, so the timer reads it only after an edit.
    fn config_changed(&self) -> bool {
        file_changed(&self.config, &self.seen)
    }

    /// Makes the timer read the settings file again whatever its time.
    fn forget_config(&self) {
        *self.seen.lock().unwrap_or_else(PoisonError::into_inner) = None;
    }

    fn load(&self) -> Result<(Config, Vec<u64>), String> {
        let mut bytes = Vec::new();
        fs::File::open(&self.config)
            .and_then(|file| file.take(CONFIG_LIMIT + 1).read_to_end(&mut bytes))
            .map_err(|_| "Could not read NoBlockedMessages settings.".to_owned())?;
        if bytes.len() > CONFIG_LIMIT as usize {
            return Err("NoBlockedMessages settings file is too large.".to_owned());
        }
        let config: Config =
            serde_json::from_slice(bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes))
                .map_err(|_| {
                    "NoBlockedMessages settings contain invalid JSON or an unknown option."
                        .to_owned()
                })?;
        let ids = parse_override_users(&config.override_users)?;
        Ok((config, ids))
    }

    fn store(&self, config: &Config) -> Result<(), String> {
        let failed = || "Could not save NoBlockedMessages settings.".to_owned();
        let bytes = serde_json::to_vec_pretty(config).map_err(|_| failed())?;
        let temporary = self.config.with_extension("json.tmp");
        fs::write(&temporary, bytes).map_err(|_| failed())?;
        fs::rename(&temporary, &self.config).map_err(|_| failed())
    }

    fn apply_if_changed(&self, flags: u32, ids: &[u64]) -> Result<(), Status> {
        let mut applied = self.applied.lock().unwrap_or_else(PoisonError::into_inner);
        if applied
            .as_ref()
            .is_some_and(|(prev_flags, prev_ids)| *prev_flags == flags && prev_ids.as_slice() == ids)
        {
            return Ok(());
        }
        self.blocked.configure(flags, ids)?;
        *applied = Some((flags, ids.to_vec()));
        Ok(())
    }

    fn sync_and_refresh(&self) -> Result<(), Status> {
        let loaded = self.load();
        let (config, override_subtitle, has_overrides) = match &loaded {
            Ok((config, ids)) => {
                if let Err(status) = self.apply_if_changed(config.flags(), ids) {
                    self.host.log(
                        LogLevel::WARN,
                        &format!("failed to apply blocked-message settings (status {status})"),
                    );
                }
                (
                    config.clone(),
                    format_override_summary(ids, config.default_hide_users),
                    !ids.is_empty(),
                )
            }
            Err(error) => {
                if self
                    .applied
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .is_none()
                {
                    let fallback = Config::default();
                    let _ = self.apply_if_changed(fallback.flags(), &[]);
                }
                (Config::default(), error.clone(), false)
            }
        };

        let status = self
            .status
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let key = format!(
            "{}|{}|{}|{}|{}|{override_subtitle}|{has_overrides}|{status}",
            config.also_hide_ignored_users,
            config.disable_notifications,
            config.allow_automod_messages,
            config.hide_blocked_user_replies,
            config.default_hide_users,
        );
        let mut shown = self.shown.lock().unwrap_or_else(PoisonError::into_inner);
        if *shown == key {
            return Ok(());
        }

        let mut items = vec![
            SettingsItem::Section {
                title: "What is hidden",
                subtitle: "",
            },
            SettingsItem::Switch {
                id: "alsoHideIgnoredUsers",
                title: "Hide ignored users",
                subtitle: "Not only blocked ones",
                checked: config.also_hide_ignored_users,
            },
            SettingsItem::Switch {
                id: "disableNotifications",
                title: "Disable notifications",
                subtitle: "No unread badges or pings from hidden users",
                checked: config.disable_notifications,
            },
            SettingsItem::Switch {
                id: "allowAutoModMessages",
                title: "Allow AutoMod messages",
                subtitle: "Even about hidden users",
                checked: config.allow_automod_messages,
            },
            SettingsItem::Switch {
                id: "hideBlockedUserReplies",
                title: "Hide replies to blocked users",
                subtitle: "Off: they show as ordinary messages",
                checked: config.hide_blocked_user_replies,
            },
            SettingsItem::Switch {
                id: "defaultHideUsers",
                title: "Hide users by default",
                subtitle: "Off: hide only the override users",
                checked: config.default_hide_users,
            },
            SettingsItem::Section {
                title: "Override users",
                subtitle: "The exceptions to “Hide users by default”",
            },
            SettingsItem::Button {
                id: "edit-file",
                title: "User IDs",
                subtitle: &override_subtitle,
                label: "Edit settings file",
            },
            SettingsItem::Button {
                id: "clipboard",
                title: "Import override users",
                subtitle: "User IDs, separated by commas or lines",
                label: "Paste from clipboard",
            },
        ];
        if has_overrides {
            items.push(SettingsItem::Button {
                id: "clear-overrides",
                title: "Clear override users",
                subtitle: "",
                label: "Clear",
            });
        }
        if !status.is_empty() {
            items.push(SettingsItem::Text {
                title: "Latest action",
                subtitle: &status,
            });
        }

        let result = self.settings.set_items(&items);
        if result.is_ok() {
            *shown = key;
        }
        result
    }

    fn set_bool(&self, id: &str, value: bool) -> Result<String, String> {
        let (mut config, _) = self.load()?;
        match id {
            "alsoHideIgnoredUsers" => config.also_hide_ignored_users = value,
            "disableNotifications" => config.disable_notifications = value,
            "allowAutoModMessages" => config.allow_automod_messages = value,
            "hideBlockedUserReplies" => config.hide_blocked_user_replies = value,
            "defaultHideUsers" => config.default_hide_users = value,
            _ => return Ok(String::new()),
        }
        self.store(&config)?;
        Ok(String::new())
    }

    fn import_overrides_from_clipboard(&self) -> Result<String, String> {
        let text = self
            .desktop
            .clipboard_text()
            .map_err(|_| "Could not read the clipboard.".to_owned())?
            .filter(|text| text.len() <= MAX_CLIPBOARD)
            .ok_or_else(|| "Copy one or more Discord user IDs to the clipboard first.".to_owned())?;
        let ids = parse_override_users(&text)?;
        if ids.is_empty() {
            return Err("The clipboard does not contain any Discord user IDs.".to_owned());
        }
        let (mut config, _) = self.load()?;
        config.override_users = format_override_csv(&ids);
        self.store(&config)?;
        let noun = if ids.len() == 1 { "user ID" } else { "user IDs" };
        Ok(format!("Saved {} override {noun}.", ids.len()))
    }

    fn clear_overrides(&self) -> Result<String, String> {
        let (mut config, _) = self.load()?;
        config.override_users.clear();
        self.store(&config)?;
        Ok("Cleared override users.".to_owned())
    }

    fn report(&self, status: String) {
        *self.status.lock().unwrap_or_else(PoisonError::into_inner) = status;
        let _ = self.sync_and_refresh();
    }
}

unsafe extern "C" fn on_settings(user: *mut c_void, id: PcStr, _: u64, value: u8) {
    let _ = std::panic::catch_unwind(|| {
        // SAFETY: the lifecycle keeps the state and borrowed input alive.
        let state = unsafe { &*user.cast::<Arc<State>>() };
        let Ok(id) = (unsafe { id.as_str() }) else {
            return;
        };
        let result = match id {
            "alsoHideIgnoredUsers"
            | "disableNotifications"
            | "allowAutoModMessages"
            | "hideBlockedUserReplies"
            | "defaultHideUsers" => state.set_bool(id, value != 0),
            "edit-file" => state
                .desktop
                .edit_file(CONFIG)
                .map(|()| String::new())
                .map_err(|_| "Could not open the settings file.".to_owned()),
            "clipboard" => state.import_overrides_from_clipboard(),
            "clear-overrides" => state.clear_overrides(),
            _ => return,
        };
        state.report(result.unwrap_or_else(|error| error));
    });
}

export_plugin! {
    type: NoBlockedMessages,
    id: "protonncord.no-blocked-messages",
    name: "NoBlockedMessages",
    version: "0.2.0",
    capabilities: ["blocked_messages", "settings", "tasks", "desktop"]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_counts_as_changed_once_for_each_edit() {
        let path = std::env::temp_dir().join(format!("protonncord-stamp-{}.json", std::process::id()));
        let _ = fs::remove_file(&path);
        let seen = Mutex::new(None);
        assert!(file_changed(&path, &seen), "the first look");
        assert!(!file_changed(&path, &seen), "still missing");
        fs::write(&path, b"{}").unwrap();
        assert!(file_changed(&path, &seen), "created");
        assert!(!file_changed(&path, &seen), "untouched");
        fs::write(&path, b"{ }").unwrap();
        assert!(file_changed(&path, &seen), "edited");
        assert!(!file_changed(&path, &seen), "untouched again");
        *seen.lock().unwrap() = None;
        assert!(file_changed(&path, &seen), "forgotten");
        fs::remove_file(&path).unwrap();
        assert!(file_changed(&path, &seen), "removed");
    }

    #[test]
    fn defaults_match_js_plugin() {
        let config = Config::default();
        assert!(config.also_hide_ignored_users);
        assert!(!config.disable_notifications);
        assert!(config.allow_automod_messages);
        assert!(!config.hide_blocked_user_replies);
        assert!(config.default_hide_users);
        assert!(config.override_users.is_empty());

        let flags = config.flags();
        assert_eq!(
            flags,
            BLOCKED_ACTIVE | BLOCKED_HIDE_IGNORED | BLOCKED_ALLOW_AUTOMOD | BLOCKED_DEFAULT_HIDE
        );
    }

    #[test]
    fn config_round_trips_and_applies_defaults_for_missing_fields() {
        let json = r#"{ "disableNotifications": true, "overrideUsers": "123456789012345678" }"#;
        let config: Config = serde_json::from_str(json).unwrap();
        assert!(config.also_hide_ignored_users);
        assert!(config.disable_notifications);
        assert!(config.allow_automod_messages);
        assert!(!config.hide_blocked_user_replies);
        assert!(config.default_hide_users);
        assert_eq!(config.override_users, "123456789012345678");

        let serialized = serde_json::to_string(&config).unwrap();
        let reparsed: Config = serde_json::from_str(&serialized).unwrap();
        assert_eq!(config, reparsed);
    }

    #[test]
    fn parses_sorts_and_dedups_override_users() {
        let ids =
            parse_override_users(" 300, 100\n200; 100 ,  ").expect("valid override user list");
        assert_eq!(ids, vec![100, 200, 300]);
        assert_eq!(format_override_csv(&ids), "100, 200, 300");
        assert!(parse_override_users("").unwrap().is_empty());
    }

    #[test]
    fn rejects_invalid_override_user_ids() {
        assert!(parse_override_users("0").is_err());
        assert!(parse_override_users("123, abc").is_err());
        assert!(parse_override_users("99999999999999999999999999").is_err());
        assert!(parse_override_users("-42").is_err());
    }

    #[test]
    fn formats_override_summary_by_mode() {
        assert_eq!(
            format_override_summary(&[], true),
            "None configured (shown collapsed overrides)."
        );
        assert_eq!(
            format_override_summary(&[], false),
            "None configured (hidden completely overrides)."
        );
        assert_eq!(
            format_override_summary(&[10, 20, 30, 40], true),
            "4 users shown collapsed: 10, 20, 30, +1 more"
        );
    }
}
