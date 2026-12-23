//! PolishWording: Equicord's plugin of the same name for Phoenix. Each new
//! message you send gets its contractions' apostrophes back, optionally its
//! contractions spelled out, its sentences capitalised and full stops at the
//! ends of its lines. Code, inline or fenced, is left as it is, and so are
//! links, mentions and emojis.
//!
//! The text processing follows the original step for step, quirks included:
//! JavaScript's ASCII `\w` and `\b`, its whitespace set, and its sentence
//! split, which only ends a sentence at `?` or `!` (or a new line).

use protoncord_phoenix_api::{
    Host, PcStr, Plugin, Status, export_plugin,
    options::{Opt, Options},
};
use protonncord_plugin_kit::{
    edit_content,
    saved::{Saved, take_over},
    text::{fixed_parts, still_fits},
};
use regex::{Captures, Regex};
use std::{
    collections::hash_map::RandomState,
    ffi::c_void,
    hash::{BuildHasher, Hasher},
    sync::{Arc, LazyLock},
};

/// How contractions are written: as typed, with their apostrophe, or in
/// full.
const TYPED: &str = "dont";
const APOSTROPHE: &str = "don't";
const IN_FULL: &str = "do not";

const OPTIONS: &[Opt] = &[
    Opt::choice("contractions", "Write \"dont\" as", "", &[TYPED, APOSTROPHE, IN_FULL], APOSTROPHE),
    Opt::switch("fixCapitalization", "Capitalise sentences", "", false),
    Opt::switch("fixPunctuation", "Full stops at line ends", "", false),
    Opt::only("fixCapitalization", "on"),
    Opt::field("blockedWords", "Never capitalise", "iPhone, eBay", ""),
    Opt::only("fixPunctuation", "on"),
    Opt::slider("fixPunctuationFrequency", "Messages given full stops", (0.0, 100.0, 5.0), "%", "100"),
];

/// The choice in place of what were two switches.
fn chosen_before(saved: &Saved) -> Vec<(&'static str, String)> {
    let contractions = match (saved.on("fixApostrophes"), saved.on("expandContractions")) {
        (_, Some(true)) => IN_FULL,
        (Some(false), _) => TYPED,
        _ => return Vec::new(),
    };
    vec![("contractions", contractions.to_owned())]
}

const DESCRIPTION: &str = "Fixes apostrophes, capitals and full stops in the messages you send.";

/// The original's contractions, in its order: the apostrophe fix and the
/// expansion both rely on it.
const CONTRACTIONS: &[(&str, &str)] = &[
    ("wasn't", "was not"),
    ("can't", "cannot"),
    ("don't", "do not"),
    ("won't", "will not"),
    ("isn't", "is not"),
    ("aren't", "are not"),
    ("haven't", "have not"),
    ("hasn't", "has not"),
    ("hadn't", "had not"),
    ("doesn't", "does not"),
    ("didn't", "did not"),
    ("shouldn't", "should not"),
    ("wouldn't", "would not"),
    ("couldn't", "could not"),
    ("that's", "that is"),
    ("what's", "what is"),
    ("there's", "there is"),
    ("how's", "how is"),
    ("where's", "where is"),
    ("when's", "when is"),
    ("who's", "who is"),
    ("why's", "why is"),
    ("you'll", "you will"),
    ("i'll", "I will"),
    ("they'll", "they will"),
    ("it'll", "it will"),
    ("i'm", "I am"),
    ("you're", "you are"),
    ("they're", "they are"),
    ("he's", "he is"),
    ("she's", "she is"),
    ("i've", "I have"),
    ("you've", "you have"),
    ("we've", "we have"),
    ("they've", "they have"),
    ("you'd", "you would"),
    ("he'd", "he would"),
    ("she'd", "she would"),
    ("it'd", "it would"),
    ("we'd", "we would"),
    ("they'd", "they would"),
    ("y'all", "you all"),
    ("here's", "here is"),
];

/// Inline and fenced code, as the original finds it.
static CODE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?s)```.*?```|`.*?`").expect("code regex"));

/// Contractions that without their apostrophe are words of their own, so
/// are not given one: "ill", "shed" and "wed".
const ALSO_WORDS: &[&str] = &["i'll", "she'd", "we'd"];

/// A contraction written without its apostrophe. `(?-u)` gives
/// JavaScript's ASCII `\b` and case-insensitivity.
static MISSING: LazyLock<Regex> = LazyLock::new(|| {
    let words: Vec<String> = CONTRACTIONS
        .iter()
        .filter(|(short, _)| !ALSO_WORDS.contains(short))
        .map(|(short, _)| short.replace('\'', ""))
        .collect();
    Regex::new(&format!(r"(?i-u)\b({})\b", words.join("|"))).expect("missing apostrophe regex")
});

/// A contraction with its apostrophe.
static CONTRACTION: LazyLock<Regex> = LazyLock::new(|| {
    let words: Vec<&str> = CONTRACTIONS.iter().map(|(short, _)| *short).collect();
    Regex::new(&format!(r"(?i-u)\b({})\b", words.join("|"))).expect("contraction regex")
});

/// A line that ends with a link.
static LINK_AT_END: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"https?://\S+$|www\.\S+$").expect("link regex"));

/// Which fixes to make to one message.
#[derive(Clone, Copy, Default)]
struct Fixes<'a> {
    apostrophes: bool,
    expand: bool,
    capitalize: bool,
    /// Already decided against the frequency.
    full_stops: bool,
    /// Comma separated.
    blocked: &'a str,
}

/// `input` with `fixes` made, outside code, links and markup.
fn polish(input: &str, fixes: &Fixes) -> String {
    // Those are swapped for numbered placeholders the fixes leave alone, as
    // the original does with code: the sentences around them stay whole.
    let mut prefix = String::from("__VC_POLISH_CODE_");
    while input.contains(&prefix) {
        prefix.insert(0, '_');
    }
    let mut kept: Vec<String> = Vec::new();
    let mut keep = |part: &str| {
        kept.push(part.to_owned());
        format!("{prefix}{}{END}", kept.len() - 1)
    };
    let mut text = CODE.replace_all(input, |found: &Captures| keep(&found[0])).into_owned();
    text = fixed_parts(&text).into_iter().map(|(fixed, part)| if fixed { keep(part) } else { part.to_owned() }).collect();

    // Contractions are fixed first when they are to be expanded.
    if fixes.apostrophes || fixes.expand {
        text = ensure_apostrophes(&text);
    }
    if fixes.capitalize {
        text = capitalize(&text, fixes.blocked);
    }
    if fixes.full_stops {
        text = add_full_stops(&text);
    }
    if fixes.expand {
        text = expand_contractions(&text);
    }
    put_back(&text, &prefix, &kept)
}

/// Ends a placeholder: nothing a sentence, a link or a word ends with, so
/// what comes before it stays whole.
const END: char = '\u{a7}';

/// `text` with each placeholder made of `prefix` and a number replaced by
/// what it stands for.
fn put_back(text: &str, prefix: &str, kept: &[String]) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find(prefix) {
        let after = &rest[at + prefix.len()..];
        out.push_str(&rest[..at]);
        let part = after.split_once(END).and_then(|(number, next)| {
            let number = number.parse::<usize>().ok()?;
            Some((number, kept.get(number)?, next))
        });
        match part {
            Some((number, part, next)) => {
                // A link may have code in it, which was swapped before it.
                out.push_str(&put_back(part, prefix, &kept[..number]));
                rest = next;
            }
            None => {
                out.push_str(prefix);
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

/// Whether each ASCII letter in `word` is upper case, in order.
fn cap_data(word: &str) -> Vec<bool> {
    word.chars().filter(char::is_ascii_alphabetic).map(|letter| letter.is_ascii_uppercase()).collect()
}

/// `word` with the case of `data` put on its letters, the last entry
/// standing for any letters past the end.
fn restore_cap(word: &str, data: &[bool]) -> String {
    let mut at = 0;
    word.chars()
        .map(|letter| {
            if !letter.is_ascii_alphabetic() {
                return letter;
            }
            let upper = data.get(at).copied().unwrap_or(false);
            if at + 1 < data.len() {
                at += 1;
            }
            if upper { letter.to_ascii_uppercase() } else { letter.to_ascii_lowercase() }
        })
        .collect()
}

/// `text` with the apostrophes back in contractions written without them.
fn ensure_apostrophes(text: &str) -> String {
    MISSING
        .replace_all(text, |found: &Captures| {
            let word = &found[0];
            let lower = word.to_ascii_lowercase();
            match CONTRACTIONS.iter().find(|(short, _)| short.replace('\'', "") == lower) {
                Some((short, _)) => restore_cap(short, &cap_data(word)),
                None => word.to_owned(),
            }
        })
        .into_owned()
}

/// `text` with its contractions spelled out.
fn expand_contractions(text: &str) -> String {
    CONTRACTION
        .replace_all(text, |found: &Captures| {
            let word = &found[0];
            let lower = word.to_ascii_lowercase();
            match CONTRACTIONS.iter().find(|(short, _)| *short == lower) {
                Some((_, long)) => restore_cap(long, &cap_data(word)),
                None => word.to_owned(),
            }
        })
        .into_owned()
}

/// JavaScript's `\s`.
fn js_space(c: char) -> bool {
    matches!(
        c,
        '\t' | '\n'
            | '\u{0b}'
            | '\u{0c}'
            | '\r'
            | ' '
            | '\u{a0}'
            | '\u{1680}'
            | '\u{2000}'..='\u{200a}'
            | '\u{2028}'
            | '\u{2029}'
            | '\u{202f}'
            | '\u{205f}'
            | '\u{3000}'
            | '\u{feff}'
    )
}

/// JavaScript's `\w`.
fn js_word(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

/// Whether whitespace starting at `chars[at]` ends a sentence: the
/// original's lookbehinds, `(?<!\w\.\w.)(?<!\b[A-Z][a-z]\.)(?<![A-Z]\.)
/// (?<!\.)(?<=[.?!])`, except that a full stop ends one too: in the
/// original `(?<!\.)` beside `(?<=[.?!])` left only `?` and `!`. An
/// ellipsis does not.
fn ends_sentence(chars: &[char], at: usize) -> bool {
    let back = |n: usize| at.checked_sub(n).map(|i| chars[i]);
    let after_mark = matches!(back(1), Some('.' | '?' | '!'));
    let after_dot = back(1) == Some('.');
    // `.` in JavaScript is any character but a line terminator.
    let any = |c: Option<char>| c.is_some_and(|c| !matches!(c, '\n' | '\r' | '\u{2028}' | '\u{2029}'));
    let initials = back(4).is_some_and(js_word) && back(3) == Some('.') && back(2).is_some_and(js_word) && any(back(1));
    let title = after_dot
        && back(2).is_some_and(|c| c.is_ascii_lowercase())
        && back(3).is_some_and(|c| c.is_ascii_uppercase())
        && !back(4).is_some_and(js_word);
    let capital = after_dot && back(2).is_some_and(|c| c.is_ascii_uppercase());
    let ellipsis = after_dot && back(2) == Some('.');
    after_mark && !ellipsis && !initials && !title && !capital
}

/// `text` split into sentences and what is between them, `(is_between,
/// part)`, as the original's split regex makes them.
fn sentences(text: &str) -> Vec<(bool, String)> {
    let chars: Vec<char> = text.chars().collect();
    let mut parts = Vec::new();
    let (mut start, mut at) = (0, 0);
    while at < chars.len() {
        let run = if js_space(chars[at]) && ends_sentence(&chars, at) {
            chars[at..].iter().take_while(|c| js_space(**c)).count()
        } else if chars[at] == '\n' {
            chars[at..].iter().take_while(|c| **c == '\n').count()
        } else {
            0
        };
        if run == 0 {
            at += 1;
            continue;
        }
        parts.push((false, chars[start..at].iter().collect()));
        parts.push((true, chars[at..at + run].iter().collect()));
        at += run;
        start = at;
    }
    parts.push((false, chars[start..].iter().collect()));
    parts
}

/// `text` with each sentence's first letter in capitals, unless its first
/// word is blocked or it starts with `http`, and each lone `i` as `I`.
fn capitalize(text: &str, blocked: &str) -> String {
    let blocked = blocked_words(blocked);
    let mut result = String::with_capacity(text.len());
    for (between, part) in sentences(text) {
        if between || part.chars().all(js_space) {
            result.push_str(&part);
            continue;
        }
        let rest = part.trim_start_matches(js_space);
        let first: String = rest.chars().take_while(|&c| js_word(c) || c == '\'' || c == '-').collect();
        let is_blocked = !first.is_empty() && blocked.contains(&first.to_lowercase());
        if is_blocked || part.starts_with("http") {
            result.push_str(&part);
            continue;
        }
        let mut chars = rest.chars();
        result.push_str(&part[..part.len() - rest.len()]);
        if let Some(first) = chars.next() {
            result.extend(first.to_uppercase());
        }
        result.push_str(chars.as_str());
    }
    capital_i(&result)
}

/// The blocked words, as the original reads them: split at a comma and at
/// most one whitespace after it.
fn blocked_words(blocked: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut rest = blocked;
    loop {
        let (word, next) = match rest.find(',') {
            Some(comma) => {
                let after = &rest[comma + 1..];
                let after = after.strip_prefix(|c: char| js_space(c)).unwrap_or(after);
                (&rest[..comma], Some(after))
            }
            None => (rest, None),
        };
        if !word.is_empty() {
            words.push(word.to_lowercase());
        }
        match next {
            Some(next) => rest = next,
            None => return words,
        }
    }
}

/// `text` with each `i` standing alone as `I`, as the original's
/// `\bi\b(?!\s+is\b)(?=['\s]|$)` does.
fn capital_i(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = chars.clone();
    for at in 0..chars.len() {
        if chars[at] != 'i' || (at > 0 && js_word(chars[at - 1])) {
            continue;
        }
        let next = chars.get(at + 1).copied();
        if !next.is_none_or(|c| c == '\'' || js_space(c)) {
            continue;
        }
        // Not when followed by "is", as in "i is".
        let spaces = chars[at + 1..].iter().take_while(|c| js_space(**c)).count();
        let after = &chars[at + 1 + spaces..];
        let is = spaces > 0 && after.starts_with(&['i', 's']) && !after.get(2).is_some_and(|c| js_word(*c));
        if !is {
            out[at] = 'I';
        }
    }
    out.into_iter().collect()
}

/// `text` with a full stop after each line that ends in a letter or digit
/// and not in a link. Trailing whitespace and a final empty line go, as in
/// the original.
fn add_full_stops(text: &str) -> String {
    if text.is_empty() {
        return String::new();
    }
    let lines: Vec<&str> = text.split('\n').collect();
    let mut done = Vec::with_capacity(lines.len());
    for (index, line) in lines.iter().enumerate() {
        let line = line.trim_end_matches(js_space);
        if line.is_empty() {
            if index + 1 < lines.len() {
                done.push(String::new());
            }
        } else if line.ends_with(|c: char| c.is_ascii_alphanumeric()) && !LINK_AT_END.is_match(line) {
            done.push(format!("{line}."));
        } else {
            done.push(line.to_owned());
        }
    }
    done.join("\n")
}

/// The full stop frequency as a percentage, 0 to 100; 100 when it is not a
/// number.
fn frequency(text: &str) -> f64 {
    let number = text.trim().trim_end_matches('%').trim().parse::<f64>().ok().filter(|n| n.is_finite());
    number.map_or(100.0, |n| n.clamp(0.0, 100.0))
}

/// A number in [0, 100), as `Math.random() * 100`.
fn roll() -> f64 {
    let mut hasher = RandomState::new().build_hasher();
    hasher.write_u64(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |t| t.as_nanos() as u64));
    (hasher.finish() >> 11) as f64 / (1u64 << 53) as f64 * 100.0
}

struct PolishWording {
    host: Host,
    options: Arc<Options>,
}

impl Plugin for PolishWording {
    fn new(host: Host) -> Result<Self, Status> {
        take_over(host, "contractions", &["fixApostrophes", "expandContractions"], chosen_before);
        Ok(Self { host, options: Arc::new(Options::load(host, OPTIONS)?) })
    }

    fn start(&mut self) -> Result<(), Status> {
        self.options.publish("PolishWording", DESCRIPTION)?;
        // SAFETY: the plugin instance outlives the registration; the host
        // drains events before dropping it.
        unsafe { self.options.settings().set_handler(Some(on_event), (self as *mut Self).cast())? };
        let options = Arc::clone(&self.options);
        self.host.send_hooks()?.set(move |outgoing| {
            // New messages only, as the original's onBeforeMessageSend.
            if outgoing.message != 0 {
                return None;
            }
            let (contractions, blocked) = (options.text("contractions"), options.text("blockedWords"));
            let fixes = Fixes {
                apostrophes: contractions == APOSTROPHE,
                expand: contractions == IN_FULL,
                capitalize: options.on("fixCapitalization"),
                full_stops: options.on("fixPunctuation") && roll() < frequency(&options.text("fixPunctuationFrequency")),
                blocked: &blocked,
            };
            if !(fixes.apostrophes || fixes.expand || fixes.capitalize || fixes.full_stops) {
                return None;
            }
            edit_content(outgoing.body, |content| Some(polish(content, &fixes)).filter(|new| still_fits(content, new)))
        })?;
        Ok(())
    }
}

unsafe extern "C" fn on_event(user: *mut c_void, id: PcStr, _channel: u64, value: u8) {
    let _ = std::panic::catch_unwind(|| {
        // SAFETY: the user pointer is the plugin instance.
        let plugin = unsafe { &*user.cast::<PolishWording>() };
        if let Ok(id) = unsafe { id.as_str() } {
            let _ = plugin.options.handle(id, value);
        }
    });
}

export_plugin! {
    type: PolishWording,
    id: "protonncord.polish-wording",
    name: "PolishWording",
    version: "0.1.0",
    capabilities: ["send", "settings", "storage"]
}

#[cfg(test)]
mod tests {
    use super::*;

    const APOSTROPHES: Fixes = Fixes { apostrophes: true, expand: false, capitalize: false, full_stops: false, blocked: "" };
    const EXPAND: Fixes = Fixes { apostrophes: false, expand: true, capitalize: false, full_stops: false, blocked: "" };
    const CAPITALS: Fixes = Fixes { apostrophes: false, expand: false, capitalize: true, full_stops: false, blocked: "" };
    const FULL_STOPS: Fixes = Fixes { apostrophes: false, expand: false, capitalize: false, full_stops: true, blocked: "" };

    #[test]
    fn apostrophes_go_back_in_with_the_case_kept() {
        assert_eq!(polish("dont do that, Im here", &APOSTROPHES), "don't do that, I'm here");
        assert_eq!(polish("DONT", &APOSTROPHES), "DON'T");
        assert_eq!(polish("Yall and theyre", &APOSTROPHES), "Y'all and they're");
        // Whole words only.
        assert_eq!(polish("dontt cantor", &APOSTROPHES), "dontt cantor");
        // Words of their own are left as they are.
        assert_eq!(polish("ill shed wed", &APOSTROPHES), "ill shed wed");
    }

    #[test]
    fn every_contraction_has_its_word_without_an_apostrophe() {
        for (short, _) in CONTRACTIONS.iter().filter(|(short, _)| !ALSO_WORDS.contains(short)) {
            assert_eq!(polish(&short.replace('\'', ""), &APOSTROPHES), *short);
        }
    }

    #[test]
    fn contractions_are_expanded_with_the_case_kept() {
        assert_eq!(polish("I don't know, Can't say", &EXPAND), "I do not know, Cannot say");
        assert_eq!(polish("WON'T", &EXPAND), "WILL NOT");
        // Fixed first, then expanded.
        assert_eq!(polish("dont", &EXPAND), "do not");
        // The case comes from what was written, not the map.
        assert_eq!(polish("i'm", &EXPAND), "i am");
        for (short, long) in CONTRACTIONS {
            assert_eq!(polish(short, &EXPAND), long.to_lowercase());
        }
    }

    #[test]
    fn sentences_start_with_capitals() {
        assert_eq!(polish("hi there? yes! ok\nnext line", &CAPITALS), "Hi there? Yes! Ok\nNext line");
        assert_eq!(polish("  hi", &CAPITALS), "  Hi");
        // Unlike the original, a full stop ends one too, but an ellipsis
        // does not.
        assert_eq!(polish("hi. there... so", &CAPITALS), "Hi. There... so");
        // Nor do these.
        assert_eq!(polish("see e.g? this", &CAPITALS), "See e.g? this");
        // Links are left alone.
        assert_eq!(polish("https://example.com", &CAPITALS), "https://example.com");
    }

    #[test]
    fn a_lone_i_is_capitalized() {
        assert_eq!(polish("so i think i'm right and i", &CAPITALS), "So I think I'm right and I");
        assert_eq!(polish("x i is y", &CAPITALS), "X i is y");
        assert_eq!(polish("x i, y", &CAPITALS), "X i, y");
        assert_eq!(polish("x in it", &CAPITALS), "X in it");
    }

    #[test]
    fn blocked_words_are_not_capitalized() {
        let fixes = Fixes { blocked: "Lol, brb,  xd", ..CAPITALS };
        assert_eq!(polish("lol ok? brb! sure", &fixes), "lol ok? brb! Sure");
        assert_eq!(blocked_words("Lol, brb,  xd,,"), vec!["lol", "brb", " xd"]);
        // A word is matched whole.
        assert_eq!(polish("lolz", &fixes), "Lolz");
    }

    #[test]
    fn lines_end_with_full_stops() {
        assert_eq!(polish("hi\nthere  \n\nok!\n", &FULL_STOPS), "hi.\nthere.\n\nok!");
        assert_eq!(polish("see https://example.com/a\nwww.example.com", &FULL_STOPS), "see https://example.com/a\nwww.example.com");
        assert_eq!(polish("ends in 5", &FULL_STOPS), "ends in 5.");
        assert_eq!(polish("smile :)", &FULL_STOPS), "smile :)");
    }

    #[test]
    fn code_is_kept() {
        let all = Fixes { apostrophes: true, expand: true, capitalize: true, full_stops: true, blocked: "" };
        assert_eq!(polish("dont run `dont i`", &all), "Do not run `dont i`");
        assert_eq!(polish("look:\n```\ndont i\n```\nim done", &all), "Look:\n```\ndont i\n```\nI am done.");
        // Code in the middle of a sentence keeps it whole.
        assert_eq!(polish("run `x` now", &CAPITALS), "Run `x` now");
        // So are links, and what Discord reads as a mention or an emoji.
        assert_eq!(
            polish("dont https://x.com/im/dont. <:im:1> im <@2>", &all),
            "Do not https://x.com/im/dont. <:im:1> I am <@2>"
        );
        assert_eq!(polish("i saw https://a.b/c? yes", &CAPITALS), "I saw https://a.b/c? Yes");
        assert_eq!(polish("dont https://a.b/`im`/c", &APOSTROPHES), "don't https://a.b/`im`/c");
        assert_eq!(polish("dont https://a.b/`im`", &all), "Do not https://a.b/`im`");
        assert_eq!(polish("dont run `x`, `y`2", &APOSTROPHES), "don't run `x`, `y`2");
        // Text that looks like a placeholder is kept too.
        assert_eq!(polish("__VC_POLISH_CODE_0__ `a`", &APOSTROPHES), "__VC_POLISH_CODE_0__ `a`");
    }

    #[test]
    fn what_was_set_before_is_chosen() {
        let chosen = |values: &[(&str, &[u8])]| chosen_before(&Saved::of(values)).pop().map(|(_, value)| value);
        assert_eq!(chosen(&[("fixApostrophes", &[1]), ("expandContractions", &[1])]).as_deref(), Some(IN_FULL));
        assert_eq!(chosen(&[("fixApostrophes", &[0])]).as_deref(), Some(TYPED));
        assert_eq!(chosen(&[("fixApostrophes", &[1]), ("expandContractions", &[0])]), None);
    }

    #[test]
    fn the_fixes_run_in_the_original_order() {
        let all = Fixes { apostrophes: true, expand: true, capitalize: true, full_stops: true, blocked: "" };
        assert_eq!(polish("im here? dont know", &all), "I am here? Do not know.");
    }

    /// What the original's textProcessing returns for these, run in Node,
    /// apart from where this port fixes it: words of their own keep their
    /// spelling, and a full stop ends a sentence.
    #[test]
    fn output_matches_the_original() {
        let fixes = |a, e, c, p, blocked| Fixes { apostrophes: a, expand: e, capitalize: c, full_stops: p, blocked };
        let cases = [
            (
                fixes(true, false, false, false, ""),
                "dont do that, Im here DONT Yall theyre dontt cantor ill shed",
                "don't do that, I'm here DON'T Y'all they're dontt cantor ill shed",
            ),
            (
                fixes(false, true, false, false, ""),
                "I don't know, Can't say WON'T dont i'm y'all",
                "I do not know, Cannot say WILL NOT do not i am you all",
            ),
            (
                fixes(false, false, true, false, ""),
                "hi there? yes! ok\nnext line.  hi. there see e.g? this A.b? c Mr. x\nhttps://example.com x? http y",
                "Hi there? Yes! Ok\nNext line.  Hi. There see e.g? this A.b? c Mr. x\nhttps://example.com x? http y",
            ),
            (
                fixes(false, false, true, false, ""),
                "so i think i'm right and i x i is y x i, y x in it i\tis i  isx",
                "So I think I'm right and I x i is y x i, y x in it i\tis I  isx",
            ),
            (fixes(false, false, true, false, "Lol, brb,  xd"), "lol ok? brb! sure? xd? lolz? -lol", "lol ok? brb! Sure? Xd? Lolz? -lol"),
            (
                fixes(false, false, false, true, ""),
                "hi\nthere  \n\nok!\n\nsee https://example.com/a\nwww.example.com\nends in 5\nsmile :)\r\nx\n\n",
                "hi.\nthere.\n\nok!\n\nsee https://example.com/a\nwww.example.com\nends in 5.\nsmile :)\nx.\n",
            ),
            (fixes(true, true, true, true, ""), "dont run `dont i`", "Do not run `dont i`"),
            (fixes(true, true, true, true, ""), "look:\n```\ndont i\n```\nim done", "Look:\n```\ndont i\n```\nI am done."),
            (fixes(false, false, true, false, ""), "run `x` now? `y` ok", "Run `x` now? `y` ok"),
            (fixes(true, false, false, false, ""), "__VC_POLISH_CODE_0__ `a` dont", "__VC_POLISH_CODE_0__ `a` don't"),
            (fixes(true, true, true, true, ""), "im here? dont know", "I am here? Do not know."),
            (
                fixes(true, true, true, true, ""),
                "```unclosed dont `x` im? ß straße? éa! ÿes? i\u{a0}is ok",
                "```unclosed dont `x` I am? SS straße? Éa! Ÿes? I\u{a0}is ok.",
            ),
            (fixes(true, false, true, true, ""), "\n\nwhat?!  \n  hello?\u{3000}there\n i", "\n\nWhat?!\n  Hello?\u{3000}There.\n I."),
            (
                fixes(true, true, true, false, ""),
                "Couldnt wouldnt WHOS whos Hows y'ALL YALL Ive IVE iM",
                "Could not would not WHO IS who is How is yOU ALL YOU ALL I have I HAVE I AM",
            ),
        ];
        for (fixes, input, expected) in cases {
            assert_eq!(polish(input, &fixes), expected, "for {input:?}");
        }
    }

    #[test]
    fn frequency_is_a_clamped_percentage() {
        assert_eq!(frequency("100"), 100.0);
        assert_eq!(frequency(" 50% "), 50.0);
        assert_eq!(frequency("250"), 100.0);
        assert_eq!(frequency("-3"), 0.0);
        assert_eq!(frequency("lots"), 100.0);
        assert_eq!(frequency("NaN"), 100.0);
        for _ in 0..100 {
            let n = roll();
            assert!((0.0..100.0).contains(&n));
        }
    }

    #[test]
    fn new_message_bodies_are_rewritten() {
        let body = r#"{"content":"dont","nonce":"1"}"#;
        let changed = edit_content(body, |content| Some(polish(content, &APOSTROPHES))).unwrap();
        assert!(changed.contains(r#""content":"don't""#));
        assert_eq!(edit_content(r#"{"content":"fine"}"#, |content| Some(polish(content, &APOSTROPHES))), None);
    }
}
