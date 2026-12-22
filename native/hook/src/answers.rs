//! What searches of the whole image answered, kept for the next start.
//!
//! A search goes over hundreds of megabytes, on Phoenix's main thread and
//! before its window. The image of one build never changes, so what a
//! search found once is where it is at the next start too. Each answer is
//! an offset into the image, and is believed only while the image still
//! shows there what was searched for ([`crate::Image`] checks); anything
//! else is searched for again.

use std::{
    collections::BTreeMap,
    fmt::Write as _,
};

/// What a search looked for, whatever address the image is mapped at.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Kind {
    /// Direct calls of an address.
    Calls,
    /// Loads of an address.
    Loads,
    /// Indirect calls through an address.
    Indirect,
    /// Bytes in read-only data.
    Data,
    /// Bytes in code.
    Code,
    /// A pattern in code.
    Pattern,
}

impl Kind {
    const ALL: [(Self, &'static str); 6] = [
        (Self::Calls, "calls"),
        (Self::Loads, "loads"),
        (Self::Indirect, "indirect"),
        (Self::Data, "data"),
        (Self::Code, "code"),
        (Self::Pattern, "pattern"),
    ];

    fn name(self) -> &'static str {
        Self::ALL.iter().find(|(kind, _)| *kind == self).map_or("", |(_, name)| name)
    }
}

/// Each question asked, with the offsets it was answered with.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Answers(BTreeMap<(Kind, String), Vec<u32>>);

impl Answers {
    pub(crate) fn get(&self, kind: Kind, key: &str) -> Option<&[u32]> {
        // A tuple of borrowed parts cannot look up one of owned ones.
        self.0.get(&(kind, key.to_owned())).map(Vec::as_slice)
    }

    pub(crate) fn insert(&mut self, kind: Kind, key: String, offsets: Vec<u32>) {
        self.0.insert((kind, key), offsets);
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// One line for each: the kind, what was looked for and where it is.
    pub fn text(&self) -> String {
        let mut text = String::new();
        for ((kind, key), offsets) in &self.0 {
            let _ = write!(text, "{} {key}", kind.name());
            for offset in offsets {
                let _ = write!(text, " {offset:x}");
            }
            text.push('\n');
        }
        text
    }

    /// What [`Answers::text`] wrote, or nothing if any line is not that.
    pub fn parse<'a>(lines: impl Iterator<Item = &'a str>) -> Option<Self> {
        let mut answers = Self::default();
        for line in lines {
            let mut words = line.split(' ');
            let kind = words.next()?;
            let kind = Kind::ALL.iter().find(|(_, name)| *name == kind)?.0;
            let key = words.next().filter(|key| !key.is_empty())?.to_owned();
            let offsets = words.map(|word| u32::from_str_radix(word, 16).ok()).collect::<Option<Vec<_>>>()?;
            if answers.0.insert((kind, key), offsets).is_some() {
                return None;
            }
        }
        Some(answers)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn answers_survive_being_written_and_nothing_else_is_read() {
        let mut answers = Answers::default();
        answers.insert(Kind::Calls, "1a2b".into(), vec![0x10, 0x2000]);
        answers.insert(Kind::Pattern, "48??8d".into(), Vec::new());
        answers.insert(Kind::Data, "@1000:0c".into(), vec![7]);
        let text = answers.text();
        assert_eq!(text.lines().count(), 3);
        assert_eq!(Answers::parse(text.lines()), Some(answers));
        assert_eq!(Answers::parse("".lines()), Some(Answers::default()));
        for bad in ["calls", "calls ", "other 1 2", "calls 1 xyz", "calls 1  2", "calls 1 2\ncalls 1 3", "calls 1 1ffffffff"] {
            assert_eq!(Answers::parse(bad.lines()), None, "{bad}");
        }
    }
}
