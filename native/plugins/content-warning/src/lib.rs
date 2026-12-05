//! ContentWarning: Equicord's plugin of the same name for Phoenix. A
//! message holding one of the user's trigger words is drawn as a spoiler,
//! shown when clicked, with the words it holds named under it.

use protoncord_phoenix_api::{
    Host, PcStr, Plugin, Status, export_plugin,
    options::{Opt, Options},
};
use protonncord_plugin_kit::render::{Change, message};
use regex::{Regex, RegexBuilder};
use std::{
    ffi::c_void,
    sync::{Arc, PoisonError, RwLock},
};

const OPTIONS: &[Opt] = &[
    Opt::section("Warnings", ""),
    Opt::text("words", "Trigger words", "Separated by commas", ""),
    Opt::switch("name", "Name the words", "Say under the message which words it holds", true),
];

/// One trigger word, matched whole and in any case.
fn word(word: &str) -> Option<(String, Regex)> {
    let word_char = |c: Option<char>| c.is_some_and(|c| c.is_alphanumeric() || c == '_');
    let start = if word_char(word.chars().next()) { r"\b" } else { "" };
    let end = if word_char(word.chars().last()) { r"\b" } else { "" };
    let regex = RegexBuilder::new(&format!("{start}{}{end}", regex::escape(word))).case_insensitive(true).build().ok()?;
    Some((word.to_owned(), regex))
}

fn words(list: &str) -> Vec<(String, Regex)> {
    list.split(',').map(str::trim).filter(|entry| !entry.is_empty()).filter_map(word).collect()
}

/// The trigger words `text` holds, in the list's order.
fn held<'a>(text: &str, words: &'a [(String, Regex)]) -> Vec<&'a str> {
    words.iter().filter(|(_, regex)| regex.is_match(text)).map(|(word, _)| word.as_str()).collect()
}

/// `text` as one spoiler. Spoiler bars inside it are escaped so they
/// cannot end it early.
fn spoiler(text: &str) -> String {
    format!("||{}||", text.replace("||", r"\|\|"))
}

/// `word` with markdown's own characters escaped, to name it as written.
fn plain(word: &str) -> String {
    let mut out = String::with_capacity(word.len());
    for c in word.chars() {
        if matches!(c, '\\' | '*' | '_' | '~' | '`' | '|' | '<' | '>' | '#' | '[' | ']' | '(' | ')' | '-') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

type Shared = Arc<RwLock<Vec<(String, Regex)>>>;

struct ContentWarning {
    host: Host,
    options: Arc<Options>,
    words: Shared,
}

impl ContentWarning {
    fn load_words(&self) {
        *self.words.write().unwrap_or_else(PoisonError::into_inner) = words(&self.options.text("words"));
    }
}

impl Plugin for ContentWarning {
    fn new(host: Host) -> Result<Self, Status> {
        Ok(Self { host, options: Arc::new(Options::load(host, OPTIONS)?), words: Shared::default() })
    }

    fn start(&mut self) -> Result<(), Status> {
        self.options.publish("ContentWarning", "Hides messages holding your trigger words behind a spoiler.")?;
        self.load_words();
        // SAFETY: the plugin instance outlives the registration; the host
        // drains events before dropping it.
        unsafe { self.options.settings().set_handler(Some(on_event), (self as *mut Self).cast())? };
        let words = Arc::clone(&self.words);
        let options = Arc::clone(&self.options);
        self.host.render()?.set(move |shown| {
            let words = words.read().unwrap_or_else(PoisonError::into_inner);
            if words.is_empty() {
                return None;
            }
            let message = message(shown.json)?;
            let held = held(&message.content, &words);
            if held.is_empty() {
                return None;
            }
            let mut change = Change::content(spoiler(&message.content));
            if options.on("name") {
                let named: Vec<String> = held.iter().map(|word| plain(word)).collect();
                change.accessories.push(format!("Content warning: {}", named.join(", ")));
            }
            change.answer()
        })?;
        Ok(())
    }
}

unsafe extern "C" fn on_event(user: *mut c_void, id: PcStr, _channel: u64, value: u8) {
    let _ = std::panic::catch_unwind(|| {
        // SAFETY: the user pointer is the plugin instance.
        let plugin = unsafe { &*user.cast::<ContentWarning>() };
        if let Ok(id) = unsafe { id.as_str() }
            && plugin.options.handle(id, value) == Ok(true)
        {
            plugin.load_words();
            if let Ok(render) = plugin.host.render() {
                let _ = render.refresh();
            }
        }
    });
}

export_plugin! {
    type: ContentWarning,
    id: "protonncord.content-warning",
    name: "ContentWarning",
    version: "0.1.0",
    capabilities: ["render", "settings", "storage", "desktop"]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn whole_words_in_any_case() {
        let list = words("spider, ,c++");
        assert_eq!(held("A SPIDER and c++", &list), ["spider", "c++"]);
        assert!(held("spiders everywhere", &list).is_empty());
    }

    #[test]
    fn the_text_becomes_one_spoiler() {
        assert_eq!(spoiler("a ||b|| c"), r"||a \|\|b\|\| c||");
        assert_eq!(plain("c++_x"), r"c++\_x");
    }
}
