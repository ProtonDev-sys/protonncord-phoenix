//! MessageCompression: a message longer than Discord allows is sent
//! compressed, so it fits, and messages sent so are drawn expanded.
//!
//! The text is compressed with LZUTF8 and its bytes written 14 bits to a
//! character, as CJK ideographs from U+4E00 to U+8DFF, which Discord counts
//! as one character each, after the mark 🗜 and one character saying how
//! many bits of the last are padding. Without the plugin, the message reads
//! as the mark and a run of ideographs.

use protoncord_phoenix_api::{Host, LogLevel, PcStr, Plugin, Status, TWEAK_LONG_MESSAGES, export_plugin, options::{Opt, Options}};
use protonncord_plugin_kit::{
    edit_content, lzutf8,
    render::Change,
    text::{LIMIT, NITRO_LIMIT, units},
};
use std::{
    ffi::c_void,
    sync::{Arc, atomic::{AtomicBool, Ordering}},
};

const TITLE: &str = "MessageCompression";
const DESCRIPTION: &str = "Compresses a message longer than Discord allows so it fits, and expands such messages when shown.";
/// What a compressed message starts with.
const MARK: char = '🗜';
const FIRST: u32 = 0x4e00;
const BITS: u32 = 14;
/// The most text drawn in place of a message: the renderer's limit.
const MOST_SHOWN: usize = 16 << 10;

const OPTIONS: &[Opt] = &[
    Opt::switch("nitro", "I have Nitro", "", false),
];

/// `text`, compressed and written as characters after the mark.
pub fn compress(text: &str) -> String {
    let bytes = lzutf8::compress(text);
    let total = bytes.len() as u32 * 8;
    let padding = (BITS - total % BITS) % BITS;
    let mut out = String::with_capacity(bytes.len() * 2 + 8);
    out.push(MARK);
    out.push(char::from_u32(FIRST + padding).expect("an ideograph"));
    let (mut held, mut count) = (0u32, 0u32);
    for byte in bytes {
        held = held << 8 | u32::from(byte);
        count += 8;
        while count >= BITS {
            count -= BITS;
            out.push(char::from_u32(FIRST + (held >> count & ((1 << BITS) - 1))).expect("an ideograph"));
        }
        held &= (1 << count) - 1;
    }
    if count > 0 {
        out.push(char::from_u32(FIRST + (held << (BITS - count))).expect("an ideograph"));
    }
    out
}

/// What a compressed message says, or `None` if it is not one.
pub fn expand(message: &str) -> Option<String> {
    let mut chars = message.trim().strip_prefix(MARK)?.chars();
    let value = |c: char| (u32::from(c).wrapping_sub(FIRST) < 1 << BITS).then(|| u32::from(c) - FIRST);
    let padding = value(chars.next()?)?;
    let values: Vec<u32> = chars.map(value).collect::<Option<_>>()?;
    let total = (values.len() as u32 * BITS).checked_sub(padding)?;
    if padding >= BITS || total % 8 != 0 {
        return None;
    }
    let mut bytes = Vec::with_capacity(total as usize / 8);
    let (mut held, mut count) = (0u32, 0u32);
    for value in values {
        held = held << BITS | value;
        count += BITS;
        while count >= 8 && bytes.len() < total as usize / 8 {
            count -= 8;
            bytes.push((held >> count) as u8);
        }
        held &= (1 << count) - 1;
    }
    lzutf8::decompress(&bytes)
}

/// At most `MOST_SHOWN` bytes of `text`, whole characters.
fn shown(text: &str) -> &str {
    let mut end = text.len().min(MOST_SHOWN);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

struct MessageCompression {
    host: Host,
    options: Arc<Options>,
}

impl Plugin for MessageCompression {
    fn new(host: Host) -> Result<Self, Status> {
        Ok(Self { host, options: Arc::new(Options::load(host, OPTIONS)?) })
    }

    fn start(&mut self) -> Result<(), Status> {
        self.options.publish(TITLE, DESCRIPTION)?;
        // SAFETY: the plugin instance outlives the registration; the host
        // drains events before dropping it.
        unsafe { self.options.settings().set_handler(Some(on_event), (self as *mut Self).cast())? };
        let (host, options) = (self.host, Arc::clone(&self.options));
        self.host.send_hooks()?.set(move |outgoing| {
            let limit = if options.on("nitro") { NITRO_LIMIT } else { LIMIT };
            edit_content(outgoing.body, |content| {
                let length = units(content);
                if length <= limit {
                    return None;
                }
                let compressed = compress(content);
                if units(&compressed) > limit {
                    host.log(LogLevel::WARN, &format!("a message of {length} characters is too long even compressed"));
                    return None;
                }
                host.log(LogLevel::INFO, &format!("compressed a message of {length} characters to {}", units(&compressed)));
                Some(compressed)
            })
        })?;
        let expanded = AtomicBool::new(false);
        self.host.render()?.set(move |shown_message| {
            if !shown_message.json.contains(MARK) {
                return None;
            }
            let message = protonncord_plugin_kit::render::message(shown_message.json)?;
            let text = expand(&message.content)?;
            if !expanded.swap(true, Ordering::Relaxed) {
                host.log(LogLevel::INFO, &format!("expanded a compressed message of {} characters", units(&text)));
            }
            let mut change = Change::content(shown(&text));
            if text.len() > MOST_SHOWN {
                change.accessories.push("Expanded, too long to show all of it".into());
            }
            change.answer()
        })?;
        // The host turns it off again when the plugin unloads. Without it,
        // Phoenix refuses a long message before it gets here, and those
        // others send are expanded all the same.
        if let Err(status) = self.host.client().and_then(|client| client.on(TWEAK_LONG_MESSAGES)) {
            host.log(LogLevel::WARN, &format!("long messages cannot be sent: status {status}"));
            self.options.set_notice("Long messages cannot be sent with this version of Discord.");
        }
        Ok(())
    }
}

unsafe extern "C" fn on_event(user: *mut c_void, id: PcStr, _channel: u64, value: u8) {
    let _ = std::panic::catch_unwind(|| {
        // SAFETY: the user pointer is the plugin instance.
        let plugin = unsafe { &*user.cast::<MessageCompression>() };
        if let Ok(id) = unsafe { id.as_str() } {
            let _ = plugin.options.handle(id, value);
        }
    });
}

export_plugin! {
    type: MessageCompression,
    id: "protonncord.message-compression",
    name: "MessageCompression",
    version: "0.1.0",
    capabilities: ["send", "render", "client", "settings", "storage"]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips() {
        for text in [
            "a",
            "ab",
            "hello",
            "née, naïve café 😀 — ünïcödé",
            &"The quick brown fox jumps over the lazy dog.\n".repeat(100),
            &(0..3000).map(|i| char::from(b'a' + (i * 7 % 26) as u8)).collect::<String>(),
        ] {
            let compressed = compress(text);
            assert!(compressed.starts_with(MARK));
            assert!(compressed.chars().skip(1).all(|c| (0x4e00..0x8e00).contains(&u32::from(c))));
            assert_eq!(expand(&compressed).as_deref(), Some(text), "{text}");
        }
    }

    #[test]
    fn makes_a_long_message_fit() {
        let text = "Each line of this message says much the same as the line before it.\n".repeat(60);
        assert!(units(&text) > LIMIT);
        let compressed = compress(&text);
        assert!(units(&compressed) <= LIMIT, "{}", units(&compressed));
    }

    #[test]
    fn leaves_other_messages_alone() {
        assert_eq!(expand("hello"), None);
        assert_eq!(expand("🗜"), None);
        assert_eq!(expand("🗜 not compressed"), None);
        // Padding that does not add up.
        let compressed = compress("hello there");
        let mut broken: String = compressed.chars().take(1).collect();
        broken.push(char::from_u32(FIRST + 13).unwrap());
        broken.extend(compressed.chars().skip(2));
        assert_eq!(expand(&broken), None);
    }

    #[test]
    fn shows_at_most_what_the_renderer_takes() {
        let long = "é".repeat(MOST_SHOWN);
        assert!(shown(&long).len() <= MOST_SHOWN);
        assert!(shown(&long).len() >= MOST_SHOWN - 1);
        assert_eq!(shown("short"), "short");
    }
}
