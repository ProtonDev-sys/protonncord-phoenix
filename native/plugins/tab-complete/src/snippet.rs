//! Snippets, as the Language Server Protocol writes them: text with tab
//! stops (`$1`, `${2:default}`, `${3|one,two|}`, `$0` for where the caret
//! ends). A call is one: `print(${1:value})$0` types `print(value)` with
//! `value` selected, and Tab goes on to the next stop.

use crate::blocks::Language;

/// A snippet's text, and its stops in the order Tab visits them, as byte
/// ranges of the text. The last is where the caret ends.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Expanded {
    pub text: String,
    pub stops: Vec<(usize, usize)>,
}

/// Reads a snippet. Choices give their first option; a stop named twice
/// is visited at its first place.
pub fn expand(snippet: &str) -> Expanded {
    let mut text = String::new();
    let mut found: Vec<(u32, usize, usize)> = Vec::new();
    let chars: Vec<char> = snippet.chars().collect();
    read(&chars, &mut 0, &mut text, &mut found, false);
    found.sort_by_key(|(index, start, _)| (if *index == 0 { u32::MAX } else { *index }, *start));
    let mut stops: Vec<(usize, usize)> = Vec::new();
    let mut seen: Vec<u32> = Vec::new();
    for (index, start, end) in found {
        if !seen.contains(&index) {
            seen.push(index);
            stops.push((start, end));
        }
    }
    // Without a `$0`, the caret ends after the text.
    if !seen.contains(&0) {
        stops.push((text.len(), text.len()));
    }
    Expanded { text, stops }
}

/// Reads up to the end, or to the `}` that ends a default when `nested`.
fn read(chars: &[char], at: &mut usize, text: &mut String, found: &mut Vec<(u32, usize, usize)>, nested: bool) {
    while *at < chars.len() {
        let c = chars[*at];
        match c {
            '\\' if *at + 1 < chars.len() => {
                text.push(chars[*at + 1]);
                *at += 2;
            }
            '}' if nested => {
                *at += 1;
                return;
            }
            '$' => {
                *at += 1;
                if let Some(index) = number(chars, at) {
                    found.push((index, text.len(), text.len()));
                } else if chars.get(*at) == Some(&'{') {
                    *at += 1;
                    let Some(index) = number(chars, at) else {
                        text.push_str("${");
                        continue;
                    };
                    let start = text.len();
                    match chars.get(*at) {
                        Some(':') => {
                            *at += 1;
                            read(chars, at, text, found, true);
                        }
                        Some('|') => {
                            *at += 1;
                            // The first choice; the rest are skipped.
                            let mut first = true;
                            while *at < chars.len() && chars[*at] != '|' {
                                match chars[*at] {
                                    ',' => first = false,
                                    '\\' if *at + 1 < chars.len() => {
                                        *at += 1;
                                        if first {
                                            text.push(chars[*at]);
                                        }
                                    }
                                    other if first => text.push(other),
                                    _ => {}
                                }
                                *at += 1;
                            }
                            // Past `|}`.
                            *at = (*at + 2).min(chars.len());
                        }
                        Some('}') => *at += 1,
                        _ => {}
                    }
                    found.push((index, start, text.len()));
                } else {
                    text.push('$');
                }
            }
            _ => {
                text.push(c);
                *at += 1;
            }
        }
    }
}

fn number(chars: &[char], at: &mut usize) -> Option<u32> {
    let start = *at;
    while chars.get(*at).is_some_and(char::is_ascii_digit) {
        *at += 1;
    }
    (start != *at).then(|| chars[start..*at].iter().collect::<String>().parse().ok()).flatten()
}

/// Text that stands for itself in a snippet.
fn escaped(text: &str) -> String {
    text.chars().fold(String::new(), |mut out, c| {
        if matches!(c, '$' | '}' | '\\') {
            out.push('\\');
        }
        out.push(c);
        out
    })
}

/// Whether a parameter must be given: not one marked optional (`x?`,
/// `x: number?`, `x=1`) or one that takes any number (`...`, `*args`,
/// `args...`).
fn required(parameter: &str) -> bool {
    let parameter = parameter.trim();
    !(parameter.ends_with('?') || parameter.contains('=') || parameter.starts_with("...") || parameter.starts_with('*') || parameter.ends_with("..."))
}

/// A call of `name` with its required parameters filled in, each a stop,
/// by their names. With none, the caret goes between the brackets when
/// the function takes any, and after them when it takes none.
pub fn call(name: &str, parameters: &[String], language: Language) -> String {
    let wanted: Vec<String> = parameters.iter().filter(|parameter| required(parameter)).cloned().collect();
    if wanted.is_empty() {
        return if parameters.is_empty() { format!("{}()$0", escaped(name)) } else { format!("{}($0)", escaped(name)) };
    }
    let names = crate::declared::parameter_names(&wanted, language);
    let filled: Vec<String> = names.iter().enumerate().map(|(at, parameter)| format!("${{{}:{}}}", at + 1, escaped(parameter))).collect();
    format!("{}({})$0", escaped(name), filled.join(", "))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stops_are_read_in_order() {
        let call = expand("print(${1:value})$0");
        assert_eq!(call.text, "print(value)");
        assert_eq!(call.stops, [(6, 11), (12, 12)]);
        let both = expand("f(${2:b}, ${1:a})");
        assert_eq!(both.text, "f(b, a)");
        assert_eq!(both.stops, [(5, 6), (2, 3), (7, 7)]);
        let choice = expand("${1|one,two|} \\$x $0");
        assert_eq!((choice.text.as_str(), choice.stops.as_slice()), ("one $x ", [(0, 3), (7, 7)].as_slice()));
        let nested = expand("${1:a${2:b}}");
        assert_eq!(nested.text, "ab");
        assert_eq!(nested.stops, [(0, 2), (1, 2), (2, 2)]);
        let bare = expand("for $1 in $2 do");
        assert_eq!(bare.stops, [(4, 4), (8, 8), (11, 11)]);
    }

    fn texts(all: &[&str]) -> Vec<String> {
        all.iter().map(|text| (*text).to_owned()).collect()
    }

    #[test]
    fn calls_fill_in_what_they_need() {
        assert_eq!(call("print", &texts(&["...: any"]), Language::Luau), "print($0)");
        assert_eq!(call("tick", &[], Language::Luau), "tick()$0");
        assert_eq!(call("new", &texts(&["className: string", "parent: Instance?"]), Language::Luau), "new(${1:className})$0");
        assert_eq!(call("f", &texts(&["a: number", "b"]), Language::Luau), "f(${1:a}, ${2:b})$0");
        assert_eq!(expand(&call("f", &texts(&["a: number", "b"]), Language::Luau)).text, "f(a, b)");
        assert_eq!(call("strcpy", &texts(&["char *dest", "const char *src"]), Language::C), "strcpy(${1:dest}, ${2:src})$0");
        assert_eq!(call("open", &texts(&["file", "mode='r'"]), Language::Python), "open(${1:file})$0");
        assert_eq!(call("log", &texts(&["...data"]), Language::JavaScript), "log($0)");
    }
}
