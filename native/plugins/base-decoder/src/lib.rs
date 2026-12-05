//! BaseDecoder: Equicord's DecodeBase64 for Phoenix. A message's menu gets
//! **Decode Base64**, which finds the Base64 in the message's text, decodes
//! it and shows what is readable, with a button that copies it.

use protoncord_phoenix_api::{
    Dialog, DialogOutcome, Host, LogLevel, MENU_ICON_DETAILS, MENU_ITEM_NEEDS_TEXT, MENU_MESSAGE, MenuClick, MenuItem, PcStr, Plugin,
    Status, export_plugin,
    options::{Opt, Options},
};
use protonncord_plugin_kit::clicked_message;
use std::{ffi::c_void, sync::Arc};

const ITEM: &str = "decode-base64";

const OPTIONS: &[Opt] = &[
    Opt::section("Window", "What Decode Base64 shows"),
    Opt::switch("encoded", "The Base64 too", "Above what each piece decodes to", false),
];

fn is_base64(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'+' || byte == b'/'
}

/// The runs of Base64 in `text`: at least four characters of its alphabet,
/// with their padding, standing as words of their own.
fn candidates(text: &str) -> Vec<&str> {
    let bytes = text.as_bytes();
    let mut found = Vec::new();
    let mut at = 0;
    while at < bytes.len() {
        if !is_base64(bytes[at]) || (at > 0 && is_base64(bytes[at - 1])) {
            at += 1;
            continue;
        }
        let mut end = at;
        while end < bytes.len() && is_base64(bytes[end]) {
            end += 1;
        }
        let mut padded = end;
        while padded < bytes.len() && padded - end < 2 && bytes[padded] == b'=' {
            padded += 1;
        }
        if end - at >= 4 {
            found.push(&text[at..padded]);
        }
        at = padded.max(at + 1);
    }
    found
}

/// Decodes standard Base64, padded or not.
fn decode(encoded: &str) -> Option<Vec<u8>> {
    let digits: Vec<u8> = encoded
        .trim_end_matches('=')
        .bytes()
        .map(|byte| match byte {
            b'A'..=b'Z' => Some(byte - b'A'),
            b'a'..=b'z' => Some(byte - b'a' + 26),
            b'0'..=b'9' => Some(byte - b'0' + 52),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        })
        .collect::<Option<_>>()?;
    if digits.len() % 4 == 1 {
        return None;
    }
    let mut out = Vec::with_capacity(digits.len() * 3 / 4);
    for chunk in digits.chunks(4) {
        let value = chunk.iter().enumerate().fold(0u32, |value, (index, &digit)| value | u32::from(digit) << (18 - 6 * index));
        out.extend_from_slice(&value.to_be_bytes()[1..chunk.len()]);
    }
    Some(out)
}

/// Each piece of Base64 that decodes to readable text, with that text.
fn decoded(text: &str) -> Vec<(&str, String)> {
    candidates(text)
        .into_iter()
        .filter_map(|encoded| Some((encoded, String::from_utf8(decode(encoded)?).ok()?)))
        .filter(|(_, text)| {
            !text.trim().is_empty() && !text.chars().any(|c| c.is_control() && c != '\n' && c != '\t' && c != '\r')
        })
        .collect()
}

/// What the window shows: each decoded text, under its Base64 if wanted.
fn body(found: &[(&str, String)], encoded: bool) -> String {
    let pieces: Vec<String> = found
        .iter()
        .map(|(base64, text)| if encoded { format!("{base64}\n{text}") } else { text.clone() })
        .collect();
    pieces.join(if encoded { "\n\n" } else { "\n" })
}

fn show(host: Host, options: &Options, click: &MenuClick<'_>) -> Result<(), Status> {
    if click.item != ITEM {
        return Ok(());
    }
    let Some(message) = clicked_message(click.target) else { return Ok(()) };
    let content = message.get("content").and_then(|content| content.as_str()).unwrap_or_default();
    let found = decoded(content);
    host.log(LogLevel::INFO, &format!("{} pieces of Base64 that decode to text", found.len()));
    let desktop = host.desktop()?;
    let shown = body(&found, options.on("encoded"));
    let (text, buttons): (&str, &[&str]) =
        if found.is_empty() { ("This message has no Base64 in it.", &[]) } else { (&shown, &["Copy"]) };
    if desktop.show(&Dialog { title: "Decoded Base64", body: text, markdown: false, buttons, image: None, active: None })?
        == DialogOutcome::Button(0)
    {
        desktop.set_clipboard_text(&body(&found, false))?;
        host.log(LogLevel::INFO, "copied the decoded text");
    }
    Ok(())
}

struct BaseDecoder {
    host: Host,
    options: Arc<Options>,
}

impl Plugin for BaseDecoder {
    fn new(host: Host) -> Result<Self, Status> {
        Ok(Self { host, options: Arc::new(Options::load(host, OPTIONS)?) })
    }

    fn start(&mut self) -> Result<(), Status> {
        self.options.publish("BaseDecoder", "Decodes the Base64 in a message and shows it.")?;
        // SAFETY: the plugin instance outlives the registration; the host
        // drains events before dropping it.
        unsafe { self.options.settings().set_handler(Some(on_event), (self as *mut Self).cast())? };
        let (host, options, menus) = (self.host, Arc::clone(&self.options), self.host.menus()?);
        menus.set_handler(move |click| {
            if let Err(status) = show(host, &options, click) {
                host.log(LogLevel::WARN, &format!("could not show the decoded text: {status}"));
            }
        })?;
        menus.set_items(&[MenuItem {
            menu: MENU_MESSAGE,
            id: ITEM,
            label: "Decode Base64",
            flags: MENU_ITEM_NEEDS_TEXT,
            icon: MENU_ICON_DETAILS,
        }])
    }
}

unsafe extern "C" fn on_event(user: *mut c_void, id: PcStr, _channel: u64, value: u8) {
    let _ = std::panic::catch_unwind(|| {
        // SAFETY: the user pointer is the plugin instance.
        let plugin = unsafe { &*user.cast::<BaseDecoder>() };
        if let Ok(id) = unsafe { id.as_str() } {
            let _ = plugin.options.handle(id, value);
        }
    });
}

export_plugin! {
    type: BaseDecoder,
    id: "protonncord.base-decoder",
    name: "BaseDecoder",
    version: "0.1.0",
    capabilities: ["menus", "desktop", "settings", "storage"]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_is_found_and_decoded() {
        assert_eq!(decode("aGVsbG8gd29ybGQ="), Some(b"hello world".to_vec()));
        assert_eq!(decode("aGVsbG8gd29ybGQ"), Some(b"hello world".to_vec()));
        assert_eq!(decode("aGk="), Some(b"hi".to_vec()));
        assert_eq!(decode("abcde"), None);
        assert_eq!(candidates("see aGVsbG8gd29ybGQ= and aGV5 ok"), ["aGVsbG8gd29ybGQ=", "aGV5"]);
        // Fewer than four characters is too short to be worth decoding.
        assert!(candidates("aGk=").is_empty());
    }

    #[test]
    fn only_readable_text_is_shown() {
        let found = decoded("look: aGVsbG8gd29ybGQ= thanks");
        assert_eq!(found, [("aGVsbG8gd29ybGQ=", "hello world".to_owned())]);
        assert_eq!(body(&found, false), "hello world");
        assert_eq!(body(&found, true), "aGVsbG8gd29ybGQ=\nhello world");
        // Ordinary words decode to bytes that are not text.
        assert!(decoded("test this message please").is_empty());
    }
}
