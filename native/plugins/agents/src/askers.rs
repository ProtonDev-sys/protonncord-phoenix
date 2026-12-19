//! Who answers which keyword. Each asker is a keyword, the backend and
//! model that answer a message starting with it, and whether that backend
//! may act with the user's own tools first: `@claude` can be Claude Code
//! while `@grok` is the Grok CLI.

use crate::backends::Backend;
use serde_json::{Value, json};

/// The most askers kept.
pub const MOST: usize = 8;
/// The longest keyword kept.
const LONGEST: usize = 40;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Asker {
    pub keyword: String,
    pub backend: Backend,
    /// Empty for the backend's usual one.
    pub model: String,
    /// Whether it may run commands and the MCP servers chosen, for a tool
    /// on this PC.
    pub act: bool,
    /// How hard it thinks: one of the backends' levels, fitted to what its
    /// model takes when asked.
    pub effort: &'static str,
}

impl Asker {
    pub fn new(keyword: &str, backend: Backend) -> Self {
        Self { keyword: keyword.to_owned(), backend, model: String::new(), act: false, effort: "medium" }
    }

    fn json(&self) -> Value {
        json!({"keyword": self.keyword, "backend": self.backend.name(), "model": self.model, "act": self.act, "effort": self.effort})
    }

    fn from_json(value: &Value) -> Option<Self> {
        Some(Self {
            keyword: keyword(value["keyword"].as_str()?),
            backend: Backend::named(value["backend"].as_str().unwrap_or_default()),
            model: value["model"].as_str().unwrap_or_default().trim().to_owned(),
            act: value["act"] == true,
            // Askers kept before there was a choice answered at low effort;
            // [`think_more`] raises those.
            effort: crate::backends::effort(value["effort"].as_str().unwrap_or_default()),
        })
    }

    /// Whether it may act: only a tool on this PC can.
    pub fn acts(&self) -> bool {
        self.act && self.backend.program().is_some()
    }
}

/// A keyword as kept: one line, no commas, not too long.
pub fn keyword(typed: &str) -> String {
    let kept: String = typed.chars().filter(|character| *character != ',' && !character.is_control()).take(LONGEST).collect();
    kept.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The keywords a new install has, each with the plugin version that
/// brought it: `@claude` is Claude Code, `@grok` the Grok CLI, `@gemini`
/// the Antigravity CLI and `@codex` Codex, each with the user's own
/// subscription.
const DEFAULTS: &[(u32, &str, Backend)] = &[
    (1, "@claude", Backend::ClaudeCode),
    (1, "@grok", Backend::GrokCli),
    (2, "@gemini", Backend::AntigravityCli),
    (2, "@codex", Backend::Codex),
];
/// The newest keywords' number, kept with the askers. It counts the other
/// changes made once to askers kept before them, too: 3 is [`think_more`].
pub const DEFAULTS_SEEN: u32 = 3;

/// Askers kept before 3 thought at low effort, which was the only one for a
/// while and then the first; too little to work anything out, so they think
/// at medium. Done once: one the user sets to Low afterwards stays.
pub fn think_more(askers: &mut [Asker], seen: u32) {
    if seen < 3 {
        for asker in askers.iter_mut().filter(|asker| asker.effort == "low") {
            asker.effort = "medium";
        }
    }
}

/// The slash command a keyword gives: its letters, digits, `-` and `_`,
/// lowercase, with a `-` for each run of anything else between them, at
/// most 32. `@claude` is `/claude`, `hey grok` is `/hey-grok`. Empty for a
/// keyword with none.
pub fn command(keyword: &str) -> String {
    let mut name = String::new();
    let mut gap = false;
    for character in keyword.chars().flat_map(char::to_lowercase) {
        if character.is_ascii_lowercase() || character.is_ascii_digit() || character == '-' || character == '_' {
            if gap && !name.is_empty() {
                name.push('-');
            }
            gap = false;
            name.push(character);
        } else {
            gap = true;
        }
    }
    name.truncate(32);
    name.trim_end_matches('-').to_owned()
}

/// The askers of a new install.
pub fn defaults() -> Vec<Asker> {
    DEFAULTS.iter().map(|(_, keyword, backend)| Asker::new(keyword, *backend)).collect()
}

/// Adds the keywords that came after `seen` to askers kept before them,
/// unless one is already used; whether any was added. They are added once:
/// one removed afterwards stays gone.
pub fn add_newer(askers: &mut Vec<Asker>, seen: u32) -> bool {
    let before = askers.len();
    for (_, keyword, backend) in DEFAULTS.iter().filter(|(since, ..)| *since > seen) {
        let used = askers.iter().any(|asker| asker.keyword.eq_ignore_ascii_case(keyword));
        if !used && askers.len() < MOST {
            askers.push(Asker::new(keyword, *backend));
        }
    }
    askers.len() > before
}

/// The askers from the settings of before, when every keyword had the one
/// backend: a keyword naming Grok or Claude gets its own, unless the backend
/// chosen was already one of theirs.
pub fn from_old(keywords: &str, backend: Backend, model: &str) -> Vec<Asker> {
    let askers: Vec<Asker> = keywords
        .split(',')
        .map(keyword)
        .filter(|keyword| !keyword.is_empty())
        .take(MOST)
        .map(|keyword| {
            let named = keyword.to_lowercase();
            let own = if named.contains("grok") && !matches!(backend, Backend::GrokCli | Backend::Xai) {
                Some(Backend::GrokCli)
            } else if named.contains("claude") && !matches!(backend, Backend::ClaudeCode | Backend::Anthropic) {
                Some(Backend::ClaudeCode)
            } else {
                None
            };
            match own {
                Some(own) => Asker::new(&keyword, own),
                None => Asker { model: model.trim().to_owned(), ..Asker::new(&keyword, backend) },
            }
        })
        .collect();
    if askers.is_empty() { defaults() } else { askers }
}

/// The askers kept as `text`; none for anything unreadable.
pub fn read(text: &[u8]) -> Option<Vec<Asker>> {
    let list: Vec<Value> = serde_json::from_slice(text).ok()?;
    Some(list.iter().filter_map(Asker::from_json).take(MOST).collect())
}

pub fn write(askers: &[Asker]) -> String {
    Value::Array(askers.iter().map(Asker::json).collect()).to_string()
}

/// The question after `keyword`, if `text` starts with it. The keyword must
/// stand alone: `@grokking` is not `@grok`. A keyword alone asks the meme's
/// question.
pub fn after(text: &str, keyword: &str) -> Option<String> {
    let text = text.trim_start();
    if keyword.is_empty() {
        return None;
    }
    let head = text.get(..keyword.len())?;
    if !head.eq_ignore_ascii_case(keyword) {
        return None;
    }
    let rest = &text[keyword.len()..];
    if rest.chars().next().is_some_and(|next| next.is_alphanumeric() || next == '_') {
        return None;
    }
    let question = rest.trim_start_matches(|character: char| character.is_whitespace() || matches!(character, ',' | ':')).trim();
    Some(if question.is_empty() { "is this true?".to_owned() } else { question.to_owned() })
}

/// The asker `text` starts with, the longest keyword winning, and the
/// question after it.
pub fn asked(text: &str, askers: &[Asker]) -> Option<(usize, String)> {
    askers
        .iter()
        .enumerate()
        .filter_map(|(at, asker)| Some((at, asker.keyword.len(), after(text, &asker.keyword)?)))
        .max_by_key(|(at, length, _)| (*length, std::cmp::Reverse(*at)))
        .map(|(at, _, question)| (at, question))
}

/// `answer` without the keywords it may start with, so that sending it does
/// not ask again.
pub fn not_asking(answer: &str, askers: &[Asker]) -> String {
    let mut answer = answer.trim();
    while let Some((at, _)) = asked(answer, askers) {
        answer = answer[askers[at].keyword.len().min(answer.len())..].trim_start();
        answer = answer.trim_start_matches([',', ':']).trim_start();
    }
    answer.to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn askers() -> Vec<Asker> {
        vec![
            Asker::new("@grok", Backend::GrokCli),
            Asker::new("@claude", Backend::ClaudeCode),
            Asker::new("@claude opus", Backend::Anthropic),
        ]
    }

    #[test]
    fn each_keyword_asks_its_own() {
        let askers = askers();
        assert_eq!(asked("@claude who is this", &askers), Some((1, "who is this".into())));
        assert_eq!(asked("  @Grok, is this true?", &askers), Some((0, "is this true?".into())));
        assert_eq!(asked("@grok", &askers), Some((0, "is this true?".into())));
        assert_eq!(asked("@claude opus: explain", &askers), Some((2, "explain".into())), "the longest keyword wins");
        assert_eq!(asked("@claude opusy", &askers), Some((1, "opusy".into())));
        assert_eq!(asked("@grokking it", &askers), None);
        assert_eq!(asked("hey @grok", &askers), None);
        assert_eq!(asked("é", &askers), None, "a keyword longer than the text, or cut inside a letter");
        assert_eq!(asked("@grok who", &[Asker::new("", Backend::GrokCli)]), None);
    }

    #[test]
    fn an_answer_never_asks_again() {
        let askers = askers();
        assert_eq!(not_asking("@claude @grok it is", &askers), "it is");
        assert_eq!(not_asking("@grok", &askers), "");
        assert_eq!(not_asking("@claude opus, yes", &askers), "yes");
        assert_eq!(not_asking("ask @grok", &askers), "ask @grok");
    }

    #[test]
    fn newer_keywords_are_given_once_and_only_where_free() {
        assert_eq!(defaults().iter().map(|asker| asker.keyword.as_str()).collect::<Vec<_>>(), ["@claude", "@grok", "@gemini", "@codex"]);
        assert_eq!(defaults()[2].backend, Backend::AntigravityCli);
        // Askers kept before @gemini and @codex get both, after their own.
        let mut kept = vec![Asker::new("@grok", Backend::GrokCli), Asker::new("@Gemini", Backend::Gemini)];
        assert!(add_newer(&mut kept, 1));
        assert_eq!(kept.iter().map(|asker| asker.keyword.as_str()).collect::<Vec<_>>(), ["@grok", "@Gemini", "@codex"]);
        assert_eq!(kept[1].backend, Backend::Gemini, "a keyword of the user's is left as it is");
        // Once seen, nothing is added again.
        assert!(!add_newer(&mut kept, DEFAULTS_SEEN));
        let mut full: Vec<Asker> = (0..MOST).map(|at| Asker::new(&format!("@k{at}"), Backend::ClaudeCode)).collect();
        assert!(!add_newer(&mut full, 1), "no more than the most");
    }

    #[test]
    fn askers_kept_at_low_effort_think_more_once() {
        let mut kept = askers();
        kept[1].effort = "high";
        think_more(&mut kept, 2);
        assert_eq!(kept.iter().map(|asker| asker.effort).collect::<Vec<_>>(), ["medium", "high", "medium"]);
        kept[0].effort = "low";
        think_more(&mut kept, DEFAULTS_SEEN);
        assert_eq!(kept[0].effort, "low", "Low chosen afterwards stays");
        assert_eq!(Asker::new("@x", Backend::ClaudeCode).effort, "medium");
    }

    #[test]
    fn each_keyword_has_a_slash_command() {
        assert_eq!(command("@claude"), "claude");
        assert_eq!(command("@Claude Opus"), "claude-opus");
        assert_eq!(command("hey, grok!"), "hey-grok");
        assert_eq!(command("@my_bot-2"), "my_bot-2");
        assert_eq!(command("@@@"), "");
        assert_eq!(command("@é"), "");
        assert_eq!(command(&"a".repeat(40)).len(), 32);
        assert_eq!(command(&format!("{} b", "a".repeat(31))), "a".repeat(31), "never ends with a dash");
    }

    #[test]
    fn askers_are_kept_and_read_back() {
        let mut list = askers();
        list[1].model = "claude-sonnet-5-5".into();
        list[1].act = true;
        list[2].effort = "high";
        assert_eq!(read(write(&list).as_bytes()), Some(list));
        assert_eq!(read(b"not json"), None);
        assert_eq!(keyword("  @my,\n  bot  "), "@my bot");
        assert!(Asker { act: true, ..Asker::new("@x", Backend::ClaudeCode) }.acts());
        assert!(!Asker { act: true, ..Asker::new("@x", Backend::Anthropic) }.acts(), "an API has no tools here");
    }

    #[test]
    fn the_old_settings_become_one_asker_a_keyword() {
        let old = from_old("@grok, @claude", Backend::ClaudeCode, "");
        assert_eq!(old, [Asker::new("@grok", Backend::GrokCli), Asker::new("@claude", Backend::ClaudeCode)]);
        let api = from_old("@grok, @ai", Backend::Xai, "grok-4");
        assert_eq!(api[0], Asker { model: "grok-4".into(), ..Asker::new("@grok", Backend::Xai) });
        assert_eq!(api[1], Asker { model: "grok-4".into(), ..Asker::new("@ai", Backend::Xai) });
        assert_eq!(from_old(" , ", Backend::Codex, ""), defaults());
    }
}
