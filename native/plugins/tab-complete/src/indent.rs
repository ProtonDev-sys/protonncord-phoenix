//! What Tab, Shift+Tab and Enter do in a code block, as an editor does
//! them: indent to the next stop or indent the lines selected, take a level
//! off, and start a new line as deep as the one before, a level deeper
//! after a line that opens one, with the closing line put back a level.

use crate::{
    blocks::{Block, Language},
    text::{Change, columns, indent_of, line_end, line_start, word_end},
};

/// What the plugin was set to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Style {
    /// Spaces a level is.
    pub width: usize,
    /// Whether Enter after a Luau line that opens a block writes its `end`.
    pub close_luau: bool,
}

impl Style {
    fn level(self) -> String {
        " ".repeat(self.width)
    }
}

/// The lines `start..end` touches inside the block: from the start of the
/// first to the end of the last. A selection ending at the start of a
/// line does not take that line.
fn lines(text: &str, block: &Block, start: usize, end: usize) -> (usize, usize) {
    let first = line_start(text, start).max(block.start);
    let last = if end > start && end > first && text[..end].ends_with('\n') { end - 1 } else { end };
    (first, line_end(text, last.max(first)).min(block.end.max(first)))
}

/// Tab: spaces to the next stop at the caret, or over a selection within
/// a line; a level more on every line of a selection across lines.
pub fn tab(text: &str, block: &Block, start: usize, end: usize, style: Style) -> Change {
    if text[start..end].contains('\n') {
        let (first, last) = lines(text, block, start, end);
        let level = style.level();
        let mut out = String::new();
        for (at, line) in text[first..last].split('\n').enumerate() {
            if at > 0 {
                out.push('\n');
            }
            if !line.trim().is_empty() {
                out.push_str(&level);
            }
            out.push_str(line);
        }
        let caret = first + out.len();
        return Change { start: first, end: last, text: out, caret };
    }
    let before = &text[line_start(text, start)..start];
    let column = columns(before, style.width);
    let spaces = style.width - column % style.width;
    Change { start, end, text: " ".repeat(spaces), caret: start + spaces }
}

/// Shift+Tab: a level less on the caret's line or every line selected;
/// nothing when they have none.
pub fn untab(text: &str, block: &Block, start: usize, end: usize, style: Style) -> Option<Change> {
    let (first, last) = lines(text, block, start, end);
    let mut out = String::new();
    let mut taken_before_caret = 0;
    let mut at = first;
    for (index, line) in text[first..last].split('\n').enumerate() {
        if index > 0 {
            out.push('\n');
        }
        let indent = indent_of(line);
        let taken = if indent.starts_with('\t') {
            1
        } else {
            indent.bytes().take(style.width).take_while(|byte| *byte == b' ').count()
        };
        if at <= start {
            taken_before_caret += taken.min(start.saturating_sub(at));
        }
        out.push_str(&line[taken..]);
        at += line.len() + 1;
    }
    if out.len() == last - first {
        return None;
    }
    let caret = if start == end { start - taken_before_caret } else { first + out.len() };
    Some(Change { start: first, end: last, text: out, caret })
}

/// The first word of a line, or its first character when that is not a
/// word's.
fn first_token(line: &str) -> &str {
    let line = line.trim_start();
    match line.chars().next() {
        Some(c) if crate::text::is_word(c) => &line[..word_end(line, 0)],
        Some(c) => &line[..c.len_utf8()],
        None => "",
    }
}

/// Whether a line starting with `token` closes a level, or carries on the
/// one it is in at the level before (`else`).
fn closes(language: Language, token: &str) -> bool {
    match language {
        Language::Luau => matches!(token, "end" | "else" | "elseif" | "until" | "}" | ")" | "]"),
        Language::Python => matches!(token, "else" | "elif" | "except" | "finally" | ")" | "]" | "}"),
        _ => matches!(token, "}" | ")" | "]"),
    }
}

/// The last line before `at` with something on it, within the block.
fn previous_line<'a>(text: &'a str, block: &Block, at: usize) -> Option<&'a str> {
    let mut end = line_start(text, at);
    while end > block.start {
        let start = line_start(text, end - 1);
        let line = &text[start..end - 1];
        if !line.trim().is_empty() {
            return Some(line);
        }
        end = start;
    }
    None
}

/// Luau's blocks left open in `code`: `function`, `do`, `then` and
/// `repeat` open one (`elseif ... then` carries one on), `end` and `until`
/// close one. Strings and comments are skipped, near enough.
pub fn open_luau_blocks(code: &str) -> i32 {
    let mut depth = 0;
    for line in code.lines() {
        let mut word = String::new();
        let mut quote: Option<char> = None;
        let mut chars = line.chars().peekable();
        let mut words = Vec::new();
        while let Some(c) = chars.next() {
            if let Some(open) = quote {
                if c == '\\' {
                    chars.next();
                } else if c == open {
                    quote = None;
                }
                continue;
            }
            if c == '-' && chars.peek() == Some(&'-') {
                break;
            }
            if matches!(c, '"' | '\'' | '`') {
                quote = Some(c);
            }
            if crate::text::is_word(c) {
                word.push(c);
            } else if !word.is_empty() {
                words.push(std::mem::take(&mut word));
            }
        }
        if !word.is_empty() {
            words.push(word);
        }
        for word in words {
            match word.as_str() {
                "function" | "do" | "then" | "repeat" => depth += 1,
                "elseif" | "end" | "until" => depth -= 1,
                _ => {}
            }
        }
    }
    depth
}

/// Enter: a new line as deep as the caret's, a level deeper after a line
/// that opens one, with a line that closes one put back a level first.
/// Between brackets the closing one goes on a line of its own; a Luau
/// block left open gets its `end`.
pub fn enter(text: &str, block: &Block, start: usize, end: usize, style: Style) -> Change {
    let language = block.language;
    let line = line_start(text, start);
    let before = &text[line..start];
    let after = &text[end..line_end(text, end)];
    let mut indent = indent_of(before).to_owned();
    let mut written = before.to_owned();
    // A line that closes a level, still as deep as the one before it, goes
    // back a level.
    let token = first_token(before);
    if closes(language, token)
        && indent.len() >= style.width
        && let Some(previous) = previous_line(text, block, line)
        && columns(indent_of(previous), style.width) == columns(&indent, style.width)
        && !language.opens(previous)
    {
        indent = indent[..indent.len() - style.width.min(indent.len())].to_owned();
        written = format!("{indent}{}", before.trim_start());
    }
    let opens = language.opens(&written);
    let mut inner = indent.clone();
    if opens {
        inner.push_str(&style.level());
    } else if language == Language::Python
        && matches!(first_token(&written), "return" | "pass" | "break" | "continue" | "raise")
        && inner.len() >= style.width
    {
        inner.truncate(inner.len() - style.width);
    }
    let mut out = format!("{written}\n{inner}");
    let caret = line + out.len();
    let last_open = written.trim_end().chars().last();
    let closer = last_open.and_then(Language::closer);
    if opens && closer.is_some() && after.trim_start().starts_with(closer.unwrap_or(' ')) {
        out.push('\n');
        out.push_str(&indent);
        return Change { start: line, end: end + (after.len() - after.trim_start().len()), text: out, caret };
    }
    if opens && language == Language::Luau && style.close_luau && closer.is_none() {
        let mut code = text[block.start..block.end].to_owned();
        // Count with the line as it is going to be.
        code.replace_range(line - block.start..start - block.start, &written);
        if open_luau_blocks(&code) > 0 {
            out.push('\n');
            out.push_str(&indent);
            out.push_str("end");
        }
    }
    Change { start: line, end, text: out, caret }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::blocks::at;

    const FOUR: Style = Style { width: 4, close_luau: true };

    /// Runs `key` on `text`, whose caret is `|` (and selection `[..]`),
    /// and gives the text after it with its caret.
    fn run(text: &str, key: impl Fn(&str, &Block, usize, usize) -> Option<Change>) -> String {
        let (start, end, text) = if let Some(open) = text.find('[') {
            let close = text.find(']').unwrap();
            (open, close - 1, text.replacen('[', "", 1).replacen(']', "", 1))
        } else {
            let caret = text.find('|').unwrap();
            (caret, caret, text.replacen('|', "", 1))
        };
        let block = at(&text, end).expect("in a block");
        let Some(change) = key(&text, &block, start, end) else { return "unchanged".into() };
        let mut after = change.apply(&text);
        after.insert(change.caret, '|');
        after
    }

    fn tab_(text: &str) -> String {
        run(text, |text, block, start, end| Some(tab(text, block, start, end, FOUR)))
    }
    fn untab_(text: &str) -> String {
        run(text, |text, block, start, end| untab(text, block, start, end, FOUR))
    }
    fn enter_(text: &str) -> String {
        run(text, |text, block, start, end| Some(enter(text, block, start, end, FOUR)))
    }

    #[test]
    fn tab_goes_to_the_next_stop() {
        assert_eq!(tab_("```lua\n|x"), "```lua\n    |x");
        assert_eq!(tab_("```lua\nab|"), "```lua\nab  |");
        assert_eq!(tab_("```lua\n    |"), "```lua\n        |");
        assert_eq!(tab_("```lua\na[bc]d"), "```lua\na   |d");
    }

    #[test]
    fn tab_and_shift_tab_move_lines() {
        assert_eq!(tab_("```lua\n[a\n\nb]\n"), "```lua\n    a\n\n    b|\n");
        assert_eq!(untab_("```lua\n[    a\n      b]"), "```lua\na\n  b|");
        assert_eq!(untab_("```lua\n      x|y"), "```lua\n  x|y");
        assert_eq!(untab_("```lua\n  |  x"), "```lua\n|x");
        assert_eq!(untab_("```lua\nx|"), "unchanged");
        // A selection starting on the fence's line moves only code.
        assert_eq!(tab_("[```lua\na\nb]"), "```lua\n    a\n    b|");
    }

    #[test]
    fn enter_keeps_the_depth_and_opens_levels() {
        assert_eq!(enter_("```lua\n    x = 1|"), "```lua\n    x = 1\n    |");
        assert_eq!(enter_("```lua\nif x then|"), "```lua\nif x then\n    |\nend");
        assert_eq!(enter_("```lua\nfor i = 1, 3 do|\nend"), "```lua\nfor i = 1, 3 do\n    |\nend");
        assert_eq!(enter_("```lua\nlocal t = {|}"), "```lua\nlocal t = {\n    |\n}");
        assert_eq!(
            enter_("```lua\nx.Touched:Connect(function(hit)|)"),
            "```lua\nx.Touched:Connect(function(hit)\n    |\nend)"
        );
        assert_eq!(enter_("```cpp\nint main() {|"), "```cpp\nint main() {\n    |");
        assert_eq!(enter_("```cpp\nint main() {|}"), "```cpp\nint main() {\n    |\n}");
        assert_eq!(enter_("```py\ndef f():|"), "```py\ndef f():\n    |");
        assert_eq!(enter_("```py\ndef f():\n    return 1|"), "```py\ndef f():\n    return 1\n|");
        // Text after the caret moves down.
        assert_eq!(enter_("```lua\n  ab|cd"), "```lua\n  ab\n  |cd");
    }

    #[test]
    fn closing_lines_go_back_a_level() {
        assert_eq!(enter_("```lua\nif x then\n    y()\n    end|"), "```lua\nif x then\n    y()\nend\n|");
        assert_eq!(enter_("```lua\nif x then\n    y()\n    else|\nend"), "```lua\nif x then\n    y()\nelse\n    |\nend");
        assert_eq!(enter_("```cpp\nif (x) {\n    y();\n    }|"), "```cpp\nif (x) {\n    y();\n}\n|");
        // Already put back by hand: left alone.
        assert_eq!(enter_("```lua\nif x then\n    y()\nend|"), "```lua\nif x then\n    y()\nend\n|");
    }

    #[test]
    fn luau_blocks_are_counted() {
        assert_eq!(open_luau_blocks("if x then\n  y()\nend"), 0);
        assert_eq!(open_luau_blocks("if x then\nelseif y then\nelse\n"), 1);
        assert_eq!(open_luau_blocks("local s = \"end\" -- end\nwhile true do"), 1);
        assert_eq!(open_luau_blocks("repeat\nuntil x"), 0);
        // An `end` already there is not written again.
        assert_eq!(enter_("```lua\nif x then|\n    y()\nend"), "```lua\nif x then\n    |\n    y()\nend");
    }
}
