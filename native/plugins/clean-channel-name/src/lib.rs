//! CleanChannelName: Equicord's plugin of the same name for Phoenix. A
//! server's channel list shows channel names without emoji and decoration:
//! `🆕-product-updates` as `product-updates`, `📢 | Announcements` as
//! `Announcements`, small capitals as letters.
//!
//! Only the list changes; the channels keep their names everywhere else,
//! and nothing is sent. A channel's menu has **Keep Original Name**, which
//! leaves that channel as it is (or cleans it again); the settings page
//! lists those channels.

use icu_normalizer::ComposingNormalizerBorrowed;
use icu_properties::{
    CodePointMapData, CodePointSetData,
    props::{ExtendedPictographic, GeneralCategory, GeneralCategoryGroup},
};
use protoncord_phoenix_api::{
    Host, LogLevel, MENU_CHANNEL, MENU_ICON_NONE, MenuItem, PcStr, Plugin, Status, export_plugin,
    options::{Opt, Options},
};
use protonncord_plugin_kit::{clicked_id, ids};
use std::{
    ffi::c_void,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

const OPTIONS: &[Opt] =
    &[Opt::section("Channel names", ""), Opt::text("kept", "Left as they are", "Channel IDs, separated by commas", "")];
const KEEP_ITEM: &str = "keep-original-name";

/// Discord's small capitals and the letters they stand for, as Equicord
/// maps them.
const SMALL_CAPS: &[(char, char)] = &[
    ('ᴀ', 'a'), ('ʙ', 'b'), ('ᴄ', 'c'), ('ᴅ', 'd'), ('ᴇ', 'e'), ('ꜰ', 'f'), ('ɢ', 'g'), ('ʜ', 'h'), ('ɪ', 'i'),
    ('ᴊ', 'j'), ('ᴋ', 'k'), ('ʟ', 'l'), ('ᴍ', 'm'), ('ɴ', 'n'), ('ᴏ', 'o'), ('ᴘ', 'p'), ('ǫ', 'q'), ('ʀ', 'r'),
    ('ꜱ', 's'), ('ᴛ', 't'), ('ᴜ', 'u'), ('ᴠ', 'v'), ('ᴡ', 'w'), ('ʏ', 'y'), ('ᴢ', 'z'),
];

/// Printable ASCII, what Equicord's patterns write as `[ -~]`.
fn printable(c: char) -> bool {
    (' '..='~').contains(&c)
}

fn pictographic(c: char) -> bool {
    CodePointSetData::new::<ExtendedPictographic>().contains(c)
}

fn letter(c: char) -> bool {
    GeneralCategoryGroup::Letter.contains(CodePointMapData::<GeneralCategory>::new().get(c))
}

/// Replaces each `-?X-?`, where `is_x` says what X is, with `separator`.
fn separate(chars: &[char], is_x: impl Fn(char) -> bool, separator: char) -> Vec<char> {
    let mut out = Vec::with_capacity(chars.len());
    let mut at = 0;
    while at < chars.len() {
        let start = if chars[at] == '-' && chars.get(at + 1).is_some_and(|&c| is_x(c)) {
            Some(at + 1)
        } else if is_x(chars[at]) {
            Some(at)
        } else {
            None
        };
        match start {
            Some(x) => {
                at = x + 1;
                if chars.get(at) == Some(&'-') {
                    at += 1;
                }
                out.push(separator);
            }
            None => {
                out.push(chars[at]);
                at += 1;
            }
        }
    }
    out
}

/// Takes out each `[^ -~]?\p{Extended_Pictographic}[^ -~]?`: an emoji with
/// the joiner or variation selector beside it.
fn without_emoji(chars: &[char]) -> Vec<char> {
    let mut out = Vec::with_capacity(chars.len());
    let mut at = 0;
    while at < chars.len() {
        let emoji = if !printable(chars[at]) && chars.get(at + 1).is_some_and(|&c| pictographic(c)) {
            Some(at + 1)
        } else if pictographic(chars[at]) {
            Some(at)
        } else {
            None
        };
        match emoji {
            Some(emoji) => {
                at = emoji + 1;
                if chars.get(at).is_some_and(|&c| !printable(c)) {
                    at += 1;
                }
            }
            None => {
                out.push(chars[at]);
                at += 1;
            }
        }
    }
    out
}

/// The name without emoji and decoration, as Equicord's `computeClean`
/// makes it, then without spaces at either end. Voice channels and
/// categories (types 2 and 4) separate words with spaces, others with
/// dashes. A name that would be left empty stays as it is.
fn clean(name: &str, kind: u64) -> String {
    let separator = if matches!(kind, 2 | 4) { ' ' } else { '-' };
    let normal = ComposingNormalizerBorrowed::new_nfkc().normalize(name);
    let chars: Vec<char> = normal
        .chars()
        .map(|c| SMALL_CAPS.iter().find(|(small, _)| *small == c).map_or(c, |(_, plain)| *plain))
        .collect();
    let chars = without_emoji(&chars);
    let chars = separate(&chars, |c| c == '|', separator);
    let chars = separate(&chars, |c| !letter(c) && !printable(c), separator);
    let mut text = String::with_capacity(chars.len());
    for c in chars {
        if !(c == '-' && text.ends_with('-')) {
            text.push(c);
        }
    }
    let text = text.strip_prefix('-').unwrap_or(&text);
    let text = text.strip_suffix('-').unwrap_or(text).trim();
    if text.is_empty() { name.to_owned() } else { text.to_owned() }
}

/// `kept` with `channel` added, or taken out when it is there already.
fn toggled(kept: &str, channel: u64) -> String {
    let mut channels: Vec<u64> = ids(kept).into_iter().filter(|&id| id != 0).collect();
    if let Some(at) = channels.iter().position(|&id| id == channel) {
        channels.remove(at);
    } else {
        channels.push(channel);
    }
    channels.sort_unstable();
    channels.iter().map(u64::to_string).collect::<Vec<_>>().join(", ")
}

/// Cleaned names logged, for the check: the first few only.
const LOGGED: usize = 5;

struct Shared {
    host: Host,
    options: Options,
    logged: AtomicUsize,
}

impl Shared {
    /// The list asks again about every channel.
    fn refresh(&self) {
        if let Err(status) = self.host.lists().and_then(|lists| lists.refresh()) {
            self.host.log(LogLevel::WARN, &format!("could not refresh the channel list: status {status}"));
        }
    }

    fn name(&self, channel: u64, json: &str) -> Option<String> {
        if ids(&self.options.text("kept")).contains(&channel) {
            return None;
        }
        let listed: serde_json::Value = serde_json::from_str(json).ok()?;
        let name = listed["name"].as_str()?;
        let cleaned = clean(name, listed["type"].as_u64().unwrap_or(0));
        if cleaned == name {
            return None;
        }
        if self.logged.fetch_add(1, Ordering::Relaxed) < LOGGED {
            self.host.log(LogLevel::INFO, &format!("showing a channel as \"{cleaned}\""));
        }
        Some(cleaned)
    }
}

struct CleanChannelName {
    shared: Arc<Shared>,
}

impl Plugin for CleanChannelName {
    fn new(host: Host) -> Result<Self, Status> {
        Ok(Self { shared: Arc::new(Shared { host, options: Options::load(host, OPTIONS)?, logged: AtomicUsize::new(0) }) })
    }

    fn start(&mut self) -> Result<(), Status> {
        let shared = &self.shared;
        shared.options.publish("CleanChannelName", "Shows channel names in the channel list without emoji and decoration.")?;
        let user = (&raw const self.shared).cast_mut().cast();
        // SAFETY: the plugin instance, and the Arc in it, outlive the
        // registration.
        unsafe { shared.options.settings().set_handler(Some(on_setting), user)? };
        let namer = Arc::clone(shared);
        shared.host.lists()?.set_channel_namer(move |listed| namer.name(listed.channel, listed.json))?;
        let clicked = Arc::clone(shared);
        let menus = shared.host.menus()?;
        menus.set_handler(move |click| {
            if click.item != KEEP_ITEM {
                return;
            }
            let Some(channel) = clicked_id(click.target, "channel") else { return };
            let kept = toggled(&clicked.options.text("kept"), channel);
            if clicked.options.set_text("kept", &kept).is_ok() {
                clicked.host.log(LogLevel::INFO, "changed the channels left as they are");
                clicked.refresh();
            }
        })?;
        menus.set_items(&[MenuItem {
            menu: MENU_CHANNEL,
            id: KEEP_ITEM,
            label: "Keep Original Name",
            flags: 0,
            icon: MENU_ICON_NONE,
        }])?;
        shared.host.log(LogLevel::INFO, "cleaning channel names in the channel list");
        Ok(())
    }
}

unsafe extern "C" fn on_setting(user: *mut c_void, id: PcStr, _channel: u64, value: u8) {
    let _ = std::panic::catch_unwind(|| {
        // SAFETY: the user pointer is the plugin's `Arc<Shared>`.
        let shared = unsafe { &*user.cast::<Arc<Shared>>() };
        if let Ok(id) = unsafe { id.as_str() }
            && shared.options.handle(id, value) == Ok(true)
        {
            shared.refresh();
        }
    });
}

export_plugin! {
    type: CleanChannelName,
    id: "protonncord.clean-channel-name",
    name: "CleanChannelName",
    version: "0.1.0",
    capabilities: ["lists", "menus", "settings", "storage", "desktop"]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn emoji_and_their_joiners_go() {
        assert_eq!(clean("🆕-product-updates", 5), "product-updates");
        assert_eq!(clean("♾\u{fe0f}-collab-announcements", 5), "collab-announcements");
        assert_eq!(clean("💙-wellbeing-bulletin", 0), "wellbeing-bulletin");
    }

    #[test]
    fn bars_and_symbols_become_separators() {
        assert_eq!(clean("📢 | Announcements", 4), "Announcements");
        assert_eq!(clean("chat│general", 0), "chat-general");
        assert_eq!(clean("「general」", 0), "general");
        assert_eq!(clean("voice・room", 2), "voice room");
    }

    #[test]
    fn decoration_becomes_letters() {
        assert_eq!(clean("ᴄʜᴀᴛ", 0), "chat");
        // NFKC: full-width and mathematical letters are plain ones.
        assert_eq!(clean("ｇｅｎｅｒａｌ", 0), "general");
        assert_eq!(clean("𝐠𝐞𝐧𝐞𝐫𝐚𝐥", 0), "general");
    }

    #[test]
    fn plain_names_and_other_scripts_stay() {
        assert_eq!(clean("general-chat", 0), "general-chat");
        assert_eq!(clean("Town Hall General", 4), "Town Hall General");
        assert_eq!(clean("общий-чат", 0), "общий-чат");
        assert_eq!(clean("雑談", 0), "雑談");
    }

    #[test]
    fn a_name_of_only_emoji_is_left() {
        assert_eq!(clean("🎉", 0), "🎉");
    }

    #[test]
    fn the_menu_item_adds_and_takes_out_a_channel() {
        assert_eq!(toggled("", 5), "5");
        assert_eq!(toggled("7, 5", 6), "5, 6, 7");
        assert_eq!(toggled("5, 7", 5), "7");
    }
}
