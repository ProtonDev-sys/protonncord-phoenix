//! ContentWarning: Equicord's plugin of the same name for Phoenix. A
//! message holding one of the user's trigger words is drawn as a spoiler,
//! shown when clicked, with the words it holds named under it.

use protoncord_phoenix_api::{
    Host, PcStr, Plugin, Status, export_plugin,
    options::{Opt, Options, table_text},
};
use protonncord_plugin_kit::{
    render::{Change, message},
    taken::take_over,
};
use regex::{RegexSet, RegexSetBuilder};
use std::{
    ffi::c_void,
    sync::{Arc, PoisonError, RwLock},
};

const OPTIONS: &[Opt] = &[
    Opt::table("triggers", "", &["Word or phrase"]),
    Opt::switch("name", "Say which words it holds", "", true),
];

/// The trigger words, and what finds them in a message.
#[derive(Default)]
struct Triggers {
    words: Vec<String>,
    set: Option<RegexSet>,
}

/// A trigger word as a pattern: matched whole where its ends are word
/// characters.
fn pattern(word: &str) -> String {
    let word_char = |c: Option<char>| c.is_some_and(|c| c.is_alphanumeric() || c == '_');
    let start = if word_char(word.chars().next()) { r"\b" } else { "" };
    let end = if word_char(word.chars().last()) { r"\b" } else { "" };
    format!("{start}{}{end}", regex::escape(word))
}

impl Triggers {
    fn new<'a>(words: impl IntoIterator<Item = &'a str>) -> Self {
        let words: Vec<String> = words.into_iter().map(str::trim).filter(|word| !word.is_empty()).map(str::to_owned).collect();
        if words.is_empty() {
            return Self::default();
        }
        // Room for as many words as the table can hold.
        let set = RegexSetBuilder::new(words.iter().map(|word| pattern(word))).case_insensitive(true).size_limit(16 << 20).build().ok();
        Self { words, set }
    }

    /// The trigger words `text` holds, in the table's order.
    fn held(&self, text: &str) -> Vec<&str> {
        let Some(set) = &self.set else { return Vec::new() };
        set.matches(text).iter().filter_map(|at| self.words.get(at)).map(String::as_str).collect()
    }
}

/// `text` as one spoiler. What is in it cannot end it early, nor keep its
/// end from being one: bars are escaped, and a last backslash is parted
/// from the bars after it.
fn spoiler(text: &str) -> String {
    let mut inside = text.replace("||", r"\|\|");
    if let Some(rest) = inside.strip_suffix('|')
        && !rest.ends_with('\\')
    {
        inside = format!(r"{rest}\|");
    } else if inside.ends_with('\\') {
        inside.push(' ');
    }
    format!("||{inside}||")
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

type Shared = Arc<RwLock<Triggers>>;

struct ContentWarning {
    host: Host,
    options: Arc<Options>,
    words: Shared,
}

impl ContentWarning {
    fn load_words(&self) {
        let rows = self.options.rows("triggers");
        let triggers = Triggers::new(rows.iter().flatten().map(String::as_str));
        *self.words.write().unwrap_or_else(PoisonError::into_inner) = triggers;
    }
}

impl Plugin for ContentWarning {
    fn new(host: Host) -> Result<Self, Status> {
        Ok(Self { host, options: Arc::new(Options::load(host, OPTIONS)?), words: Shared::default() })
    }

    fn start(&mut self) -> Result<(), Status> {
        take_over(self.host, &["words"], |old| {
            let rows: Vec<[&str; 1]> = old[0].split(',').map(str::trim).filter(|word| !word.is_empty()).map(|word| [word]).collect();
            rows.is_empty() || !self.options.rows("triggers").is_empty() || self.options.set_text("triggers", &table_text(&rows)).is_ok()
        })?;
        self.options.publish("ContentWarning", "Hides messages holding your trigger words behind a spoiler.")?;
        self.load_words();
        // SAFETY: the plugin instance outlives the registration; the host
        // drains events before dropping it.
        unsafe { self.options.settings().set_handler(Some(on_event), (self as *mut Self).cast())? };
        let words = Arc::clone(&self.words);
        let options = Arc::clone(&self.options);
        self.host.render()?.set(move |shown| {
            let words = words.read().unwrap_or_else(PoisonError::into_inner);
            words.set.as_ref()?;
            let message = message(shown.json)?;
            let held = words.held(&message.content);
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
    capabilities: ["render", "settings", "storage"]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn whole_words_in_any_case() {
        let triggers = Triggers::new(["spider", " ", "c++ ", "big dog"]);
        assert_eq!(triggers.held("A SPIDER and c++"), ["spider", "c++"]);
        assert_eq!(triggers.held("a Big Dog"), ["big dog"]);
        assert!(triggers.held("spiders everywhere").is_empty());
        assert!(Triggers::new([]).held("anything").is_empty());
    }

    #[test]
    fn the_text_becomes_one_spoiler() {
        assert_eq!(spoiler("a ||b|| c"), r"||a \|\|b\|\| c||");
        assert_eq!(plain("c++_x"), r"c++\_x");
    }

    #[test]
    fn the_end_of_the_text_cannot_undo_the_spoiler() {
        assert_eq!(spoiler(r"blood \"), r"||blood \ ||");
        assert_eq!(spoiler("blood |"), r"||blood \|||");
        assert_eq!(spoiler("blood ||"), r"||blood \|\|||");
        assert_eq!(spoiler(r"blood \|"), r"||blood \|||");
    }
}
