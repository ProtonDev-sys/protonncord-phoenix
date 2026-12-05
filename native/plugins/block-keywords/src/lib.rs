//! BlockKeywords: Equicord's plugin of the same name for Phoenix. Messages
//! holding a blocked word or pattern are taken out of chat.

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
    Opt::section("Blocking", ""),
    Opt::text("words", "Blocked words", "Separated by commas", ""),
    Opt::switch("regex", "Patterns", "Each entry is a regular expression", false),
    Opt::switch("case", "Match case", "Upper and lower case count as different", false),
];

/// The entries of a comma-separated list. Commas inside `[...]` and
/// `{...}`, or after a backslash, belong to the entry, so patterns such as
/// `a{1,3}` survive.
fn entries(list: &str) -> Vec<String> {
    let mut entries = Vec::new();
    let mut current = String::new();
    let (mut brackets, mut braces, mut escaped) = (0usize, 0usize, false);
    for c in list.chars() {
        if escaped {
            escaped = false;
        } else {
            match c {
                '\\' => escaped = true,
                '[' => brackets += 1,
                ']' => brackets = brackets.saturating_sub(1),
                '{' => braces += 1,
                '}' => braces = braces.saturating_sub(1),
                ',' if brackets == 0 && braces == 0 => {
                    entries.push(std::mem::take(&mut current));
                    continue;
                }
                _ => {}
            }
        }
        current.push(c);
    }
    entries.push(current);
    entries.into_iter().map(|entry| entry.trim().to_owned()).filter(|entry| !entry.is_empty()).collect()
}

/// A plain word as a pattern: the word escaped, matched whole where its
/// ends are word characters.
fn word_pattern(word: &str) -> String {
    let word_char = |c: Option<char>| c.is_some_and(|c| c.is_alphanumeric() || c == '_');
    let start = if word_char(word.chars().next()) { r"\b" } else { "" };
    let end = if word_char(word.chars().last()) { r"\b" } else { "" };
    format!("{start}{}{end}", regex::escape(word))
}

/// The matcher for the options' entries, and the entries that are not
/// valid patterns.
fn matcher(list: &str, patterns: bool, case: bool) -> (Option<Regex>, Vec<String>) {
    let mut valid = Vec::new();
    let mut invalid = Vec::new();
    for entry in entries(list) {
        let pattern = if patterns { entry.clone() } else { word_pattern(&entry) };
        match RegexBuilder::new(&pattern).case_insensitive(!case).size_limit(1 << 20).build() {
            Ok(_) => valid.push(format!("(?:{pattern})")),
            Err(_) => invalid.push(entry),
        }
    }
    if valid.is_empty() {
        return (None, invalid);
    }
    let regex = RegexBuilder::new(&valid.join("|")).case_insensitive(!case).size_limit(8 << 20).build().ok();
    (regex, invalid)
}

type Shared = Arc<RwLock<Option<Regex>>>;

struct BlockKeywords {
    host: Host,
    options: Arc<Options>,
    matcher: Shared,
}

impl BlockKeywords {
    /// Builds the matcher from the options as they are now.
    fn compile(&self) {
        let (regex, invalid) = matcher(&self.options.text("words"), self.options.on("regex"), self.options.on("case"));
        *self.matcher.write().unwrap_or_else(PoisonError::into_inner) = regex;
        self.options.set_notice(&if invalid.is_empty() { String::new() } else { format!("Not a pattern: {}", invalid.join(", ")) });
    }
}

impl Plugin for BlockKeywords {
    fn new(host: Host) -> Result<Self, Status> {
        Ok(Self { host, options: Arc::new(Options::load(host, OPTIONS)?), matcher: Shared::default() })
    }

    fn start(&mut self) -> Result<(), Status> {
        self.options.publish("BlockKeywords", "Hides messages holding words you block.")?;
        self.compile();
        // SAFETY: the plugin instance outlives the registration; the host
        // drains events before dropping it.
        unsafe { self.options.settings().set_handler(Some(on_event), (self as *mut Self).cast())? };
        let matcher = Arc::clone(&self.matcher);
        self.host.render()?.set(move |shown| {
            let matcher = matcher.read().unwrap_or_else(PoisonError::into_inner);
            let regex = matcher.as_ref()?;
            let message = message(shown.json)?;
            regex.is_match(&message.content).then(|| Change::hide().answer()).flatten()
        })?;
        Ok(())
    }
}

unsafe extern "C" fn on_event(user: *mut c_void, id: PcStr, _channel: u64, value: u8) {
    let _ = std::panic::catch_unwind(|| {
        // SAFETY: the user pointer is the plugin instance.
        let plugin = unsafe { &*user.cast::<BlockKeywords>() };
        if let Ok(id) = unsafe { id.as_str() }
            && plugin.options.handle(id, value) == Ok(true)
        {
            plugin.compile();
            if let Ok(render) = plugin.host.render() {
                let _ = render.refresh();
            }
        }
    });
}

export_plugin! {
    type: BlockKeywords,
    id: "protonncord.block-keywords",
    name: "BlockKeywords",
    version: "0.1.0",
    capabilities: ["render", "settings", "storage", "desktop"]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commas_split_outside_groups() {
        assert_eq!(entries(" spoiler , ending,, "), ["spoiler", "ending"]);
        assert_eq!(entries(r"a{1,3}, [x,y]z, b\,c"), ["a{1,3}", "[x,y]z", r"b\,c"]);
        assert!(entries("").is_empty());
    }

    #[test]
    fn plain_words_match_whole() {
        let (regex, invalid) = matcher("cat, c++", false, false);
        let regex = regex.unwrap();
        assert!(invalid.is_empty());
        assert!(regex.is_match("a CAT sat"));
        assert!(!regex.is_match("concatenate"));
        assert!(regex.is_match("I like c++."));
        assert!(!matcher("Cat", false, true).0.unwrap().is_match("cat"));
    }

    #[test]
    fn patterns_and_bad_ones() {
        let (regex, invalid) = matcher(r"^spoil(er|s)$, (unclosed", true, false);
        assert_eq!(invalid, ["(unclosed"]);
        assert!(regex.unwrap().is_match("Spoiler"));
        assert!(matcher("(", true, false).0.is_none());
        assert!(matcher("", false, false).0.is_none());
    }
}
