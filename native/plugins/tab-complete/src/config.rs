//! How each language's blocks behave: whether the plugin works in them,
//! the words after ```` ``` ```` that name the language, how wide a level
//! of indentation is, and whether its language server is used; and the
//! language servers the user added. Kept as JSON in the plugin's storage.

use crate::{blocks::Language, servers::Added};
use serde_json::{Value, json};

/// The most servers that can be added.
pub const MOST_SERVERS: usize = 32;

/// The widths a level may be.
pub const WIDTHS: [usize; 4] = [2, 3, 4, 8];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Setup {
    /// Whether Tab, Enter and suggestions work in its blocks.
    pub on: bool,
    /// The words after a fence that name it, lowercase.
    pub words: Vec<String>,
    /// Spaces a level is.
    pub width: usize,
    /// Whether its language server is used, when there is one.
    pub server: bool,
    /// Luau: whether Enter after a line that opens a block writes its `end`.
    pub close_end: bool,
    /// Luau: whether luau-lsp is given Roblox's types.
    pub roblox: bool,
}

impl Setup {
    fn default_for(language: Language) -> Self {
        Self {
            on: true,
            words: language.default_words().split_whitespace().map(str::to_owned).collect(),
            width: if matches!(language, Language::JavaScript | Language::TypeScript) { 2 } else { 4 },
            server: true,
            close_end: true,
            roblox: true,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    /// Each language's, in the order of [`Language::ALL`].
    setups: Vec<Setup>,
    /// The servers the user added, each by its own name.
    pub servers: Vec<Added>,
}

impl Default for Config {
    fn default() -> Self {
        Self { setups: Language::ALL.iter().map(|language| Setup::default_for(*language)).collect(), servers: Vec::new() }
    }
}

fn index(language: Language) -> usize {
    Language::ALL.iter().position(|other| *other == language).unwrap_or(Language::ALL.len() - 1)
}

/// The words a user typed, as the plugin keeps them: lowercase, without
/// backticks, each once.
pub fn words(typed: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for word in typed.split([' ', ',', ';', '\t', '\n']).map(|word| word.trim_matches('`').trim().to_lowercase()) {
        if !word.is_empty() && word.len() <= 32 && !out.contains(&word) && out.len() < 24 {
            out.push(word);
        }
    }
    out
}

impl Config {
    pub fn setup(&self, language: Language) -> &Setup {
        &self.setups[index(language)]
    }

    pub fn setup_mut(&mut self, language: Language) -> &mut Setup {
        &mut self.setups[index(language)]
    }

    /// The language a block whose fence says `word` is in, if the plugin
    /// works in it: the language that lists the word, or else "Other",
    /// which a server added for the word works in when it is off.
    pub fn language(&self, word: &str) -> Option<Language> {
        let word = word.to_lowercase();
        let named = Language::ALL[..Language::ALL.len() - 1]
            .iter()
            .copied()
            .find(|language| !word.is_empty() && self.setup(*language).words.contains(&word))
            .unwrap_or(Language::Other);
        (self.setup(named).on || (named == Language::Other && self.added_for(&word).is_some())).then_some(named)
    }

    /// The added server for blocks whose fence says `word`: the first that
    /// is on and lists it.
    pub fn added_for(&self, word: &str) -> Option<&Added> {
        let word = word.to_lowercase();
        (!word.is_empty()).then(|| self.servers.iter().find(|added| added.on && added.words.contains(&word)))?
    }

    /// Keeps `added`, in place of one of its name.
    pub fn add(&mut self, added: Added) -> usize {
        match self.servers.iter().position(|kept| kept.name == added.name) {
            Some(at) => {
                self.servers[at] = added;
                at
            }
            None => {
                self.servers.push(added);
                self.servers.len() - 1
            }
        }
    }

    pub fn json(&self) -> Value {
        let languages: serde_json::Map<String, Value> = Language::ALL
            .iter()
            .map(|language| {
                let setup = self.setup(*language);
                (
                    language.name().to_owned(),
                    json!({
                        "on": setup.on,
                        "words": setup.words,
                        "width": setup.width,
                        "server": setup.server,
                        "close_end": setup.close_end,
                        "roblox": setup.roblox,
                    }),
                )
            })
            .collect();
        json!({ "languages": languages, "servers": self.servers.iter().map(Added::json).collect::<Vec<_>>() })
    }

    /// What was kept, over the defaults: anything missing or wrong keeps
    /// its default.
    pub fn from_json(value: &Value) -> Self {
        let mut config = Self::default();
        for language in Language::ALL {
            let kept = &value["languages"][language.name()];
            let setup = config.setup_mut(language);
            let switch = |key: &str, default: bool| kept[key].as_bool().unwrap_or(default);
            setup.on = switch("on", setup.on);
            setup.server = switch("server", setup.server);
            setup.close_end = switch("close_end", setup.close_end);
            setup.roblox = switch("roblox", setup.roblox);
            if let Some(width) = kept["width"].as_u64().map(|width| width as usize).filter(|width| WIDTHS.contains(width)) {
                setup.width = width;
            }
            if let Some(list) = kept["words"].as_array() {
                let typed: Vec<&str> = list.iter().filter_map(Value::as_str).collect();
                setup.words = words(&typed.join(" "));
            }
        }
        for added in value["servers"].as_array().into_iter().flatten().filter_map(Added::from_json) {
            if config.servers.len() < MOST_SERVERS && !config.servers.iter().any(|kept| kept.name == added.name) {
                config.servers.push(added);
            }
        }
        config
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocks_are_matched_by_their_words() {
        let mut config = Config::default();
        assert_eq!(config.language("LUA"), Some(Language::Luau));
        assert_eq!(config.language("cpp"), Some(Language::Cpp));
        assert_eq!(config.language(""), Some(Language::Other));
        assert_eq!(config.language("diff"), Some(Language::Other));
        config.setup_mut(Language::Luau).words = words("lua, `glua`");
        assert_eq!(config.language("glua"), Some(Language::Luau));
        assert_eq!(config.language("rbx"), Some(Language::Other));
        config.setup_mut(Language::Other).on = false;
        assert_eq!(config.language("rbx"), None);
        config.setup_mut(Language::Luau).on = false;
        assert_eq!(config.language("lua"), None, "a language switched off is not taken for another");
    }

    #[test]
    fn the_config_is_kept_as_json() {
        let mut config = Config::default();
        config.setup_mut(Language::Python).width = 2;
        config.setup_mut(Language::Luau).server = false;
        assert_eq!(Config::from_json(&config.json()), config);
        let odd = Config::from_json(&json!({ "languages": { "Luau": { "width": 5, "on": "yes" } } }));
        assert_eq!(odd, Config::default());
        assert_eq!(words("a a  B,c"), ["a", "b", "c"]);
    }

    #[test]
    fn added_servers_are_kept_and_serve_their_blocks() {
        let zls = Added {
            name: "zls".into(),
            package: Some("zls".into()),
            version: "0.17.1".into(),
            program: "zls".into(),
            file: None,
            before: Vec::new(),
            arguments: Vec::new(),
            words: vec!["zig".into()],
            home: Some("zls".into()),
            entries: vec!["run:zls".into()],
            on: true,
        };
        let mut config = Config::default();
        assert_eq!(config.add(zls.clone()), 0);
        let mut newer = zls.clone();
        newer.version = "0.18.0".into();
        assert_eq!(config.add(newer), 0, "one of the same name is replaced");
        assert_eq!(config.servers.len(), 1);
        assert_eq!(config.added_for("ZIG").map(|added| added.name.as_str()), Some("zls"));
        assert_eq!(config.added_for(""), None);
        assert_eq!(Config::from_json(&config.json()), config);
        config.servers[0].on = false;
        assert_eq!(config.added_for("zig"), None);
    }
}
