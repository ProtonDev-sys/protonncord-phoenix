//! Discord's fenced code blocks in the message box's text: which one the
//! caret is in, what language it names, and where its code is.
//!
//! Discord pairs fences in order: the first ```` ``` ```` opens a block,
//! the next one closes it, and a block left open runs to the end of the
//! text while it is being typed. The language is the word right after the
//! opening fence, ended by a new line; the code starts on the line after.

/// A language the plugin knows: what its completions and its language
/// server are.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Language {
    Luau,
    C,
    Cpp,
    Python,
    JavaScript,
    TypeScript,
    Rust,
    /// A block that names no language, or one the plugin does not know:
    /// words from the block only.
    Other,
}

impl Language {
    pub const ALL: [Self; 8] =
        [Self::Luau, Self::C, Self::Cpp, Self::Python, Self::JavaScript, Self::TypeScript, Self::Rust, Self::Other];

    pub fn name(self) -> &'static str {
        match self {
            Self::Luau => "Luau",
            Self::C => "C",
            Self::Cpp => "C++",
            Self::Python => "Python",
            Self::JavaScript => "JavaScript",
            Self::TypeScript => "TypeScript",
            Self::Rust => "Rust",
            Self::Other => "Other blocks",
        }
    }

    /// The words after a fence that name it, at first.
    pub fn default_words(self) -> &'static str {
        match self {
            Self::Luau => "lua luau rbx roblox rbxlua",
            Self::C => "c h",
            Self::Cpp => "cpp c++ cc cxx hpp hh hxx",
            Self::Python => "py python python3 py3",
            Self::JavaScript => "js javascript jsx mjs cjs node",
            Self::TypeScript => "ts typescript tsx mts",
            Self::Rust => "rs rust",
            Self::Other => "",
        }
    }

    /// The language a fence's word names, as Discord's highlighter reads
    /// it (case does not matter).
    pub fn named(word: &str) -> Self {
        match word.to_ascii_lowercase().as_str() {
            "lua" | "luau" | "rbx" | "roblox" | "rbxlua" => Self::Luau,
            "c" | "h" => Self::C,
            "cpp" | "c++" | "cc" | "cxx" | "hpp" | "hh" | "hxx" | "cplusplus" => Self::Cpp,
            "py" | "python" | "python3" | "py3" => Self::Python,
            "js" | "javascript" | "jsx" | "mjs" | "cjs" | "node" => Self::JavaScript,
            "ts" | "typescript" | "tsx" | "mts" => Self::TypeScript,
            "rs" | "rust" => Self::Rust,
            _ => Self::Other,
        }
    }

    /// The extension of the scratch file a language server is shown.
    pub fn extension(self) -> &'static str {
        match self {
            Self::Luau => "luau",
            Self::C => "c",
            Self::Cpp => "cpp",
            Self::Python => "py",
            Self::JavaScript => "js",
            Self::TypeScript => "ts",
            Self::Rust => "rs",
            Self::Other => "txt",
        }
    }

    /// The language ID the Language Server Protocol uses.
    pub fn lsp_id(self) -> &'static str {
        match self {
            Self::Luau => "luau",
            Self::C => "c",
            Self::Cpp => "cpp",
            Self::Python => "python",
            Self::JavaScript => "javascript",
            Self::TypeScript => "typescript",
            Self::Rust => "rust",
            Self::Other => "plaintext",
        }
    }

    /// Whether a new line after `line` (the text before the caret on its
    /// line) goes one level deeper.
    pub fn opens(self, line: &str) -> bool {
        let trimmed = strip_comment(self, line).trim_end();
        if trimmed.ends_with(['{', '(', '[']) {
            return true;
        }
        match self {
            Self::Luau => {
                let last = trimmed.rsplit(|c: char| !(c.is_alphanumeric() || c == '_')).next().unwrap_or("");
                matches!(last, "then" | "do" | "repeat" | "else")
                    || (trimmed.ends_with(')') && opens_function(trimmed))
                    || (last == "function")
            }
            Self::Python => trimmed.ends_with(':'),
            _ => false,
        }
    }

    /// The text that closes a block the line opened, when the caret sits
    /// right before it: `}` after `{`, and so on.
    pub fn closer(open: char) -> Option<char> {
        match open {
            '{' => Some('}'),
            '(' => Some(')'),
            '[' => Some(']'),
            _ => None,
        }
    }

    /// What a line comment starts with.
    fn comment(self) -> Option<&'static str> {
        match self {
            Self::Luau => Some("--"),
            Self::Python => Some("#"),
            Self::C | Self::Cpp | Self::JavaScript | Self::TypeScript | Self::Rust => Some("//"),
            Self::Other => None,
        }
    }
}

/// Whether a Luau line ending in `)` starts a function: `function f(a)`,
/// `local function f()`, `x = function()`. A call such as `print(x)` does
/// not.
fn opens_function(line: &str) -> bool {
    let Some(open) = matching_open(line) else { return false };
    let head = line[..open].trim_end();
    let head = head.trim_end_matches(|c: char| c.is_alphanumeric() || c == '_' || c == '.' || c == ':');
    head.trim_end().ends_with("function") || line[..open].trim_end().ends_with("function")
}

/// Where the `(` that the line's last `)` closes is.
fn matching_open(line: &str) -> Option<usize> {
    let mut depth = 0i32;
    for (at, c) in line.char_indices().rev() {
        match c {
            ')' => depth += 1,
            '(' => {
                depth -= 1;
                if depth == 0 {
                    return Some(at);
                }
            }
            _ => {}
        }
    }
    None
}

/// The line without a trailing comment. Comment markers inside strings are
/// rare enough in a chat message to be taken as comments.
fn strip_comment(language: Language, line: &str) -> &str {
    match language.comment().and_then(|marker| line.find(marker)) {
        Some(at) => &line[..at],
        None => line,
    }
}

/// A code block of the text, in byte offsets.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Block {
    pub language: Language,
    /// The word after the fence, as written.
    pub word: String,
    /// Where the code starts: after the fence's line.
    pub start: usize,
    /// Where the code ends: the closing fence, or the end of the text.
    pub end: usize,
    /// Whether a fence closes it.
    pub closed: bool,
}

impl Block {
    /// The block's code.
    #[cfg(test)]
    pub fn code<'a>(&self, text: &'a str) -> &'a str {
        &text[self.start..self.end]
    }
}

/// Every code block in `text`, in order.
pub fn blocks(text: &str) -> Vec<Block> {
    let fences: Vec<usize> = fence_positions(text);
    let mut out = Vec::new();
    let mut pairs = fences.chunks(2);
    for pair in pairs.by_ref() {
        let open = pair[0] + 3;
        let close = pair.get(1).copied();
        let end = close.unwrap_or(text.len());
        // The language word runs to the end of the fence's line; without a
        // new line before the block ends there is no code region yet (the
        // user is typing the language), or the block is all on one line.
        let rest = &text[open..end];
        let (word, start) = match rest.find('\n') {
            Some(newline) => {
                let word = rest[..newline].trim();
                if word.contains(char::is_whitespace) {
                    // Not a language: the code starts right after the fence.
                    (String::new(), open)
                } else {
                    (word.to_owned(), open + newline + 1)
                }
            }
            None if close.is_some() => (String::new(), open),
            None => continue,
        };
        out.push(Block { language: Language::named(&word), word, start, end, closed: close.is_some() });
    }
    out
}

/// Where each run of three backticks starts. A longer run counts as one
/// fence at its start, as Discord reads ```` ```` ````.
fn fence_positions(text: &str) -> Vec<usize> {
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let mut at = 0;
    while at + 3 <= bytes.len() {
        if &bytes[at..at + 3] == b"```" {
            out.push(at);
            at += 3;
        } else {
            at += 1;
        }
    }
    out
}

/// The block whose code the byte offset `at` is in: from its first
/// character up to and including its end.
pub fn at(text: &str, at: usize) -> Option<Block> {
    blocks(text).into_iter().find(|block| block.start <= at && at <= block.end && block.start < block.end.max(block.start + 1))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_open_block_runs_to_the_end() {
        let text = "look:\n```lua\nlocal x = 1\n";
        let block = at(text, text.len()).unwrap();
        assert_eq!(block.language, Language::Luau);
        assert_eq!(block.code(text), "local x = 1\n");
        assert!(!block.closed);
    }

    #[test]
    fn the_caret_on_the_fence_line_is_not_in_code() {
        let text = "```lu";
        assert_eq!(at(text, text.len()), None);
        let text = "```lua\n";
        assert_eq!(at(text, 4), None);
        assert!(at(text, text.len()).is_some());
    }

    #[test]
    fn closed_blocks_and_text_after_them() {
        let text = "```cpp\nint x;\n```\nafter";
        let block = at(text, 9).unwrap();
        assert_eq!(block.language, Language::Cpp);
        assert!(block.closed);
        assert_eq!(block.code(text), "int x;\n");
        assert_eq!(at(text, text.len()), None);
        // A second block after the first.
        let text = "```py\na\n```\n```ts\nb";
        assert_eq!(at(text, text.len()).unwrap().language, Language::TypeScript);
    }

    #[test]
    fn a_block_without_a_language() {
        let text = "```\nfoo bar";
        let block = at(text, text.len()).unwrap();
        assert_eq!(block.language, Language::Other);
        assert_eq!(block.code(text), "foo bar");
        let text = "```one line```";
        assert_eq!(at(text, 5).unwrap().code(text), "one line");
    }

    #[test]
    fn lines_that_open_a_level() {
        assert!(Language::Luau.opens("if x then"));
        assert!(Language::Luau.opens("for i = 1, 10 do"));
        assert!(Language::Luau.opens("local function f(a, b)"));
        assert!(Language::Luau.opens("x.Touched:Connect(function(hit)"));
        assert!(Language::Luau.opens("local t = {"));
        assert!(Language::Luau.opens("while true do -- forever"));
        assert!(!Language::Luau.opens("print(x)"));
        assert!(!Language::Luau.opens("local thenable = 1"));
        assert!(Language::Cpp.opens("int main() {"));
        assert!(!Language::Cpp.opens("int x; // {"));
        assert!(Language::Python.opens("def f(x):"));
        assert!(!Language::Python.opens("x = 1"));
    }

    #[test]
    fn languages_by_name() {
        assert_eq!(Language::named("LUA"), Language::Luau);
        assert_eq!(Language::named("c++"), Language::Cpp);
        assert_eq!(Language::named("h"), Language::C);
        assert_eq!(Language::named("diff"), Language::Other);
    }
}
