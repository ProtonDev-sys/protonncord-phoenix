//! Ingtoninator: Equicord's plugin of the same name for Phoenix. Each
//! message you send has "ington" added to one of its words, picked at
//! random: "I like cheese" goes as "I likington cheese". A button beside the
//! message box turns it on and off.
//!
//! As in the original, a word is a run of letters; "I", and words ending in
//! a, e, o, u or y, are never picked; words in links are left alone, and a
//! word that ends in part of "ington" is finished instead ("sing" becomes
//! "sington"). Words in code, and inside mentions, emojis and other `<...>`
//! markup, are left alone too, so they keep working.

use protoncord_phoenix_api::{
    COMPOSER_ACTIVE, COMPOSER_EVENT_ID, COMPOSER_HIDDEN, COMPOSER_NEUTRAL, Host, PcStr, Plugin, Status, export_plugin,
    options::{Opt, Options},
};
use protonncord_plugin_kit::{code_spans, edit_content, text::still_fits};
use std::{
    ffi::c_void,
    hash::{BuildHasher, RandomState},
    ops::Range,
    sync::Arc,
};

const OPTIONS: &[Opt] = &[
    Opt::switch("button", "Button beside the message box", "", true),
    // The button turns it on and off where there is one.
    Opt::only("button", "off"),
    Opt::switch("on", "Add -ington", "", true),
];

/// The byte ranges of the words in `text` that may be changed.
fn words(text: &str) -> Vec<Range<usize>> {
    let mut words = Vec::new();
    let mut offset = 0;
    for (code, part) in code_spans(text) {
        if !code {
            words.extend(words_outside_code(part).into_iter().map(|word| word.start + offset..word.end + offset));
        }
        offset += part.len();
    }
    words
}

fn words_outside_code(text: &str) -> Vec<Range<usize>> {
    let skipped = skipped(text);
    let mut words = Vec::new();
    let mut start = None;
    for (at, character) in text.char_indices().chain(std::iter::once((text.len(), ' '))) {
        match (character.is_alphabetic(), start) {
            (true, None) => start = Some(at),
            (false, Some(from)) => {
                if !skipped.iter().any(|range| range.contains(&from)) {
                    words.push(from..at);
                }
                start = None;
            }
            _ => {}
        }
    }
    words
}

/// The byte ranges of links (`https?://` with a dot after it, up to the
/// next space, as the original's pattern) and of `<...>` markup, such as
/// `<@123>` or `<:name:123>`.
fn skipped(text: &str) -> Vec<Range<usize>> {
    let mut ranges = Vec::new();
    let mut at = 0;
    while at < text.len() {
        let rest = &text[at..];
        let scheme = if rest.starts_with("https://") {
            8
        } else if rest.starts_with("http://") {
            7
        } else {
            0
        };
        if scheme > 0 {
            let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
            let address = &rest[scheme..end];
            // `[^\s]+\.[^\s]+`: a dot with something either side.
            if address.char_indices().any(|(dot, character)| character == '.' && dot > 0 && dot + 1 < address.len()) {
                ranges.push(at..at + end);
                at += end;
                continue;
            }
        }
        if rest.starts_with('<')
            && let Some(close) = rest.find('>')
            && !rest[..close].contains(char::is_whitespace)
            && rest[1..].starts_with(['@', '#', ':', 'a', 't', '/'])
        {
            ranges.push(at..at + close + 1);
            at += close + 1;
            continue;
        }
        at += rest.chars().next().map_or(1, char::len_utf8);
    }
    ranges
}

/// Whether the original would pick the word.
fn legal(word: &str) -> bool {
    if word == "i" || word == "I" {
        return false;
    }
    let last = word.chars().last().map(|last| last.to_lowercase().collect::<String>()).unwrap_or_default();
    !["a", "e", "o", "u", "y"].contains(&last.as_str())
}

/// What goes after `word`, in capitals: the part of "INGTON" it does not
/// end with already.
fn ington(upper: &str) -> &'static str {
    for (end, rest) in [("INGTON", ""), ("INGTO", "N"), ("INGT", "ON"), ("ING", "TON"), ("IN", "GTON"), ("I", "NGTON")] {
        if upper.ends_with(end) {
            return rest;
        }
    }
    "INGTON"
}

/// `text` with "ington" after the word `pick` chooses among those that
/// may take it, or `None` when none may.
fn ingtonize(text: &str, pick: impl FnOnce(usize) -> usize) -> Option<String> {
    let candidates: Vec<Range<usize>> = words(text).into_iter().filter(|word| legal(&text[word.clone()])).collect();
    if candidates.is_empty() {
        return None;
    }
    let word = &candidates[pick(candidates.len()) % candidates.len()];
    let upper = text[word.clone()].to_uppercase();
    let mut added = ington(&upper).to_owned();
    if text[word.clone()] != upper {
        added = added.to_lowercase();
    }
    Some(format!("{}{added}{}", &text[..word.end], &text[word.end..]))
}

/// A number below `count`, from the standard library's random hash keys.
fn random(count: usize) -> usize {
    (RandomState::new().hash_one(std::time::SystemTime::now()) % count.max(1) as u64) as usize
}

struct Ingtoninator {
    host: Host,
    options: Arc<Options>,
}

impl Ingtoninator {
    fn show_button(&self) -> Result<(), Status> {
        let settings = self.options.settings();
        if !self.options.on("button") {
            return settings.set_composer(0, COMPOSER_HIDDEN, "");
        }
        let _ = settings.set_composer_icon("Letters");
        let on = self.options.on("on");
        settings.set_composer(
            0,
            if on { COMPOSER_ACTIVE } else { COMPOSER_NEUTRAL },
            if on { "Ingtoninator Enabled" } else { "Ingtoninator Disabled" },
        )
    }

    fn event(&self, id: &str, value: u8) {
        let changed = if id == COMPOSER_EVENT_ID {
            self.options.set_switch("on", !self.options.on("on"))
        } else {
            self.options.handle(id, value)
        };
        if changed.is_ok() {
            let _ = self.show_button();
        }
    }
}

impl Plugin for Ingtoninator {
    fn new(host: Host) -> Result<Self, Status> {
        Ok(Self { host, options: Arc::new(Options::load(host, OPTIONS)?) })
    }

    fn start(&mut self) -> Result<(), Status> {
        self.options.publish("Ingtoninator", "Adds -ington to a random word of each message you send.")?;
        // SAFETY: the plugin instance outlives the registration; the host
        // drains events before dropping it.
        unsafe { self.options.settings().set_handler(Some(on_event), (self as *mut Self).cast())? };
        let options = Arc::clone(&self.options);
        self.host.send_hooks()?.set(move |outgoing| {
            // Only what is sent, as the original: edits are left as typed.
            if outgoing.message != 0 || !options.on("on") {
                return None;
            }
            edit_content(outgoing.body, |content| ingtonize(content, random).filter(|new| still_fits(content, new)))
        })?;
        // Words get their "ington" without the button too.
        let _ = self.show_button();
        Ok(())
    }
}

unsafe extern "C" fn on_event(user: *mut c_void, id: PcStr, _channel: u64, value: u8) {
    let _ = std::panic::catch_unwind(|| {
        // SAFETY: the user pointer is the plugin instance.
        let plugin = unsafe { &*user.cast::<Ingtoninator>() };
        if let Ok(id) = unsafe { id.as_str() } {
            plugin.event(id, value);
        }
    });
}

export_plugin! {
    type: Ingtoninator,
    id: "protonncord.ingtoninator",
    name: "Ingtoninator",
    version: "0.1.0",
    capabilities: ["send", "settings", "storage"]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn every(text: &str) -> Vec<String> {
        let count = words(text).into_iter().filter(|word| legal(&text[word.clone()])).count();
        (0..count).filter_map(|at| ingtonize(text, |_| at)).collect()
    }

    #[test]
    fn adds_ington_to_a_word_that_may_take_it() {
        assert_eq!(every("I like cheese"), Vec::<String>::new());
        assert_eq!(every("I want cheese"), ["I wantington cheese"]);
        assert_eq!(every("wash dog"), ["washington dog", "wash dogington"]);
        assert_eq!(every("plumcheck 1764940000"), ["plumcheckington 1764940000"]);
    }

    #[test]
    fn finishes_a_word_that_ends_in_part_of_it() {
        assert_eq!(every("sing"), ["sington"]);
        assert_eq!(every("WASHINGT"), ["WASHINGTON"]);
        assert_eq!(every("in"), ["ington"]);
        assert_eq!(every("Washington"), ["Washington"]);
        assert_eq!(every("hi"), ["hington"]);
    }

    #[test]
    fn keeps_the_case() {
        assert_eq!(every("LOUD"), ["LOUDINGTON"]);
        assert_eq!(every("Quiet"), ["Quietington"]);
    }

    #[test]
    fn leaves_links_code_and_markup_alone() {
        assert_eq!(every("look https://example.com/path"), ["lookington https://example.com/path"]);
        assert_eq!(every("x <@123> <:pog:456> `cmd` <t:1:R>"), ["xington <@123> <:pog:456> `cmd` <t:1:R>"]);
        assert_eq!(every("http://nodot word"), ["httpington://nodot word", "http://nodotington word", "http://nodot wordington"]);
        assert_eq!(every("12 34"), Vec::<String>::new());
        assert_eq!(every("café"), ["caféington"]);
    }
}
