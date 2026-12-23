//! One deleted or edited message: how it is kept, and its rows on the page.

use protoncord_phoenix_api::options::Row;
use protonncord_plugin_kit::one_line;
use serde_json::{Value, json};

/// The longest text kept of one message, in bytes: what a row can hold.
const LONGEST: usize = 4000;
/// The longest text a row shows before it is opened.
const LINE: usize = 140;
/// How much of what an edit left alone is shown on each side of it.
const AROUND: usize = 24;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Record {
    /// Its storage key, which sorts records by when they were made.
    pub key: String,
    pub edited: bool,
    /// When it was logged, as the local clock showed it.
    pub at: String,
    pub channel: u64,
    /// The server, or 0.
    pub guild: u64,
    pub author: u64,
    /// Whether the user wrote it.
    pub own: bool,
    pub name: String,
    pub before: String,
    pub after: String,
    /// The names of a deleted message's attachments.
    pub files: String,
}

/// `text` as it is kept: what a row can show of it. A control character
/// would have the host refuse the whole page.
pub fn cut(text: &str) -> String {
    let mut end = text.len().min(LONGEST);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].chars().map(|letter| if letter.is_control() && letter != '\n' { ' ' } else { letter }).collect()
}

/// The part of an edit that changed, before and after, each on one line with
/// a little of what is around it.
fn changed(before: &str, after: &str) -> (String, String) {
    let line = |text: &str| -> Vec<char> { one_line(text, usize::MAX).chars().collect() };
    let (before, after) = (line(before), line(after));
    let same = before.iter().zip(&after).take_while(|(a, b)| a == b).count();
    let room = before.len().min(after.len()) - same;
    let same_end = before.iter().rev().zip(after.iter().rev()).take(room).take_while(|(a, b)| a == b).count();
    let part = |text: &[char]| {
        let from = same.saturating_sub(AROUND);
        let to = text.len().min(text.len() - same_end + AROUND);
        let mut part: String = text[from..to].iter().take(LINE).collect();
        if from > 0 {
            part.insert(0, '\u{2026}');
        }
        if to < text.len() || to - from > LINE {
            part.push('\u{2026}');
        }
        part
    };
    (part(&before), part(&after))
}

impl Record {
    pub fn to_json(&self) -> String {
        json!({
            "edited": self.edited, "at": self.at, "channel": self.channel.to_string(), "guild": self.guild.to_string(),
            "author": self.author.to_string(), "own": self.own, "name": self.name, "before": self.before, "after": self.after,
            "files": self.files,
        })
        .to_string()
    }

    pub fn from_json(key: String, bytes: &[u8]) -> Option<Self> {
        let value: Value = serde_json::from_slice(bytes).ok()?;
        let id = |field: &str| value[field].as_str().and_then(|id| id.parse().ok()).unwrap_or(0);
        let text = |field: &str| cut(value[field].as_str().unwrap_or_default());
        Some(Self {
            key,
            edited: value["edited"].as_bool()?,
            at: text("at"),
            channel: id("channel"),
            guild: id("guild"),
            author: id("author"),
            own: value["own"].as_bool().unwrap_or(false),
            name: text("name"),
            before: text("before"),
            after: text("after"),
            files: text("files"),
        })
    }

    /// Whether each of `words`, in small letters, is in it.
    pub fn has(&self, words: &[String]) -> bool {
        if words.is_empty() {
            return true;
        }
        let texts = [&self.name, &self.before, &self.after, &self.files, &self.at].map(|text| text.to_lowercase());
        words.iter().all(|word| texts.iter().any(|text| text.contains(word)))
    }

    /// Its row on the page, and folded under it what does not fit there.
    pub fn rows(&self) -> Vec<Row> {
        let who = match self.name.as_str() {
            "" if self.author == 0 => "Someone".to_owned(),
            // The host may know them.
            "" => format!("<@{}>", self.author),
            name => one_line(name, 40),
        };
        // A DM is named after who wrote in it, unless that was the user.
        let place = if self.guild == 0 && !self.own { "DM".to_owned() } else { format!("<#{}>", self.channel) };
        let subtitle = if self.edited {
            let (before, after) = changed(&self.before, &self.after);
            format!("{before} \u{2192} {after}")
        } else if self.files.is_empty() {
            one_line(&self.before, LINE)
        } else {
            let text = if self.before.trim().is_empty() { String::new() } else { format!("{} \u{b7} ", one_line(&self.before, LINE)) };
            format!("{text}{}", one_line(&self.files, LINE))
        };
        let whole = |title: &str, text: &str| Row::Text { title: title.to_owned(), subtitle: text.trim().to_owned() }.under();
        let fits = |text: &str, line: usize| text.chars().count() <= line && !text.trim().contains('\n');
        let row = Row::Text { title: format!("{who} \u{b7} {place} \u{b7} {}", self.at), subtitle };
        let mut rows = vec![row.tagged(if self.edited { "Edited" } else { "Deleted" })];
        if self.edited && !(fits(&self.before, AROUND) && fits(&self.after, AROUND)) {
            rows.extend([whole("Before", &self.before), whole("After", &self.after)]);
        } else if !self.edited && !fits(&self.before, LINE) {
            rows.push(whole("Whole message", &self.before));
        }
        rows
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record() -> Record {
        Record {
            key: "0001".into(),
            edited: true,
            at: "14:02, 4 Dec".into(),
            channel: 20,
            guild: 0,
            author: 40,
            own: false,
            name: "Ann".into(),
            before: "old  words".into(),
            after: "new".into(),
            files: String::new(),
        }
    }

    /// The tag, title and subtitle of its row, and how many are under it.
    fn shown(record: &Record) -> (String, String, String, usize) {
        let rows = record.rows();
        let Row::Tagged(tag, row) = &rows[0] else { panic!("no tag") };
        let Row::Text { title, subtitle } = &**row else { panic!("not a text row") };
        (tag.clone(), title.clone(), subtitle.clone(), rows.len() - 1)
    }

    #[test]
    fn a_record_round_trips_and_reads_as_a_row() {
        let record = record();
        assert_eq!(Record::from_json("0001".into(), record.to_json().as_bytes()), Some(record.clone()));
        assert_eq!(shown(&record), ("Edited".into(), "Ann \u{b7} DM \u{b7} 14:02, 4 Dec".into(), "old words \u{2192} new".into(), 0));
        // As an earlier version kept one.
        let old = br#"{"edited":false,"at":"14:02, 4 Dec","channel":"20","guild":"7","author":"40","name":"","before":"hi","after":""}"#;
        let old = Record::from_json("0002".into(), old).unwrap();
        assert_eq!(shown(&old), ("Deleted".into(), "<@40> \u{b7} <#20> \u{b7} 14:02, 4 Dec".into(), "hi".into(), 0));
    }

    #[test]
    fn a_deleted_picture_is_named() {
        let picture = Record { edited: false, before: String::new(), files: "cat.png".into(), ..record() };
        assert_eq!(shown(&picture).2, "cat.png");
        let both = Record { before: "look".into(), ..picture };
        assert_eq!(shown(&both).2, "look \u{b7} cat.png");
        let nothing = Record { edited: false, before: String::new(), ..record() };
        assert_eq!(shown(&nothing).2, "(no text)");
    }

    #[test]
    fn a_long_one_opens() {
        let long = Record { edited: false, before: "word ".repeat(100), ..record() };
        assert_eq!(shown(&long).3, 1);
        let lines = Record { edited: false, before: "one\ntwo".into(), ..record() };
        assert_eq!((shown(&lines).2, shown(&lines).3), ("one two".into(), 1));
        assert_eq!(shown(&Record { before: "word ".repeat(100), ..record() }).3, 2);
    }

    #[test]
    fn an_edit_shows_what_changed() {
        assert_eq!(changed("see you at 5", "see you at 6"), ("see you at 5".into(), "see you at 6".into()));
        let (start, end) = ("a".repeat(60), "b".repeat(60));
        let (before, after) = changed(&format!("{start}old{end}"), &format!("{start}new{end}"));
        assert_eq!(before, format!("\u{2026}{}old{}\u{2026}", "a".repeat(AROUND), "b".repeat(AROUND)));
        assert_eq!(after, format!("\u{2026}{}new{}\u{2026}", "a".repeat(AROUND), "b".repeat(AROUND)));
        // Text taken away where the same letters repeat.
        assert_eq!(changed("aaa", "aa"), ("aaa".into(), "aa".into()));
        assert_eq!(changed("same", "same"), ("same".into(), "same".into()));
        assert!(changed("x", &"y".repeat(500)).1.chars().count() <= LINE + 1);
    }

    #[test]
    fn what_a_row_cannot_hold_is_left_out() {
        assert_eq!(cut("\u{1b}[31mred\tone\ntwo"), " [31mred one\ntwo");
        let long = cut(&"\u{e9}".repeat(3000));
        assert!(long.len() <= LONGEST && long.chars().all(|letter| letter == '\u{e9}'));
    }
}
