//! ToneIndicators: Equicord's plugin of the same name for Phoenix. Tone
//! indicators such as `/j` and `/srs` in a message are spelled out in a
//! small line under it.

use protoncord_phoenix_api::{
    Host, PcStr, Plugin, Status, export_plugin,
    options::{Opt, Options},
};
use protonncord_plugin_kit::render::{Change, message};
use std::{ffi::c_void, sync::Arc};

const OPTIONS: &[Opt] = &[
    Opt::section("Tone indicators", ""),
    Opt::text("prefix", "Prefix", "What starts an indicator", "/"),
    Opt::text("custom", "Your own", "Such as jk=Joking; srs=Serious", ""),
];

/// Discord's common tone indicators and what they mean.
const INDICATORS: &[(&str, &str)] = &[
    ("j", "joking"),
    ("hj", "half joking"),
    ("s", "sarcastic"),
    ("sarc", "sarcastic"),
    ("gen", "genuine"),
    ("g", "genuine"),
    ("genq", "genuine question"),
    ("gq", "genuine question"),
    ("srs", "serious"),
    ("nsrs", "non-serious"),
    ("pos", "positive connotation"),
    ("pc", "positive connotation"),
    ("neu", "neutral connotation"),
    ("neg", "negative connotation"),
    ("nc", "negative connotation"),
    ("p", "platonic"),
    ("r", "romantic"),
    ("a", "alterous"),
    ("c", "copypasta"),
    ("l", "lyrics"),
    ("ly", "lyrics"),
    ("lh", "light-hearted"),
    ("nm", "not mad"),
    ("lu", "a little upset"),
    ("nbh", "not directed at anybody here"),
    ("nay", "not directed at you"),
    ("ay", "directed at you"),
    ("nsb", "not subtweeting"),
    ("x", "sexual intent"),
    ("sx", "sexual intent"),
    ("nx", "non-sexual intent"),
    ("nsx", "non-sexual intent"),
    ("rh", "rhetorical question"),
    ("rt", "rhetorical question"),
    ("t", "teasing"),
    ("ij", "inside joke"),
    ("m", "metaphorically"),
    ("li", "literally"),
    ("hyp", "hyperbole"),
    ("ex", "exaggeration"),
    ("f", "fake"),
    ("q", "quote"),
    ("th", "threat"),
    ("cb", "clickbait"),
    ("ref", "reference"),
    ("nf", "not forced"),
    ("nbr", "not being rude"),
    ("ot", "off-topic"),
    ("nj", "not joking"),
    ("naj", "not a joke"),
];

/// The user's own indicators, written `jk=Joking; srs=Serious`.
fn custom(list: &str) -> Vec<(String, String)> {
    list.split(';')
        .filter_map(|entry| entry.split_once('='))
        .map(|(key, meaning)| (key.trim().to_lowercase(), meaning.trim().to_owned()))
        .filter(|(key, meaning)| !key.is_empty() && !meaning.is_empty())
        .collect()
}

/// `text` without code, which holds no indicators.
fn without_code(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for (index, part) in text.split("```").enumerate() {
        if index % 2 == 0 {
            for (index, part) in part.split('`').enumerate() {
                if index % 2 == 0 {
                    out.push_str(part);
                }
                out.push(' ');
            }
        }
        out.push(' ');
    }
    out
}

/// Each indicator `text` uses, once, in order, with what it means.
fn indicators(text: &str, prefix: &str, custom: &[(String, String)]) -> Vec<(String, String)> {
    let prefix = if prefix.is_empty() { "/" } else { prefix };
    let text = without_code(text);
    let mut found: Vec<(String, String)> = Vec::new();
    let mut at = 0;
    while let Some(offset) = text[at..].find(prefix) {
        let start = at + offset;
        at = start + prefix.len();
        // An indicator starts a word: after a space or at the start.
        if text[..start].chars().next_back().is_some_and(|c| !c.is_whitespace()) {
            continue;
        }
        let rest = &text[at..];
        let length = rest.find(|c: char| !(c.is_alphabetic() || c == '_')).unwrap_or(rest.len());
        let word = &rest[..length];
        // It ends at a space, the end or punctuation, though not at a
        // slash, so `s/find/replace` is not read as one.
        let next = rest[length..].chars().next();
        if word.is_empty() || next.is_some_and(|c| c.is_alphanumeric() || c == '/') {
            continue;
        }
        let key = word.to_lowercase();
        let meaning = custom
            .iter()
            .find(|(name, _)| *name == key)
            .map(|(_, meaning)| meaning.clone())
            .or_else(|| INDICATORS.iter().find(|(name, _)| *name == key).map(|(_, meaning)| (*meaning).to_owned()));
        if let Some(meaning) = meaning
            && !found.iter().any(|(name, _)| *name == key)
        {
            found.push((key, meaning));
        }
    }
    found
}

/// The small line spelling out `found`.
fn line(prefix: &str, found: &[(String, String)]) -> String {
    let prefix = if prefix.is_empty() { "/" } else { prefix };
    found.iter().map(|(name, meaning)| format!("{prefix}{name}: {meaning}")).collect::<Vec<_>>().join(" · ")
}

struct ToneIndicators {
    host: Host,
    options: Arc<Options>,
}

impl Plugin for ToneIndicators {
    fn new(host: Host) -> Result<Self, Status> {
        Ok(Self { host, options: Arc::new(Options::load(host, OPTIONS)?) })
    }

    fn start(&mut self) -> Result<(), Status> {
        self.options.publish("ToneIndicators", "Spells out tone indicators such as /j under the message.")?;
        // SAFETY: the plugin instance outlives the registration; the host
        // drains events before dropping it.
        unsafe { self.options.settings().set_handler(Some(on_event), (self as *mut Self).cast())? };
        let options = Arc::clone(&self.options);
        self.host.render()?.set(move |shown| {
            let prefix = options.text("prefix");
            let message = message(shown.json)?;
            let found = indicators(&message.content, &prefix, &custom(&options.text("custom")));
            if found.is_empty() {
                return None;
            }
            Change::accessory(line(&prefix, &found)).answer()
        })?;
        Ok(())
    }
}

unsafe extern "C" fn on_event(user: *mut c_void, id: PcStr, _channel: u64, value: u8) {
    let _ = std::panic::catch_unwind(|| {
        // SAFETY: the user pointer is the plugin instance.
        let plugin = unsafe { &*user.cast::<ToneIndicators>() };
        if let Ok(id) = unsafe { id.as_str() }
            && plugin.options.handle(id, value) == Ok(true)
            && let Ok(render) = plugin.host.render()
        {
            let _ = render.refresh();
        }
    });
}

export_plugin! {
    type: ToneIndicators,
    id: "protonncord.tone-indicators",
    name: "ToneIndicators",
    version: "0.1.0",
    capabilities: ["render", "settings", "storage", "desktop"]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(text: &str) -> Vec<String> {
        indicators(text, "/", &[]).into_iter().map(|(name, _)| name).collect()
    }

    #[test]
    fn indicators_are_found_once_in_order() {
        assert_eq!(names("that was great /j /SRS, really /j"), ["j", "srs"]);
        assert_eq!(names("/gen question?"), ["gen"]);
        assert_eq!(line("/", &indicators("ok /j", "/", &[])), "/j: joking");
    }

    #[test]
    fn other_slashes_are_not_indicators() {
        assert!(names("s/find/replace").is_empty());
        assert!(names("and/j").is_empty());
        assert!(names("/jk is not one").is_empty());
        assert!(names("https://example.com/j").is_empty());
        assert!(names("`/j` and ```\n/srs\n```").is_empty());
    }

    #[test]
    fn own_indicators_and_prefix() {
        let own = custom("jk=Just kidding; bad entry; srs = Very serious");
        assert_eq!(own, [("jk".into(), "Just kidding".into()), ("srs".into(), "Very serious".into())]);
        let found = indicators("lol \\jk \\srs", "\\", &own);
        assert_eq!(line("\\", &found), "\\jk: Just kidding · \\srs: Very serious");
    }
}
