//! The settings page's rows after the options: how each language's blocks
//! are typed in, the language servers there are, and finding and adding
//! more. Made from a [`View`] of how things stand, whenever they change.

use crate::{
    blocks::Language,
    config::{Config, Serving, WIDTHS},
    lsp::Server,
    registry::{self, Package},
    servers::{self, Added},
};
use protoncord_phoenix_api::options::Row;
use std::collections::HashMap;

/// About as much of what a server is as fits on a line beside its button.
const ONE_LINE: usize = 84;
/// The most servers a search shows.
const MOST_FOUND: usize = 8;

/// Servers offered before anything is searched for: for the languages the
/// plugin knows, by their names in the registry, the built-in server each
/// is, what they are for, and what the user is asked to allow for them
/// past the manifest's.
pub const SUGGESTED: [(&str, Server, &str, &[&str]); 5] = [
    ("luau-lsp", Server::LuauLsp, "Luau, with Roblox's types", &[]),
    ("clangd", Server::Clangd, "C and C++", &[]),
    ("pyright", Server::Pyright, "Python · needs Node.js", &["run:npm", "run:node"]),
    ("typescript-language-server", Server::TypeScript, "JavaScript and TypeScript · needs Node.js", &["run:npm", "run:node"]),
    ("rust-analyzer", Server::RustAnalyzer, "Rust", &[]),
];

/// The server of the registry the plugin knows how to run itself, which is
/// installed as its own copy.
pub fn built_in(name: &str) -> Option<Server> {
    Server::named(name).filter(|server| matches!(server, Server::LuauLsp | Server::Clangd | Server::RustAnalyzer))
}

/// The key of the server the registry calls `name`.
pub fn key_of(name: &str) -> String {
    built_in(name).map_or_else(|| format!("added:{name}"), |server| server.program().to_owned())
}

/// What is being done to a server.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Doing {
    Installing,
    Updating,
    Removing,
}

impl Doing {
    fn name(self) -> &'static str {
        match self {
            Self::Installing => "Installing",
            Self::Updating => "Updating",
            Self::Removing => "Removing",
        }
    }
}

/// How what is done to a server goes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Work {
    /// Under way: what it is at.
    Now(Doing, String),
    /// It failed, and why.
    Failed(Doing, String),
}

/// How a server that is not being worked on stands.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Standing {
    Starting,
    Running,
    /// What is wrong, in a word or two and in a line.
    Trouble(&'static str, String),
}

/// How adding a server of the user's own went.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Adding {
    #[default]
    Idle,
    Now,
    Failed(String),
}

/// What the page shows.
pub struct View<'a> {
    pub config: &'a Config,
    /// The language whose blocks are set up.
    pub picked: Language,
    /// The plugin's own copies of the servers it knows, and their versions.
    pub ours: &'a [(Server, String)],
    /// By servers' keys.
    pub standing: &'a HashMap<String, Standing>,
    pub work: &'a HashMap<String, Work>,
    pub packages: &'a [Package],
    pub loading: bool,
    /// Why the registry could not be loaded.
    pub error: Option<&'a str>,
    pub query: &'a str,
    /// What was typed of the user's own server: its command, its blocks.
    pub own: (&'a str, &'a str),
    pub adding: &'a Adding,
}

/// Up to three names, and how many more there are.
fn listed(names: &[String]) -> String {
    match names {
        [first, second, third, _, rest @ ..] => format!("{first}, {second}, {third} and {} more", rest.len() + 1),
        names => names.join(", "),
    }
}

/// `text` in at most `most` characters, cut between words.
fn shortened(text: &str, most: usize) -> String {
    if text.chars().count() <= most {
        return text.to_owned();
    }
    let start: String = text.chars().take(most).collect();
    let end = start.rfind(' ').unwrap_or(start.len());
    format!("{}…", start[..end].trim_end_matches([' ', ',', '.', ';', ':', '-', '·']))
}

/// `parts` that are not empty, apart.
fn line(parts: &[&str]) -> String {
    parts.iter().filter(|part| !part.is_empty()).copied().collect::<Vec<_>>().join(" · ")
}

/// `text` as the host takes it, on one line and at most `most` bytes long:
/// the page is refused for one that is not, and an installer may have said
/// anything.
fn clean(text: &str, most: usize) -> String {
    let mut out = String::new();
    for character in text.chars().map(|character| if character.is_whitespace() { ' ' } else { character }).filter(|character| !character.is_control()) {
        if out.len() + character.len_utf8() > most {
            break;
        }
        out.push(character);
    }
    out
}

fn section(title: &str, subtitle: &str) -> Row {
    Row::Section { title: title.into(), subtitle: subtitle.into() }
}

fn text(title: &str, subtitle: &str) -> Row {
    Row::Text { title: clean(title, 200), subtitle: clean(subtitle, 1000) }
}

fn button(id: String, title: &str, subtitle: &str, label: &str) -> Row {
    Row::Button { id, title: clean(title, 200), subtitle: clean(subtitle, 1000), label: label.into() }
}

fn field(id: String, title: &str, subtitle: &str, value: &str, hint: &str) -> Row {
    Row::Field { id, title: clean(title, 200), subtitle: clean(subtitle, 1000), value: clean(value, 4000), hint: clean(hint, 200), search: false }
}

/// One of the servers there are, for its row.
struct Kept<'a> {
    key: String,
    name: &'a str,
    /// The languages it is for.
    languages: String,
    /// Its version, or that it is the user's own.
    version: String,
    on: bool,
    /// The words of the blocks it is for.
    words: Vec<String>,
    /// The version it can be updated to.
    newer: Option<String>,
    /// The rows for what is changed about it, and what removing it does,
    /// when it can be removed.
    fields: Vec<Row>,
    removes: Option<&'static str>,
}

impl View<'_> {
    fn package(&self, name: &str) -> Option<&Package> {
        self.packages.iter().find(|package| package.name == name)
    }

    /// The version the registry has of `name` past `version`.
    fn newer(&self, name: &str, version: &str) -> Option<String> {
        self.package(name)
            .filter(|package| package.plan.is_ok() && registry::is_newer(&package.version, version))
            .map(|package| registry::shown_version(&package.version).to_owned())
    }

    fn ours(&self, server: Server) -> Option<&str> {
        self.ours.iter().find(|(own, _)| *own == server).map(|(_, version)| version.as_str())
    }

    fn is_here(&self, server: Server) -> bool {
        self.ours(server).is_some() || self.config.found.contains(&server)
    }

    /// The rows after the options.
    pub fn rows(&self) -> Vec<Row> {
        let mut rows = self.blocks();
        let kept = self.servers();
        if !kept.is_empty() {
            rows.push(section("Language servers", ""));
            kept.iter().for_each(|server| self.server(server, &mut rows));
        }
        rows.push(section("Add a language server", ""));
        self.finding(&mut rows);
        self.own(&mut rows);
        rows
    }

    /// How the picked language's blocks are typed in.
    fn blocks(&self) -> Vec<Row> {
        let (picked, setup) = (self.picked, self.config.setup(self.picked));
        let mut rows = vec![
            section("Code blocks", ""),
            Row::Choice {
                id: "lang".into(),
                title: "Language".into(),
                subtitle: String::new(),
                options: Language::ALL.iter().map(|language| language.name().to_owned()).collect(),
                chosen: Language::ALL.iter().position(|language| *language == picked).unwrap_or(0),
            },
        ];
        let title = match picked {
            Language::Other => "All other blocks".to_owned(),
            named => format!("{} blocks", named.name()),
        };
        rows.push(Row::Switch { id: "lang.on".into(), title, subtitle: String::new(), checked: setup.on });
        // How blocks that are left alone are typed in changes nothing.
        if !setup.on {
            return rows;
        }
        if picked != Language::Other {
            rows.push(field("lang.words".into(), "Names after ```", "", &setup.words.join(" "), picked.default_words()));
        }
        rows.push(Row::Choice {
            id: "lang.width".into(),
            title: "Indent".into(),
            subtitle: String::new(),
            options: WIDTHS.iter().map(|width| format!("{width} spaces")).collect(),
            chosen: WIDTHS.iter().position(|width| *width == setup.width).unwrap_or(2),
        });
        if picked == Language::Luau {
            rows.push(Row::Switch {
                id: "lang.end".into(),
                title: "Enter adds the closing end".into(),
                subtitle: String::new(),
                checked: setup.close_end,
            });
        }
        rows
    }

    /// The servers there are: those added, the last first, then the ones
    /// the plugin knows that the PC has.
    fn servers(&self) -> Vec<Kept<'_>> {
        let added = self.config.servers.iter().map(|added| self.added(added));
        let known = Server::ALL.into_iter().filter(|server| self.is_here(*server)).map(|server| self.known(server));
        added.chain(known).collect()
    }

    fn added<'a>(&'a self, added: &'a Added) -> Kept<'a> {
        let key = added.key();
        let installed = added.package.is_some();
        Kept {
            name: &added.name,
            languages: listed(if added.languages.is_empty() { &added.words } else { &added.languages }),
            version: if installed { registry::shown_version(&added.version).to_owned() } else { "on this PC".into() },
            on: added.on,
            words: added.words.clone(),
            newer: added.package.as_deref().and_then(|name| self.newer(name, &added.version)),
            fields: vec![
                field(format!("words.{key}"), "Names after ```", "", &added.words.join(" "), &added.first_words.join(" ")),
                field(
                    format!("args.{key}"),
                    "Arguments",
                    "",
                    &servers::joined(&added.arguments),
                    match servers::joined(&added.first_arguments).as_str() {
                        "" => "None",
                        first => first,
                    },
                ),
            ],
            removes: Some(if added.home.is_some() { "Deletes it from this PC" } else { "Takes it off this list" }),
            key,
        }
    }

    fn known(&self, server: Server) -> Kept<'_> {
        let ours = self.ours(server);
        let languages: Vec<String> = server.languages().map(|language| language.name().to_owned()).collect();
        Kept {
            key: server.program().to_owned(),
            name: server.program(),
            languages: listed(&languages),
            version: ours.map_or_else(|| "on this PC".into(), |version| registry::shown_version(version).to_owned()),
            on: self.config.uses(server),
            words: server.languages().flat_map(|language| self.config.setup(language).words.clone()).collect(),
            newer: ours.and_then(|version| self.newer(server.program(), version)),
            fields: Vec::new(),
            removes: ours.map(|_| "Deletes it from this PC"),
        }
    }

    /// The server that has all of `kept`'s blocks, when another does.
    fn other_for(&self, kept: &Kept) -> Option<String> {
        let mut other = None;
        for word in &kept.words {
            let (key, name) = match self.config.serving(word, |server| self.is_here(server))? {
                Serving::Added(added) => (added.key(), added.name.clone()),
                Serving::BuiltIn(server) => (server.program().to_owned(), server.program().to_owned()),
            };
            if key == kept.key {
                return None;
            }
            other = other.or(Some(name));
        }
        other
    }

    /// A server's row: a switch, with what can be changed about it under it.
    fn server(&self, kept: &Kept, rows: &mut Vec<Row>) {
        let work = self.work.get(&kept.key);
        if let Some(Work::Now(doing, told)) = work {
            rows.push(text(kept.name, told).tagged(doing.name()));
            return;
        }
        let standing = self.standing.get(&kept.key).filter(|_| kept.on);
        let about = match (work, standing) {
            (Some(Work::Failed(_, why)), _) => why.clone(),
            (_, Some(Standing::Trouble(_, why))) => why.clone(),
            _ if kept.on => {
                let other = self.other_for(kept).map(|other| format!("{other} is used instead")).unwrap_or_default();
                line(&[&kept.languages, &kept.version, &other])
            }
            _ => line(&[&kept.languages, &kept.version]),
        };
        let tag = match (work, standing) {
            (Some(Work::Failed(Doing::Removing, _)), _) => "Not removed",
            (Some(Work::Failed(..)), _) => "Not updated",
            (_, Some(Standing::Trouble(tag, _))) => tag,
            _ if kept.newer.is_some() => "Update",
            (_, Some(Standing::Running)) => "Running",
            (_, Some(Standing::Starting)) => "Starting",
            _ => "",
        };
        let row = Row::Switch { id: format!("on.{}", kept.key), title: clean(kept.name, 200), subtitle: clean(&about, 1000), checked: kept.on };
        rows.push(row.tagged(tag));
        rows.extend(kept.fields.iter().cloned().map(Row::under));
        if let Some(newer) = &kept.newer {
            rows.push(button(format!("update.{}", kept.key), "Update", &format!("To {newer}"), "Update").under());
        }
        if let Some(removes) = kept.removes {
            rows.push(button(format!("remove.{}", kept.key), "Remove", removes, "Remove").under());
        }
    }

    /// The search bar, and what it found, or before anything is searched
    /// for the servers for the languages the plugin knows.
    fn finding(&self, rows: &mut Vec<Row>) {
        rows.push(Row::Field {
            id: "find".into(),
            title: String::new(),
            subtitle: String::new(),
            value: clean(self.query, 200),
            hint: "Search by name or language".into(),
            search: true,
        });
        let mut shown: Vec<&str> = Vec::new();
        let mut found = Vec::new();
        if self.query.is_empty() {
            for (name, server, about, _) in SUGGESTED {
                let added = self.config.servers.iter().any(|added| added.name == name);
                // One being installed is shown, whatever there is of it yet.
                if self.now(&key_of(name)).is_some() || !(added || self.is_here(server)) {
                    shown.push(name);
                    found.push(self.offered(name, about, "Install"));
                }
            }
        } else if self.packages.is_empty() {
            match self.error.filter(|_| !self.loading) {
                Some(error) => found.push(button("reload".into(), "The list of servers did not load", error, "Try again")),
                None => found.push(text("Loading the list of servers", "")),
            }
        } else {
            for package in registry::search(self.packages, self.query, MOST_FOUND) {
                shown.push(&package.name);
                found.push(self.found(package));
            }
            if found.is_empty() {
                let asked: String = self.query.chars().take(40).collect();
                found.push(text(&format!("No server for “{asked}”"), ""));
            }
        }
        // What is being installed stays in sight, whatever is looked for
        // by then.
        for (key, work) in self.work {
            let name = key.strip_prefix("added:").unwrap_or(key);
            if let Work::Now(Doing::Installing, told) = work
                && !shown.contains(&name)
            {
                rows.push(text(name, told).tagged(Doing::Installing.name()));
            }
        }
        rows.extend(found);
    }

    /// What is being done to the server of `key`.
    fn now(&self, key: &str) -> Option<(Doing, &str)> {
        match self.work.get(key) {
            Some(Work::Now(doing, told)) => Some((*doing, told)),
            _ => None,
        }
    }

    /// The row of a server that can be installed.
    fn offered(&self, name: &str, about: &str, label: &str) -> Row {
        let key = key_of(name);
        match self.work.get(&key) {
            Some(Work::Now(doing, told)) => text(name, told).tagged(doing.name()),
            Some(Work::Failed(Doing::Installing, why)) => button(format!("get.{name}"), name, why, "Try again"),
            _ => button(format!("get.{name}"), name, about, label),
        }
    }

    /// The row of a server a search found.
    fn found(&self, package: &Package) -> Row {
        let languages = listed(&package.languages);
        let plan = match &package.plan {
            Ok(plan) => plan,
            Err(why) => return text(&package.name, &line(&[&languages, why])),
        };
        // What it needs goes without saying when it is its own language.
        let needs = plan.programs().iter().find_map(|program| servers::part_of(program));
        let needs = needs.filter(|part| !package.languages.iter().any(|language| language == part)).map(|part| format!("needs {part}"));
        let about = shortened(&line(&[&languages, needs.as_deref().unwrap_or(""), &package.description]), ONE_LINE);
        let version = match built_in(&package.name) {
            Some(server) => self.ours(server).or_else(|| self.config.found.contains(&server).then_some("")),
            None => self.config.servers.iter().find(|added| added.package.as_ref() == Some(&package.name)).map(|added| added.version.as_str()),
        };
        match version {
            Some(version) if self.now(&key_of(&package.name)).is_none() => {
                if !version.is_empty() && registry::is_newer(&package.version, version) {
                    self.offered(&package.name, &about, "Update")
                } else {
                    text(&package.name, &about).tagged("Installed")
                }
            }
            _ => self.offered(&package.name, &about, "Install"),
        }
    }

    /// A server of the user's own, added by its command.
    fn own(&self, rows: &mut Vec<Row>) {
        rows.push(text("Use a server you already have", ""));
        rows.push(field("own.command".into(), "Command", "", self.own.0, "gopls serve").under());
        rows.push(field("own.words".into(), "Names after ```", "", self.own.1, "go golang").under());
        rows.push(
            match self.adding {
                Adding::Now => text("Adding it", "Waiting for you to allow it"),
                Adding::Failed(why) => button("own.add".into(), "Not added", why, "Try again"),
                Adding::Idle => button("own.add".into(), "Add it", "", "Add"),
            }
            .under(),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::registry::{Install, Launch, Plan};

    fn package(name: &str, language: &str, version: &str) -> Package {
        Package {
            name: name.into(),
            description: format!("{language} support."),
            languages: vec![language.into()],
            version: version.into(),
            lspconfig: None,
            plan: Ok(Plan {
                install: Install::Npm { packages: vec![name.into()] },
                launch: Launch::NpmBin { package: name.into(), bin: name.into() },
                home: format!("mason-{name}"),
            }),
        }
    }

    fn added(name: &str, words: &str, version: &str) -> Added {
        let words = crate::config::words(words);
        Added {
            name: name.into(),
            package: Some(name.into()),
            version: version.into(),
            program: "node".into(),
            home: Some(format!("mason-{name}")),
            first_words: words.clone(),
            words,
            on: true,
            ..Added::default()
        }
    }

    /// Everything a view is made of, to be changed by a test.
    #[derive(Default)]
    struct Stage {
        config: Config,
        ours: Vec<(Server, String)>,
        standing: HashMap<String, Standing>,
        work: HashMap<String, Work>,
        packages: Vec<Package>,
        loading: bool,
        error: Option<String>,
        query: String,
        adding: Adding,
    }

    impl Stage {
        fn rows(&self) -> Vec<Row> {
            let view = View {
                config: &self.config,
                picked: Language::Luau,
                ours: &self.ours,
                standing: &self.standing,
                work: &self.work,
                packages: &self.packages,
                loading: self.loading,
                error: self.error.as_deref(),
                query: &self.query,
                own: ("", ""),
                adding: &self.adding,
            };
            view.rows()
        }

        /// The page after its first section, one row a line: `>` for one
        /// folded away, what it is, its title, its tag and its subtitle.
        fn page(&self) -> Vec<String> {
            fn of(row: &Row) -> String {
                match row {
                    Row::Section { title, .. } => format!("# {title}"),
                    Row::Text { title, subtitle } => format!("text {title} | {subtitle}"),
                    Row::Button { id, title, subtitle, label } => format!("{id} [{label}] {title} | {subtitle}"),
                    Row::Switch { id, title, subtitle, checked } => format!("{id} {} {title} | {subtitle}", if *checked { "on" } else { "off" }),
                    Row::Field { id, value, hint, .. } => format!("{id} = {value} ({hint})"),
                    Row::Input { id, .. } | Row::Choice { id, .. } | Row::Shaped { id, .. } => id.clone(),
                    Row::Tagged(tag, row) => format!("{} <{tag}>", of(row)),
                    Row::Under(row) => format!("> {}", of(row)),
                }
            }
            self.rows().iter().map(of).skip_while(|row| !row.starts_with("# ") || row == "# Code blocks").collect()
        }
    }

    #[test]
    fn blocks_that_are_left_alone_have_nothing_to_set() {
        let mut stage = Stage::default();
        let ids = |stage: &Stage| -> Vec<String> {
            stage
                .rows()
                .iter()
                .filter_map(|row| match row {
                    Row::Choice { id, .. } | Row::Switch { id, .. } | Row::Field { id, .. } => Some(id.clone()),
                    _ => None,
                })
                .filter(|id| id.starts_with("lang"))
                .collect()
        };
        assert_eq!(ids(&stage), ["lang", "lang.on", "lang.words", "lang.width", "lang.end"]);
        stage.config.setup_mut(Language::Luau).on = false;
        assert_eq!(ids(&stage), ["lang", "lang.on"]);
    }

    #[test]
    fn a_new_page_offers_a_server_for_each_language() {
        let mut stage = Stage::default();
        assert_eq!(stage.page()[..4], [
            "# Add a language server",
            "find =  (Search by name or language)",
            "get.luau-lsp [Install] luau-lsp | Luau, with Roblox's types",
            "get.clangd [Install] clangd | C and C++",
        ]);
        assert_eq!(stage.page().iter().filter(|row| row.starts_with("get.")).count(), 5);
        assert_eq!(stage.page()[7], "text Use a server you already have | ");
        assert!(stage.page()[8..].iter().all(|row| row.starts_with("> ")));
        // What the PC has is not offered.
        stage.config.found = vec![Server::Clangd];
        stage.config.add(added("pyright", "py python", "1.1"));
        assert_eq!(stage.page().iter().filter(|row| row.starts_with("get.")).count(), 3);
        // Every suggestion the registry is not needed for yet is one of its
        // own, or asks for what installs it.
        for (name, server, _, entries) in SUGGESTED {
            assert_eq!(entries.is_empty(), built_in(name) == Some(server), "{name}");
        }
    }

    #[test]
    fn a_servers_row_says_how_it_stands() {
        let mut stage = Stage { packages: vec![package("zls", "Zig", "0.17.1"), package("luau-lsp", "Luau", "1.66.0")], ..Stage::default() };
        stage.config.add(added("zls", "zig", "0.17.1"));
        stage.ours = vec![(Server::LuauLsp, "1.65.0".into())];
        let first = |stage: &Stage| stage.page()[1].clone();
        assert_eq!(stage.page()[..8], [
            "# Language servers",
            "on.added:zls on zls | zig · 0.17.1",
            "> words.added:zls = zig (zig)",
            "> args.added:zls =  (None)",
            "> remove.added:zls [Remove] Remove | Deletes it from this PC",
            "on.luau-lsp on luau-lsp | Luau · 1.65.0 <Update>",
            "> update.luau-lsp [Update] Update | To 1.66.0",
            "> remove.luau-lsp [Remove] Remove | Deletes it from this PC",
        ]);
        stage.standing.insert("added:zls".into(), Standing::Running);
        assert_eq!(first(&stage), "on.added:zls on zls | zig · 0.17.1 <Running>");
        stage.standing.insert("added:zls".into(), Standing::Trouble("Stopped", "It stopped".into()));
        assert_eq!(first(&stage), "on.added:zls on zls | It stopped <Stopped>");
        stage.config.servers[0].on = false;
        assert_eq!(first(&stage), "on.added:zls off zls | zig · 0.17.1");
        // Being worked on, it is only that.
        stage.work.insert("added:zls".into(), Work::Now(Doing::Updating, "Downloading".into()));
        assert_eq!(stage.page()[1..3], ["text zls | Downloading <Updating>", "on.luau-lsp on luau-lsp | Luau · 1.65.0 <Update>"]);
        stage.work.insert("added:zls".into(), Work::Failed(Doing::Updating, "github.com could not be reached".into()));
        assert_eq!(first(&stage), "on.added:zls off zls | github.com could not be reached <Not updated>");
        // One the PC has without the plugin is only used or not.
        let mut stage = Stage::default();
        stage.config.found = vec![Server::Clangd];
        assert_eq!(stage.page()[1..3], ["on.clangd on clangd | C, C++ · on this PC", "# Add a language server"]);
    }

    #[test]
    fn a_server_that_another_stands_in_for_says_so() {
        let mut stage = Stage::default();
        stage.config.found = vec![Server::Pyright];
        stage.config.add(added("pylsp", "py python python3 py3", "1"));
        let row = |stage: &Stage| stage.page().into_iter().find(|row| row.starts_with("on.pyright")).unwrap();
        assert_eq!(row(&stage), "on.pyright-langserver on pyright-langserver | Python · on this PC · pylsp is used instead");
        // One that has some of its blocks does not stand in for it.
        stage.config.servers[0].words.pop();
        assert_eq!(row(&stage), "on.pyright-langserver on pyright-langserver | Python · on this PC");
    }

    #[test]
    fn a_search_shows_what_it_found() {
        let mut stage = Stage { query: "zig".into(), loading: true, ..Stage::default() };
        let found = |stage: &Stage| {
            let page = stage.page();
            let at = page.iter().position(|row| row.starts_with("find")).unwrap() + 1;
            let end = page.iter().position(|row| row.starts_with("text Use a server")).unwrap();
            page[at..end].to_vec()
        };
        assert_eq!(found(&stage), ["text Loading the list of servers | "]);
        (stage.loading, stage.error) = (false, Some("api.github.com could not be reached".into()));
        assert_eq!(found(&stage), ["reload [Try again] The list of servers did not load | api.github.com could not be reached"]);
        stage.packages = vec![package("zls", "Zig", "0.17.1"), package("old", "Zig", "1"), package("ruff", "Python", "1")];
        stage.packages[1].plan = Err("Does not run on Windows".into());
        assert_eq!(found(&stage), ["get.zls [Install] zls | Zig · needs Node.js · Zig support.", "text old | Zig · Does not run on Windows"]);
        stage.work.insert("added:zls".into(), Work::Now(Doing::Installing, "Unpacking".into()));
        assert_eq!(found(&stage)[0], "text zls | Unpacking <Installing>");
        // Still there when something else is looked for.
        stage.query = "python".into();
        assert_eq!(found(&stage), ["text zls | Unpacking <Installing>", "get.ruff [Install] ruff | Python · needs Node.js · Python support."]);
        stage.query.clear();
        assert_eq!(found(&stage).len(), 6);
        stage.query = "zig".into();
        stage.work.insert("added:zls".into(), Work::Failed(Doing::Installing, "npm: 404".into()));
        assert_eq!(found(&stage)[0], "get.zls [Try again] zls | npm: 404");
        stage.work.clear();
        stage.config.add(added("zls", "zig", "0.17.1"));
        assert_eq!(found(&stage)[0], "text zls | Zig · needs Node.js · Zig support. <Installed>");
        stage.config.servers[0].version = "0.17.0".into();
        assert_eq!(found(&stage)[0], "get.zls [Update] zls | Zig · needs Node.js · Zig support.");
        stage.query = "klingon".into();
        assert_eq!(found(&stage), ["text No server for “klingon” | "]);
    }

    #[test]
    fn the_manifests_page_is_the_first_one_shown() {
        use serde_json::{Value, json};
        fn of(row: &Row) -> Value {
            let mut item = match row {
                Row::Section { title, subtitle } => json!({ "kind": "section", "title": title, "subtitle": subtitle }),
                Row::Text { title, subtitle } => json!({ "kind": "text", "title": title, "subtitle": subtitle }),
                Row::Button { id, title, subtitle, label } => {
                    json!({ "kind": "button", "id": id, "title": title, "subtitle": subtitle, "label": label })
                }
                Row::Switch { id, title, subtitle, checked } => {
                    json!({ "kind": "switch", "id": id, "title": title, "subtitle": subtitle, "checked": checked })
                }
                Row::Field { id, title, subtitle, value, hint, search } => {
                    json!({ "kind": "input", "id": id, "title": title, "subtitle": subtitle, "value": value, "hint": hint, "search": search })
                }
                Row::Choice { id, title, subtitle, options, chosen } => {
                    json!({ "kind": "choice", "id": id, "title": title, "subtitle": subtitle, "options": options, "chosen": chosen })
                }
                Row::Under(row) => {
                    let mut item = of(row);
                    item["under"] = json!(true);
                    item
                }
                Row::Tagged(..) | Row::Input { .. } | Row::Shaped { .. } => panic!("not on the first page"),
            };
            // As the manifest leaves them out.
            item.as_object_mut().unwrap().retain(|key, value| key == "title" || (*value != json!("") && *value != json!(false)));
            item
        }
        let manifest: Value = serde_json::from_str(include_str!("../plugin.json")).unwrap();
        let declared = manifest["settings"]["items"].as_array().unwrap();
        let shown: Vec<Value> = Stage::default().rows().iter().map(of).collect();
        assert_eq!(declared[crate::OPTIONS.len()..], shown);
    }

    #[test]
    fn a_page_is_one_the_host_takes() {
        // IDs are 1 to 64 characters without spaces, hints under 200 bytes.
        let mut stage = Stage::default();
        let long = "nomicfoundation-solidity-language-server";
        stage.config.add(added(long, "solidity", "1"));
        stage.packages = vec![package(long, "Solidity", "2")];
        stage.query = "solidity".into();
        fn check(row: &Row) {
            match row {
                Row::Tagged(tag, row) => {
                    assert!(tag.len() <= 60);
                    check(row);
                }
                Row::Under(row) => check(row),
                Row::Button { id, .. } | Row::Switch { id, .. } | Row::Choice { id, .. } | Row::Input { id, .. } | Row::Shaped { id, .. } => {
                    assert!((1..=64).contains(&id.len()), "{id}");
                }
                Row::Field { id, hint, .. } => assert!((1..=64).contains(&id.len()) && hint.len() <= 200, "{id}"),
                Row::Text { .. } | Row::Section { .. } => {}
            }
        }
        stage.rows().iter().for_each(check);
        assert_eq!(clean("a\tb\u{1b}[31mc\nd", 100), "a b[31mc d");
        assert_eq!(clean("ééé", 5), "éé");
        assert_eq!(shortened("a language server, for all", 20), "a language server…");
        assert_eq!(shortened("a language server", 17), "a language server");
        assert_eq!(listed(&["a", "b", "c", "d", "e"].map(str::to_owned)), "a, b, c and 2 more");
        assert_eq!(listed(&["a", "b", "c"].map(str::to_owned)), "a, b, c");
    }
}
