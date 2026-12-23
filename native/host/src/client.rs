//! `protoncord.client`: small changes to Discord's client that plugins
//! switch on by name. Each is a [`ClientTweak`] built on a tweak in
//! `tweaks.rs`, whose sites are found, checked and installed before
//! Phoenix's entry point; it does nothing until a plugin asks, and stops
//! when the last plugin that asked lets go or unloads.
//!
//! Several plugins may ask for the same tweak: it stays on while any does,
//! with the value the latest asked for.

mod always_trust;
mod custom_idle;
mod disable_call_idle;
mod expand_roles;
mod image_quality;
mod long_messages;
mod multi_voice;
mod experiments;
mod no_f1;
mod no_rpc;
mod platform_spoofer;
mod no_masked_paste;
mod no_middle_click_open;
mod no_pending_count;
mod no_system_badge;
mod open_in_app;
mod notification_volume;
mod title;
mod youtube_adblock;

use crate::tweaks::Tweak;
use std::{
    collections::BTreeMap,
    sync::{Mutex, PoisonError},
};

pub(crate) use always_trust::TWEAK as ALWAYS_TRUST_TWEAK;
pub(crate) use custom_idle::TWEAK as CUSTOM_IDLE_TWEAK;
pub(crate) use disable_call_idle::TWEAK as DISABLE_CALL_IDLE_TWEAK;
pub(crate) use expand_roles::TWEAK as EXPAND_ROLES_TWEAK;
pub(crate) use image_quality::TWEAK as IMAGE_QUALITY_TWEAK;
pub(crate) use long_messages::{LIMIT_TEST as LENGTH_LIMIT_TEST, TWEAK as LONG_MESSAGES_TWEAK, length_check};
pub(crate) use multi_voice::{JOIN as MULTI_VOICE_JOIN, LOCKS as MULTI_VOICE_LOCKS, TWEAK as MULTI_VOICE_TWEAK};
pub(crate) use experiments::TWEAK as EXPERIMENTS_TWEAK;
pub(crate) use no_f1::{
    FOCUS_KEY, FOCUS_PRESS, KEY_TEST as NO_F1_KEY_TEST, TWEAK as NO_F1_TWEAK, focus_answer,
    forget_focus_answer, installed as focus_press_installed,
};
pub(crate) use no_rpc::TWEAK as NO_RPC_TWEAK;
pub(crate) use platform_spoofer::TWEAK as PLATFORM_TWEAK;
pub(crate) use no_masked_paste::TWEAK as NO_MASKED_PASTE_TWEAK;
pub(crate) use no_middle_click_open::TWEAK as NO_MIDDLE_CLICK_OPEN_TWEAK;
pub(crate) use no_pending_count::TWEAK as NO_PENDING_COUNT_TWEAK;
pub(crate) use no_system_badge::TWEAK as NO_SYSTEM_BADGE_TWEAK;
pub(crate) use open_in_app::TWEAK as OPEN_IN_APP_TWEAK;
pub(crate) use notification_volume::TWEAK as NOTIFICATION_VOLUME_TWEAK;
pub(crate) use title::TWEAK as TITLE_TWEAK;
pub(crate) use youtube_adblock::TWEAK as YOUTUBE_ADBLOCK_TWEAK;

pub(crate) struct ClientTweak {
    /// What a plugin names it by, such as `no-f1`.
    pub(crate) name: &'static str,
    /// The name `protoncord.features` reports it under.
    pub(crate) feature: &'static str,
    /// The permission a plugin needs to ask for it, as `Scopes::holds`
    /// takes it.
    pub(crate) permission: &'static str,
    /// The tweak whose sites it works through.
    pub(crate) tweak: &'static Tweak,
    /// Whether it takes a value.
    pub(crate) accepts: fn(&str) -> bool,
    /// Makes Phoenix behave as the value says; `None` is Phoenix's own way.
    pub(crate) apply: fn(Option<&str>),
}

const CLIENT_TWEAKS: &[&ClientTweak] = &[
    &no_f1::CLIENT,
    &title::CLIENT,
    &always_trust::CLIENT,
    &no_system_badge::CLIENT,
    &custom_idle::CLIENT,
    &disable_call_idle::CLIENT,
    &multi_voice::CLIENT,
    &no_rpc::CLIENT,
    &platform_spoofer::CLIENT,
    &no_middle_click_open::CLIENT,
    &open_in_app::CLIENT,
    &notification_volume::CLIENT,
    &no_pending_count::CLIENT,
    &image_quality::CLIENT,
    &youtube_adblock::CLIENT,
    &no_masked_paste::CLIENT,
    &long_messages::CLIENT,
    &experiments::CLIENT,
    &expand_roles::CLIENT,
    &crate::hover_bar::SHOW_ALL_CLIENT,
    &crate::quick_reactions::MORE_CLIENT,
];

/// Who asked for each tweak and with what value, oldest first.
static ASKED: Mutex<BTreeMap<&'static str, Vec<(u64, String)>>> = Mutex::new(BTreeMap::new());

pub(crate) fn find(name: &str) -> Option<&'static ClientTweak> {
    CLIENT_TWEAKS.iter().copied().find(|tweak| tweak.name == name)
}

pub(crate) fn all() -> &'static [&'static ClientTweak] {
    CLIENT_TWEAKS
}

/// Whether the tweak can be made on this Phoenix build, or why not.
pub(crate) fn status(tweak: &ClientTweak) -> Result<(), String> {
    crate::tweaks::status(tweak.tweak.title)
}

/// Turns `tweak` on for `owner`, or changes its value.
pub(crate) fn set(owner: u64, tweak: &'static ClientTweak, value: &str) {
    change(tweak, |asked| {
        asked.retain(|(who, _)| *who != owner);
        asked.push((owner, value.to_owned()));
    });
}

/// Turns `tweak` off for `owner`.
pub(crate) fn clear(owner: u64, tweak: &'static ClientTweak) {
    change(tweak, |asked| asked.retain(|(who, _)| *who != owner));
}

/// Turns off every tweak `owner` asked for.
pub(crate) fn revoke(owner: u64) {
    for tweak in CLIENT_TWEAKS {
        clear(owner, tweak);
    }
}

fn change(tweak: &'static ClientTweak, edit: impl FnOnce(&mut Vec<(u64, String)>)) {
    let mut asked = ASKED.lock().unwrap_or_else(PoisonError::into_inner);
    let list = asked.entry(tweak.name).or_default();
    let before = list.last().map(|(_, value)| value.clone());
    edit(list);
    let after = list.last().map(|(_, value)| value.clone());
    if before == after {
        return;
    }
    // Applied under the lock, so changes reach Phoenix in the order made.
    (tweak.apply)(after.as_deref());
    let what = match (&before, &after) {
        (None, Some(_)) => "is on, as a plugin asked",
        (Some(_), Some(_)) => "has a new value",
        _ => "is off",
    };
    crate::log("client", "INFO", &format!("{} {what}", tweak.name));
}

/// Accepts only the empty value: the tweak is on or off.
pub(crate) fn no_value(value: &str) -> bool {
    value.is_empty()
}

#[cfg(test)]
mod tests {
    #[test]
    fn names_are_unique_and_each_tweak_is_listed() {
        let mut names: Vec<&str> = super::all().iter().map(|tweak| tweak.name).collect();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), super::all().len());
        for tweak in super::all() {
            assert!(crate::tweaks::report().iter().any(|(title, _)| *title == tweak.tweak.title));
            assert!(tweak.feature.starts_with("client."));
            assert!(protoncord_sandbox::grants::KINDS.iter().any(|kind| kind.key == tweak.permission));
        }
    }
}
