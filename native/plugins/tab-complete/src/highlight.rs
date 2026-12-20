//! A suggestion's signature or type, coloured as a code block colours
//! code: parameter names as variables, types as types, keywords as
//! keywords, and the brackets and commas between them muted.

/// What a piece of a signature is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    Name,
    Type,
    Keyword,
    Value,
    Punctuation,
}

const KEYWORDS: [&str; 14] =
    ["function", "fn", "def", "self", "const", "unsigned", "signed", "struct", "class", "local", "async", "mut", "nil", "None"];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Token {
    Word,
    Number,
    Quoted,
    Space,
    Mark,
}

fn tokens(text: &str) -> Vec<(Token, &str)> {
    let mut out = Vec::new();
    let mut rest = text;
    while let Some(first) = rest.chars().next() {
        let (token, length) = if first.is_alphabetic() || first == '_' {
            (Token::Word, rest.find(|c: char| !(c.is_alphanumeric() || c == '_')).unwrap_or(rest.len()))
        } else if first.is_ascii_digit() {
            (Token::Number, rest.find(|c: char| !(c.is_ascii_alphanumeric() || c == '.')).unwrap_or(rest.len()))
        } else if first == '"' || first == '\'' {
            let end = rest[1..].find(first).map_or(rest.len(), |at| at + 2);
            (Token::Quoted, end)
        } else if first.is_whitespace() {
            (Token::Space, rest.find(|c: char| !c.is_whitespace()).unwrap_or(rest.len()))
        } else {
            (Token::Mark, first.len_utf8())
        };
        out.push((token, &rest[..length]));
        rest = &rest[length..];
    }
    out
}

/// `detail` in pieces, each with what it is.
pub fn highlight(detail: &str) -> Vec<(String, Role)> {
    let tokens = tokens(detail);
    // Each parameter: where it is, whether it is written `name: type`,
    // and its last word, which names it when it is not.
    let mut roles: Vec<Role> = vec![Role::Punctuation; tokens.len()];
    let mut depth = 0usize;
    let mut parameter_start = 0;
    let mut defaulted = false;
    for (at, (token, text)) in tokens.iter().enumerate() {
        roles[at] = match token {
            Token::Space | Token::Mark => Role::Punctuation,
            Token::Number | Token::Quoted => Role::Value,
            Token::Word if defaulted => Role::Value,
            Token::Word if labelled(&tokens, at) => Role::Name,
            Token::Word if KEYWORDS.contains(text) => Role::Keyword,
            Token::Word => Role::Type,
        };
        match *text {
            "(" => {
                depth += 1;
                parameter_start = at + 1;
                defaulted = false;
            }
            "," | ")" if depth == 1 => {
                name_parameter(&tokens, &mut roles, parameter_start, at);
                parameter_start = at + 1;
                defaulted = false;
                if *text == ")" {
                    depth = 0;
                }
            }
            ")" => depth = depth.saturating_sub(1),
            "=" if depth == 1 => defaulted = true,
            _ => {}
        }
    }
    // Pieces side by side with the same role are one.
    let mut out: Vec<(String, Role)> = Vec::new();
    for ((_, text), role) in tokens.iter().zip(roles) {
        match out.last_mut() {
            Some((joined, last)) if *last == role => joined.push_str(text),
            _ => out.push(((*text).to_owned(), role)),
        }
    }
    out
}

/// Whether the word at `at` is followed by a single `:`, as a name is
/// by its type, and not by `::`.
fn labelled(tokens: &[(Token, &str)], at: usize) -> bool {
    let Some(colon) = (at + 1..tokens.len()).find(|next| tokens[*next].0 != Token::Space) else { return false };
    tokens[colon].1 == ":" && tokens.get(colon + 1).is_none_or(|(_, after)| *after != ":")
}

/// A parameter written without `name: type`, such as `char *dest` or a
/// bare `a`: its last word before any default is its name.
fn name_parameter(tokens: &[(Token, &str)], roles: &mut [Role], start: usize, end: usize) {
    let within = start..end;
    if tokens[within.clone()].iter().any(|(_, text)| *text == ":") {
        return;
    }
    let before_default = tokens[within.clone()].iter().position(|(_, text)| *text == "=").map_or(end, |at| start + at);
    if let Some(last) = (start..before_default).rev().find(|at| tokens[*at].0 == Token::Word)
        && roles[last] != Role::Keyword
    {
        roles[last] = Role::Name;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn roles(detail: &str) -> Vec<(&str, Role)> {
        // Leaked for the comparison: tests only.
        highlight(detail).into_iter().map(|(text, role)| (&*Box::leak(text.into_boxed_str()), role)).collect()
    }

    #[test]
    fn signatures_are_coloured() {
        use Role::*;
        assert_eq!(roles("(a: number, b): string"), [
            ("(", Punctuation),
            ("a", Name),
            (": ", Punctuation),
            ("number", Type),
            (", ", Punctuation),
            ("b", Name),
            ("): ", Punctuation),
            ("string", Type),
        ]);
        assert_eq!(roles("(char *dest, const char *src)"), [
            ("(", Punctuation),
            ("char", Type),
            (" *", Punctuation),
            ("dest", Name),
            (", ", Punctuation),
            ("const", Keyword),
            (" ", Punctuation),
            ("char", Type),
            (" *", Punctuation),
            ("src", Name),
            (")", Punctuation),
        ]);
        assert_eq!(roles("(file, mode='r')"), [
            ("(", Punctuation),
            ("file", Name),
            (", ", Punctuation),
            ("mode", Name),
            ("=", Punctuation),
            ("'r'", Value),
            (")", Punctuation),
        ]);
        assert_eq!(roles("Player"), [("Player", Type)]);
        assert_eq!(roles("std::string")[0], ("std", Type));
        assert_eq!(roles("function(self, name: string): Instance")[0], ("function", Keyword));
    }
}
