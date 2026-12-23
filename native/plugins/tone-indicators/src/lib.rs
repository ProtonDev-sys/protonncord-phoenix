//! ToneIndicators: Equicord's plugin of the same name for Phoenix. Tone
//! indicators such as `/j` and `/srs` in a message are spelled out in a
//! small line under it.

use protoncord_phoenix_api::{
    Host, PcStr, Plugin, Status, export_plugin,
    options::{Opt, Options, table_text},
};
use protonncord_plugin_kit::{
    render::{Change, message},
    taken::take_over,
};
use std::{
    ffi::c_void,
    sync::{Arc, PoisonError, RwLock},
};

const OPTIONS: &[Opt] = &[Opt::table("own", "Your own", &["Indicator", "What it means"])];

/// Discord's common tone indicators and what they mean.
const INDICATORS: &[(&str, &str)] = &[
    ("j", "joking"),
    ("jk", "just kidding"),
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
    ("i", "ironic"),
    ("ui", "unironic"),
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

/// The user's own indicators, from the table's rows: the letters without
/// their slash, and what they mean.
fn own(rows: &[Vec<String>]) -> Vec<(String, String)> {
    rows.iter()
        .filter_map(|row| Some((row.first()?.trim().trim_start_matches('/').to_lowercase(), row.get(1)?.trim().to_owned())))
        .filter(|(key, meaning)| !key.is_empty() && !meaning.is_empty())
        .collect()
}

/// The table's rows for the line an earlier version kept them in,
/// `jk=Joking; srs=Serious`.
fn rows_from(list: &str) -> Vec<[&str; 2]> {
    list.split(';')
        .filter_map(|entry| entry.split_once('='))
        .map(|(key, meaning)| [key.trim(), meaning.trim()])
        .filter(|row| row.iter().all(|cell| !cell.is_empty()))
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
fn indicators(text: &str, own: &[(String, String)]) -> Vec<(String, String)> {
    let text = without_code(text);
    let mut found: Vec<(String, String)> = Vec::new();
    let mut at = 0;
    while let Some(offset) = text[at..].find('/') {
        let start = at + offset;
        at = start + 1;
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
        let meaning = own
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
fn line(found: &[(String, String)]) -> String {
    found.iter().map(|(name, meaning)| format!("/{name}: {meaning}")).collect::<Vec<_>>().join(" · ")
}

struct ToneIndicators {
    host: Host,
    options: Options,
    own: Arc<RwLock<Vec<(String, String)>>>,
}

impl ToneIndicators {
    fn load_own(&self) {
        *self.own.write().unwrap_or_else(PoisonError::into_inner) = own(&self.options.rows("own"));
    }
}

impl Plugin for ToneIndicators {
    fn new(host: Host) -> Result<Self, Status> {
        Ok(Self { host, options: Options::load(host, OPTIONS)?, own: Arc::default() })
    }

    fn start(&mut self) -> Result<(), Status> {
        take_over(self.host, &["custom", "prefix"], |old| {
            let rows = rows_from(&old[0]);
            rows.is_empty() || !self.options.rows("own").is_empty() || self.options.set_text("own", &table_text(&rows)).is_ok()
        })?;
        self.load_own();
        self.options.publish("ToneIndicators", "Spells out tone indicators such as /j under the message.")?;
        // SAFETY: the plugin instance outlives the registration; the host
        // drains events before dropping it.
        unsafe { self.options.settings().set_handler(Some(on_event), (self as *mut Self).cast())? };
        let own = Arc::clone(&self.own);
        self.host.render()?.set(move |shown| {
            if !shown.json.contains('/') {
                return None;
            }
            let message = message(shown.json)?;
            let found = indicators(&message.content, &own.read().unwrap_or_else(PoisonError::into_inner));
            if found.is_empty() {
                return None;
            }
            Change::accessory(line(&found)).answer()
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
        {
            plugin.load_own();
            if let Ok(render) = plugin.host.render() {
                let _ = render.refresh();
            }
        }
    });
}

export_plugin! {
    type: ToneIndicators,
    id: "protonncord.tone-indicators",
    name: "ToneIndicators",
    version: "0.1.0",
    capabilities: ["render", "settings", "storage"]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(text: &str) -> Vec<String> {
        indicators(text, &[]).into_iter().map(|(name, _)| name).collect()
    }

    #[test]
    fn indicators_are_found_once_in_order() {
        assert_eq!(names("that was great /j /SRS, really /j"), ["j", "srs"]);
        assert_eq!(names("/gen question?"), ["gen"]);
        assert_eq!(names("lol /jk /ui"), ["jk", "ui"]);
        assert_eq!(line(&indicators("ok /j", &[])), "/j: joking");
    }

    #[test]
    fn other_slashes_are_not_indicators() {
        assert!(names("s/find/replace").is_empty());
        assert!(names("and/j").is_empty());
        assert!(names("/zz is not one").is_empty());
        assert!(names("https://example.com/j").is_empty());
        assert!(names("`/j` and ```\n/srs\n```").is_empty());
    }

    #[test]
    fn own_indicators_come_first() {
        let table = [["/JK ", "Just kidding"], ["empty", ""], ["srs", " Very serious"]].map(|row| row.map(str::to_owned).to_vec());
        let own = own(&table);
        assert_eq!(own, [("jk".into(), "Just kidding".into()), ("srs".into(), "Very serious".into())]);
        assert_eq!(line(&indicators("lol /jk /srs", &own)), "/jk: Just kidding · /srs: Very serious");
    }

    #[test]
    fn an_earlier_line_becomes_rows() {
        assert_eq!(rows_from("jk=Joking; bad entry; srs = Very serious;"), [["jk", "Joking"], ["srs", "Very serious"]]);
    }
}
