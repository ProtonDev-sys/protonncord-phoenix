//! How each language's blocks behave: whether the plugin works in them,
//! the words after ```` ``` ```` that name the language, how wide a level
//! of indentation is, and whether its language server is used; and the
//! language servers the user added. Kept as JSON in the plugin's storage.

use crate::{blocks::Language, lsp::Server, servers::Added};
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
    /// The servers the user added, each by its own name, the last added
    /// first: for blocks more than one is for, the first serves.
    pub servers: Vec<Added>,
    /// The servers the plugin knows that the PC has without the plugin.
    pub found: Vec<Server>,
}

/// The server for a block.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Serving<'a> {
    Added(&'a Added),
    BuiltIn(Server),
}

impl Default for Config {
    fn default() -> Self {
        let setups = Language::ALL.iter().map(|language| Setup::default_for(*language)).collect();
        Self { setups, servers: Vec::new(), found: Vec::new() }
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

    /// The language that lists `word`, lowercase, or else "Other".
    fn named(&self, word: &str) -> Language {
        Language::ALL[..Language::ALL.len() - 1]
            .iter()
            .copied()
            .find(|language| !word.is_empty() && self.setup(*language).words.iter().any(|own| own == word))
            .unwrap_or(Language::Other)
    }

    /// The servers added that are on and list `word`, lowercase.
    fn added_for(&self, word: &str) -> impl Iterator<Item = &Added> {
        self.servers.iter().filter(move |added| !word.is_empty() && added.on && added.words.iter().any(|own| own == word))
    }

    /// The language a block whose fence says `word` is in, if the plugin
    /// works in it: the language that lists the word, or else "Other",
    /// which a server added for the word works in when it is off.
    pub fn language(&self, word: &str) -> Option<Language> {
        let word = word.to_lowercase();
        let named = self.named(&word);
        (self.setup(named).on || (named == Language::Other && self.added_for(&word).next().is_some())).then_some(named)
    }

    /// The server for blocks whose fence says `word`: one added for a few
    /// languages, then the language's own when the PC has it (`here`), then
    /// one added for many, then the language's own, which the PC may have
    /// by now.
    pub fn serving(&self, word: &str, here: impl Fn(Server) -> bool) -> Option<Serving<'_>> {
        let word = word.to_lowercase();
        let named = self.named(&word);
        let own = Server::of(named).filter(|_| self.setup(named).server);
        self.added_for(&word)
            .find(|added| !added.is_broad())
            .map(Serving::Added)
            .or_else(|| own.filter(|server| here(*server)).map(Serving::BuiltIn))
            .or_else(|| self.added_for(&word).next().map(Serving::Added))
            .or_else(|| own.map(Serving::BuiltIn))
    }

    /// Whether the server the plugin knows is used, in any of its languages.
    pub fn uses(&self, server: Server) -> bool {
        server.languages().any(|language| self.setup(language).server)
    }

    /// Uses the server the plugin knows, or not, in all of its languages.
    pub fn use_server(&mut self, server: Server, on: bool) {
        server.languages().for_each(|language| self.setup_mut(language).server = on);
    }

    /// Every word for the languages `words` name: a server for Python is
    /// for each kind of block that is Python here.
    pub fn all_names(&self, words: &[String]) -> Vec<String> {
        let named = Language::ALL.iter().filter(|language| words.iter().any(|word| word == language.lsp_id()));
        let more: Vec<String> = named.flat_map(|language| self.setup(*language).words.clone()).collect();
        self::words(&[words, &more].concat().join(" "))
    }

    /// Keeps `added`, in place of one of its name, or else first.
    pub fn add(&mut self, added: Added) {
        match self.servers.iter_mut().find(|kept| kept.name == added.name) {
            Some(kept) => *kept = added,
            None => self.servers.insert(0, added),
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
        json!({
            "languages": languages,
            "servers": self.servers.iter().map(Added::json).collect::<Vec<_>>(),
            "found": self.found.iter().map(|server| server.program()).collect::<Vec<_>>(),
        })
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
        for server in value["found"].as_array().into_iter().flatten().filter_map(|name| Server::named(name.as_str()?)) {
            if !config.found.contains(&server) {
                config.found.push(server);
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
        config.found = vec![Server::Clangd];
        assert_eq!(Config::from_json(&config.json()), config);
        let odd = Config::from_json(&json!({ "languages": { "Luau": { "width": 5, "on": "yes" } } }));
        assert_eq!(odd, Config::default());
        assert_eq!(words("a a  B,c"), ["a", "b", "c"]);
    }

    fn added(name: &str, for_words: &str) -> Added {
        let words = words(for_words);
        Added { name: name.into(), program: name.into(), first_words: words.clone(), words, on: true, ..Added::default() }
    }

    /// The name of the server for `word`.
    fn serving(config: &Config, word: &str, here: bool) -> Option<String> {
        config.serving(word, |_| here).map(|serving| match serving {
            Serving::Added(added) => added.name.clone(),
            Serving::BuiltIn(server) => server.program().to_owned(),
        })
    }

    #[test]
    fn added_servers_are_kept_and_serve_their_blocks() {
        let mut config = Config::default();
        config.add(added("zls", "zig"));
        config.add(Added { version: "0.18.0".into(), ..added("zls", "zig") });
        assert_eq!(config.servers.len(), 1, "one of the same name is replaced");
        assert_eq!(config.servers[0].version, "0.18.0");
        assert_eq!(serving(&config, "ZIG", false).as_deref(), Some("zls"));
        assert_eq!(serving(&config, "", false), None);
        assert_eq!(Config::from_json(&config.json()), config);
        // It works in its blocks even where no other unknown one does.
        config.setup_mut(Language::Other).on = false;
        assert_eq!((config.language("zig"), config.language("nim")), (Some(Language::Other), None));
        config.servers[0].on = false;
        assert_eq!((serving(&config, "zig", false), config.language("zig")), (None, None));
    }

    #[test]
    fn each_block_has_the_server_that_is_most_its_own() {
        let mut config = Config::default();
        assert_eq!(serving(&config, "py", false).as_deref(), Some("pyright-langserver"), "it may be there by now");
        // One for everything serves only where no other does.
        config.add(added("spelling", "md rust py js ts lua go"));
        assert_eq!(serving(&config, "py", true).as_deref(), Some("pyright-langserver"));
        assert_eq!(serving(&config, "py", false).as_deref(), Some("spelling"));
        assert_eq!(serving(&config, "go", true).as_deref(), Some("spelling"));
        config.add(added("ruff", "py python"));
        config.add(added("pylsp", "py python"));
        assert_eq!(serving(&config, "py", true).as_deref(), Some("pylsp"), "the last added");
        config.servers[0].on = false;
        assert_eq!(serving(&config, "py", true).as_deref(), Some("ruff"));
        config.use_server(Server::Clangd, false);
        assert!(!config.uses(Server::Clangd) && !config.setup(Language::Cpp).server && config.uses(Server::Pyright));
        assert_eq!(serving(&config, "cpp", true), None);
    }

    #[test]
    fn a_server_is_for_every_name_of_its_language() {
        let mut config = Config::default();
        config.setup_mut(Language::Python).words.push("django".into());
        assert_eq!(config.all_names(&words("py python")), words("py python python3 py3 django"));
        assert_eq!(config.all_names(&words("zig zir")), words("zig zir"));
        // Lua is not Luau, though its blocks are named so.
        assert_eq!(config.all_names(&words("lua")), words("lua"));
    }
}
