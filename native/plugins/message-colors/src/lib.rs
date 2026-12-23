//! MessageColors: Vencord's plugin of the same name for Phoenix. A colour
//! code in a message (`#ff8800`, `rgb(255 136 0)`, `hsl(32 100% 50%)`) gets
//! a swatch of its colour before it, or is drawn in its colour. Only how
//! chat shows the message changes.

use protoncord_phoenix_api::{
    Host, PcStr, Plugin, Status, export_plugin,
    options::{Opt, Options},
};
use protonncord_plugin_kit::render::{Change, Span, message};
use regex::Regex;
use std::{
    ffi::c_void,
    sync::{Arc, LazyLock},
};

const OPTIONS: &[Opt] = &[
    // `SQUARE` and `TEXT` in the order of the switch this was.
    Opt::choice("tint", "Show the colour as", "", &[SQUARE, TEXT], SQUARE),
];

const SQUARE: &str = "A square";
const TEXT: &str = "Coloured text";
/// What goes before a code: the swatch, then a space.
const SWATCH: &str = "■";
/// The most codes shown in one message.
const MOST: usize = 32;
const FENCE: &str = "```";

/// A colour code: a hex code not inside a word, a link or a mention, or a
/// CSS colour function.
static CODE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(?:^|[^\w#&/<=?])(#(?:[0-9a-f]{8}|[0-9a-f]{6}|[0-9a-f]{3,4}))\b|\b((?:rgb|hsl)a?\([^()\n]{1,64}\))")
        .expect("colour code pattern")
});

/// A number in a colour function, with its unit: `%`, an angle's, or none.
fn number(part: &str) -> Option<(f32, &str)> {
    let end = part.find(|c: char| !(c.is_ascii_digit() || c == '.' || c == '-' || c == '+')).unwrap_or(part.len());
    let value: f32 = part[..end].parse().ok()?;
    value.is_finite().then_some((value, &part[end..]))
}

/// An alpha value, 0 to 1.
fn alpha(part: Option<&str>) -> Option<f32> {
    match part.map(number) {
        None => Some(1.0),
        Some(Some((value, "%"))) => Some(value / 100.0),
        Some(Some((value, ""))) => Some(value),
        Some(_) => None,
    }
    .map(|value| value.clamp(0.0, 1.0))
}

fn hsl_to_rgb(hue: f32, saturation: f32, lightness: f32) -> [f32; 3] {
    let chroma = (1.0 - (2.0 * lightness - 1.0).abs()) * saturation;
    let hue = hue.rem_euclid(360.0) / 60.0;
    let second = chroma * (1.0 - (hue % 2.0 - 1.0).abs());
    let (r, g, b) = match hue as u32 {
        0 => (chroma, second, 0.0),
        1 => (second, chroma, 0.0),
        2 => (0.0, chroma, second),
        3 => (0.0, second, chroma),
        4 => (second, 0.0, chroma),
        _ => (chroma, 0.0, second),
    };
    let base = lightness - chroma / 2.0;
    [r + base, g + base, b + base]
}

/// The colour `code` names, as `0xRRGGBBAA`.
fn parse(code: &str) -> Option<u32> {
    if let Some(hex) = code.strip_prefix('#') {
        let full: String = match hex.len() {
            3 | 4 => hex.chars().flat_map(|c| [c, c]).collect(),
            6 | 8 => hex.to_owned(),
            _ => return None,
        };
        let value = u32::from_str_radix(&full, 16).ok()?;
        return Some(if full.len() == 6 { value << 8 | 0xff } else { value });
    }
    let open = code.find('(')?;
    let name = code[..open].to_ascii_lowercase();
    let inside = code[open + 1..].strip_suffix(')')?;
    let parts: Vec<&str> = inside.split([',', ' ', '/', '\t']).filter(|part| !part.is_empty()).collect();
    if !(3..=4).contains(&parts.len()) {
        return None;
    }
    let alpha = alpha(parts.get(3).copied())?;
    let rgb = if name.starts_with("rgb") {
        let channel = |part: &str| match number(part)? {
            (value, "%") => Some(value / 100.0),
            (value, "") => Some(value / 255.0),
            _ => None,
        };
        [channel(parts[0])?, channel(parts[1])?, channel(parts[2])?]
    } else {
        let hue = match number(parts[0])? {
            (value, "" | "deg") => value,
            (value, "turn") => value * 360.0,
            (value, "rad") => value.to_degrees(),
            _ => return None,
        };
        let percent = |part: &str| match number(part)? {
            (value, "%") => Some((value / 100.0).clamp(0.0, 1.0)),
            _ => None,
        };
        hsl_to_rgb(hue, percent(parts[1])?, percent(parts[2])?)
    };
    let byte = |value: f32| (value.clamp(0.0, 1.0) * 255.0).round() as u32;
    Some(byte(rgb[0]) << 24 | byte(rgb[1]) << 16 | byte(rgb[2]) << 8 | byte(alpha))
}

/// Where each colour code is in `text`, outside code blocks, with its
/// colour as `#rrggbbaa`.
fn codes(text: &str) -> Vec<(usize, usize, String)> {
    let mut found = Vec::new();
    let mut offset = 0;
    for (index, part) in text.split(FENCE).enumerate() {
        if index % 2 == 0 {
            for captures in CODE.captures_iter(part) {
                let Some(code) = captures.get(1).or_else(|| captures.get(2)) else { continue };
                if let Some(rgba) = parse(code.as_str()) {
                    found.push((offset + code.start(), offset + code.end(), format!("#{rgba:08x}")));
                }
            }
        }
        offset += part.len() + FENCE.len();
    }
    found.truncate(MOST);
    found
}

/// How `text` is drawn: with a swatch before each code, or each code in its
/// colour.
fn change(text: &str, tint: bool) -> Option<Change> {
    let found = codes(text);
    if found.is_empty() {
        return None;
    }
    if tint {
        let spans = found.into_iter().map(|(start, end, color)| Span::colored(start..end, color)).collect();
        return Some(Change { spans, ..Change::default() });
    }
    let mut content = String::with_capacity(text.len() + found.len() * 4);
    let mut spans = Vec::with_capacity(found.len());
    let mut at = 0;
    for (start, _, color) in found {
        content.push_str(&text[at..start]);
        spans.push(Span::colored(content.len()..content.len() + SWATCH.len(), color));
        content.push_str(SWATCH);
        content.push(' ');
        at = start;
    }
    content.push_str(&text[at..]);
    Some(Change { content: Some(content), spans, ..Change::default() })
}

struct MessageColors {
    host: Host,
    options: Arc<Options>,
}

impl Plugin for MessageColors {
    fn new(host: Host) -> Result<Self, Status> {
        Ok(Self { host, options: Arc::new(Options::load(host, OPTIONS)?) })
    }

    fn start(&mut self) -> Result<(), Status> {
        self.options.publish("MessageColors", "Shows the colour of colour codes in messages.")?;
        // SAFETY: the plugin instance outlives the registration; the host
        // drains events before dropping it.
        unsafe { self.options.settings().set_handler(Some(on_event), (self as *mut Self).cast())? };
        let options = Arc::clone(&self.options);
        self.host.render()?.set(move |shown| {
            if !shown.json.contains(['#', '(']) {
                return None;
            }
            let message = message(shown.json)?;
            change(&message.content, options.text("tint") == TEXT)?.answer()
        })?;
        Ok(())
    }
}

unsafe extern "C" fn on_event(user: *mut c_void, id: PcStr, _channel: u64, value: u8) {
    let _ = std::panic::catch_unwind(|| {
        // SAFETY: the user pointer is the plugin instance.
        let plugin = unsafe { &*user.cast::<MessageColors>() };
        if let Ok(id) = unsafe { id.as_str() }
            && plugin.options.handle(id, value) == Ok(true)
            && let Ok(render) = plugin.host.render()
        {
            let _ = render.refresh();
        }
    });
}

export_plugin! {
    type: MessageColors,
    id: "protonncord.message-colors",
    name: "MessageColors",
    version: "0.1.0",
    capabilities: ["render", "settings", "storage"]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(text: &str) -> Vec<(&str, String)> {
        codes(text).into_iter().map(|(start, end, color)| (&text[start..end], color)).collect()
    }

    #[test]
    fn codes_are_found_in_each_form() {
        assert_eq!(found("use #ff8800 or #FFF"), vec![("#ff8800", "#ff8800ff".into()), ("#FFF", "#ffffffff".into())]);
        assert_eq!(found("#ff880080"), vec![("#ff880080", "#ff880080".into())]);
        assert_eq!(found("rgb(255, 0, 0) rgba(0 0 255 / 50%)"), vec![
            ("rgb(255, 0, 0)", "#ff0000ff".into()),
            ("rgba(0 0 255 / 50%)", "#0000ff80".into()),
        ]);
        assert_eq!(found("hsl(120, 100%, 50%) hsl(0.5turn 100% 25%)"), vec![
            ("hsl(120, 100%, 50%)", "#00ff00ff".into()),
            ("hsl(0.5turn 100% 25%)", "#008080ff".into()),
        ]);
    }

    #[test]
    fn links_mentions_words_and_code_blocks_are_left() {
        assert!(found("https://example.com/#abc").is_empty());
        assert!(found("<#123456789012345678> word#abc #ff88zz #12345").is_empty());
        assert!(found("```\n#ff8800\n```").is_empty());
        assert!(found("rgb(1, 2) hsl(1, 2, 3)").is_empty());
        assert_eq!(found("```css\nx```\n`#abc`"), vec![("#abc", "#aabbccff".into())]);
    }

    #[test]
    fn a_swatch_goes_before_each_code() {
        let change = change("a #ff8800 b #00f", false).unwrap();
        let content = change.content.as_deref().unwrap();
        assert_eq!(content, "a ■ #ff8800 b ■ #00f");
        assert_eq!(change.spans.len(), 2);
        for span in &change.spans {
            assert_eq!(&content[span.start..span.end], "■");
        }
        assert_eq!(change.spans[1].color.as_deref(), Some("#0000ffff"));
    }

    #[test]
    fn tinting_colours_the_code_and_keeps_the_text() {
        let change = change("a #ff8800", true).unwrap();
        assert_eq!(change.content, None);
        assert_eq!((change.spans[0].start, change.spans[0].end), (2, 9));
        assert!(super::change("no colours here", false).is_none());
    }
}
