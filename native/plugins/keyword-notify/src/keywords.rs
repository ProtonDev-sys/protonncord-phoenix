//! The keywords file and which messages match it, as Equicord's
//! KeywordNotify decides.

use protonncord_plugin_kit::snowflake;
use regex::{Regex, RegexBuilder};
use serde::Deserialize;
use serde_json::Value;

/// The keywords file, by its name in the plugin's data folder.
pub const FILE: &str = "keywords.json";

/// Written when there is no keywords file: one keyword, still empty.
pub const STARTER: &str = r#"{
  "keywords": [
    {
      "regex": "",
      "ignore_case": true,
      "ignore_bots": true,
      "whitelist": [],
      "blacklist": [],
      "list_priority": "blacklist"
    }
  ]
}
"#;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    keywords: Vec<Raw>,
}

/// One keyword as the file has it.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Raw {
    regex: String,
    #[serde(default)]
    ignore_case: bool,
    #[serde(default = "yes")]
    ignore_bots: bool,
    #[serde(default)]
    whitelist: Vec<String>,
    #[serde(default)]
    blacklist: Vec<String>,
    #[serde(default)]
    list_priority: Priority,
}

fn yes() -> bool {
    true
}

/// Which list wins when a message is on both.
#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Priority {
    #[default]
    Blacklist,
    Whitelist,
}

struct Keyword {
    regex: Regex,
    ignore_bots: bool,
    whitelist: Vec<u64>,
    blacklist: Vec<u64>,
    priority: Priority,
}

/// The keywords in use.
#[derive(Default)]
pub struct Keywords {
    keywords: Vec<Keyword>,
    /// What is wrong with the file, if anything is.
    pub problem: Option<String>,
}

/// A message, as the keywords see it.
pub struct Message<'a> {
    pub channel: u64,
    pub guild: u64,
    pub author: u64,
    pub bot: bool,
    pub json: &'a Value,
}

impl Keywords {
    pub fn parse(text: &str) -> Self {
        let file: File = match serde_json::from_str(text) {
            Ok(file) => file,
            Err(error) => return Self { keywords: Vec::new(), problem: Some(format!("{FILE}: {error}")) },
        };
        let mut keywords = Self::default();
        for (index, raw) in file.keywords.into_iter().enumerate() {
            // An empty keyword matches nothing, as in the original.
            if raw.regex.is_empty() {
                continue;
            }
            match RegexBuilder::new(&raw.regex).case_insensitive(raw.ignore_case).size_limit(1 << 20).build() {
                Ok(regex) => keywords.keywords.push(Keyword {
                    regex,
                    ignore_bots: raw.ignore_bots,
                    whitelist: raw.whitelist.iter().filter_map(|id| id.parse().ok()).collect(),
                    blacklist: raw.blacklist.iter().filter_map(|id| id.parse().ok()).collect(),
                    priority: raw.list_priority,
                }),
                Err(_) => {
                    keywords.problem.get_or_insert_with(|| format!("Keyword {} is not a regular expression", index + 1));
                }
            }
        }
        keywords
    }

    /// No keywords, because the file could not be read.
    pub fn failed(problem: &str) -> Self {
        Self { keywords: Vec::new(), problem: Some(problem.to_owned()) }
    }

    pub fn active(&self) -> usize {
        self.keywords.len()
    }

    /// The first text of the message a keyword matches, if one does.
    pub fn matches(&self, message: &Message<'_>) -> Option<String> {
        let texts = texts(message.json);
        self.keywords.iter().filter(|keyword| keyword.applies(message)).find_map(|keyword| {
            texts.iter().find_map(|text| keyword.regex.find(text).map(|found| found.as_str().to_owned()))
        })
    }
}

impl Keyword {
    /// Whether the keyword's lists and bot setting let it look at the
    /// message. An ID on a list may be a channel's, a user's or a server's.
    fn applies(&self, message: &Message<'_>) -> bool {
        let on = |list: &[u64]| {
            list.iter().any(|&id| id == message.channel || id == message.author || (message.guild != 0 && id == message.guild))
        };
        if message.bot && self.ignore_bots && (self.whitelist.is_empty() || !self.whitelist.contains(&message.author)) {
            return false;
        }
        let (white, black) = (on(&self.whitelist), on(&self.blacklist));
        if white && black {
            return self.priority == Priority::Whitelist;
        }
        !(black || (!self.whitelist.is_empty() && !white))
    }
}

/// The message's text, and its embeds' titles, descriptions and fields.
fn texts(json: &Value) -> Vec<&str> {
    let mut texts = vec![json["content"].as_str().unwrap_or_default()];
    for embed in json["embeds"].as_array().into_iter().flatten() {
        texts.extend(embed["title"].as_str());
        texts.extend(embed["description"].as_str());
        for field in embed["fields"].as_array().into_iter().flatten() {
            texts.extend(field["name"].as_str());
            texts.extend(field["value"].as_str());
        }
    }
    texts
}

/// The author of a message's JSON and whether they are a bot.
pub fn author(json: &Value) -> (u64, bool) {
    (snowflake(&json["author"]["id"]), json["author"]["bot"].as_bool() == Some(true))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn message(json: &Value, channel: u64, author: u64, bot: bool) -> Message<'_> {
        Message { channel, guild: 9, author, bot, json }
    }

    #[test]
    fn keywords_match_text_and_embeds() {
        let keywords = Keywords::parse(r#"{"keywords":[{"regex":"proton+","ignore_case":true}]}"#);
        assert_eq!(keywords.active(), 1);
        let text = json!({"content": "hi PROTONN"});
        assert_eq!(keywords.matches(&message(&text, 1, 2, false)).as_deref(), Some("PROTONN"));
        let embed = json!({"content": "", "embeds": [{"fields": [{"name": "x", "value": "proton"}]}]});
        assert_eq!(keywords.matches(&message(&embed, 1, 2, false)).as_deref(), Some("proton"));
        let case = Keywords::parse(r#"{"keywords":[{"regex":"proton"}]}"#);
        assert_eq!(case.matches(&message(&text, 1, 2, false)), None);
    }

    #[test]
    fn lists_and_bots_decide_as_the_original() {
        let text = json!({"content": "proton"});
        let keywords = Keywords::parse(
            r#"{"keywords":[{"regex":"proton","whitelist":["1"],"blacklist":["2"],"list_priority":"blacklist"}]}"#,
        );
        assert!(keywords.matches(&message(&text, 1, 3, false)).is_some());
        // On both lists: the blacklist wins.
        assert!(keywords.matches(&message(&text, 1, 2, false)).is_none());
        // Not on a whitelist that has IDs.
        assert!(keywords.matches(&message(&text, 5, 3, false)).is_none());
        // Bots are left out unless they are on the whitelist.
        assert!(keywords.matches(&message(&text, 1, 3, true)).is_none());
        let bots = Keywords::parse(r#"{"keywords":[{"regex":"proton","whitelist":["3"]}]}"#);
        assert!(bots.matches(&message(&text, 1, 3, true)).is_some());
    }

    #[test]
    fn a_bad_file_or_keyword_is_named() {
        assert!(Keywords::parse("{").problem.is_some());
        let keywords = Keywords::parse(r#"{"keywords":[{"regex":"("},{"regex":"ok"},{"regex":""}]}"#);
        assert_eq!(keywords.active(), 1);
        assert_eq!(keywords.problem.as_deref(), Some("Keyword 1 is not a regular expression"));
        assert_eq!(Keywords::parse(STARTER).active(), 0);
        assert!(Keywords::parse(STARTER).problem.is_none());
    }
}
