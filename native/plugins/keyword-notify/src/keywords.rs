//! The keywords, what of a message they are looked for in, and which
//! messages are looked at.

use protoncord_phoenix_api::options::ids_in;
use regex::{Regex, RegexBuilder};
use serde_json::Value;

/// Keywords were once written in this file, in the plugin's data folder.
pub const FILE: &str = "keywords.json";

/// The keywords in use.
#[derive(Default)]
pub struct Keywords {
    regexes: Vec<Regex>,
    /// Each regex that cannot be read, and why.
    pub problems: Vec<(String, String)>,
}

impl Keywords {
    /// The keywords of the page's table: a word or a few, found as they
    /// stand whatever their capitals, or a regex written `/pattern/flags`.
    pub fn new(rows: &[Vec<String>]) -> Self {
        let mut keywords = Self::default();
        for keyword in rows.iter().filter_map(|row| row.first()).map(|keyword| keyword.trim()).filter(|keyword| !keyword.is_empty()) {
            let regex = match pattern(keyword) {
                Some((pattern, flags)) => compile(pattern, flags),
                None => compile(&whole(keyword), "i"),
            };
            match regex {
                Ok(regex) => keywords.regexes.push(regex),
                Err(why) => keywords.problems.push((keyword.to_owned(), why)),
            }
        }
        keywords
    }

    pub fn is_empty(&self) -> bool {
        self.regexes.is_empty()
    }

    /// What of `text` a keyword is, if one is in it.
    pub fn find(&self, text: &str) -> Option<String> {
        // A regex that matches nothing at all matches everywhere.
        let found = |regex: &Regex| regex.find_iter(text).map(|found| found.as_str()).find(|found| !found.trim().is_empty());
        self.regexes.iter().find_map(found).map(str::to_owned)
    }

    /// The same for a message's embeds: their titles, descriptions and
    /// fields.
    pub fn find_in_embeds(&self, message: &Value) -> Option<String> {
        message["embeds"].as_array().into_iter().flatten().find_map(|embed| {
            let fields = embed["fields"].as_array().into_iter().flatten().flat_map(|field| [&field["name"], &field["value"]]);
            [&embed["title"], &embed["description"]].into_iter().chain(fields).filter_map(Value::as_str).find_map(|text| self.find(text))
        })
    }
}

/// `keyword` as a pattern that finds it as a whole word. Only where words
/// are parted from others: many scripts write them without a space between.
fn whole(keyword: &str) -> String {
    let edge = |letter: Option<char>| if letter.is_some_and(|letter| letter.is_alphanumeric() && letter < '\u{590}') { r"\b" } else { "" };
    let (first, last) = (edge(keyword.chars().next()), edge(keyword.chars().next_back()));
    format!("{first}{}{last}", regex::escape(keyword))
}

/// The pattern and flags of a keyword written `/pattern/flags`; any other
/// is text.
fn pattern(keyword: &str) -> Option<(&str, &str)> {
    let (pattern, flags) = keyword.strip_prefix('/')?.rsplit_once('/')?;
    (!pattern.is_empty() && flags.chars().all(|flag| "gimsuyv".contains(flag))).then_some((pattern, flags))
}

fn compile(pattern: &str, flags: &str) -> Result<Regex, String> {
    let mut builder = RegexBuilder::new(pattern);
    builder
        .case_insensitive(flags.contains('i'))
        .multi_line(flags.contains('m'))
        .dot_matches_new_line(flags.contains('s'))
        .size_limit(1 << 20);
    builder.build().map_err(|error| {
        let text = error.to_string();
        // A parse error draws the pattern over several lines; its last says
        // what is wrong.
        let why = text.lines().rev().find_map(|line| line.strip_prefix("error: ")).unwrap_or(&text).trim();
        let mut letters = why.chars();
        letters.next().map(|first| first.to_uppercase().chain(letters).collect()).unwrap_or_default()
    })
}

/// Whether the lists let a message be looked at, by the IDs of where and
/// whose it is: not where it is on `never`, and only where it is on `only`
/// if anything is.
pub fn looked_at(ids: [u64; 3], only: &[u64], never: &[u64]) -> bool {
    let on = |list: &[u64]| ids.iter().any(|id| *id != 0 && list.contains(id));
    !on(never) && (only.is_empty() || on(only))
}

/// What a keywords file becomes on the page.
#[derive(Debug, Default, PartialEq)]
pub struct Old {
    pub keywords: Vec<[String; 1]>,
    pub only: String,
    pub never: String,
    pub bots: bool,
    /// Each keyword had lists of its own; now they are everyone's, and
    /// these were not the same.
    pub merged: bool,
}

/// Reads a keywords file. Its keywords were all regexes.
pub fn from_file(text: &str) -> Option<Old> {
    let file: Value = serde_json::from_str(text.strip_prefix('\u{feff}').unwrap_or(text)).ok()?;
    let mut old = Old::default();
    let mut lists: Vec<[Vec<u64>; 2]> = Vec::new();
    for keyword in file["keywords"].as_array()? {
        let Some(regex) = keyword["regex"].as_str().filter(|regex| !regex.is_empty()) else { continue };
        let flags = if keyword["ignore_case"].as_bool() == Some(true) { "i" } else { "" };
        old.keywords.push([format!("/{regex}/{flags}")]);
        old.bots |= keyword["ignore_bots"].as_bool() == Some(false);
        let list = |name: &str| ids_in(&keyword[name].to_string());
        lists.push([list("whitelist"), list("blacklist")]);
    }
    let all = |which: usize| {
        let ids: Vec<String> = lists.iter().flat_map(|lists| &lists[which]).map(u64::to_string).collect();
        ids.join(", ")
    };
    // One that looked everywhere still does, so then all do.
    if lists.iter().all(|[only, _]| !only.is_empty()) {
        old.only = all(0);
    }
    old.never = all(1);
    old.merged = lists.windows(2).any(|pair| pair[0] != pair[1]);
    Some(old)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn keywords(words: &[&str]) -> Keywords {
        Keywords::new(&words.iter().map(|word| vec![(*word).to_owned()]).collect::<Vec<_>>())
    }

    #[test]
    fn a_keyword_is_found_as_a_word_whatever_its_capitals() {
        let proton = keywords(&["proton"]);
        assert_eq!(proton.find("hi PROTON!").as_deref(), Some("PROTON"));
        assert_eq!(proton.find("protons"), None);
        assert_eq!(proton.find("a proton-like thing").as_deref(), Some("proton"));
        assert_eq!(keywords(&["C++"]).find("I write c++, mostly").as_deref(), Some("c++"));
        assert_eq!(keywords(&["be right back"]).find("I'll Be right back").as_deref(), Some("Be right back"));
        assert_eq!(keywords(&["猫"]).find("黒猫です").as_deref(), Some("猫"));
        // Its signs are text, not a pattern.
        assert_eq!(keywords(&["a.c"]).find("abc"), None);
    }

    #[test]
    fn a_regex_is_used_as_written() {
        let keywords = keywords(&["/proton+/", "/^bye$/im", "", "/(/", "/x*/"]);
        assert_eq!(keywords.find("protonns").as_deref(), Some("protonn"));
        assert_eq!(keywords.find("PROTON"), None);
        assert_eq!(keywords.find("hi\nBYE").as_deref(), Some("BYE"));
        // One that may match nothing is found only where it is something.
        assert_eq!(keywords.find("hello"), None);
        assert_eq!(keywords.find("axx").as_deref(), Some("xx"));
        let [(which, why)] = &keywords.problems[..] else { panic!("{:?}", keywords.problems) };
        assert_eq!((which.as_str(), why.as_str()), ("/(/", "Unclosed group"));
        assert!(super::Keywords::new(&[]).is_empty());
    }

    #[test]
    fn embeds_are_looked_in() {
        let proton = keywords(&["proton"]);
        let embed = |embed: Value| proton.find_in_embeds(&json!({"content": "", "embeds": [{"title": null}, embed]}));
        assert_eq!(embed(json!({"fields": [{"name": "x", "value": "proton"}]})).as_deref(), Some("proton"));
        assert_eq!(embed(json!({"description": "Proton"})).as_deref(), Some("Proton"));
        assert_eq!(embed(json!({"footer": "proton", "fields": "proton"})), None);
        assert_eq!(proton.find_in_embeds(&Value::Null), None);
    }

    #[test]
    fn lists_say_where_to_look() {
        assert!(looked_at([1, 9, 2], &[], &[]));
        assert!(looked_at([1, 9, 2], &[9], &[]));
        assert!(!looked_at([1, 9, 2], &[5], &[]));
        assert!(!looked_at([1, 9, 2], &[1], &[2]));
        // A DM has no server.
        assert!(!looked_at([1, 0, 2], &[0], &[]));
    }

    #[test]
    fn a_keywords_file_becomes_the_page() {
        let one = r#"{"keywords":[{"regex":"proton+","ignore_case":true,"ignore_bots":false,"whitelist":["100000000000000001"],"blacklist":["100000000000000002"]},{"regex":""}]}"#;
        assert_eq!(
            from_file(one),
            Some(Old {
                keywords: vec![["/proton+/i".to_owned()]],
                only: "100000000000000001".into(),
                never: "100000000000000002".into(),
                bots: true,
                merged: false,
            })
        );
        let two = r#"{"keywords":[{"regex":"a","whitelist":["100000000000000001"]},{"regex":"b"}]}"#;
        let two = from_file(two).unwrap();
        assert_eq!((two.keywords.len(), two.only.as_str(), two.bots, two.merged), (2, "", false, true));
        // What was written when there was no file.
        assert_eq!(from_file(r#"{"keywords":[{"regex":"","ignore_case":true}]}"#), Some(Old::default()));
        assert_eq!(from_file("{"), None);
        assert_eq!(from_file("[]"), None);
    }
}
