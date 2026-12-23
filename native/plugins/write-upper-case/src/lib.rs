//! WriteUpperCase: Equicord's plugin of the same name for Phoenix. The
//! first letter of each sentence you send becomes a capital, unless the
//! sentence starts with one of the words left as they are. Code, links,
//! mentions and emojis are left as they are.

use protoncord_phoenix_api::{
    Host, PcStr, Plugin, Status, export_plugin,
    options::{Opt, Options},
};
use protonncord_plugin_kit::{code_spans, edit_content, text::fixed_parts};
use std::{ffi::c_void, sync::Arc};

const OPTIONS: &[Opt] = &[Opt::field("blocked", "Never capitalise", "iPhone, eBay", "")];

/// The words, lowercase, from a comma-separated list.
fn words(list: &str) -> Vec<String> {
    let mut words: Vec<String> =
        list.split(',').map(|word| word.trim().to_lowercase()).filter(|word| !word.is_empty()).collect();
    words.dedup();
    words
}

/// Whether `text` starts with `word`, a lowercase one, and no longer one.
fn starts_with_word(text: &str, word: &str) -> bool {
    let mut letters = text.chars().flat_map(char::to_lowercase);
    word.chars().all(|letter| letters.next() == Some(letter)) && !letters.next().is_some_and(char::is_alphanumeric)
}

/// Whether the full stop after `text` is an abbreviation's or an ellipsis's,
/// not a sentence's: `e.g`, `a.m`, `..`.
fn is_abbreviation(text: &str) -> bool {
    let word = text.rsplit(char::is_whitespace).next().unwrap_or_default().trim_start_matches(['(', '[', '"', '\'']);
    let mut parts = word.split('.');
    text.ends_with('.')
        || (word.contains('.') && parts.all(|part| part.chars().count() == 1 && part.chars().all(char::is_alphabetic)))
}

/// `text` with each sentence's first letter a capital: the first one, the
/// first of each line, and each after `.`, `!` or `?` (and any closing
/// quotes or brackets) and whitespace.
fn capitalised(text: &str, blocked: &[String]) -> String {
    let mut out = String::with_capacity(text.len());
    let (mut start, mut ended) = (true, false);
    let parts = code_spans(text).into_iter().flat_map(|(code, part)| if code { vec![(true, part)] } else { fixed_parts(part) });
    for (fixed, part) in parts {
        if fixed {
            // A word of the sentence it is in, whatever it is.
            out.push_str(part);
            (start, ended) = (false, false);
            continue;
        }
        for (at, letter) in part.char_indices() {
            if start && letter.is_alphanumeric() {
                start = false;
                let rest = &part[at..];
                if !starts_with_word(rest, "www") && !blocked.iter().any(|word| starts_with_word(rest, word)) {
                    out.extend(letter.to_uppercase());
                    continue;
                }
            }
            out.push(letter);
            match letter {
                '\n' => (start, ended) = (true, false),
                '.' => ended = !is_abbreviation(&part[..at]),
                '!' | '?' => ended = true,
                // Closing quotes and brackets belong to the sentence that
                // ended.
                '\'' | '"' | ')' | ']' if ended => {}
                _ if ended && letter.is_whitespace() => (start, ended) = (true, false),
                _ => {
                    ended = false;
                    // Quotes, brackets and Markdown's marks may come before
                    // the first letter; a face such as `:p` is not one.
                    start &= letter.is_whitespace() || matches!(letter, '\'' | '"' | '(' | '[' | '*' | '_' | '~' | '|' | '>' | '#' | '-');
                }
            }
        }
    }
    out
}

struct WriteUpperCase {
    host: Host,
    options: Arc<Options>,
}

impl Plugin for WriteUpperCase {
    fn new(host: Host) -> Result<Self, Status> {
        Ok(Self { host, options: Arc::new(Options::load(host, OPTIONS)?) })
    }

    fn start(&mut self) -> Result<(), Status> {
        self.options.publish("WriteUpperCase", "Starts each sentence you send with a capital letter.")?;
        // SAFETY: the plugin instance outlives the registration; the host
        // drains events before dropping it.
        unsafe { self.options.settings().set_handler(Some(on_event), (self as *mut Self).cast())? };
        let options = Arc::clone(&self.options);
        self.host.send_hooks()?.set(move |outgoing| {
            if outgoing.message != 0 {
                return None;
            }
            let blocked = words(&options.text("blocked"));
            edit_content(outgoing.body, |content| Some(capitalised(content, &blocked)))
        })?;
        Ok(())
    }
}

unsafe extern "C" fn on_event(user: *mut c_void, id: PcStr, _channel: u64, value: u8) {
    let _ = std::panic::catch_unwind(|| {
        // SAFETY: the user pointer is the plugin instance.
        let plugin = unsafe { &*user.cast::<WriteUpperCase>() };
        if let Ok(id) = unsafe { id.as_str() } {
            let _ = plugin.options.handle(id, value);
        }
    });
}

export_plugin! {
    type: WriteUpperCase,
    id: "protonncord.write-upper-case",
    name: "WriteUpperCase",
    version: "0.1.0",
    capabilities: ["send", "settings", "storage"]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sentences_start_with_capitals() {
        let capitalised = |text| capitalised(text, &[]);
        assert_eq!(capitalised("hello there. how are you? fine!  good"), "Hello there. How are you? Fine!  Good");
        assert_eq!(capitalised("he said \"hi.\" then left"), "He said \"hi.\" Then left");
        assert_eq!(capitalised("ünicode. ß"), "Ünicode. SS");
        assert_eq!(capitalised("one\ntwo\n- three\n**four** five"), "One\nTwo\n- Three\n**Four** five");
        assert_eq!(capitalised(":p ok"), ":p ok");
    }

    #[test]
    fn not_every_full_stop_ends_a_sentence() {
        let capitalised = |text| capitalised(text, &[]);
        assert_eq!(capitalised("fruit, e.g. apples (i.e. red) at 9 a.m. today"), "Fruit, e.g. apples (i.e. red) at 9 a.m. today");
        assert_eq!(capitalised("well... maybe. yes"), "Well... maybe. Yes");
        assert_eq!(capitalised("version 1.2. then 3.5 more"), "Version 1.2. Then 3.5 more");
    }

    #[test]
    fn words_never_capitalised_are_whole_ones() {
        let blocked = words("iPhone, ok");
        assert_eq!(capitalised("ok then. iPhone it is", &blocked), "ok then. iPhone it is");
        assert_eq!(capitalised("okay. iphones", &blocked), "Okay. Iphones");
    }

    #[test]
    fn code_links_and_markup_are_left_alone() {
        let capitalised = |text| capitalised(text, &[]);
        assert_eq!(capitalised("run `ls`. then go"), "Run `ls`. Then go");
        assert_eq!(capitalised("run `ls` now"), "Run `ls` now");
        assert_eq!(capitalised("`ls` now. ok"), "`ls` now. Ok");
        assert_eq!(capitalised("https://x.com is a link. www.x.com too"), "https://x.com is a link. www.x.com too");
        assert_eq!(capitalised("<@1> hi. <:pog:2> yes"), "<@1> hi. <:pog:2> yes");
    }
}
