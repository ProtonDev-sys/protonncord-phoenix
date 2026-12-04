//! The rules file and what it does to a message, as Vencord's TextReplace
//! does it: string rules first, then regex rules, each in file order, each
//! seeing the text the rules before it left.

use regex::{Captures, Regex, RegexBuilder};
use serde_json::{Map, Value};

/// The rules file, by its name in the plugin's data folder.
pub const FILE: &str = "rules.json";

/// Written when there is no rules file: one rule of each kind, both off.
pub const STARTER: &str = r#"{
  "strings": [
    { "find": "brb", "replace": "be right back", "only_if_includes": "", "enabled": false }
  ],
  "regexes": [
    { "find": "/(\\d+) ?km\\b/gi", "replace": "$1 kilometres", "only_if_includes": "", "enabled": false }
  ]
}
"#;

/// What the page shows about a rules file that is not all usable.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Problem {
    pub title: &'static str,
    pub detail: String,
}

struct StringRule {
    find: String,
    replace: String,
    only_if_includes: String,
}

struct RegexRule {
    regex: Regex,
    /// The `g` flag: every match, not only the first.
    global: bool,
    /// Whether the regex has named groups, which makes `$<name>` special.
    named: bool,
    replace: String,
    only_if_includes: String,
}

/// The rules in use.
#[derive(Default)]
pub struct Rules {
    strings: Vec<StringRule>,
    regexes: Vec<RegexRule>,
    /// The first thing wrong with the file, if anything is.
    pub problem: Option<Problem>,
}

/// One rule as the file has it.
struct Raw {
    find: String,
    replace: String,
    only_if_includes: String,
    name: String,
    enabled: bool,
}

impl Raw {
    fn read(entry: &Value) -> Result<Self, String> {
        let Value::Object(fields) = entry else { return Err("Expected an object".into()) };
        let text = |key: &str| -> Result<Option<String>, String> {
            match fields.get(key) {
                None => Ok(None),
                Some(Value::String(text)) => Ok(Some(text.clone())),
                Some(_) => Err(format!("“{key}” must be text")),
            }
        };
        if let Some(key) =
            fields.keys().find(|key| !matches!(key.as_str(), "find" | "replace" | "only_if_includes" | "name" | "enabled"))
        {
            return Err(format!("Unknown key “{key}”"));
        }
        let enabled = match fields.get("enabled") {
            None => true,
            Some(Value::Bool(enabled)) => *enabled,
            Some(_) => return Err("“enabled” must be true or false".into()),
        };
        Ok(Self {
            find: text("find")?.ok_or("Missing “find”")?,
            // The original turns a typed `\n` into a line break.
            replace: text("replace")?.ok_or("Missing “replace”")?.replace("\\n", "\n"),
            only_if_includes: text("only_if_includes")?.unwrap_or_default(),
            name: text("name")?.unwrap_or_default(),
            enabled,
        })
    }

    /// How a problem names this rule: its name, or what it finds.
    fn label(&self) -> String {
        let label = if self.name.is_empty() { &self.find } else { &self.name };
        let short: String = label.chars().take(40).collect();
        if short.len() < label.len() { format!("“{short}…”") } else { format!("“{short}”") }
    }
}

impl Rules {
    /// The rules in a rules file. Rules that are off or find nothing are
    /// left out; so is each one that is wrong, and the first wrong thing is
    /// kept as the problem.
    pub fn parse(text: &str) -> Self {
        let text = text.strip_prefix('\u{feff}').unwrap_or(text);
        if text.trim().is_empty() {
            return Self::default();
        }
        let fields = match serde_json::from_str::<Value>(text) {
            Ok(Value::Object(fields)) => fields,
            Ok(_) => return Self::broken("Expected an object with “strings” and “regexes”".into()),
            Err(error) => return Self::broken(capitalised(&error.to_string())),
        };
        let mut rules = Self::default();
        if let Some(key) = fields.keys().find(|key| !matches!(key.as_str(), "strings" | "regexes")) {
            rules.note("Invalid rules file", format!("Unknown key “{key}”"));
        }
        for raw in rules.list(&fields, "strings", "String rule") {
            rules.strings.push(StringRule { find: raw.find, replace: raw.replace, only_if_includes: raw.only_if_includes });
        }
        for raw in rules.list(&fields, "regexes", "Regex") {
            match compile(&raw.find) {
                Ok((regex, global)) => rules.regexes.push(RegexRule {
                    named: regex.capture_names().any(|name| name.is_some()),
                    regex,
                    global,
                    replace: raw.replace,
                    only_if_includes: raw.only_if_includes,
                }),
                Err(error) => rules.note("Invalid regex", format!("{}: {error}", raw.label())),
            }
        }
        rules
    }

    /// No rules, because of `detail`.
    pub fn broken(detail: String) -> Self {
        Self::failed("Invalid rules file", detail)
    }

    /// No rules, because of a problem called `title`.
    pub fn failed(title: &'static str, detail: String) -> Self {
        Self { problem: Some(Problem { title, detail }), ..Self::default() }
    }

    /// The rules in `fields[key]` that are on and find something.
    fn list(&mut self, fields: &Map<String, Value>, key: &str, kind: &str) -> Vec<Raw> {
        let Some(list) = fields.get(key) else { return Vec::new() };
        let Value::Array(list) = list else {
            self.note("Invalid rules file", format!("“{key}” must be a list"));
            return Vec::new();
        };
        let mut rules = Vec::new();
        for (index, entry) in list.iter().enumerate() {
            match Raw::read(entry) {
                Ok(raw) if raw.enabled && !raw.find.is_empty() => rules.push(raw),
                Ok(_) => {}
                Err(error) => self.note("Invalid rule", format!("{kind} {}: {error}", index + 1)),
            }
        }
        rules
    }

    fn note(&mut self, title: &'static str, detail: String) {
        self.problem.get_or_insert(Problem { title, detail });
    }

    /// How many rules are in use.
    pub fn active(&self) -> usize {
        self.strings.len() + self.regexes.len()
    }

    /// `content` with the rules applied, or `None` when none of them
    /// changes it.
    pub fn apply(&self, content: &str) -> Option<String> {
        if content.is_empty() || self.active() == 0 {
            return None;
        }
        let mut text = content.to_owned();
        for rule in &self.strings {
            if !rule.only_if_includes.is_empty() && !text.contains(&rule.only_if_includes) {
                continue;
            }
            // Spaces around the text let a rule like " brb " match at either
            // end; one space is taken off each end afterwards.
            let replaced = replace_text(&format!(" {text} "), &rule.find, &rule.replace);
            text = strip_one_space(&replaced).to_owned();
        }
        for rule in &self.regexes {
            if !rule.only_if_includes.is_empty() && !text.contains(&rule.only_if_includes) {
                continue;
            }
            text = replace_regex(&text, rule);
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
fn replace_regex(text: &str, rule: &RegexRule) -> String {
    let mut out = String::with_capacity(text.len());
    let mut last = 0;
    for captures in rule.regex.captures_iter(text) {
        let Some(found) = captures.get(0) else { continue };
        out.push_str(&text[last..found.start()]);
        substitute(&mut out, &rule.replace, text, found.start(), found.end(), Some((&captures, rule.named)));
        last = found.end();
        if !rule.global {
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

/// The pattern and flags of a regex rule's `find`, read as the original
/// reads it: `/pattern/flags`, `/pattern`, `pattern/flags` or `pattern`.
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

/// A regex rule's `find` as a regex, and whether it replaces every match.
fn compile(find: &str) -> Result<(Regex, bool), String> {
    let (pattern, flags) = split_find(find);
    let mut builder = RegexBuilder::new(pattern);
    let mut global = false;
    for flag in flags.unwrap_or("g").chars() {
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
        let rules = Rules::parse(json);
        assert_eq!(rules.problem, None, "{json}");
        rules
    }

    fn string(find: &str, replace: &str, only: &str) -> String {
        format!(r#"{{"strings":[{{"find":{find:?},"replace":{replace:?},"only_if_includes":{only:?}}}]}}"#)
    }

    fn regex(find: &str, replace: &str, only: &str) -> String {
        format!(r#"{{"regexes":[{{"find":{find:?},"replace":{replace:?},"only_if_includes":{only:?}}}]}}"#)
    }

    #[test]
    fn the_starter_file_is_valid_and_off() {
        let starter = rules(STARTER);
        assert_eq!(starter.active(), 0);
        assert_eq!(starter.apply("brb, 5 km"), None);
        let on = rules(&STARTER.replace(r#""enabled": false"#, r#""enabled": true"#));
        assert_eq!(on.active(), 2);
        assert_eq!(on.apply("brb, 5 KM and 7km").as_deref(), Some("be right back, 5 kilometres and 7 kilometres"));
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
    fn an_invalid_regex_is_reported_and_left_out() {
        let rules = Rules::parse(
            r#"{"strings":[{"find":"a","replace":"b"}],
                "regexes":[{"find":"/x(/g","replace":""},{"find":"/c/","replace":"d"},{"find":"/e/y","replace":""}]}"#,
        );
        assert_eq!(rules.active(), 2);
        let problem = rules.problem.clone().unwrap();
        assert_eq!(problem.title, "Invalid regex");
        assert!(problem.detail.starts_with("“/x(/g”: Unclosed group"), "{}", problem.detail);
        assert_eq!(rules.apply("ac").as_deref(), Some("bd"));
        let sticky = Rules::parse(r#"{"regexes":[{"name":"Sticky","find":"/e/y","replace":""}]}"#);
        assert_eq!(sticky.problem.unwrap().detail, "“Sticky”: The y flag is not supported");
    }

    #[test]
    fn a_broken_file_is_reported() {
        let broken = Rules::parse("{\"strings\": [");
        assert_eq!(broken.active(), 0);
        assert_eq!(broken.problem.unwrap().title, "Invalid rules file");
        assert_eq!(Rules::parse("[]").problem.unwrap().title, "Invalid rules file");
        let unknown = Rules::parse(r#"{"strings":[{"find":"a","replace":"b","onlyIfIncludes":"c"},{"find":"x","replace":"y"}]}"#);
        assert_eq!(unknown.active(), 1);
        assert_eq!(unknown.problem.unwrap().detail, "String rule 1: Unknown key “onlyIfIncludes”");
        assert_eq!(Rules::parse(r#"{"strings":[{"find":"a"}]}"#).problem.unwrap().detail, "String rule 1: Missing “replace”");
        assert_eq!(Rules::parse(r#"{"regex":[]}"#).problem.unwrap().detail, "Unknown key “regex”");
        assert!(Rules::parse("").problem.is_none());
        assert!(Rules::parse("\u{feff}{}").problem.is_none());
    }

    #[test]
    fn rules_that_are_off_or_find_nothing_are_left_out() {
        let rules = rules(
            r#"{"strings":[{"find":"","replace":"x"},{"find":"a","replace":"b","enabled":false}],
                "regexes":[{"find":"/x(/","replace":"","enabled":false}]}"#,
        );
        assert_eq!(rules.active(), 0);
        assert_eq!(rules.apply("a"), None);
    }
}
