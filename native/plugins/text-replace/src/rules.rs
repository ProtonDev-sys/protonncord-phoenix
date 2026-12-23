//! The rules and what they do to a message, as Vencord's TextReplace does
//! it: each in turn, seeing the text the rules before it left.

use regex::{Captures, Regex, RegexBuilder};
use serde_json::Value;

/// Rules were once written in this file, in the plugin's data folder.
pub const FILE: &str = "rules.json";

/// One rule, as the page's table has it: what to find, what to put there,
/// and what a message must have for it to be used.
pub type Row = [String; 3];

enum Find {
    Text(String),
    Pattern {
        regex: Regex,
        /// The `g` flag: every match, not only the first.
        global: bool,
        /// Whether the regex has named groups, which makes `$<name>` special.
        named: bool,
    },
}

struct Rule {
    find: Find,
    replace: String,
    only_if_includes: String,
}

/// The rules in use.
#[derive(Default)]
pub struct Rules {
    rules: Vec<Rule>,
    /// Each pattern that cannot be read, and why.
    pub problems: Vec<(String, String)>,
}

/// The rules in a rules file, in the order they were used in: its strings,
/// then its regexes. Those that were off are left out.
pub fn from_file(text: &str) -> Option<Vec<Row>> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let file: Value = serde_json::from_str(text).ok()?;
    let mut rows = Vec::new();
    for (list, regexes) in [("strings", false), ("regexes", true)] {
        for rule in file.get(list).and_then(Value::as_array).into_iter().flatten() {
            let text = |key: &str| rule.get(key).and_then(Value::as_str).unwrap_or_default().to_owned();
            let find = text("find");
            if find.is_empty() || rule.get("enabled") == Some(&Value::Bool(false)) {
                continue;
            }
            let find = match (regexes, pattern(&find).is_some()) {
                // A pattern is written with its slashes; without any it
                // replaced every match.
                (true, false) => {
                    let (pattern, flags) = split_find(&find);
                    format!("/{pattern}/{}", flags.unwrap_or("g"))
                }
                // Text that would read as a pattern.
                (false, true) => format!("/{}/g", regex::escape(&find)),
                _ => find,
            };
            rows.push([find, text("replace"), text("only_if_includes")]);
        }
    }
    Some(rows)
}

impl Rules {
    /// The rules of the page's table. One that finds nothing is left out,
    /// and so is a pattern that cannot be read.
    pub fn new(rows: &[Vec<String>]) -> Self {
        let mut rules = Self::default();
        for row in rows {
            let cell = |at: usize| row.get(at).map_or("", String::as_str);
            let find = match pattern(cell(0)) {
                _ if cell(0).is_empty() => continue,
                None => Find::Text(cell(0).to_owned()),
                Some((pattern, flags)) => match compile(pattern, flags) {
                    Ok((regex, global)) => {
                        Find::Pattern { named: regex.capture_names().any(|name| name.is_some()), regex, global }
                    }
                    Err(error) => {
                        rules.problems.push((cell(0).to_owned(), error));
                        continue;
                    }
                },
            };
            // The original turns a typed `\n` into a line break.
            rules.rules.push(Rule { find, replace: cell(1).replace("\\n", "\n"), only_if_includes: cell(2).to_owned() });
        }
        rules
    }

    /// How many rules are in use.
    pub fn active(&self) -> usize {
        self.rules.len()
    }

    /// `content` with the rules applied, or `None` when none of them
    /// changes it.
    pub fn apply(&self, content: &str) -> Option<String> {
        if content.is_empty() || self.active() == 0 {
            return None;
        }
        let mut text = content.to_owned();
        for rule in &self.rules {
            if !rule.only_if_includes.is_empty() && !text.contains(&rule.only_if_includes) {
                continue;
            }
            text = match &rule.find {
                // Spaces around the text let a rule like " brb " match at
                // either end; one space is taken off each end afterwards.
                Find::Text(find) => strip_one_space(&replace_text(&format!(" {text} "), find, &rule.replace)).to_owned(),
                Find::Pattern { regex, global, named } => replace_regex(&text, regex, *global, *named, &rule.replace),
            };
        }
        (text != content).then(|| text.trim_matches(js_space).to_owned())
    }
}

/// What JavaScript's `\s` and `trim` count as space.
fn js_space(c: char) -> bool {
    (c.is_whitespace() && c != '\u{85}') || c == '\u{feff}'
}

fn strip_one_space(text: &str) -> &str {
    let mut text = text;
    if let Some(first) = text.chars().next()
        && js_space(first)
    {
        text = &text[first.len_utf8()..];
    }
    if let Some(last) = text.chars().next_back()
        && js_space(last)
    {
        text = &text[..text.len() - last.len_utf8()];
    }
    text
}

/// JavaScript's `text.replaceAll(find, replace)` for a string `find`.
fn replace_text(text: &str, find: &str, replace: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut last = 0;
    for (start, found) in text.match_indices(find) {
        out.push_str(&text[last..start]);
        substitute(&mut out, replace, text, start, start + found.len(), None);
        last = start + found.len();
    }
    out.push_str(&text[last..]);
    out
}

/// JavaScript's `text.replace(regex, replace)`: every match with `g`,
/// otherwise the first.
fn replace_regex(text: &str, regex: &Regex, global: bool, named: bool, replace: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut last = 0;
    for captures in regex.captures_iter(text) {
        let Some(found) = captures.get(0) else { continue };
        out.push_str(&text[last..found.start()]);
        substitute(&mut out, replace, text, found.start(), found.end(), Some((&captures, named)));
        last = found.end();
        if !global {
            break;
        }
    }
    out.push_str(&text[last..]);
    out
}

/// JavaScript's replacement patterns: `$$`, `$&`, `` $` ``, `$'`, `$1`–`$99`
/// and, when the regex has named groups, `$<name>`. Anything else is kept
/// as written.
fn substitute(
    out: &mut String,
    template: &str,
    text: &str,
    start: usize,
    end: usize,
    captures: Option<(&Captures<'_>, bool)>,
) {
    let groups = captures.map_or(0, |(captures, _)| captures.len() - 1);
    let group = |out: &mut String, index: usize| {
        if let Some(found) = captures.and_then(|(captures, _)| captures.get(index)) {
            out.push_str(found.as_str());
        }
    };
    let mut rest = template;
    while let Some(at) = rest.find('$') {
        out.push_str(&rest[..at]);
        let after = &rest[at + 1..];
        let bytes = after.as_bytes();
        rest = match bytes.first() {
            Some(b'$') => {
                out.push('$');
                &after[1..]
            }
            Some(b'&') => {
                out.push_str(&text[start..end]);
                &after[1..]
            }
            Some(b'`') => {
                out.push_str(&text[..start]);
                &after[1..]
            }
            Some(b'\'') => {
                out.push_str(&text[end..]);
                &after[1..]
            }
            Some(&first) if first.is_ascii_digit() => {
                let one = usize::from(first - b'0');
                let two = bytes.get(1).filter(|byte| byte.is_ascii_digit()).map(|&second| one * 10 + usize::from(second - b'0'));
                if let Some(two) = two.filter(|&two| (1..=groups).contains(&two)) {
                    group(out, two);
                    &after[2..]
                } else if (1..=groups).contains(&one) {
                    group(out, one);
                    &after[1..]
                } else {
                    out.push('$');
                    after
                }
            }
            Some(b'<') if captures.is_some_and(|(_, named)| named) && after.contains('>') => {
                let close = after.find('>').unwrap_or(after.len());
                if let Some(found) = captures.and_then(|(captures, _)| captures.name(&after[1..close])) {
                    out.push_str(found.as_str());
                }
                &after[close + 1..]
            }
            _ => {
                out.push('$');
                after
            }
        };
    }
    out.push_str(rest);
}

/// The pattern and flags of a `find` written `/pattern/flags`; any other is
/// text.
fn pattern(find: &str) -> Option<(&str, &str)> {
    let (pattern, flags) = find.strip_prefix('/')?.rsplit_once('/')?;
    (!pattern.is_empty() && flags.chars().all(|flag| "gimsuyv".contains(flag))).then_some((pattern, flags))
}

/// The pattern and flags of a regex rule's `find` in a rules file, read as
/// the original reads it: `/pattern/flags`, `/pattern`, `pattern/flags` or `pattern`.
/// `None` flags mean none were written, which the original takes as `g`.
fn split_find(find: &str) -> (&str, Option<&str>) {
    // The original's own regex for this does not match across lines; then
    // the whole of `find` is the pattern, with no flags.
    if find.contains(['\n', '\r', '\u{2028}', '\u{2029}']) {
        return (find, Some(""));
    }
    for leading in [true, false] {
        let body = if leading {
            match find.strip_prefix('/') {
                Some(body) => body,
                None => continue,
            }
        } else {
            find
        };
        if body.is_empty() {
            continue;
        }
        // The shortest pattern after which the rest is nothing or `/flags`.
        for end in body.char_indices().skip(1).map(|(index, _)| index).chain([body.len()]) {
            let rest = &body[end..];
            if rest.is_empty() {
                return (body, None);
            }
            if let Some(flags) = rest.strip_prefix('/')
                && flags.chars().all(|flag| "gimsuyv".contains(flag))
            {
                return (&body[..end], Some(flags));
            }
        }
    }
    (find, Some(""))
}

/// A pattern as a regex, and whether it replaces every match.
fn compile(pattern: &str, flags: &str) -> Result<(Regex, bool), String> {
    let mut builder = RegexBuilder::new(pattern);
    let mut global = false;
    for flag in flags.chars() {
        match flag {
            'g' => global = true,
            'i' => _ = builder.case_insensitive(true),
            'm' => _ = builder.multi_line(true),
            's' => _ = builder.dot_matches_new_line(true),
            // Rust's regexes are Unicode already.
            'u' => {}
            other => return Err(format!("The {other} flag is not supported")),
        }
    }
    let regex = builder.build().map_err(|error| {
        let text = error.to_string();
        // A parse error draws the pattern over several lines; its last says
        // what is wrong.
        let reason = text.lines().rev().find_map(|line| line.strip_prefix("error: ")).unwrap_or(&text);
        capitalised(reason.trim())
    })?;
    Ok((regex, global))
}

fn capitalised(text: &str) -> String {
    let mut chars = text.chars();
    chars.next().map(|first| first.to_uppercase().chain(chars).collect()).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rules(json: &str) -> Rules {
        let rows: Vec<Vec<String>> = from_file(json).expect(json).into_iter().map(Vec::from).collect();
        let rules = Rules::new(&rows);
        assert_eq!(rules.problems, [], "{json}");
        rules
    }

    fn table(rows: &[[&str; 3]]) -> Rules {
        Rules::new(&rows.iter().map(|row| row.map(str::to_owned).to_vec()).collect::<Vec<_>>())
    }

    fn string(find: &str, replace: &str, only: &str) -> String {
        format!(r#"{{"strings":[{{"find":{find:?},"replace":{replace:?},"only_if_includes":{only:?}}}]}}"#)
    }

    fn regex(find: &str, replace: &str, only: &str) -> String {
        format!(r#"{{"regexes":[{{"find":{find:?},"replace":{replace:?},"only_if_includes":{only:?}}}]}}"#)
    }

    #[test]
    fn a_find_between_slashes_is_a_pattern() {
        assert_eq!(pattern("/a/gi"), Some(("a", "gi")));
        assert_eq!(pattern("/a/b/"), Some(("a/b", "")));
        for text in ["/shrug", "//", "a/b/g", "/tmp/file", "/"] {
            assert_eq!(pattern(text), None, "{text}");
        }
        let mixed = table(&[["/(\\d+) ?km\\b/gi", "$1 kilometres", ""], ["kilometres", "miles", "!"]]);
        assert_eq!(mixed.apply("5 KM and 7km").as_deref(), Some("5 kilometres and 7 kilometres"));
        assert_eq!(mixed.apply("5 km!").as_deref(), Some("5 miles!"));
    }

    #[test]
    fn a_rules_file_becomes_rows() {
        let file = r#"{"strings":[{"find":"brb","replace":"be right back"},{"find":"off","replace":"","enabled":false},{"find":"/a.b/","replace":"c"}],
            "regexes":[{"find":"o+","replace":"0"},{"find":"/x/i","replace":"y","only_if_includes":"!"}]}"#;
        assert_eq!(
            from_file(file).unwrap(),
            [["brb", "be right back", ""], ["//a\\.b//g", "c", ""], ["/o+/g", "0", ""], ["/x/i", "y", "!"]].map(|row| row.map(str::to_owned))
        );
        assert_eq!(rules(file).apply("brb /a.b/ foo").as_deref(), Some("be right back c f0"));
        assert_eq!(from_file("{"), None);
        assert_eq!(from_file("\u{feff}{}"), Some(Vec::new()));
    }

    #[test]
    fn string_rules_replace_every_match() {
        let rules = rules(&string("brb", "be right back", ""));
        assert_eq!(rules.active(), 1);
        assert_eq!(rules.apply("brb, brb").as_deref(), Some("be right back, be right back"));
        assert_eq!(rules.apply("nothing here"), None);
        // Case matters, as in the original.
        assert_eq!(rules.apply("BRB"), None);
    }

    #[test]
    fn string_rules_with_spaces_match_at_either_end() {
        let rules = rules(&string(" u ", " you ", ""));
        assert_eq!(rules.apply("u ok u").as_deref(), Some("you ok you"));
        assert_eq!(rules.apply("menu"), None);
    }

    #[test]
    fn replacements_turn_a_typed_backslash_n_into_a_line_break() {
        let rules = rules(&string("//", r"\n", ""));
        assert_eq!(rules.apply("a//b").as_deref(), Some("a\nb"));
    }

    #[test]
    fn string_replacements_read_dollar_patterns_as_javascript_does() {
        assert_eq!(rules(&string("cost", "$$5 $& $1", "")).apply("cost").as_deref(), Some("$5 cost $1"));
    }

    #[test]
    fn only_if_includes_gates_a_rule_on_the_text_so_far() {
        let rules = rules(
            r#"{"strings":[{"find":"a","replace":"b","only_if_includes":"!"},{"find":"x","replace":"!","only_if_includes":""}],
                "regexes":[{"find":"c","replace":"d","only_if_includes":"!"}]}"#,
        );
        assert_eq!(rules.apply("ac"), None);
        assert_eq!(rules.apply("ac!").as_deref(), Some("bd!"));
        // The string rule that adds "!" runs after the one gated on it, and
        // before the regex rule gated on it.
        assert_eq!(rules.apply("acx").as_deref(), Some("ad!"));
    }

    #[test]
    fn regex_groups_fill_the_replacement() {
        let swap = rules(&regex(r"/(\w+)@(\w+)/g", "$2 at $1", ""));
        assert_eq!(swap.apply("me@home you@work").as_deref(), Some("home at me work at you"));
        // $0 and groups past the last are kept as written; $10 falls back to $1.
        let one = rules(&regex(r"/(a)/g", "$0$3$10", ""));
        assert_eq!(one.apply("a").as_deref(), Some("$0$3a0"));
        let named = rules(&regex(r"/(?<word>\w+)!/", "<$<word>> $<none>.", ""));
        assert_eq!(named.apply("hi!").as_deref(), Some("<hi> ."));
        let unnamed = rules(&regex(r"/(\w+)!/", "$<word>", ""));
        assert_eq!(unnamed.apply("hi!").as_deref(), Some("$<word>"));
        let around = rules(&regex("/b/", "[$`|$']", ""));
        assert_eq!(around.apply("abc").as_deref(), Some("a[a|c]c"));
    }

    #[test]
    fn regex_flags_are_read_from_slashes() {
        assert_eq!(split_find("/a/gi"), ("a", Some("gi")));
        assert_eq!(split_find("/a/"), ("a", Some("")));
        assert_eq!(split_find("/a"), ("a", None));
        assert_eq!(split_find("a"), ("a", None));
        assert_eq!(split_find("a/i"), ("a", Some("i")));
        assert_eq!(split_find("/a/b/g"), ("a/b", Some("g")));
        assert_eq!(split_find("/a/x"), ("a/x", None));
        assert_eq!(split_find("/"), ("/", None));
        assert_eq!(split_find("/a\nb/g"), ("/a\nb/g", Some("")));
    }

    #[test]
    fn g_replaces_every_match_and_no_g_only_the_first() {
        assert_eq!(rules(&regex("/o/g", "0", "")).apply("foo").as_deref(), Some("f00"));
        assert_eq!(rules(&regex("/o/", "0", "")).apply("foo").as_deref(), Some("f0o"));
        // Written without slashes, a pattern is global, as in the original.
        assert_eq!(rules(&regex("o", "0", "")).apply("foo").as_deref(), Some("f00"));
    }

    #[test]
    fn i_m_and_s_flags_work() {
        assert_eq!(rules(&regex("/hello/gi", "bye", "")).apply("HeLLo").as_deref(), Some("bye"));
        assert_eq!(rules(&regex("/hello/g", "bye", "")).apply("HeLLo"), None);
        assert_eq!(rules(&regex("/^x/gm", "y", "")).apply("x\nx").as_deref(), Some("y\ny"));
        assert_eq!(rules(&regex("/^x/g", "y", "")).apply("x\nx").as_deref(), Some("y\nx"));
        assert_eq!(rules(&regex("/a.b/s", "-", "")).apply("a\nb c").as_deref(), Some("- c"));
        assert_eq!(rules(&regex("/a.b/", "-", "")).apply("a\nb c"), None);
        assert_eq!(rules(&regex("/x/gu", "y", "")).apply("xx").as_deref(), Some("yy"));
        // Slashes escaped as JavaScript needs them are fine too.
        assert_eq!(rules(&regex(r"/a\/b/", "c", "")).apply("a/b").as_deref(), Some("c"));
    }

    #[test]
    fn the_result_is_trimmed_once_a_rule_changes_it() {
        assert_eq!(rules(&regex("/x/", " ", "")).apply("ax ").as_deref(), Some("a"));
        assert_eq!(rules(&regex("/x/", "y", "")).apply("a "), None);
    }

    #[test]
    fn a_pattern_that_cannot_be_read_is_named_and_left_out() {
        let rules = table(&[["a", "b", ""], ["/x(/g", "", ""], ["/c/", "d", ""], ["/e/y", "", ""], ["", "x", ""]]);
        assert_eq!(rules.active(), 2);
        assert_eq!(rules.apply("ac").as_deref(), Some("bd"));
        let [(first, why), (second, flag)] = &rules.problems[..] else { panic!("{:?}", rules.problems) };
        assert_eq!((first.as_str(), second.as_str()), ("/x(/g", "/e/y"));
        assert!(why.starts_with("Unclosed group"), "{why}");
        assert_eq!(flag, "The y flag is not supported");
    }
}
