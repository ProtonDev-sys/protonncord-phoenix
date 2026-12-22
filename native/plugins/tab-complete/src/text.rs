//! The message box's text as the plugin works on it: Rust strings with
//! byte offsets, turned to and from the UTF-16 offsets the host counts in.

/// What the field holds, as the host says.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Field {
    pub version: u64,
    pub text: String,
    /// The selection, in bytes: equal when it is only the caret.
    pub start: usize,
    pub end: usize,
    /// Where the field is in Phoenix's window, in logical pixels.
    pub place: Option<(f32, f32, f32, f32)>,
}

impl Field {
    /// The field from the host's state, or `None` when no field has the
    /// keyboard.
    pub fn parse(json: &str) -> Option<Self> {
        let value: serde_json::Value = serde_json::from_str(json).ok()?;
        if value["focused"] != true {
            return None;
        }
        let text = value["text"].as_str()?.to_owned();
        let start = byte_offset(&text, value["start"].as_u64()? as usize);
        let end = byte_offset(&text, value["end"].as_u64()? as usize).max(start);
        let place = value["box"].as_object().and_then(|place| {
            let number = |key: &str| place.get(key).and_then(serde_json::Value::as_f64).map(|value| value as f32);
            Some((number("x")?, number("y")?, number("width")?, number("height")?))
        });
        Some(Self { version: value["version"].as_u64()?, text, start, end, place })
    }

    pub fn collapsed(&self) -> bool {
        self.start == self.end
    }
}

/// The byte offset of a UTF-16 offset, rounded down to a character.
pub fn byte_offset(text: &str, units: usize) -> usize {
    let mut counted = 0;
    for (at, c) in text.char_indices() {
        if counted >= units {
            return at;
        }
        counted += c.len_utf16();
    }
    text.len()
}

/// The UTF-16 offset of a byte offset.
pub fn units(text: &str, bytes: usize) -> usize {
    text[..bytes.min(text.len())].encode_utf16().count()
}

/// Where the line holding `at` starts.
pub fn line_start(text: &str, at: usize) -> usize {
    text[..at].rfind('\n').map_or(0, |newline| newline + 1)
}

/// Where the line holding `at` ends, before its new line.
pub fn line_end(text: &str, at: usize) -> usize {
    text[at..].find('\n').map_or(text.len(), |newline| at + newline)
}

/// The spaces and tabs a line starts with.
pub fn indent_of(line: &str) -> &str {
    &line[..line.len() - line.trim_start_matches([' ', '\t']).len()]
}

/// How wide some indentation is, a tab counting as `width` spaces.
pub fn columns(indent: &str, width: usize) -> usize {
    indent.chars().map(|c| if c == '\t' { width } else { 1 }).sum()
}

pub fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// Where the word that ends at `at` starts.
pub fn word_start(text: &str, at: usize) -> usize {
    text[..at].char_indices().rev().take_while(|(_, c)| is_word(*c)).last().map_or(at, |(start, _)| start)
}

/// Where the word that starts at `at` ends.
pub fn word_end(text: &str, at: usize) -> usize {
    text[at..].char_indices().find(|(_, c)| !is_word(*c)).map_or(text.len(), |(end, _)| at + end)
}

/// An edit of the text, in bytes: `start..end` becomes `text`, and the
/// caret goes to `caret` in the text after it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Change {
    pub start: usize,
    pub end: usize,
    pub text: String,
    pub caret: usize,
}

impl Change {
    /// The text after the change.
    pub fn apply(&self, text: &str) -> String {
        format!("{}{}{}", &text[..self.start], self.text, &text[self.end..])
    }

    /// The change as the host takes it, in UTF-16 offsets.
    pub fn units(&self, before: &str) -> (usize, usize, usize) {
        let after = self.apply(before);
        (units(before, self.start), units(before, self.end), units(&after, self.caret))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offsets_go_both_ways() {
        let text = "a😀é\nb";
        assert_eq!(byte_offset(text, 0), 0);
        assert_eq!(byte_offset(text, 1), 1);
        assert_eq!(byte_offset(text, 3), 5);
        assert_eq!(byte_offset(text, 4), 7);
        assert_eq!(byte_offset(text, 99), text.len());
        assert_eq!(units(text, 5), 3);
        assert_eq!(units(text, text.len()), 6);
    }

    #[test]
    fn the_state_is_read() {
        let field = Field::parse(r#"{"version":3,"focused":true,"text":"😀ab","start":3,"end":4,"box":{"x":1,"y":2,"width":3,"height":4}}"#)
            .unwrap();
        assert_eq!((field.start, field.end), (5, 6));
        assert_eq!(field.place, Some((1.0, 2.0, 3.0, 4.0)));
        assert_eq!(Field::parse(r#"{"version":3,"focused":false}"#), None);
    }

    #[test]
    fn lines_and_words() {
        let text = "ab\n  cd.ef\n";
        assert_eq!(line_start(text, 7), 3);
        assert_eq!(line_end(text, 7), 10);
        assert_eq!(indent_of("  \tx"), "  \t");
        assert_eq!(columns("  \t", 4), 6);
        assert_eq!(word_start(text, 10), 8);
        assert_eq!(word_start(text, 8), 8);
        assert_eq!(word_end(text, 5), 7);
        let change = Change { start: 8, end: 10, text: "😀".into(), caret: 12 };
        assert_eq!(change.apply(text), "ab\n  cd.😀\n");
        assert_eq!(change.units(text), (8, 10, 10));
    }
}
