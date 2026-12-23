//! CleanChannelName: Equicord's plugin of the same name for Phoenix. A
//! server's channel list shows channel names without emoji and decoration:
//! `🆕-product-updates` as `product-updates`, `📢 | Announcements` as
//! `Announcements`, small capitals as letters.
//!
//! Only the list changes; the channels keep their names everywhere else,
//! and nothing is sent. A channel's menu has **Keep Original Name**, which
//! leaves that channel as it is; the settings page lists those channels.

use icu_normalizer::ComposingNormalizerBorrowed;
use icu_properties::{
    CodePointMapData, CodePointSetData,
    props::{ExtendedPictographic, GeneralCategory},
};
use protoncord_phoenix_api::{
    CHANNELS, Host, LogLevel, PcStr, Plugin, Status, export_plugin,
    options::{Opt, Options},
};
use std::{
    ffi::c_void,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

const OPTIONS: &[Opt] = &[Opt::list("kept", "Keep original names", CHANNELS, "Keep Original Name")];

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

/// Whether `c` is written in words: a letter, a digit, or a mark on one,
/// without which Hindi or Thai cannot be read. The marks that pick how a
/// character is drawn are none of these.
fn in_words(c: char) -> bool {
    use GeneralCategory::{
        DecimalNumber, LowercaseLetter, ModifierLetter, NonspacingMark, OtherLetter, SpacingMark, TitlecaseLetter, UppercaseLetter,
    };
    let drawn = matches!(c, '\u{fe00}'..='\u{fe0f}' | '\u{e0100}'..='\u{e01ef}');
    !drawn
        && matches!(
            CodePointMapData::<GeneralCategory>::new().get(c),
            UppercaseLetter | LowercaseLetter | TitlecaseLetter | ModifierLetter | OtherLetter | NonspacingMark | SpacingMark | DecimalNumber
        )
}

/// Whether the character at `at` is decoration. A joiner inside a word, as
/// Persian has, is not.
fn decoration(chars: &[char], at: usize) -> bool {
    let word = |at: Option<usize>| at.and_then(|at| chars.get(at)).is_some_and(|&c| in_words(c));
    match chars[at] {
        '\u{200c}' | '\u{200d}' => !(word(at.checked_sub(1)) && word(Some(at + 1))),
        c => !printable(c) && !in_words(c),
    }
}

/// Replaces each `-?X-?`, where `is_x` says where an X is, with `separator`.
fn separate(chars: &[char], is_x: impl Fn(usize) -> bool, separator: char) -> Vec<char> {
    let mut out = Vec::with_capacity(chars.len());
    let mut at = 0;
    while at < chars.len() {
        let start = if chars[at] == '-' && at + 1 < chars.len() && is_x(at + 1) {
            Some(at + 1)
        } else if is_x(at) {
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
/// the joiner or variation selector beside it, though not a letter of the
/// word beside it, which Equicord's pattern takes where it is not Latin.
fn without_emoji(chars: &[char]) -> Vec<char> {
    let beside = |c: char| !printable(c) && !in_words(c);
    let mut out = Vec::with_capacity(chars.len());
    let mut at = 0;
    while at < chars.len() {
        let emoji = if beside(chars[at]) && chars.get(at + 1).is_some_and(|&c| pictographic(c)) {
            Some(at + 1)
        } else if pictographic(chars[at]) {
            Some(at)
        } else {
            None
        };
        match emoji {
            Some(emoji) => {
                at = emoji + 1;
                if chars.get(at).is_some_and(|&c| beside(c)) {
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
    let chars = separate(&chars, |at| chars[at] == '|', separator);
    let chars = separate(&chars, |at| decoration(&chars, at), separator);
    let mut text = String::with_capacity(chars.len());
    for c in chars {
        if !(matches!(c, '-' | ' ') && text.ends_with(c)) {
            text.push(c);
        }
    }
    let text = text.strip_prefix('-').unwrap_or(&text);
    let text = text.strip_suffix('-').unwrap_or(text).trim();
    if text.is_empty() { name.to_owned() } else { text.to_owned() }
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
        if self.options.ids("kept").contains(&channel) {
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
            shared.host.log(LogLevel::INFO, "changed the channels left as they are");
            shared.refresh();
        }
    });
}

export_plugin! {
    type: CleanChannelName,
    id: "protonncord.clean-channel-name",
    name: "CleanChannelName",
    version: "0.1.0",
    capabilities: ["lists", "settings", "storage"]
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
        // Marks on letters, digits of their own, and a joiner in a word.
        for name in ["हिंदी-चैट", "ห้องแชท-๑๒", "می\u{200c}خواهم", "دردشة-٣"] {
            let normal = ComposingNormalizerBorrowed::new_nfkc().normalize(name);
            assert_eq!(clean(name, 0), normal);
        }
    }

    #[test]
    fn an_emoji_leaves_the_word_beside_it_whole() {
        assert_eq!(clean("💬чат", 0), "чат");
        assert_eq!(clean("雑談💬", 0), "雑談");
        assert_eq!(clean("💬हिंदी", 0), "हिंदी");
        assert_eq!(clean("1\u{fe0f}\u{20e3}-rules", 0), "1-rules");
        assert_eq!(clean("👨\u{200d}💻-code", 0), "code");
        assert_eq!(clean("General 🎮 Chat", 2), "General Chat");
    }

    #[test]
    fn a_name_of_only_emoji_is_left() {
        assert_eq!(clean("🎉", 0), "🎉");
    }
}
