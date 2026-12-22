//! UrlHighlighter: Equicord's plugin of the same name for Phoenix. Links in
//! messages that match one of the user's glob patterns are drawn on a
//! highlight of the user's colour. Only how chat shows the message changes.

use protoncord_phoenix_api::{
    Host, PcStr, Plugin, Status, export_plugin,
    options::{Opt, Options},
};
use protonncord_plugin_kit::render::{Change, Span, message};
use regex::Regex;
use std::{
    ffi::c_void,
    sync::{Arc, LazyLock, PoisonError, RwLock},
};

const OPTIONS: &[Opt] = &[
    Opt::field("patterns", "Links to highlight", "*github.com/*, …", ""),
    Opt::field("colour", "Colour", COLOUR, COLOUR),
];

/// The highlight's colour until another is typed.
const COLOUR: &str = "#faa61a";
/// The highlight's alpha when the colour gives none.
const ALPHA: u32 = 0x59;
/// The most links highlighted in one message.
const MOST: usize = 16;

/// A link as Discord finds one in text: `http(s)://` up to a space.
static LINK: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\bhttps?://[^\s<>]+").expect("link pattern"));

/// `pattern` matches all of `text`: `*` stands for any run of characters
/// and `?` for one, case aside.
fn glob(pattern: &str, text: &str) -> bool {
    let pattern: Vec<char> = pattern.to_lowercase().chars().collect();
    let text: Vec<char> = text.to_lowercase().chars().collect();
    let (mut p, mut t) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while t < text.len() {
        if p < pattern.len() && (pattern[p] == '?' || pattern[p] == text[t]) {
            p += 1;
            t += 1;
        } else if p < pattern.len() && pattern[p] == '*' {
            star = Some((p, t));
            p += 1;
        } else if let Some((at, from)) = star {
            p = at + 1;
            t = from + 1;
            star = Some((at, from + 1));
        } else {
            return false;
        }
    }
    pattern[p..].iter().all(|&character| character == '*')
}

/// A link matches a pattern as written, or without its `http(s)://`.
fn matches(patterns: &[String], link: &str) -> bool {
    let bare = link.split_once("://").map_or(link, |(_, rest)| rest);
    patterns.iter().any(|pattern| glob(pattern, link) || glob(pattern, bare))
}

/// `#rgb`, `#rrggbb` or `#rrggbbaa` as `#rrggbbaa`, with [`ALPHA`] when it
/// has none.
fn colour(text: &str) -> Option<String> {
    let hex = text.trim().strip_prefix('#')?;
    if !hex.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    let full: String = match hex.len() {
        3 => hex.chars().flat_map(|c| [c, c]).collect(),
        6 | 8 => hex.to_owned(),
        _ => return None,
    };
    let value = u32::from_str_radix(&full, 16).ok()?;
    Some(format!("#{:08x}", if full.len() == 6 { value << 8 | ALPHA } else { value }))
}

/// Where each link of `text` is, outside code, a link in angle brackets
/// and a masked link's address.
fn links(text: &str) -> Vec<(usize, usize)> {
    let mut found = Vec::new();
    let mut offset = 0;
    for (index, block) in text.split("```").enumerate() {
        if index % 2 == 0 {
            let mut inline = offset;
            for (index, part) in block.split('`').enumerate() {
                if index % 2 == 0 {
                    for link in LINK.find_iter(part) {
                        let before = part[..link.start()].chars().next_back();
                        if matches!(before, Some('<' | '(')) {
                            continue;
                        }
                        // Trailing punctuation is the sentence's, as Discord reads it.
                        let trimmed = link.as_str().trim_end_matches(['.', ',', ':', ';', '!', '?', '"', '\'', ')', ']']);
                        found.push((inline + link.start(), inline + link.start() + trimmed.len()));
                    }
                }
                inline += part.len() + 1;
            }
        }
        offset += block.len() + 3;
    }
    found.truncate(MOST);
    found
}

/// The spans that highlight the links in `text` matching `patterns`.
fn highlights(text: &str, patterns: &[String], colour: &str) -> Vec<Span> {
    links(text)
        .into_iter()
        .filter(|&(start, end)| matches(patterns, &text[start..end]))
        .map(|(start, end)| Span { start, end, background: Some(colour.to_owned()), ..Span::default() })
        .collect()
}

#[derive(Default)]
struct Settings {
    patterns: Vec<String>,
    colour: String,
}

struct UrlHighlighter {
    host: Host,
    options: Arc<Options>,
    settings: Arc<RwLock<Settings>>,
}

impl UrlHighlighter {
    /// Reads the options as they are now.
    fn apply(&self) {
        let patterns: Vec<String> = self
            .options
            .text("patterns")
            .split(',')
            .map(str::trim)
            .filter(|pattern| !pattern.is_empty())
            .map(str::to_owned)
            .collect();
        let written = self.options.text("colour");
        let parsed = colour(if written.is_empty() { COLOUR } else { &written });
        self.options.set_notice(&if parsed.is_some() { String::new() } else { format!("Not a colour: {written}") });
        *self.settings.write().unwrap_or_else(PoisonError::into_inner) =
            Settings { patterns, colour: parsed.unwrap_or_else(|| format!("{COLOUR}{ALPHA:02x}")) };
    }
}

impl Plugin for UrlHighlighter {
    fn new(host: Host) -> Result<Self, Status> {
        Ok(Self { host, options: Arc::new(Options::load(host, OPTIONS)?), settings: Arc::default() })
    }

    fn start(&mut self) -> Result<(), Status> {
        self.options.publish("UrlHighlighter", "Highlights links that match your patterns.")?;
        self.apply();
        // SAFETY: the plugin instance outlives the registration; the host
        // drains events before dropping it.
        unsafe { self.options.settings().set_handler(Some(on_event), (self as *mut Self).cast())? };
        let settings = Arc::clone(&self.settings);
        self.host.render()?.set(move |shown| {
            let settings = settings.read().unwrap_or_else(PoisonError::into_inner);
            if settings.patterns.is_empty() {
                return None;
            }
            let message = message(shown.json)?;
            let spans = highlights(&message.content, &settings.patterns, &settings.colour);
            Change { spans, ..Change::default() }.answer()
        })?;
        Ok(())
    }
}

unsafe extern "C" fn on_event(user: *mut c_void, id: PcStr, _channel: u64, value: u8) {
    let _ = std::panic::catch_unwind(|| {
        // SAFETY: the user pointer is the plugin instance.
        let plugin = unsafe { &*user.cast::<UrlHighlighter>() };
        if let Ok(id) = unsafe { id.as_str() }
            && plugin.options.handle(id, value) == Ok(true)
        {
            plugin.apply();
            if let Ok(render) = plugin.host.render() {
                let _ = render.refresh();
            }
        }
    });
}

export_plugin! {
    type: UrlHighlighter,
    id: "protonncord.url-highlighter",
    name: "UrlHighlighter",
    version: "0.1.0",
    capabilities: ["render", "settings", "storage"]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn patterns(list: &[&str]) -> Vec<String> {
        list.iter().map(|pattern| (*pattern).to_owned()).collect()
    }

    #[test]
    fn globs_match_whole_links() {
        assert!(glob("*github.com/*", "https://github.com/a/b"));
        assert!(glob("github.com/*", "GitHub.com/x"));
        assert!(glob("exa?ple.com", "example.com"));
        assert!(!glob("github.com", "github.com/a"));
        assert!(!glob("*.org/*", "https://example.com/"));
        assert!(matches(&patterns(&["example.com/*"]), "https://example.com/x"));
    }

    #[test]
    fn links_are_found_outside_code_and_brackets() {
        let text = "see https://example.com/a. and `https://example.com/b` <https://example.com/c> [x](https://example.com/d)";
        let found: Vec<&str> = links(text).into_iter().map(|(start, end)| &text[start..end]).collect();
        assert_eq!(found, vec!["https://example.com/a"]);
        assert!(links("```\nhttps://example.com/e\n```").is_empty());
    }

    #[test]
    fn matching_links_are_highlighted() {
        let text = "a https://example.com/x b https://other.org/y";
        let spans = highlights(text, &patterns(&["*example.com*"]), "#faa61a59");
        assert_eq!(spans.len(), 1);
        assert_eq!(&text[spans[0].start..spans[0].end], "https://example.com/x");
        assert_eq!(spans[0].background.as_deref(), Some("#faa61a59"));
    }

    #[test]
    fn colours_get_an_alpha() {
        assert_eq!(colour("#faa61a").as_deref(), Some("#faa61a59"));
        assert_eq!(colour("#f00").as_deref(), Some("#ff000059"));
        assert_eq!(colour("#ff000080").as_deref(), Some("#ff000080"));
        assert_eq!(colour("red"), None);
    }
}
