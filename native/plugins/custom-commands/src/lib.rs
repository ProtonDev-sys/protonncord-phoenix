//! CustomCommands: your own slash commands that send saved text, for
//! Phoenix. They are a table on the settings page: a name, the text it
//! sends and, if anything, a description for Phoenix's command list, which
//! otherwise shows the text. Each `{word}` in the text is an option the
//! command asks for, filled in with what you type, and a typed `\n` is a
//! line break. Commands an earlier version kept in `commands.json` are taken
//! from there once.

use protoncord_phoenix_api::{
    CONFLICT, Command, CommandOption, CommandReply, Host, Invocation, LogLevel, MAX_COMMAND_OPTIONS, MAX_COMMAND_REPLY,
    MAX_COMMANDS, PcStr, Plugin, Status, export_plugin,
    options::{Opt, Options, Row, table_text},
};
use protonncord_plugin_kit::{
    commands::{command_name, set_untaken},
    one_line,
    saved::that_fit,
    serde_json::{self, Value},
};
use std::{
    ffi::c_void,
    fs,
    path::Path,
    sync::{Arc, Mutex, PoisonError, RwLock},
    time::Duration,
};

const TITLE: &str = "CustomCommands";
const DESCRIPTION: &str = "Your own slash commands that send saved text.";
/// Commands were once written in this file, in the plugin's data folder.
const FILE: &str = "commands.json";
const OPTIONS: &[Opt] = &[Opt::table("commands", "", &["/command", "Text to send, {word} is asked for", "Description"])];

/// A command of the table.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Custom {
    name: String,
    description: String,
    text: String,
    /// The options its text names, in order, each once.
    options: Vec<String>,
}

/// The commands of the table, and each that cannot be used and why.
#[derive(Default)]
struct Customs {
    commands: Vec<Custom>,
    problems: Vec<(String, String)>,
}

/// `typed` as Phoenix takes a name: small letters, and `-` for spaces.
fn name_of(typed: &str) -> String {
    typed.trim().trim_start_matches('/').split_whitespace().collect::<Vec<_>>().join("-").to_lowercase()
}

/// The text a cell stands for: `\n` is a line break, and `\\n` those two
/// characters.
fn text_of(cell: &str) -> String {
    cell.split("\\\\n").map(|part| part.replace("\\n", "\n")).collect::<Vec<_>>().join("\\n")
}

/// The cell that stands for `text`.
fn cell_of(text: &str) -> String {
    text.replace("\r\n", "\n").replace("\\n", "\\\\n").replace('\n', "\\n")
}

/// `text` split at each `{word}` in it: `(option, part)`, the option's name
/// or the text as it is. Braces around more than one word, as code has
/// them, are text.
fn parts(text: &str) -> Vec<(bool, String)> {
    let mut parts = Vec::new();
    let mut plain = String::new();
    let mut rest = text;
    while let Some(open) = rest.find('{') {
        plain.push_str(&rest[..open]);
        let after = &rest[open + 1..];
        let word = after
            .find('}')
            .filter(|&close| !after[..close].contains(char::is_whitespace))
            .map(|close| (name_of(&after[..close]), &after[close + 1..]));
        match word.filter(|(word, _)| command_name(word)) {
            Some((word, next)) => {
                parts.push((false, std::mem::take(&mut plain)));
                parts.push((true, word));
                rest = next;
            }
            None => {
                plain.push('{');
                rest = after;
            }
        }
    }
    plain.push_str(rest);
    parts.push((false, plain));
    parts
}

impl Customs {
    /// The commands of the page's table. A row without a name or a text is
    /// one still being written.
    fn new(rows: &[Vec<String>]) -> Self {
        let mut customs = Self::default();
        for row in rows {
            let cell = |at: usize| row.get(at).map_or("", |cell| cell.trim());
            let (name, text) = (name_of(cell(0)), text_of(cell(1)));
            if name.is_empty() || text.trim().is_empty() {
                continue;
            }
            let mut options: Vec<String> = Vec::new();
            for (_, word) in parts(&text).into_iter().filter(|(option, _)| *option) {
                if !options.contains(&word) {
                    options.push(word);
                }
            }
            let problem = if !command_name(&name) {
                "A name is up to 32 characters: a to z, 0 to 9, - and _"
            } else if customs.commands.iter().any(|command| command.name == name) {
                "There is another of this name"
            } else if text.len() > MAX_COMMAND_REPLY || options.len() > MAX_COMMAND_OPTIONS {
                "Its text is too long"
            } else if customs.commands.len() == MAX_COMMANDS {
                "There can be 25 commands"
            } else {
                let description = one_line(if cell(2).is_empty() { &text } else { cell(2) }, 99);
                customs.commands.push(Custom { name, description, text, options });
                continue;
            };
            customs.problems.push((format!("/{name}"), problem.to_owned()));
        }
        customs
    }
}

impl Custom {
    fn run(&self, invocation: &Invocation) -> CommandReply {
        let text: String = parts(&self.text)
            .into_iter()
            .map(|(option, part)| if option { invocation.text(&part).unwrap_or_default().trim().to_owned() } else { part })
            .collect();
        if text.trim().is_empty() {
            CommandReply::Notice("There is nothing to send.".into())
        } else if text.len() > MAX_COMMAND_REPLY {
            CommandReply::Notice("With that filled in it is too long to send.".into())
        } else {
            CommandReply::Send(text)
        }
    }
}

/// The table's rows for the commands in a commands file. Those that were
/// off are left out, and what described an option goes: its name does.
fn from_file(text: &str) -> Option<Vec<[String; 3]>> {
    let file: Value = serde_json::from_str(text.strip_prefix('\u{feff}').unwrap_or(text)).ok()?;
    let mut rows = Vec::new();
    for command in file.get("commands").and_then(Value::as_array)? {
        let text = |key: &str| command.get(key).and_then(Value::as_str).unwrap_or_default().trim().to_owned();
        let row = [text("name"), cell_of(&text("text")), text("description")];
        if command.get("enabled") != Some(&Value::Bool(false)) && !row[0].is_empty() && !row[1].is_empty() {
            rows.push(row);
        }
    }
    Some(rows)
}

/// How long the host keeps the place of a command that went, and a little.
const AGAIN: Duration = Duration::from_secs(12);

/// The commands Phoenix was given, and the places of those it refused.
type Offered = (Vec<Custom>, Vec<usize>);

struct Shared {
    host: Host,
    options: Options,
    commands: RwLock<Arc<Vec<Custom>>>,
    offered: Mutex<Option<Offered>>,
}

impl Shared {
    /// Gives Phoenix the commands as the table has them now, and names
    /// those it cannot have. `again` tries once more later when there is no
    /// room: each change takes new places while the old ones are kept a
    /// while.
    fn read(self: &Arc<Self>, again: bool) {
        let mut customs = Customs::new(&self.options.rows("commands"));
        *self.commands.write().unwrap_or_else(PoisonError::into_inner) = Arc::new(customs.commands.clone());
        // What one sends is looked up when it runs, so Phoenix is told only
        // of what it lists.
        let listed: Vec<Custom> = customs.commands.iter().map(|command| Custom { text: String::new(), ..command.clone() }).collect();
        let offered = self.offered.lock().unwrap_or_else(PoisonError::into_inner).take().filter(|(before, _)| *before == listed);
        let taken = match offered {
            Some((_, taken)) => Ok(taken),
            None => self.offer(&customs.commands),
        };
        match taken {
            Ok(taken) => {
                let names = taken.iter().map(|&at| format!("/{}", customs.commands[at].name));
                customs.problems.extend(names.map(|name| (name, "Discord or another plugin has this command".to_owned())));
                *self.offered.lock().unwrap_or_else(PoisonError::into_inner) = Some((listed, taken));
            }
            Err(status) => {
                self.host.log(LogLevel::WARN, &format!("could not set the commands: status {status}"));
                let shared = Arc::clone(self);
                if again && let Ok(task) = self.host.tasks().and_then(|tasks| tasks.after(AGAIN, move || shared.read(false))) {
                    task.detach();
                }
            }
        }
        let problems = customs.problems.into_iter().map(|(name, why)| Row::Text { title: one_line(&name, 40), subtitle: why });
        let _ = self.options.set_extra(problems.collect());
    }

    /// Lists `customs` among Phoenix's commands, and gives the places of
    /// those whose names are taken.
    fn offer(self: &Arc<Self>, customs: &[Custom]) -> Result<Vec<usize>, Status> {
        let commands = self.host.commands()?;
        if customs.is_empty() {
            return commands.clear().map(|()| Vec::new());
        }
        let options: Vec<Vec<CommandOption<'_>>> = customs
            .iter()
            .map(|custom| custom.options.iter().map(|word| CommandOption::text(word, "Goes in the text", true)).collect())
            .collect();
        let list: Vec<Command<'_>> = customs
            .iter()
            .zip(&options)
            .map(|(custom, options)| Command { name: &custom.name, description: &custom.description, options })
            .collect();
        let shared = Arc::clone(self);
        let run = move |invocation: &Invocation| {
            let commands = Arc::clone(&shared.commands.read().unwrap_or_else(PoisonError::into_inner));
            commands.iter().find(|command| command.name == invocation.name).map_or(CommandReply::Nothing, |command| command.run(invocation))
        };
        match set_untaken(commands, &list, run) {
            // Every one of them is: those listed before go.
            Err(CONFLICT) => commands.clear().map(|()| (0..customs.len()).collect()),
            done => done,
        }
    }

    /// Takes the commands of the file an earlier version kept them in, once.
    fn import(&self, folder: &Path) {
        let file = folder.join(FILE);
        let Ok(text) = fs::read_to_string(&file) else { return };
        let Some(rows) = from_file(&text) else {
            self.host.log(LogLevel::WARN, "commands.json cannot be read; its commands are not used");
            return;
        };
        if self.options.rows("commands").is_empty() && !rows.is_empty() {
            let kept = that_fit(&rows);
            if self.options.set_text("commands", &table_text(kept)).is_err() {
                self.host.log(LogLevel::WARN, "the commands in commands.json could not be kept");
                return;
            }
            if kept.len() < rows.len() {
                self.options.set_notice(&format!("{} commands did not fit. commands.imported.json has them.", rows.len() - kept.len()));
            }
        }
        let _ = fs::rename(&file, folder.join("commands.imported.json"));
    }
}

struct CustomCommands {
    shared: Arc<Shared>,
}

impl Plugin for CustomCommands {
    fn new(host: Host) -> Result<Self, Status> {
        let shared = Shared { host, options: Options::load(host, OPTIONS)?, commands: RwLock::default(), offered: Mutex::default() };
        Ok(Self { shared: Arc::new(shared) })
    }

    fn start(&mut self) -> Result<(), Status> {
        let shared = &self.shared;
        shared.options.publish(TITLE, DESCRIPTION)?;
        if let Ok(folder) = shared.host.data_dir() {
            shared.import(&folder);
        }
        shared.read(true);
        let user = (&raw const self.shared).cast_mut().cast();
        // SAFETY: the plugin instance, and the Arc in it, outlive the
        // registration; the host drains events before dropping it.
        unsafe { shared.options.settings().set_handler(Some(on_event), user) }
    }
}

unsafe extern "C" fn on_event(user: *mut c_void, id: PcStr, _channel: u64, value: u8) {
    let _ = std::panic::catch_unwind(|| {
        // SAFETY: the user pointer is the plugin's `Arc<Shared>`.
        let shared = unsafe { &*user.cast::<Arc<Shared>>() };
        if let Ok(id) = unsafe { id.as_str() }
            && shared.options.handle(id, value) == Ok(true)
        {
            shared.read(true);
        }
    });
}

export_plugin! {
    type: CustomCommands,
    id: "protonncord.custom-commands",
    name: "CustomCommands",
    version: "0.1.0",
    capabilities: ["commands", "settings", "storage", "tasks"]
}

#[cfg(test)]
mod tests {
    use super::*;
    use protoncord_phoenix_api::OptionValue;

    fn customs(rows: &[[&str; 3]]) -> Customs {
        Customs::new(&rows.iter().map(|row| row.map(str::to_owned).to_vec()).collect::<Vec<_>>())
    }

    fn invoke(command: &Custom, options: &[(&str, &str)]) -> CommandReply {
        command.run(&Invocation {
            channel: 0,
            name: command.name.clone(),
            options: options.iter().map(|(name, value)| ((*name).into(), OptionValue::Text((*value).into()))).collect(),
        })
    }

    #[test]
    fn a_row_is_a_command() {
        let read = customs(&[["/Hello There", "Hello, {Who}!\\nAnd {who} again", ""], ["bye", "Goodbye", "Says goodbye"], ["half", "", ""], ["", "x", ""]]);
        assert_eq!(read.problems, []);
        let [hello, bye] = &read.commands[..] else { panic!("{:?}", read.commands) };
        assert_eq!((hello.name.as_str(), hello.options.as_slice()), ("hello-there", &["who".to_owned()][..]));
        assert_eq!(hello.description, "Hello, {Who}! And {who} again");
        assert_eq!(bye.description, "Says goodbye");
        assert_eq!(invoke(hello, &[("who", " Sam ")]), CommandReply::Send("Hello, Sam!\nAnd Sam again".into()));
        assert_eq!(invoke(bye, &[]), CommandReply::Send("Goodbye".into()));
    }

    #[test]
    fn options_come_from_the_text() {
        let words = |text: &str| parts(text).into_iter().filter(|(option, _)| *option).map(|(_, word)| word).collect::<Vec<_>>();
        assert_eq!(words("{a} and {b-2}, {a} again, {} {two words} {é} {c"), ["a", "b-2", "a", "two-words"]);
        assert_eq!(words("{{x}} ¯\\_(ツ)_/¯"), ["x"]);
        for text in ["{ \"a\": 1 }", "{é} {} {c", "no options"] {
            assert_eq!(parts(text), [(false, text.to_owned())]);
        }
    }

    #[test]
    fn one_that_cannot_be_used_is_named_and_the_others_kept() {
        let read = customs(&[["ok", "fine", ""], ["naïve", "x", ""], ["OK", "twice", ""], ["last", "too", ""]]);
        assert_eq!(read.commands.iter().map(|command| command.name.as_str()).collect::<Vec<_>>(), ["ok", "last"]);
        let [(first, _), (second, why)] = &read.problems[..] else { panic!("{:?}", read.problems) };
        assert_eq!((first.as_str(), second.as_str(), why.as_str()), ("/naïve", "/ok", "There is another of this name"));
        let names: Vec<String> = (0..30).map(|index| format!("c{index}")).collect();
        let many: Vec<[&str; 3]> = names.iter().map(|name| [name.as_str(), "t", ""]).collect();
        let many = customs(&many);
        assert_eq!((many.commands.len(), many.problems.len()), (MAX_COMMANDS, 5));
    }

    #[test]
    fn nothing_and_too_much_are_not_sent() {
        let read = customs(&[["x", "{a}", ""]]);
        assert!(matches!(invoke(&read.commands[0], &[("a", " ")]), CommandReply::Notice(_)));
        assert!(matches!(invoke(&read.commands[0], &[("a", &"x".repeat(4001))]), CommandReply::Notice(_)));
    }

    #[test]
    fn a_commands_file_becomes_rows() {
        let file = r#"{"commands":[
            {"name":"hello","description":"Greets someone","text":"Hello,\n{who}!","options":{"who":"Who to greet"}},
            {"name":"off","text":"x","enabled":false},
            {"name":"bare","text":"y"},
            {"name":"empty","text":" "}
        ]}"#;
        let rows = from_file(file).unwrap();
        assert_eq!(rows, [["hello", "Hello,\\n{who}!", "Greets someone"], ["bare", "y", ""]].map(|row| row.map(str::to_owned)));
        let read = Customs::new(&rows.into_iter().map(Vec::from).collect::<Vec<_>>());
        assert_eq!(invoke(&read.commands[0], &[("who", "Sam")]), CommandReply::Send("Hello,\nSam!".into()));
        for text in ["C:\\new", "one\ntwo", "a\\n\nb"] {
            assert_eq!(text_of(&cell_of(text)), text);
        }
        assert_eq!(parts("{Who} { a } {a b} {c").iter().filter(|(option, _)| *option).map(|(_, word)| word.as_str()).collect::<Vec<_>>(), ["who"]);
        assert_eq!(from_file("nope"), None);
        assert_eq!(from_file("{}"), None);
        assert_eq!(from_file("\u{feff}{\"commands\":[]}"), Some(Vec::new()));
    }
}
