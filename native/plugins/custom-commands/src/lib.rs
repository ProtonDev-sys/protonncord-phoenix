//! CustomCommands: your own slash commands that send saved text, for
//! Phoenix. They are written in `commands.json` in the plugin's data
//! folder, which the settings page opens in Notepad:
//!
//! ```json
//! {
//!   "commands": [
//!     {
//!       "name": "hello",
//!       "description": "Greets someone",
//!       "text": "Hello, {who}!",
//!       "options": { "who": "Who to greet" }
//!     }
//!   ]
//! }
//! ```
//!
//! `name` and `text` are needed. Each `{word}` in the text is an option the
//! command asks for, filled in with what you type; `options` describes them.
//! `description` and `enabled` (default true) are not needed. Saved changes
//! apply within seconds.

use protoncord_phoenix_api::{
    CommandReply, Commands, Desktop, Host, Invocation, LogLevel, PcStr, Plugin, Status, TaskHandle, TimerAction,
    export_plugin,
    options::{Options, Row},
};
use protonncord_plugin_kit::{
    commands::{CommandSet, OwnedCommand, OwnedOption, command_description, command_name},
    one_line,
    serde_json::{self, Value},
};
use std::{
    ffi::c_void,
    fs::{self, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, PoisonError, RwLock},
    time::{Duration, SystemTime},
};

const TITLE: &str = "CustomCommands";
const DESCRIPTION: &str = "Your own slash commands that send saved text.";
const FILE: &str = "commands.json";
/// The largest file read.
const FILE_LIMIT: u64 = 1024 * 1024;
/// A command without a description of its own gets this.
const DEFAULT_DESCRIPTION: &str = "Sends saved text";

/// The file written when there is none: one example, switched off.
const STARTER: &str = r#"{
  "commands": [
    {
      "name": "hello",
      "description": "Greets someone",
      "text": "Hello, {who}!",
      "options": { "who": "Who to greet" },
      "enabled": false
    }
  ]
}
"#;

/// A command from the file.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Custom {
    name: String,
    description: String,
    text: String,
    /// The options, in the order the text first names them, with their
    /// descriptions.
    options: Vec<(String, String)>,
}

/// The commands the file holds, and the first thing wrong with it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Customs {
    commands: Vec<Custom>,
    problem: Option<String>,
}

/// The `{word}` options `text` names, each once, in order.
fn placeholders(text: &str) -> Vec<&str> {
    let mut found: Vec<&str> = Vec::new();
    let mut rest = text;
    while let Some(open) = rest.find('{') {
        rest = &rest[open + 1..];
        let Some(close) = rest.find('}') else { break };
        let word = &rest[..close];
        if command_name(word) && !found.contains(&word) {
            found.push(word);
        }
        if !word.contains('{') {
            rest = &rest[close + 1..];
        }
    }
    found
}

/// `text` with each `{word}` it names replaced by that option's value.
fn fill(text: &str, value: impl Fn(&str) -> String) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(open) = rest.find('{') {
        out.push_str(&rest[..open]);
        let after = &rest[open + 1..];
        match after.find('}') {
            Some(close) if command_name(&after[..close]) => {
                out.push_str(&value(&after[..close]));
                rest = &after[close + 1..];
            }
            _ => {
                out.push('{');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

impl Customs {
    fn parse(text: &str) -> Self {
        let value: Value = match serde_json::from_str(text) {
            Ok(value) => value,
            Err(error) => return Self::failed(format!("{FILE} is not JSON: {error}")),
        };
        let Some(entries) = value.get("commands").and_then(Value::as_array) else {
            return Self::failed(format!("{FILE} has no \"commands\" list."));
        };
        let mut customs = Self::default();
        for (index, entry) in entries.iter().enumerate() {
            if entry.get("enabled").and_then(Value::as_bool) == Some(false) {
                continue;
            }
            match custom(entry, &customs.commands) {
                Ok(command) if customs.commands.len() < protoncord_phoenix_api::MAX_COMMANDS => {
                    customs.commands.push(command)
                }
                Ok(command) => customs.note(format!(
                    "/{} is left out: there can be at most {} commands.",
                    command.name,
                    protoncord_phoenix_api::MAX_COMMANDS
                )),
                Err(problem) => customs.note(format!("Command {} is left out: {problem}", index + 1)),
            }
        }
        customs
    }

    fn failed(problem: String) -> Self {
        Self { commands: Vec::new(), problem: Some(problem) }
    }

    /// Keeps the first problem found.
    fn note(&mut self, problem: String) {
        self.problem.get_or_insert(problem);
    }

    fn commands(&self) -> Vec<OwnedCommand> {
        self.commands
            .iter()
            .map(|command| OwnedCommand {
                name: command.name.clone(),
                description: command.description.clone(),
                options: command
                    .options
                    .iter()
                    .map(|(name, description)| OwnedOption { name: name.clone(), description: description.clone(), required: true })
                    .collect(),
            })
            .collect()
    }

    fn run(&self, invocation: &Invocation) -> CommandReply {
        let Some(command) = self.commands.iter().find(|command| command.name == invocation.name) else {
            return CommandReply::Nothing;
        };
        let text = fill(&command.text, |name| invocation.text(name).unwrap_or_default().trim().to_owned());
        if text.trim().is_empty() {
            CommandReply::Notice(format!("/{} has nothing to send.", command.name))
        } else if text.len() > protoncord_phoenix_api::MAX_COMMAND_REPLY {
            CommandReply::Notice(format!(
                "/{} would send more than {} bytes.",
                command.name,
                protoncord_phoenix_api::MAX_COMMAND_REPLY
            ))
        } else {
            CommandReply::Send(text)
        }
    }
}

/// One command of the file, checked against those before it.
fn custom(entry: &Value, before: &[Custom]) -> Result<Custom, String> {
    let name = entry.get("name").and_then(Value::as_str).ok_or("it has no \"name\".")?.trim().trim_start_matches('/');
    if !command_name(name) {
        return Err(format!("\"{name}\" is not a name Discord takes: use 1 to 32 small letters, digits, - and _."));
    }
    if before.iter().any(|command| command.name == name) {
        return Err(format!("/{name} is named twice."));
    }
    let description = entry.get("description").and_then(Value::as_str).map_or(DEFAULT_DESCRIPTION, str::trim);
    if !command_description(description) {
        return Err(format!("/{name}'s description must be 1 to 100 characters on one line."));
    }
    let text = entry.get("text").and_then(Value::as_str).ok_or_else(|| format!("/{name} has no \"text\"."))?;
    if text.trim().is_empty() {
        return Err(format!("/{name}'s text is empty."));
    }
    if text.len() > protoncord_phoenix_api::MAX_COMMAND_REPLY {
        return Err(format!("/{name}'s text is longer than {} bytes.", protoncord_phoenix_api::MAX_COMMAND_REPLY));
    }
    let described = entry.get("options");
    let mut options = Vec::new();
    for option in placeholders(text) {
        let description = described.and_then(|options| options.get(option)).and_then(Value::as_str).map(str::trim);
        let description = match description {
            Some(description) if command_description(description) => description.to_owned(),
            Some(_) => return Err(format!("the description of /{name}'s {{{option}}} must be 1 to 100 characters on one line.")),
            None => format!("Fills in {{{option}}}"),
        };
        options.push((option.to_owned(), description));
    }
    if options.len() > protoncord_phoenix_api::MAX_COMMAND_OPTIONS {
        return Err(format!("/{name} names more than {} options.", protoncord_phoenix_api::MAX_COMMAND_OPTIONS));
    }
    Ok(Custom { name: name.to_owned(), description: description.to_owned(), text: text.to_owned(), options })
}

/// A file's size and time, or `None` while there is no such file.
type Stamp = Option<(u64, Option<SystemTime>)>;

struct Shared {
    host: Host,
    commands: Commands,
    options: Options,
    desktop: Desktop,
    path: PathBuf,
    customs: RwLock<Arc<Customs>>,
    set: CommandSet,
    /// The file's stamp when the timer last looked.
    seen: Mutex<Option<Stamp>>,
}

impl Shared {
    fn customs(&self) -> Arc<Customs> {
        Arc::clone(&self.customs.read().unwrap_or_else(PoisonError::into_inner))
    }

    /// Whether the file is another than when this was last asked, by its
    /// size and time; the first asking always says so.
    fn file_changed(&self) -> bool {
        let stamp = fs::metadata(&self.path).ok().map(|meta| (meta.len(), meta.modified().ok()));
        self.seen.lock().unwrap_or_else(PoisonError::into_inner).replace(stamp) != Some(stamp)
    }

    /// Reads the file again, gives Phoenix its commands and shows them.
    fn reload(self: &Arc<Self>) {
        let mut customs = match read(&self.path) {
            Ok(Some(text)) => Customs::parse(&text),
            Ok(None) => Customs::default(),
            Err(problem) => Customs::failed(problem.into()),
        };
        let handler = Arc::clone(self);
        match self.set.sync(self.commands, &customs.commands(), move |invocation| handler.customs().run(invocation)) {
            None | Some(Ok(())) => {}
            Some(Err(protoncord_phoenix_api::CONFLICT)) => {
                customs.problem =
                    Some("One of the names is already a command, of Discord's or another plugin's, so none are in the list.".into());
                customs.commands.clear();
            }
            Some(Err(status)) => {
                self.host.log(LogLevel::WARN, &format!("could not set the commands ({status})"));
                // Tried again on the next change of the file.
                self.set.forget();
            }
        }
        self.show(&customs);
        *self.customs.write().unwrap_or_else(PoisonError::into_inner) = Arc::new(customs);
    }

    fn show(&self, customs: &Customs) {
        let active = match customs.commands.len() {
            0 => "None active".to_owned(),
            1 => "1 command".to_owned(),
            count => format!("{count} commands"),
        };
        let mut rows = vec![
            Row::Section { title: "Commands".into(), subtitle: String::new() },
            Row::Button { id: "edit".into(), title: FILE.into(), subtitle: active, label: "Edit commands".into() },
        ];
        if let Some(problem) = &customs.problem {
            rows.push(Row::Text { title: "Commands file".into(), subtitle: problem.clone() });
        }
        rows.extend(customs.commands.iter().map(|command| Row::Text {
            title: format!("/{}", command.name),
            subtitle: one_line(&command.text, 80),
        }));
        let _ = self.options.set_extra(rows);
    }

    /// Opens the file in Notepad, writing the starter first if there is
    /// none.
    fn edit(&self) {
        let opened = write_starter(&self.path).is_ok() && self.desktop.edit_file(FILE).is_ok();
        self.options.set_notice(if opened { "" } else { "Could not open commands.json." });
    }
}

/// The file's text, or `None` while there is no file.
fn read(path: &Path) -> Result<Option<String>, &'static str> {
    let file = match fs::File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err("Could not read commands.json."),
    };
    let mut bytes = Vec::new();
    file.take(FILE_LIMIT + 1).read_to_end(&mut bytes).map_err(|_| "Could not read commands.json.")?;
    if bytes.len() as u64 > FILE_LIMIT {
        return Err("commands.json is larger than 1 MB.");
    }
    let text = String::from_utf8(bytes).map_err(|_| "commands.json is not UTF-8 text.")?;
    Ok(Some(text.strip_prefix('\u{feff}').map(str::to_owned).unwrap_or(text)))
}

fn write_starter(path: &Path) -> io::Result<()> {
    if let Some(folder) = path.parent() {
        fs::create_dir_all(folder)?;
    }
    match OpenOptions::new().create_new(true).write(true).open(path) {
        Ok(mut file) => file.write_all(STARTER.as_bytes()),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => Ok(()),
        Err(error) => Err(error),
    }
}

struct CustomCommands {
    shared: Arc<Shared>,
    timer: Option<TaskHandle>,
}

impl Plugin for CustomCommands {
    fn new(host: Host) -> Result<Self, Status> {
        let shared = Shared {
            host,
            commands: host.commands()?,
            options: Options::load(host, &[])?,
            desktop: host.desktop()?,
            path: host.data_dir()?.join(FILE),
            customs: RwLock::new(Arc::new(Customs::default())),
            set: CommandSet::default(),
            seen: Mutex::new(None),
        };
        Ok(Self { shared: Arc::new(shared), timer: None })
    }

    fn start(&mut self) -> Result<(), Status> {
        let shared = &self.shared;
        if write_starter(&shared.path).is_err() {
            shared.host.log(LogLevel::WARN, "could not write the starter commands.json");
        }
        shared.options.publish(TITLE, DESCRIPTION)?;
        shared.file_changed();
        shared.reload();
        let user = (&raw const self.shared).cast_mut().cast();
        // SAFETY: the plugin instance, and the Arc in it, outlive the
        // registration; the host drains events before dropping it.
        unsafe { shared.options.settings().set_handler(Some(on_event), user)? };
        // Saved edits to the file apply without a reload button.
        let watcher = Arc::clone(shared);
        self.timer = Some(shared.host.tasks()?.every(Duration::from_secs(1), Duration::from_secs(1), move || {
            if watcher.file_changed() {
                watcher.reload();
            }
            TimerAction::Continue
        })?);
        Ok(())
    }

    fn stop(&mut self) -> Result<(), Status> {
        self.timer = None;
        Ok(())
    }
}

unsafe extern "C" fn on_event(user: *mut c_void, id: PcStr, _channel: u64, _value: u8) {
    let _ = std::panic::catch_unwind(|| {
        // SAFETY: the user pointer is the plugin's `Arc<Shared>`.
        let shared = unsafe { &*user.cast::<Arc<Shared>>() };
        if unsafe { id.as_str() } == Ok("edit") {
            shared.edit();
        }
    });
}

export_plugin! {
    type: CustomCommands,
    id: "protonncord.custom-commands",
    name: "CustomCommands",
    version: "0.1.0",
    capabilities: ["commands", "settings", "storage", "desktop", "tasks"]
}

#[cfg(test)]
mod tests {
    use super::*;
    use protoncord_phoenix_api::OptionValue;

    fn invoke(customs: &Customs, name: &str, options: &[(&str, &str)]) -> CommandReply {
        customs.run(&Invocation {
            channel: 0,
            name: name.into(),
            options: options.iter().map(|(name, value)| ((*name).into(), OptionValue::Text((*value).into()))).collect(),
        })
    }

    #[test]
    fn the_starter_example_is_off() {
        let customs = Customs::parse(STARTER);
        assert_eq!(customs, Customs::default());
        let on = STARTER.replace("\"enabled\": false", "\"enabled\": true");
        let customs = Customs::parse(&on);
        assert_eq!(customs.problem, None);
        assert_eq!(customs.commands[0].options, [("who".to_owned(), "Who to greet".to_owned())]);
        assert_eq!(invoke(&customs, "hello", &[("who", " Sam ")]), CommandReply::Send("Hello, Sam!".into()));
    }

    #[test]
    fn options_come_from_the_text() {
        assert_eq!(placeholders("{a} and {b-2}, {a} again, {Not} {} {two words} {c"), ["a", "b-2"]);
        assert_eq!(placeholders("{{x}}"), ["x"]);
        assert_eq!(fill("{a}+{b} {Not} {c", |name| name.to_uppercase()), "A+B {Not} {c");
        assert_eq!(fill("{{x}}", |_| "1".into()), "{1}");
        let customs = Customs::parse(r#"{"commands":[{"name":"say","text":"{what} said {who}"}]}"#);
        let command = &customs.commands[0];
        assert_eq!(command.description, DEFAULT_DESCRIPTION);
        assert_eq!(command.options, [("what".into(), "Fills in {what}".into()), ("who".into(), "Fills in {who}".into())]);
        let owned = customs.commands();
        assert!(owned[0].options.iter().all(|option| option.required));
    }

    #[test]
    fn a_wrong_command_is_left_out_and_named() {
        let text = r#"{"commands":[
            {"name":"ok","text":"fine"},
            {"name":"Bad Name","text":"x"},
            {"name":"ok","text":"twice"},
            {"name":"empty","text":"  "},
            {"name":"long","description":"x","text":"{y}","options":{"y":"two\nlines"}}
        ]}"#;
        let customs = Customs::parse(text);
        assert_eq!(customs.commands.len(), 1);
        assert_eq!(
            customs.problem.as_deref(),
            Some("Command 2 is left out: \"Bad Name\" is not a name Discord takes: use 1 to 32 small letters, digits, - and _.")
        );
        assert!(Customs::parse("nope").problem.unwrap().starts_with("commands.json is not JSON"));
        assert_eq!(Customs::parse("{}").problem.as_deref(), Some("commands.json has no \"commands\" list."));
        let many: Vec<String> = (0..30).map(|index| format!(r#"{{"name":"c{index}","text":"t"}}"#)).collect();
        let customs = Customs::parse(&format!(r#"{{"commands":[{}]}}"#, many.join(",")));
        assert_eq!(customs.commands.len(), 25);
        assert_eq!(customs.problem.as_deref(), Some("/c25 is left out: there can be at most 25 commands."));
    }

    #[test]
    fn unknown_commands_send_nothing() {
        let customs = Customs::parse(r#"{"commands":[{"name":"x","text":"{a}"}]}"#);
        assert_eq!(invoke(&customs, "other", &[]), CommandReply::Nothing);
        assert!(matches!(invoke(&customs, "x", &[("a", " ")]), CommandReply::Notice(_)));
    }

    #[test]
    fn the_file_is_written_once_and_read_back() {
        let folder = std::env::temp_dir().join(format!("custom-commands-test-{}", std::process::id()));
        let path = folder.join(FILE);
        let _ = fs::remove_dir_all(&folder);
        assert_eq!(read(&path), Ok(None));
        write_starter(&path).unwrap();
        fs::write(&path, format!("\u{feff}{STARTER}")).unwrap();
        write_starter(&path).unwrap();
        assert_eq!(read(&path).unwrap().as_deref(), Some(STARTER));
        fs::write(&path, [0xff, 0xfe]).unwrap();
        assert_eq!(read(&path), Err("commands.json is not UTF-8 text."));
        let _ = fs::remove_dir_all(&folder);
    }
}
