//! Text as the host's own dialogs show it: a plugin's words with the
//! markers of their markdown taken out, measured character by character in
//! the fonts they are drawn in, and broken into lines.

use super::{
    Font,
    measure::{self, TextStyle},
};
use std::ops::Range;

/// How a run of text is marked.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Mark {
    pub(crate) bold: bool,
    pub(crate) italic: bool,
    pub(crate) struck: bool,
    pub(crate) code: bool,
}

impl Mark {
    /// How text marked so is drawn.
    pub(super) fn style(self) -> TextStyle {
        if self.code {
            TextStyle { font: Font::Code, size: 13.0, weight: 400, italic: false }
        } else {
            TextStyle { font: Font::Text, size: 14.0, weight: if self.bold { 700 } else { 400 }, italic: self.italic }
        }
    }
}

/// `text` in runs, each with how its markdown marks it. Only paired
/// markers count, and are taken out; everything else is text.
pub(crate) fn runs(text: &str) -> Vec<(Mark, &str)> {
    let mut runs = Vec::new();
    read(text, Mark::default(), &mut runs);
    runs
}

/// [`runs`] of a text that is marked `mark` as a whole. A marker's inside
/// has none of the same, so this goes no deeper than there are markers.
fn read<'a>(mut text: &'a str, mark: Mark, runs: &mut Vec<(Mark, &'a str)>) {
    let add = |runs: &mut Vec<(Mark, &'a str)>, mark: Mark, run: &'a str| {
        if !run.is_empty() {
            runs.push((mark, run));
        }
    };
    while let Some(at) = text.find(['`', '*', '_', '~']) {
        let (before, rest) = text.split_at(at);
        add(runs, mark, before);
        let marker = rest.as_bytes()[0];
        let count = rest.bytes().take_while(|&byte| byte == marker).count();
        let (delimiter, after) = rest.split_at(count);
        let marked = match delimiter {
            "*" | "_" => Some(Mark { italic: true, ..mark }),
            "**" | "__" => Some(Mark { bold: true, ..mark }),
            "***" | "___" => Some(Mark { bold: true, italic: true, ..mark }),
            "~~" => Some(Mark { struck: true, ..mark }),
            _ if marker == b'`' => Some(Mark { code: true, ..mark }),
            _ => None,
        };
        text = match marked.zip(after.split_once(delimiter)) {
            Some((marked, (inner, tail))) => {
                if marked.code {
                    add(runs, marked, if count >= 3 { fenced(inner) } else { inner });
                } else {
                    read(inner, marked, runs);
                }
                tail
            }
            None => {
                add(runs, mark, delimiter);
                after
            }
        };
    }
    add(runs, mark, text);
}

/// What is in a block of code: not the language named on its first line,
/// nor the line breaks around it.
fn fenced(inner: &str) -> &str {
    let code = match inner.split_once('\n') {
        Some((language, code)) if !language.trim_end().contains(char::is_whitespace) => code,
        _ => inner,
    };
    code.strip_suffix('\n').unwrap_or(code)
}

/// A character as it is shown: one that would change how the text around it
/// is laid out is not.
fn shown(character: char) -> char {
    match character {
        '\n' | '\t' => character,
        '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' => '\u{fffd}',
        character if character.is_control() => '\u{fffd}',
        character => character,
    }
}

/// A text to read: its characters, how each is marked and how wide each is.
pub(super) struct Text {
    pub(super) chars: Vec<char>,
    marks: Vec<Mark>,
    wide: Vec<f32>,
}

impl Text {
    pub(super) fn new(text: &str, markdown: bool) -> Self {
        let text = text.trim_end();
        let runs = if markdown { runs(text) } else { vec![(Mark::default(), text)] };
        let (mut chars, mut marks) = (Vec::new(), Vec::new());
        for (mark, run) in runs {
            chars.extend(run.chars().filter(|&character| character != '\r').map(shown));
            marks.resize(chars.len(), mark);
        }
        let wide = widths(&chars, &marks);
        Self { chars, marks, wide }
    }

    /// The characters of each line, broken to be at most `width` wide.
    pub(super) fn lines(&self, width: f32) -> Vec<Range<usize>> {
        broken(&self.chars, &self.wide, width)
    }

    pub(super) fn width(&self, range: Range<usize>) -> f32 {
        self.wide[range].iter().sum()
    }

    pub(super) fn string(&self, range: Range<usize>) -> String {
        self.chars[range].iter().collect()
    }

    /// The parts of a line that are drawn in one go, each with its mark.
    pub(super) fn parts(&self, line: Range<usize>) -> Vec<(Range<usize>, Mark)> {
        parts(&self.chars, &self.marks, line)
    }

    /// The place between two characters of `line` nearest to `x`, from
    /// where the line starts.
    pub(super) fn nearest(&self, line: Range<usize>, x: f32) -> usize {
        let mut edge = 0.0;
        for at in line.clone() {
            if x < edge + self.wide[at] / 2.0 {
                return at;
            }
            edge += self.wide[at];
        }
        line.end
    }
}

fn parts(chars: &[char], marks: &[Mark], range: Range<usize>) -> Vec<(Range<usize>, Mark)> {
    // Tabs and line breaks stand apart: neither is drawn.
    let apart = |at: usize| matches!(chars[at], '\t' | '\n');
    let mut parts: Vec<(Range<usize>, Mark)> = Vec::new();
    for at in range {
        match parts.last_mut() {
            Some((part, mark)) if part.end == at && *mark == marks[at] && !apart(at) && !apart(at - 1) => part.end = at + 1,
            _ => parts.push((at..at + 1, marks[at])),
        }
    }
    parts
}

/// How wide each character is, drawn as it is marked.
fn widths(chars: &[char], marks: &[Mark]) -> Vec<f32> {
    let mut wide = Vec::with_capacity(chars.len());
    for (part, mark) in parts(chars, marks, 0..chars.len()) {
        match chars[part.start] {
            '\n' => wide.push(0.0),
            '\t' => wide.push(measure::drawn("    ", mark.style())[4]),
            _ => {
                let text: String = chars[part].iter().collect();
                wide.extend(measure::drawn(&text, mark.style()).windows(2).map(|edges| edges[1] - edges[0]));
            }
        }
    }
    wide
}

/// Whether a line may be broken on either side of `character`, as between
/// the characters of Chinese and Japanese, which has no spaces.
fn stands_alone(character: char) -> bool {
    matches!(u32::from(character), 0x2e80..=0x9fff | 0xf900..=0xfaff | 0xff00..=0xff60 | 0x20000..=0x3ffff)
}

/// `chars`, each as wide as `wide` says, on lines of at most `width`: broken
/// at line breaks and between words, and inside a word only where it is
/// wider than a line by itself. The spaces a line is broken at stay at its
/// end, past `width` if need be.
fn broken(chars: &[char], wide: &[f32], width: f32) -> Vec<Range<usize>> {
    let mut lines = Vec::new();
    let mut start = 0;
    while start < chars.len() {
        let (mut at, mut across) = (start, 0.0);
        // Where the line may be broken, once there is a word on it.
        let (mut words, mut between) = (false, None);
        while at < chars.len() && chars[at] != '\n' {
            let space = chars[at].is_whitespace() && chars[at] != '\u{a0}';
            let alone = stands_alone(chars[at]);
            if alone && words {
                between = Some(at);
            }
            across += wide[at];
            if !space && across > width && at > start {
                break;
            }
            words |= !space;
            at += 1;
            if (space || alone) && words {
                between = Some(at);
            }
        }
        if at == chars.len() || chars[at] == '\n' {
            lines.push(start..at);
            start = at + 1;
        } else {
            let end = between.unwrap_or(at);
            lines.push(start..end);
            start = end;
        }
    }
    lines
}

/// A heading or a note, drawn in `style`, on lines of at most `width`.
pub(super) fn lines_of(text: &str, style: TextStyle, width: f32) -> Vec<String> {
    let chars: Vec<char> = text.trim().chars().map(shown).collect();
    let drawn: String = chars.iter().collect();
    let wide: Vec<f32> = measure::drawn(&drawn, style).windows(2).map(|edges| edges[1] - edges[0]).collect();
    let line = |range: Range<usize>| chars[range].iter().collect::<String>().trim().to_owned();
    broken(&chars, &wide, width).into_iter().map(line).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `text` broken where every character is one wide.
    fn even(text: &str, width: f32) -> Vec<String> {
        let chars: Vec<char> = text.chars().collect();
        let lines = broken(&chars, &vec![1.0; chars.len()], width);
        lines.into_iter().map(|line| chars[line].iter().collect()).collect()
    }

    #[test]
    fn a_line_breaks_between_words() {
        assert_eq!(even("one two three", 7.0), ["one two ", "three"]);
        assert_eq!(even("abcdefghij k", 4.0), ["abcd", "efgh", "ij k"]);
        // Spaces hang over the end; they start no line.
        assert_eq!(even("one   two", 3.0), ["one   ", "two"]);
        // A long word after an indent is broken where the line ends.
        assert_eq!(even("  abcdef", 4.0), ["  ab", "cdef"]);
        // Every line break counts, and what is not one line stays apart.
        assert_eq!(even("a\n\nb c", 9.0), ["a", "", "b c"]);
        assert!(even("", 4.0).is_empty());
        // Text without spaces goes on between any two characters.
        assert_eq!(even("ab \u{65e5}\u{672c}\u{8a9e}", 4.0), ["ab \u{65e5}", "\u{672c}\u{8a9e}"]);
    }

    #[test]
    fn paired_markers_are_formatting_and_gone() {
        let read = |text: &'static str| -> Vec<(String, &str)> {
            let named = |mark: Mark| {
                [(mark.bold, 'b'), (mark.italic, 'i'), (mark.struck, 's'), (mark.code, 'c')]
                    .into_iter()
                    .filter_map(|(set, name)| set.then_some(name))
                    .collect()
            };
            runs(text).into_iter().map(|(mark, run)| (named(mark), run)).collect()
        };
        let marked = |runs: &[(&str, &'static str)]| -> Vec<(String, &'static str)> {
            runs.iter().map(|&(mark, run)| (mark.to_owned(), run)).collect()
        };
        assert_eq!(read("**bold** and `co*de`"), marked(&[("b", "bold"), ("", " and "), ("c", "co*de")]));
        assert_eq!(read("**a *b* c**"), marked(&[("b", "a "), ("bi", "b"), ("b", " c")]));
        assert_eq!(read("~~gone~~ ~here"), marked(&[("s", "gone"), ("", " "), ("", "~"), ("", "here")]));
        assert_eq!(runs("2 * 3 = 6").iter().map(|(_, run)| *run).collect::<String>(), "2 * 3 = 6");
        assert_eq!(read("```lua\nprint(1)\n```"), marked(&[("c", "print(1)")]));
        assert_eq!(read("```one line```"), marked(&[("c", "one line")]));
    }

    #[test]
    fn a_text_keeps_its_characters_and_measures_each() {
        let text = Text::new("a\tb **c**\r\nnext\u{202e}\n\n", true);
        assert_eq!(text.string(0..text.chars.len()), "a\tb c\nnext\u{fffd}");
        assert_eq!(text.wide.len(), text.chars.len());
        assert_eq!(text.wide[5], 0.0);
        assert!(text.wide[1] > text.wide[3] * 3.0, "a tab is four spaces wide");
        let lines = text.lines(400.0);
        assert_eq!(lines, [0..5, 6..11]);
        // The tab is a part by itself, and so is what is bold.
        let parts: Vec<Range<usize>> = text.parts(lines[0].clone()).into_iter().map(|(part, _)| part).collect();
        assert_eq!(parts, [0..1, 1..2, 2..4, 4..5]);
        // A point is at the edge nearest to it.
        assert_eq!(text.nearest(6..11, -3.0), 6);
        assert_eq!(text.nearest(6..11, text.wide[6] * 0.6), 7);
        assert_eq!(text.nearest(6..11, 900.0), 11);
    }

    #[test]
    fn a_heading_is_broken_as_wide_as_it_is_drawn() {
        let style = TextStyle { font: Font::Text, size: 20.0, weight: 700, italic: false };
        let lines = lines_of("Message everyone sees, two words or more, and then some", style, 200.0);
        assert!(lines.len() > 1);
        assert!(lines.iter().all(|line| *measure::drawn(line, style).last().unwrap() <= 200.5), "{lines:?}");
        assert_eq!(lines.join(" "), "Message everyone sees, two words or more, and then some");
    }
}
