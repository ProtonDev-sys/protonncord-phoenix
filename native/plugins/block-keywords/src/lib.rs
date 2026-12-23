//! BlockKeywords: Equicord's plugin of the same name for Phoenix. Messages
//! holding a blocked word or pattern are taken out of chat.
//!
//! The words are a table on the settings page. One matches whole and in any
//! case; `/pattern/flags` is a regex, as JavaScript writes it, with the
//! flags `i`, `m` and `s`.

use protoncord_phoenix_api::{
    Host, PcStr, Plugin, Status, export_plugin,
    options::{Opt, Options, Row, table_text},
};
use protonncord_plugin_kit::{
    render::{Change, message},
    taken::take_over,
};
use regex::{RegexBuilder, RegexSet, RegexSetBuilder};
use std::{
    ffi::c_void,
    sync::{Arc, PoisonError, RwLock},
};

const OPTIONS: &[Opt] = &[Opt::table("blocked", "", &["Word, or /regex/i"])];

/// The entries of the comma-separated list an earlier version kept. Commas
/// inside `[...]` and `{...}`, or after a backslash, belong to the entry, so
/// patterns such as `a{1,3}` survive.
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

/// The table's rows for that list, which was all patterns or all words,
/// and matched in any case unless `case`.
fn rows_from(list: &str, patterns: bool, case: bool) -> Vec<[String; 1]> {
    let flags = if case { "" } else { "i" };
    entries(list)
        .into_iter()
        .map(|entry| match (patterns, case) {
            (true, _) => [format!("/{entry}/{flags}")],
            (false, false) if regex(&entry).is_none() => [entry],
            (false, _) => [format!("/{}/{flags}", word_pattern(&entry))],
        })
        .collect()
}

/// A plain word as a pattern: the word escaped, matched whole where its
/// ends are word characters.
fn word_pattern(word: &str) -> String {
    let word_char = |c: Option<char>| c.is_some_and(|c| c.is_alphanumeric() || c == '_');
    let start = if word_char(word.chars().next()) { r"\b" } else { "" };
    let end = if word_char(word.chars().last()) { r"\b" } else { "" };
    format!("{start}{}{end}", regex::escape(word))
}

/// The pattern and the flags of an entry written as a regex: text in
/// slashes, if what follows the last one is flags.
fn regex(entry: &str) -> Option<(&str, &str)> {
    entry
        .strip_prefix('/')?
        .rsplit_once('/')
        .filter(|(pattern, flags)| !pattern.is_empty() && flags.chars().all(|flag| "gimsuy".contains(flag)))
}

/// The pattern an entry stands for, its flags in it.
fn pattern(entry: &str) -> String {
    match regex(entry) {
        Some((pattern, flags)) => {
            // The others change nothing here: one match is enough.
            let flags: String = ['i', 'm', 's'].into_iter().filter(|&flag| flags.contains(flag)).collect();
            if flags.is_empty() { pattern.to_owned() } else { format!("(?{flags}){pattern}") }
        }
        None => format!("(?i){}", word_pattern(entry)),
    }
}

/// The matcher for the table's entries, and those that are not valid
/// patterns.
fn matcher(entries: impl IntoIterator<Item = String>) -> (Option<RegexSet>, Vec<String>) {
    let mut valid = Vec::new();
    let mut invalid = Vec::new();
    for entry in entries {
        let entry = entry.trim();
        let pattern = pattern(entry);
        // A plain word always is one.
        if regex(entry).is_none() || RegexBuilder::new(&pattern).size_limit(1 << 20).build().is_ok() {
            valid.push(pattern);
        } else {
            invalid.push(entry.to_owned());
        }
    }
    if valid.is_empty() {
        return (None, invalid);
    }
    // Room for as many words as the table can hold.
    let set = RegexSetBuilder::new(&valid).size_limit(16 << 20).build().ok();
    if set.is_none() {
        invalid.push("All of them together".to_owned());
    }
    (set, invalid)
}

type Shared = Arc<RwLock<Option<RegexSet>>>;

struct BlockKeywords {
    host: Host,
    options: Arc<Options>,
    matcher: Shared,
}

impl BlockKeywords {
    /// Builds the matcher from the table as it is now, and names the
    /// entries that are no pattern.
    fn compile(&self) {
        let (set, invalid) = matcher(self.options.rows("blocked").into_iter().flatten());
        *self.matcher.write().unwrap_or_else(PoisonError::into_inner) = set;
        let problem = |entry: String| Row::Text { title: entry, subtitle: "Not a regex that can be used.".to_owned() };
        let _ = self.options.set_extra(invalid.into_iter().take(20).map(problem).collect());
    }
}

impl Plugin for BlockKeywords {
    fn new(host: Host) -> Result<Self, Status> {
        Ok(Self { host, options: Arc::new(Options::load(host, OPTIONS)?), matcher: Shared::default() })
    }

    fn start(&mut self) -> Result<(), Status> {
        take_over(self.host, &["words", "regex", "case"], |old| {
            let rows = rows_from(&old[0], old[1] == "on", old[2] == "on");
            rows.is_empty() || !self.options.rows("blocked").is_empty() || self.options.set_text("blocked", &table_text(&rows)).is_ok()
        })?;
        self.options.publish("BlockKeywords", "Hides messages holding words you block.")?;
        self.compile();
        // SAFETY: the plugin instance outlives the registration; the host
        // drains events before dropping it.
        unsafe { self.options.settings().set_handler(Some(on_event), (self as *mut Self).cast())? };
        let matcher = Arc::clone(&self.matcher);
        self.host.render()?.set(move |shown| {
            let matcher = matcher.read().unwrap_or_else(PoisonError::into_inner);
            let set = matcher.as_ref()?;
            let message = message(shown.json)?;
            set.is_match(&message.content).then(|| Change::hide().answer()).flatten()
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
    capabilities: ["render", "settings", "storage"]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn of(entries: &[&str]) -> (Option<RegexSet>, Vec<String>) {
        matcher(entries.iter().map(|entry| (*entry).to_owned()))
    }

    #[test]
    fn commas_split_outside_groups() {
        assert_eq!(entries(" spoiler , ending,, "), ["spoiler", "ending"]);
        assert_eq!(entries(r"a{1,3}, [x,y]z, b\,c"), ["a{1,3}", "[x,y]z", r"b\,c"]);
        assert!(entries("").is_empty());
    }

    #[test]
    fn an_earlier_list_matches_as_it_did() {
        assert_eq!(rows_from("cat, c++", false, false), [["cat"], ["c++"]]);
        assert_eq!(rows_from("^a{1,3}$, b", true, false), [["/^a{1,3}$/i"], ["/b/i"]]);
        assert_eq!(rows_from("b", true, true), [["/b/"]]);
        assert_eq!(rows_from("/b/", false, false), [["//b//i"]]);
        let case = rows_from("Cat, a/b", false, true);
        let (set, invalid) = matcher(case.into_iter().flatten());
        assert!(invalid.is_empty());
        let set = set.unwrap();
        assert!(set.is_match("a Cat") && set.is_match("a/b"));
        assert!(!set.is_match("a cat") && !set.is_match("Cats"));
    }

    #[test]
    fn plain_words_match_whole() {
        let (set, invalid) = of(&["cat", " c++ ", "/j"]);
        let set = set.unwrap();
        assert!(invalid.is_empty());
        assert!(set.is_match("a CAT sat"));
        assert!(!set.is_match("concatenate"));
        assert!(set.is_match("I like c++."));
        assert!(set.is_match("sure /j"));
    }

    #[test]
    fn patterns_and_bad_ones() {
        let (set, invalid) = of(&["/^spoil(er|s)$/i", "/(unclosed/", "/Case/"]);
        assert_eq!(invalid, ["/(unclosed/"]);
        let set = set.unwrap();
        assert!(set.is_match("Spoiler") && set.is_match("a Case") && !set.is_match("a case"));
        assert!(of(&["/(/"]).0.is_none());
        assert!(of(&[]).0.is_none());
        // Two patterns may name a group the same.
        assert!(of(&["/(?P<a>x)/", "/(?P<a>y)/"]).0.unwrap().is_match("y"));
    }

    #[test]
    fn a_full_table_can_be_used() {
        let words: Vec<String> = (0..4000).map(|number| format!("word{number}")).collect();
        let (set, invalid) = matcher(words);
        assert!(invalid.is_empty());
        assert!(set.unwrap().is_match("is it Word3999?"));
    }
}
