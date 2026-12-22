//! Unified interface registry and `protoncord.features` v1 availability
//! reporting.
//!
//! Both `get_interface` / manifest capability checks and `protoncord.features`
//! draw from [`INTERFACES`], so roadmap interfaces are reported as
//! `PC_FEATURE_UNSUPPORTED` and return `PC_UNSUPPORTED` on lookup consistently.
//!
//! An implemented interface this Discord build has no place for is reported
//! as `PC_FEATURE_UNAVAILABLE`, with why, but is still handed out: a Discord
//! update that breaks one feature must not stop every plugin that touches
//! it. What a plugin registers there waits, and what it asks of a missing
//! place answers `PC_UNSUPPORTED`. [`note_missing`] keeps what each plugin
//! runs without, for its page.

use super::generation::catch_plugin_status;
use crate::{
    settings,
    startup::{self, SiteKind},
};
use protoncord_phoenix_api::{
    ABI_MAJOR, ABI_MINOR, FEATURE_INFO_VERSION, FEATURE_KIND_INTERFACE, FEATURE_KIND_SITE,
    FEATURE_STATE_AVAILABLE, FEATURE_STATE_UNAVAILABLE, FEATURE_STATE_UNSUPPORTED,
    FEATURES_INTERFACE_NAME, FEATURES_INTERFACE_VERSION, FeatureInfoV1, FeatureVisitorFn,
    MESSAGING_INTERFACE_NAME, MESSAGING_INTERFACE_VERSION, NOT_FOUND, OK, PcStr, SECRETS_INTERFACE_NAME, SECRETS_INTERFACE_VERSION,
    SETTINGS_INTERFACE_NAME, SETTINGS_INTERFACE_VERSION, STORAGE_INTERFACE_NAME,
    STORAGE_INTERFACE_VERSION, Status, TASKS_INTERFACE_NAME, TASKS_INTERFACE_VERSION,
    WINDOW_INTERFACE_NAME, WINDOW_INTERFACE_VERSION,
    EXTENSION_INTERFACE_VERSION, QUESTS_INTERFACE_NAME, QUESTS_INTERFACE_VERSION, TRANSLATION_INTERFACE_NAME,
    SPOTIFY_INTERFACE_NAME, SPOTIFY_INTERFACE_VERSION,
    BLOCKED_MESSAGES_INTERFACE_NAME, BLOCKED_MESSAGES_INTERFACE_VERSION,
    DESKTOP_INTERFACE_NAME, DESKTOP_INTERFACE_VERSION, DEVICES_INTERFACE_NAME,
    DEVICES_INTERFACE_VERSION, NET_INTERFACE_NAME, NET_INTERFACE_VERSION,
    REQUESTS_INTERFACE_NAME, REQUESTS_INTERFACE_VERSION, SEND_INTERFACE_NAME, SEND_INTERFACE_VERSION,
    CLIENT_INTERFACE_NAME, CLIENT_INTERFACE_VERSION,
    EXPRESSIONS_INTERFACE_NAME, EXPRESSIONS_INTERFACE_VERSION,
    CHAT_INTERFACE_NAME, CHAT_INTERFACE_VERSION,
    RENDER_INTERFACE_NAME, RENDER_INTERFACE_VERSION,
    THEME_INTERFACE_NAME, THEME_INTERFACE_VERSION,
    MENUS_INTERFACE_NAME, MENUS_INTERFACE_VERSION,
    EVENTS_INTERFACE_NAME, EVENTS_INTERFACE_VERSION,
    COMMANDS_INTERFACE_NAME, COMMANDS_INTERFACE_VERSION,
    HEADER_INTERFACE_NAME, HEADER_INTERFACE_VERSION,
    PROFILES_INTERFACE_NAME, PROFILES_INTERFACE_VERSION,
    NAVIGATION_INTERFACE_NAME, NAVIGATION_INTERFACE_VERSION,
    PRESENCE_INTERFACE_NAME, PRESENCE_INTERFACE_VERSION,
    SOUND_INTERFACE_NAME, SOUND_INTERFACE_VERSION,
    ACTIONS_INTERFACE_NAME, ACTIONS_INTERFACE_VERSION,
    AUDIO_INTERFACE_NAME, AUDIO_INTERFACE_VERSION,
    CHANNELS_INTERFACE_NAME, CHANNELS_INTERFACE_VERSION,
    ACCOUNT_INTERFACE_NAME, ACCOUNT_INTERFACE_VERSION,
    MEMBER_LIST_INTERFACE_NAME, MEMBER_LIST_INTERFACE_VERSION,
    LISTS_INTERFACE_NAME, LISTS_INTERFACE_VERSION,
    OVERLAY_INTERFACE_NAME, OVERLAY_INTERFACE_VERSION,
    SHORTCUTS_INTERFACE_NAME, SHORTCUTS_INTERFACE_VERSION, COMPOSER_INTERFACE_NAME, COMPOSER_INTERFACE_VERSION,
    UPLOADS_INTERFACE_NAME, UPLOADS_INTERFACE_VERSION,
};
use std::{
    collections::BTreeMap,
    ffi::c_void,
    mem::size_of,
    sync::{Mutex, PoisonError},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LiveInterface {
    Window,
    Settings,
    Features,
    Tasks,
    Storage,
    Secrets,
    Messaging,
    Translation,
    Quests,
    Spotify,
    BlockedMessages,
    Net,
    Desktop,
    Devices,
    Requests,
    Send,
    Client,
    Expressions,
    Render,
    Theme,
    Menus,
    Events,
    Commands,
    Header,
    Profiles,
    Navigation,
    Presence,
    Sound,
    Uploads,
    Chat,
    Actions,
    Audio,
    Channels,
    Account,
    MemberList,
    Lists,
    Overlay,
    Shortcuts,
    Composer,
}

impl LiveInterface {
    /// What a plugin does with the interface, in a few words, for the log
    /// and the plugin's page when this build cannot do it.
    pub(crate) fn feature(self) -> &'static str {
        match self {
            Self::Window => "window border",
            Self::Settings => "settings page",
            Self::Features => "feature list",
            Self::Tasks => "background tasks",
            Self::Storage => "storage",
            Self::Secrets => "secrets",
            Self::Messaging => "messaging",
            Self::Translation => "translation",
            Self::Quests => "quests",
            Self::Spotify => "Spotify",
            Self::BlockedMessages => "blocked messages",
            Self::Net => "network",
            Self::Desktop => "desktop",
            Self::Devices => "devices",
            Self::Requests => "request rules",
            Self::Send => "send rules",
            Self::Client => "client tweaks",
            Self::Expressions => "emoji, GIFs and stickers",
            Self::Render => "message rendering",
            Self::Theme => "theme colours",
            Self::Menus => "menus",
            Self::Events => "events",
            Self::Commands => "slash commands",
            Self::Header => "channel header",
            Self::Profiles => "profiles",
            Self::Navigation => "navigation",
            Self::Presence => "presence",
            Self::Sound => "sounds",
            Self::Uploads => "uploads",
            Self::Chat => "chat",
            Self::Actions => "actions",
            Self::Audio => "notification sounds",
            Self::Channels => "channels",
            Self::Account => "account",
            Self::MemberList => "member list",
            Self::Lists => "lists",
            Self::Overlay => "overlay",
            Self::Shortcuts => "shortcuts",
            Self::Composer => "composer",
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct InterfaceSpec {
    name: &'static str,
    capability: &'static str,
    /// `Some((kind, version))` for interfaces implemented in this host ABI;
    /// `None` for planned roadmap interfaces.
    live: Option<(LiveInterface, u32)>,
}

const INTERFACES: &[InterfaceSpec] = &[
    InterfaceSpec {
        name: WINDOW_INTERFACE_NAME,
        capability: "window",
        live: Some((LiveInterface::Window, WINDOW_INTERFACE_VERSION)),
    },
    InterfaceSpec {
        name: SETTINGS_INTERFACE_NAME,
        capability: "settings",
        live: Some((LiveInterface::Settings, SETTINGS_INTERFACE_VERSION)),
    },
    InterfaceSpec {
        name: FEATURES_INTERFACE_NAME,
        capability: "features",
        live: Some((LiveInterface::Features, FEATURES_INTERFACE_VERSION)),
    },
    InterfaceSpec {
        name: TASKS_INTERFACE_NAME,
        capability: "tasks",
        live: Some((LiveInterface::Tasks, TASKS_INTERFACE_VERSION)),
    },
    InterfaceSpec {
        name: STORAGE_INTERFACE_NAME,
        capability: "storage",
        live: Some((LiveInterface::Storage, STORAGE_INTERFACE_VERSION)),
    },
    InterfaceSpec {
        name: SECRETS_INTERFACE_NAME,
        capability: "secrets",
        live: Some((LiveInterface::Secrets, SECRETS_INTERFACE_VERSION)),
    },
    InterfaceSpec {
        name: MESSAGING_INTERFACE_NAME,
        capability: "messaging",
        live: Some((LiveInterface::Messaging, MESSAGING_INTERFACE_VERSION)),
    },
    InterfaceSpec {
        name: TRANSLATION_INTERFACE_NAME,
        capability: "translation",
        live: Some((LiveInterface::Translation, EXTENSION_INTERFACE_VERSION)),
    },
    InterfaceSpec {
        name: QUESTS_INTERFACE_NAME,
        capability: "quests",
        live: Some((LiveInterface::Quests, QUESTS_INTERFACE_VERSION)),
    },
    InterfaceSpec {
        name: SPOTIFY_INTERFACE_NAME,
        capability: "spotify",
        live: Some((LiveInterface::Spotify, SPOTIFY_INTERFACE_VERSION)),
    },
    InterfaceSpec {
        name: BLOCKED_MESSAGES_INTERFACE_NAME,
        capability: "blocked_messages",
        live: Some((
            LiveInterface::BlockedMessages,
            BLOCKED_MESSAGES_INTERFACE_VERSION,
        )),
    },
    InterfaceSpec {
        name: NET_INTERFACE_NAME,
        capability: "net",
        live: Some((LiveInterface::Net, NET_INTERFACE_VERSION)),
    },
    InterfaceSpec {
        name: DESKTOP_INTERFACE_NAME,
        capability: "desktop",
        live: Some((LiveInterface::Desktop, DESKTOP_INTERFACE_VERSION)),
    },
    InterfaceSpec {
        name: DEVICES_INTERFACE_NAME,
        capability: "devices",
        live: Some((LiveInterface::Devices, DEVICES_INTERFACE_VERSION)),
    },
    InterfaceSpec {
        name: REQUESTS_INTERFACE_NAME,
        capability: "requests",
        live: Some((LiveInterface::Requests, REQUESTS_INTERFACE_VERSION)),
    },
    InterfaceSpec {
        name: CLIENT_INTERFACE_NAME,
        capability: "client",
        live: Some((LiveInterface::Client, CLIENT_INTERFACE_VERSION)),
    },
    InterfaceSpec {
        name: EXPRESSIONS_INTERFACE_NAME,
        capability: "expressions",
        live: Some((LiveInterface::Expressions, EXPRESSIONS_INTERFACE_VERSION)),
    },
    InterfaceSpec {
        name: CHAT_INTERFACE_NAME,
        capability: "chat",
        live: Some((LiveInterface::Chat, CHAT_INTERFACE_VERSION)),
    },
    // Planned roadmap interfaces (see docs/plugin-api-roadmap.md).
    InterfaceSpec {
        name: "protoncord.session",
        capability: "session",
        live: None,
    },
    InterfaceSpec {
        name: CHANNELS_INTERFACE_NAME,
        capability: "channels",
        live: Some((LiveInterface::Channels, CHANNELS_INTERFACE_VERSION)),
    },
    InterfaceSpec {
        name: "protoncord.messages",
        capability: "messages",
        live: None,
    },
    InterfaceSpec {
        name: SEND_INTERFACE_NAME,
        capability: "send",
        live: Some((LiveInterface::Send, SEND_INTERFACE_VERSION)),
    },
    InterfaceSpec {
        name: "protoncord.policy",
        capability: "policy",
        live: None,
    },
    InterfaceSpec {
        name: RENDER_INTERFACE_NAME,
        capability: "render",
        live: Some((LiveInterface::Render, RENDER_INTERFACE_VERSION)),
    },
    InterfaceSpec {
        name: "protoncord.ui",
        capability: "ui",
        live: None,
    },
    InterfaceSpec {
        name: EVENTS_INTERFACE_NAME,
        capability: "events",
        live: Some((LiveInterface::Events, EVENTS_INTERFACE_VERSION)),
    },
    InterfaceSpec {
        name: HEADER_INTERFACE_NAME,
        capability: "header",
        live: Some((LiveInterface::Header, HEADER_INTERFACE_VERSION)),
    },
    InterfaceSpec {
        name: "protoncord.users",
        capability: "users",
        live: None,
    },
    InterfaceSpec {
        name: MENUS_INTERFACE_NAME,
        capability: "menus",
        live: Some((LiveInterface::Menus, MENUS_INTERFACE_VERSION)),
    },
    InterfaceSpec {
        name: COMMANDS_INTERFACE_NAME,
        capability: "commands",
        live: Some((LiveInterface::Commands, COMMANDS_INTERFACE_VERSION)),
    },
    InterfaceSpec {
        name: ACTIONS_INTERFACE_NAME,
        capability: "actions",
        live: Some((LiveInterface::Actions, ACTIONS_INTERFACE_VERSION)),
    },
    InterfaceSpec {
        name: AUDIO_INTERFACE_NAME,
        capability: "audio",
        live: Some((LiveInterface::Audio, AUDIO_INTERFACE_VERSION)),
    },
    InterfaceSpec {
        name: MEMBER_LIST_INTERFACE_NAME,
        capability: "member_list",
        live: Some((LiveInterface::MemberList, MEMBER_LIST_INTERFACE_VERSION)),
    },
    InterfaceSpec {
        name: "protoncord.services",
        capability: "services",
        live: None,
    },
    InterfaceSpec {
        name: THEME_INTERFACE_NAME,
        capability: "theme",
        live: Some((LiveInterface::Theme, THEME_INTERFACE_VERSION)),
    },
    InterfaceSpec {
        name: NAVIGATION_INTERFACE_NAME,
        capability: "navigation",
        live: Some((LiveInterface::Navigation, NAVIGATION_INTERFACE_VERSION)),
    },
    InterfaceSpec {
        name: PROFILES_INTERFACE_NAME,
        capability: "profiles",
        live: Some((LiveInterface::Profiles, PROFILES_INTERFACE_VERSION)),
    },
    InterfaceSpec {
        name: "protoncord.media",
        capability: "media",
        live: None,
    },
    InterfaceSpec {
        name: PRESENCE_INTERFACE_NAME,
        capability: "presence",
        live: Some((LiveInterface::Presence, PRESENCE_INTERFACE_VERSION)),
    },
    InterfaceSpec {
        name: SOUND_INTERFACE_NAME,
        capability: "sound",
        live: Some((LiveInterface::Sound, SOUND_INTERFACE_VERSION)),
    },
    InterfaceSpec {
        name: UPLOADS_INTERFACE_NAME,
        capability: "uploads",
        live: Some((LiveInterface::Uploads, UPLOADS_INTERFACE_VERSION)),
    },
    InterfaceSpec {
        name: "protoncord.capture",
        capability: "capture",
        live: None,
    },
    InterfaceSpec {
        name: ACCOUNT_INTERFACE_NAME,
        capability: "account",
        live: Some((LiveInterface::Account, ACCOUNT_INTERFACE_VERSION)),
    },
    InterfaceSpec {
        name: LISTS_INTERFACE_NAME,
        capability: "lists",
        live: Some((LiveInterface::Lists, LISTS_INTERFACE_VERSION)),
    },
    InterfaceSpec {
        name: OVERLAY_INTERFACE_NAME,
        capability: "overlay",
        live: Some((LiveInterface::Overlay, OVERLAY_INTERFACE_VERSION)),
    },
    InterfaceSpec {
        name: SHORTCUTS_INTERFACE_NAME,
        capability: "shortcuts",
        live: Some((LiveInterface::Shortcuts, SHORTCUTS_INTERFACE_VERSION)),
    },
    InterfaceSpec {
        name: COMPOSER_INTERFACE_NAME,
        capability: "composer",
        live: Some((LiveInterface::Composer, COMPOSER_INTERFACE_VERSION)),
    },
];

/// Result of resolving an interface name against [`INTERFACES`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum InterfaceLookup {
    Live {
        kind: LiveInterface,
        name: &'static str,
        capability: &'static str,
        version: u32,
        /// Why this build cannot do what the interface is for, when it
        /// cannot: what `protoncord.features` says of it.
        missing: Option<String>,
    },
    /// Known roadmap interface not implemented in this host ABI.
    Unsupported,
    /// Unknown interface name.
    NotFound,
}

/// Returns whether `capability` corresponds to an interface implemented in this
/// host ABI and may be requested in a plugin manifest.
pub(crate) fn is_supported_capability(capability: &str) -> bool {
    INTERFACES
        .iter()
        .any(|spec| spec.live.is_some() && spec.capability == capability)
}

/// Resolves an interface name for `get_interface`, sharing the same registry
/// and availability rules as `protoncord.features`.
pub(crate) fn lookup_interface(name: &str, has_window: bool) -> InterfaceLookup {
    let Some(spec) = INTERFACES.iter().find(|entry| entry.name == name) else {
        return InterfaceLookup::NotFound;
    };
    let Some((kind, version)) = spec.live else {
        return InterfaceLookup::Unsupported;
    };
    InterfaceLookup::Live {
        kind,
        name: spec.name,
        capability: spec.capability,
        version,
        missing: interface_availability(kind, has_window).err(),
    }
}

/// What each running plugin has asked for that this build lacks, by plugin
/// ID, in the order it first asked.
static MISSING: Mutex<BTreeMap<String, Vec<&'static str>>> = Mutex::new(BTreeMap::new());

/// Keeps that `plugin` runs without `feature`. True the first time, so the
/// caller says so once.
pub(crate) fn note_missing(plugin: &str, feature: &'static str) -> bool {
    let mut missing = MISSING.lock().unwrap_or_else(PoisonError::into_inner);
    let features = missing.entry(plugin.to_owned()).or_default();
    if features.contains(&feature) {
        return false;
    }
    features.push(feature);
    true
}

/// What `plugin` runs without on this build, for its page.
pub(crate) fn missing(plugin: &str) -> Vec<&'static str> {
    MISSING.lock().unwrap_or_else(PoisonError::into_inner).get(plugin).cloned().unwrap_or_default()
}

/// Forgets what `plugin` ran without, as it stops or starts over.
pub(crate) fn forget_missing(plugin: &str) {
    MISSING.lock().unwrap_or_else(PoisonError::into_inner).remove(plugin);
}

fn interface_availability(kind: LiveInterface, has_window: bool) -> Result<(), String> {
    match kind {
        LiveInterface::Window => {
            if has_window {
                Ok(())
            } else {
                Err("Phoenix main window is unavailable".to_owned())
            }
        }
        LiveInterface::Settings => {
            if settings::is_available() {
                Ok(())
            } else {
                Err(startup::site_status(SiteKind::SettingsUi)
                    .err()
                    .unwrap_or_else(|| "Phoenix settings integration is unavailable".to_owned()))
            }
        }
        LiveInterface::Features
        | LiveInterface::Tasks
        | LiveInterface::Storage
        | LiveInterface::Secrets
        | LiveInterface::Net
        | LiveInterface::Desktop
        | LiveInterface::Devices
        // Each tweak says for itself whether this build has its sites.
        | LiveInterface::Client
        | LiveInterface::Expressions
        | LiveInterface::Chat => Ok(()),
        // Actions use the session the send guard recognises.
        LiveInterface::Messaging
        | LiveInterface::Requests
        | LiveInterface::Send
        | LiveInterface::Actions
        | LiveInterface::Account
        | LiveInterface::Uploads => {
            startup::site_status(SiteKind::SendGuard)
        }
        LiveInterface::Theme => crate::startup::palette_status().map_err(str::to_owned),
        LiveInterface::Translation => startup::site_status(SiteKind::Translation),
        LiveInterface::Menus => startup::site_status(SiteKind::Menus),
        LiveInterface::Quests => startup::site_status(SiteKind::QuestBar),
        LiveInterface::Spotify => startup::site_status(SiteKind::Spotify),
        LiveInterface::BlockedMessages => startup::site_status(SiteKind::BlockedMessages),
        LiveInterface::Render => startup::site_status(SiteKind::Render),
        LiveInterface::Events => crate::tweaks::status(crate::events::TWEAK.title),
        LiveInterface::Commands => crate::commands::available_here(),
        LiveInterface::Header => crate::tweaks::status(crate::header::TWEAK.title),
        LiveInterface::Profiles => crate::profiles::available(),
        LiveInterface::Navigation => crate::tweaks::status(crate::navigation::TWEAK.title),
        LiveInterface::Presence => crate::presence::available(),
        LiveInterface::Audio => crate::tweaks::status(crate::sounds::TWEAK.title),
        LiveInterface::Sound => crate::sound::available(),
        LiveInterface::Channels => crate::channels::available(),
        LiveInterface::MemberList => crate::tweaks::status(crate::member_rows::TWEAK.title),
        LiveInterface::Lists => crate::tweaks::status(crate::lists::TWEAK.title),
        LiveInterface::Overlay => crate::overlay::available(),
        LiveInterface::Shortcuts => crate::shortcuts::available(),
        LiveInterface::Composer => crate::fields::available(),
    }
}

struct FeatureRecord {
    kind: u32,
    state: u32,
    interface_version: u32,
    name: &'static str,
    reason: String,
}

impl FeatureRecord {
    fn from_interface(spec: &InterfaceSpec, has_window: bool) -> Self {
        match spec.live {
            Some((kind, version)) => match interface_availability(kind, has_window) {
                Ok(()) => Self {
                    kind: FEATURE_KIND_INTERFACE,
                    state: FEATURE_STATE_AVAILABLE,
                    interface_version: version,
                    name: spec.name,
                    reason: String::new(),
                },
                Err(reason) => Self {
                    kind: FEATURE_KIND_INTERFACE,
                    state: FEATURE_STATE_UNAVAILABLE,
                    interface_version: 0,
                    name: spec.name,
                    reason,
                },
            },
            None => Self {
                kind: FEATURE_KIND_INTERFACE,
                state: FEATURE_STATE_UNSUPPORTED,
                interface_version: 0,
                name: spec.name,
                reason: format!("not implemented in host ABI {ABI_MAJOR}.{ABI_MINOR}"),
            },
        }
    }

    fn site(name: &'static str, status: Result<(), String>) -> Self {
        match status {
            Ok(()) => Self {
                kind: FEATURE_KIND_SITE,
                state: FEATURE_STATE_AVAILABLE,
                interface_version: 0,
                name,
                reason: String::new(),
            },
            Err(reason) => Self {
                kind: FEATURE_KIND_SITE,
                state: FEATURE_STATE_UNAVAILABLE,
                interface_version: 0,
                name,
                reason,
            },
        }
    }

    fn as_abi(&self) -> FeatureInfoV1 {
        FeatureInfoV1 {
            struct_size: size_of::<FeatureInfoV1>() as u32,
            version: FEATURE_INFO_VERSION,
            kind: self.kind,
            state: self.state,
            interface_version: self.interface_version,
            reserved: 0,
            name: PcStr::from_static(self.name),
            reason: PcStr::from_borrowed(&self.reason),
        }
    }
}

fn snapshot(has_window: bool) -> Vec<FeatureRecord> {
    let mut records = Vec::with_capacity(INTERFACES.len() + 3);
    for spec in INTERFACES {
        records.push(FeatureRecord::from_interface(spec, has_window));
    }
    records.push(FeatureRecord::site(
        "phoenix.settings_ui",
        startup::site_status(SiteKind::SettingsUi),
    ));
    records.push(FeatureRecord::site(
        "phoenix.window_redraw",
        startup::site_status(SiteKind::WindowRedraw),
    ));
    for tweak in crate::client::all() {
        records.push(FeatureRecord::site(tweak.feature, crate::client::status(tweak)));
    }
    for (feature, status) in crate::expressions::features() {
        records.push(FeatureRecord::site(feature, status));
    }
    for (feature, status) in crate::profiles::features() {
        records.push(FeatureRecord::site(feature, status));
    }
    for (feature, status) in crate::presence::features() {
        records.push(FeatureRecord::site(feature, status));
    }
    records.push(FeatureRecord::site("chat.jump", crate::chat::can_jump()));
    records.push(FeatureRecord::site("render.spans", crate::tweaks::status(crate::spans::TWEAK.title)));
    records
}

pub(crate) fn visit_all(
    has_window: bool,
    visitor: FeatureVisitorFn,
    user: *mut c_void,
) -> Status {
    for record in snapshot(has_window) {
        let abi = record.as_abi();
        let status = catch_plugin_status(|| {
            // SAFETY: abi and its borrowed PcStr fields stay alive for the callback.
            unsafe { visitor(user, &abi) }
        });
        if status != OK {
            return status;
        }
    }
    OK
}

pub(crate) fn visit_one(
    has_window: bool,
    name: &str,
    visitor: FeatureVisitorFn,
    user: *mut c_void,
) -> Status {
    let Some(record) = snapshot(has_window)
        .into_iter()
        .find(|entry| entry.name == name)
    else {
        return NOT_FOUND;
    };
    let abi = record.as_abi();
    catch_plugin_status(|| {
        // SAFETY: abi and its borrowed PcStr fields stay alive for the callback.
        unsafe { visitor(user, &abi) }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use protoncord_phoenix_api::CANCELLED;

    #[test]
    fn lists_implemented_and_roadmap_features_with_reasons() {
        let mut seen: Vec<(String, u32, u32, u32, String)> = Vec::new();
        unsafe extern "C" fn collect(user: *mut c_void, info: *const FeatureInfoV1) -> Status {
            // SAFETY: test passes a valid Vec and host passes a live FeatureInfoV1.
            let list = unsafe { &mut *user.cast::<Vec<(String, u32, u32, u32, String)>>() };
            let info = unsafe { &*info };
            let name = unsafe { info.name.as_str() }.unwrap().to_owned();
            let reason = unsafe { info.reason.as_str() }.unwrap().to_owned();
            list.push((
                name,
                info.kind,
                info.state,
                info.interface_version,
                reason,
            ));
            OK
        }

        assert_eq!(visit_all(true, collect, (&raw mut seen).cast()), OK);

        for implemented in [
            WINDOW_INTERFACE_NAME,
            FEATURES_INTERFACE_NAME,
            TASKS_INTERFACE_NAME,
            STORAGE_INTERFACE_NAME,
            SECRETS_INTERFACE_NAME,
        ] {
            let entry = seen
                .iter()
                .find(|entry| entry.0 == implemented)
                .unwrap_or_else(|| panic!("missing {implemented}"));
            assert_eq!(entry.1, FEATURE_KIND_INTERFACE);
            assert_eq!(entry.2, FEATURE_STATE_AVAILABLE);
            assert_eq!(entry.3, 1);
            assert!(entry.4.is_empty());
        }

        for unsupported in ["protoncord.session", "protoncord.ui"] {
            let entry = seen
                .iter()
                .find(|entry| entry.0 == unsupported)
                .unwrap_or_else(|| panic!("missing {unsupported}"));
            assert_eq!(entry.1, FEATURE_KIND_INTERFACE);
            assert_eq!(entry.2, FEATURE_STATE_UNSUPPORTED);
            assert_eq!(entry.3, 0);
            assert!(!entry.4.is_empty());
            assert_eq!(lookup_interface(unsupported, true), InterfaceLookup::Unsupported);
        }

        assert_eq!(lookup_interface("protoncord.unknown", true), InterfaceLookup::NotFound);

        let site = seen
            .iter()
            .find(|entry| entry.0 == "phoenix.settings_ui")
            .expect("missing phoenix.settings_ui site");
        assert_eq!(site.1, FEATURE_KIND_SITE);
        assert_eq!(site.2, FEATURE_STATE_UNAVAILABLE);
        assert!(!site.4.is_empty());
    }

    #[test]
    fn get_queries_single_feature_and_handles_missing_and_early_stop() {
        unsafe extern "C" fn stop_after_one(
            user: *mut c_void,
            _info: *const FeatureInfoV1,
        ) -> Status {
            // SAFETY: test passes a valid usize counter.
            let count = unsafe { &mut *user.cast::<usize>() };
            *count += 1;
            CANCELLED
        }

        let mut count = 0usize;
        assert_eq!(
            visit_all(true, stop_after_one, (&raw mut count).cast()),
            CANCELLED
        );
        assert_eq!(count, 1);

        let mut found = 0usize;
        assert_eq!(
            visit_one(
                true,
                STORAGE_INTERFACE_NAME,
                stop_after_one,
                (&raw mut found).cast()
            ),
            CANCELLED
        );
        assert_eq!(found, 1);

        assert_eq!(
            visit_one(
                true,
                "protoncord.unknown",
                stop_after_one,
                (&raw mut found).cast()
            ),
            NOT_FOUND
        );
    }

    #[test]
    fn registry_keeps_capabilities_features_and_lookup_consistent() {
        for spec in INTERFACES {
            match spec.live {
                Some((kind, version)) => {
                    assert!(is_supported_capability(spec.capability));
                    assert_eq!(
                        lookup_interface(spec.name, true),
                        InterfaceLookup::Live {
                            kind,
                            name: spec.name,
                            capability: spec.capability,
                            version,
                            missing: interface_availability(kind, true).err(),
                        }
                    );
                }
                None => {
                    assert!(!is_supported_capability(spec.capability));
                    assert_eq!(
                        lookup_interface(spec.name, true),
                        InterfaceLookup::Unsupported
                    );
                }
            }
        }
    }

    #[test]
    fn an_interface_this_build_has_no_place_for_is_found_with_why() {
        // No Phoenix is patched in a unit test, so the settings page was
        // never found: the interface is still there, with the reason
        // `protoncord.features` gives.
        let InterfaceLookup::Live { kind, missing, .. } = lookup_interface(SETTINGS_INTERFACE_NAME, true) else {
            panic!("the settings interface is implemented");
        };
        assert_eq!(kind, LiveInterface::Settings);
        let reason = missing.expect("no settings page in a unit test");
        assert!(!reason.is_empty());
        assert_eq!(interface_availability(kind, true), Err(reason));
        for name in [TRANSLATION_INTERFACE_NAME, QUESTS_INTERFACE_NAME, MENUS_INTERFACE_NAME, MESSAGING_INTERFACE_NAME] {
            assert!(
                matches!(lookup_interface(name, true), InterfaceLookup::Live { missing: Some(_), .. }),
                "{name}"
            );
        }
        // Those that need nothing of Phoenix's say nothing is missing.
        assert!(matches!(
            lookup_interface(STORAGE_INTERFACE_NAME, false),
            InterfaceLookup::Live { missing: None, .. }
        ));
    }

    #[test]
    fn what_a_plugin_runs_without_is_kept_once_until_forgotten() {
        let plugin = "test.features.missing";
        assert!(missing(plugin).is_empty());
        assert!(note_missing(plugin, "settings page"));
        assert!(!note_missing(plugin, "settings page"));
        assert!(note_missing(plugin, "menus"));
        assert_eq!(missing(plugin), ["settings page", "menus"]);
        assert!(missing("test.features.other").is_empty());
        forget_missing(plugin);
        assert!(missing(plugin).is_empty());
        assert!(note_missing(plugin, "settings page"));
        forget_missing(plugin);
    }
}
