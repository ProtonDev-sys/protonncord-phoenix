//! UrlHighlighter: Equicord's plugin of the same name for Phoenix. Links in
//! messages that match one of the user's patterns are drawn on a highlight
//! of the user's colour. Only how chat shows the message changes.
//!
//! The patterns are a table on the settings page. One is any part of a
//! link, such as `github.com`; with a `*` in it, which stands for any run
//! of characters, it is the whole link, with or without its `https://`.

use protoncord_phoenix_api::{
    Host, PcStr, Plugin, Status, export_plugin,
    options::{Opt, Options, table_text},
};
use protonncord_plugin_kit::{
    render::{Change, Span, message},
    taken::take_over,
};
use regex::Regex;
use std::{
    ffi::c_void,
    sync::{Arc, LazyLock, PoisonError, RwLock},
};

const OPTIONS: &[Opt] = &[
    Opt::table("links", "", &["github.com, or *.org/wiki/*"]),
    Opt::colour("colour", "Colour", "", "#faa61a"),
    Opt::slider("strength", "Strength", (10.0, 100.0, 5.0), "%", "35"),
];

/// The most links highlighted in one message.
const MOST: usize = 16;

/// A link as Discord finds one in text: `http(s)://` up to a space.
static LINK: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\bhttps?://[^\s<>]+").expect("link pattern"));

/// `pattern` matches all of `text`: `*` stands for any run of characters
/// and `?` for one.
fn glob(pattern: &[char], text: &[char]) -> bool {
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

/// A pattern as it is matched: any part of a link unless it says with a `*`
/// where the rest goes.
fn pattern(written: &str) -> Vec<char> {
    let written = written.trim().to_lowercase();
    if written.contains('*') { written.chars().collect() } else { format!("*{written}*").chars().collect() }
}

/// A link matches a pattern as written, or without its `http(s)://`, case
/// aside.
fn matches(patterns: &[Vec<char>], link: &str) -> bool {
    let link: Vec<char> = link.to_lowercase().chars().collect();
    let bare = link.windows(3).position(|three| three == [':', '/', '/']).map_or(&link[..], |at| &link[at + 3..]);
    patterns.iter().any(|pattern| glob(pattern, &link) || glob(pattern, bare))
}

/// The colour drawn behind a link: `colour`, `#rrggbb`, at `strength`
/// percent.
fn background(colour: &str, strength: f64) -> String {
    format!("{colour}{:02x}", (strength.clamp(0.0, 100.0) * 2.55).round() as u8)
}

/// The colour and the strength in percent of the `#rrggbbaa` an earlier
/// version took.
fn with_alpha(written: &str) -> Option<(&str, u32)> {
    let written = written.trim();
    let hex = written.strip_prefix('#')?;
    if hex.len() != 8 || !hex.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    let alpha = u32::from_str_radix(&hex[6..], 16).ok()?;
    Some((&written[..7], (f64::from(alpha) / 2.55).round() as u32))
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
fn highlights(text: &str, patterns: &[Vec<char>], colour: &str) -> Vec<Span> {
    links(text)
        .into_iter()
        .filter(|&(start, end)| matches(patterns, &text[start..end]))
        .map(|(start, end)| Span { start, end, background: Some(colour.to_owned()), ..Span::default() })
        .collect()
}

#[derive(Default)]
struct Settings {
    patterns: Vec<Vec<char>>,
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
        let rows = self.options.rows("links");
        let patterns = rows.iter().flatten().map(|written| pattern(written)).collect();
        let colour = background(&self.options.text("colour"), self.options.number("strength"));
        *self.settings.write().unwrap_or_else(PoisonError::into_inner) = Settings { patterns, colour };
    }

    /// Takes over what an earlier version kept: a list of patterns, and a
    /// colour that could have its strength in it.
    fn import(&self) -> Result<(), Status> {
        take_over(self.host, &["patterns"], |old| {
            let rows: Vec<[&str; 1]> = old[0].split(',').map(str::trim).filter(|written| !written.is_empty()).map(|written| [written]).collect();
            rows.is_empty() || !self.options.rows("links").is_empty() || self.options.set_text("links", &table_text(&rows)).is_ok()
        })?;
        take_over(self.host, &["colour"], |old| {
            let Some((colour, strength)) = with_alpha(&old[0]) else { return false };
            // Saved, it is written over the old one. The default is not
            // saved, and then the old one goes.
            self.options.set_text("strength", &strength.to_string()).is_ok() && self.options.set_text("colour", colour) == Ok(false)
        })
    }
}

impl Plugin for UrlHighlighter {
    fn new(host: Host) -> Result<Self, Status> {
        Ok(Self { host, options: Arc::new(Options::load(host, OPTIONS)?), settings: Arc::default() })
    }

    fn start(&mut self) -> Result<(), Status> {
        self.import()?;
        self.options.publish("UrlHighlighter", "Highlights links that match your patterns.")?;
        self.apply();
        // SAFETY: the plugin instance outlives the registration; the host
        // drains events before dropping it.
        unsafe { self.options.settings().set_handler(Some(on_event), (self as *mut Self).cast())? };
        let settings = Arc::clone(&self.settings);
        self.host.render()?.set(move |shown| {
            let settings = settings.read().unwrap_or_else(PoisonError::into_inner);
            if settings.patterns.is_empty() || !shown.json.contains("://") {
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

    fn patterns(list: &[&str]) -> Vec<Vec<char>> {
        list.iter().map(|written| pattern(written)).collect()
    }

    #[test]
    fn a_pattern_is_part_of_a_link_or_with_a_star_all_of_it() {
        let highlighted = |written: &str, link: &str| matches(&patterns(&[written]), link);
        assert!(highlighted("github.com", "https://GitHub.com/a/b"));
        assert!(highlighted("watch?v=", "https://example.com/watch?v=1"));
        assert!(highlighted("*github.com/*", "https://github.com/a/b"));
        assert!(highlighted("example.com/*", "https://example.com/x"));
        assert!(highlighted("https://example.com/*", "https://example.com/x"));
        assert!(!highlighted("example.com/*", "https://www.example.com/x"));
        assert!(!highlighted("*.org/*", "https://example.com/"));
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
    fn the_strength_is_the_colours_alpha() {
        assert_eq!(background("#faa61a", 35.0), "#faa61a59");
        assert_eq!(background("#faa61a", 100.0), "#faa61aff");
        assert_eq!(with_alpha("#FF000080"), Some(("#FF0000", 50)));
        assert_eq!(with_alpha(" #ffe680ff "), Some(("#ffe680", 100)));
        assert_eq!(with_alpha("#faa61a"), None);
        assert_eq!(with_alpha("#€€ab"), None);
    }
}
