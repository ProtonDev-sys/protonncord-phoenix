//! BaseDecoder: Equicord's DecodeBase64 for Phoenix. A message's menu gets
//! **Decode Base64**, which finds the Base64 in the message's text, decodes
//! it and shows what is readable, with a button that copies it.

use protoncord_phoenix_api::{
    Dialog, DialogOutcome, Host, LogLevel, MENU_ICON_DETAILS, MENU_ITEM_NEEDS_TEXT, MENU_MESSAGE, MenuClick, MenuItem, Plugin, Status,
    export_plugin,
};
use protonncord_plugin_kit::clicked_message;

const ITEM: &str = "decode-base64";
/// One word in a hundred happens to be Base64 of a few characters that can
/// be shown ("With" is "Z+a"), and next to none this long.
const NO_ACCIDENT: usize = 8;

/// Base64's alphabet and the one of links and tokens, which has `-` and `_`
/// for `+` and `/`.
fn is_base64(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || b"+/-_".contains(&byte)
}

/// The runs of Base64 in `text`: at least four characters of its alphabet,
/// with their padding, standing as words of their own.
fn candidates(text: &str) -> Vec<&str> {
    let bytes = text.as_bytes();
    let mut found = Vec::new();
    let mut at = 0;
    while at < bytes.len() {
        if !is_base64(bytes[at]) {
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
        at = padded;
    }
    found
}

/// Decodes Base64 of either alphabet, padded or not.
fn decode(encoded: &str) -> Option<Vec<u8>> {
    let digits: Vec<u8> = encoded
        .trim_end_matches('=')
        .bytes()
        .map(|byte| match byte {
            b'A'..=b'Z' => Some(byte - b'A'),
            b'a'..=b'z' => Some(byte - b'a' + 26),
            b'0'..=b'9' => Some(byte - b'0' + 52),
            b'+' | b'-' => Some(62),
            b'/' | b'_' => Some(63),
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

/// What `encoded` says, where that is readable text.
fn readable(encoded: &str) -> Option<String> {
    let text = String::from_utf8(decode(encoded)?).ok()?;
    let shows = !text.trim().is_empty() && !text.chars().any(|c| c.is_control() && !matches!(c, '\n' | '\t' | '\r'));
    shows.then_some(text)
}

/// What each piece of Base64 in `text` says. Short pieces are left out
/// where there is a longer one: they are more likely words.
fn decoded(text: &str) -> Vec<String> {
    // One piece broken into lines, as programs write a long one. A few short
    // lines that each say something are a piece each.
    let lines: Vec<&str> = text.lines().map(|line| line.trim().trim_matches('`')).filter(|line| !line.is_empty()).collect();
    if lines.len() > 1 && (lines[0].len() >= 40 || lines.iter().any(|line| readable(line).is_none())) {
        let whole = lines.concat();
        if candidates(&whole) == [whole.as_str()]
            && let Some(text) = readable(&whole)
        {
            return vec![text];
        }
    }
    let mut found: Vec<(usize, String)> = candidates(text)
        .into_iter()
        // An underline at its ends may be Discord's italics.
        .filter_map(|encoded| Some((encoded.len(), readable(encoded).or_else(|| readable(encoded.trim_matches('_')))?)))
        .collect();
    if found.iter().any(|(length, _)| *length >= NO_ACCIDENT) {
        found.retain(|(length, _)| *length >= NO_ACCIDENT);
    }
    found.into_iter().map(|(_, text)| text).collect()
}

fn show(host: Host, click: &MenuClick<'_>) -> Result<(), Status> {
    if click.item != ITEM {
        return Ok(());
    }
    let Some(message) = clicked_message(click.target) else { return Ok(()) };
    let content = message.get("content").and_then(|content| content.as_str()).unwrap_or_default();
    let found = decoded(content);
    host.log(LogLevel::INFO, &format!("{} pieces of Base64 that decode to text", found.len()));
    let desktop = host.desktop()?;
    let shown = found.join("\n");
    let (body, buttons): (&str, &[&str]) =
        if found.is_empty() { ("This message has no text in Base64.", &[]) } else { (&shown, &["Copy"]) };
    let dialog = Dialog { title: "Decoded Base64", body, markdown: false, buttons, image: None, active: None };
    if desktop.show(&dialog)? == DialogOutcome::Button(0) {
        desktop.set_clipboard_text(&shown)?;
        host.log(LogLevel::INFO, "copied the decoded text");
    }
    Ok(())
}

struct BaseDecoder {
    host: Host,
}

impl Plugin for BaseDecoder {
    fn new(host: Host) -> Result<Self, Status> {
        Ok(Self { host })
    }

    fn start(&mut self) -> Result<(), Status> {
        let host = self.host;
        host.settings()?.publish_page("BaseDecoder", "Decodes the Base64 in a message and shows it.")?;
        let menus = host.menus()?;
        menus.set_handler(move |click| {
            if let Err(status) = show(host, click) {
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

export_plugin! {
    type: BaseDecoder,
    id: "protonncord.base-decoder",
    name: "BaseDecoder",
    version: "0.1.0",
    capabilities: ["menus", "desktop", "settings"]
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
        assert_eq!(decoded("look: aGVsbG8gd29ybGQ= thanks"), ["hello world"]);
        assert_eq!(decoded("aGVsbG8gd29ybGQ= and Z29vZGJ5ZQ=="), ["hello world", "goodbye"]);
        // Ordinary words decode to bytes that are not text.
        assert!(decoded("test this message please").is_empty());
        // Or by accident to a few that are, which stand back for the rest.
        assert_eq!(decoded("With love: aGVsbG8gd29ybGQ="), ["hello world"]);
        assert_eq!(decoded("aGV5"), ["hey"]);
    }

    #[test]
    fn tokens_italics_and_broken_lines_are_read() {
        // `{"a":"??>"}` has a character of each of the two alphabets' own.
        assert_eq!(decoded("eyJhIjoiPz8+In0="), ["{\"a\":\"??>\"}"]);
        assert_eq!(decoded("eyJhIjoiPz8-In0"), ["{\"a\":\"??>\"}"]);
        assert_eq!(decoded("eyJhbGciOiJub25lIn0.eyJzdWIiOiIxIn0."), ["{\"alg\":\"none\"}", "{\"sub\":\"1\"}"]);
        assert_eq!(decoded("_aGVsbG8gd29ybGQ_"), ["hello world"]);
        assert_eq!(decoded("```\naMOpbGxv\n```"), ["héllo"]);
        assert_eq!(decoded("```\naMO\npbGxv\n```"), ["héllo"]);
        assert_eq!(decoded("aGVsbG8g\nd29ybGQ="), ["hello ", "world"]);
        let long = format!("{}\nd29ybGQ=", "aGV5".repeat(16));
        assert_eq!(decoded(&long), [format!("{}world", "hey".repeat(16))]);
    }
}
