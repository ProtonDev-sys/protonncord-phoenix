//! MessageTags: Vencord's plugin of the same name for Phoenix. You save
//! messages as tags, in the table on the settings page or with
//! `/tags-create`, and each tag becomes a slash command of its own that
//! sends its message. `/tags-list`, `/tags-preview` and `/tags-delete` show
//! and remove them, to you alone. A typed `\n` in a message is a line break.
//!
//! Tags an earlier version kept in `tags.json` are taken from there once.

use protoncord_phoenix_api::{
    CONFLICT, CommandReply, Commands, Host, Invocation, LogLevel, PcStr, Plugin, Status, TaskHandle, export_plugin,
    options::{Opt, Options, Row, table_text},
};
use protonncord_plugin_kit::{
    commands::{self, CommandSet, OwnedCommand, OwnedOption, command_name},
    one_line,
    saved::that_fit,
    serde_json::{self, Value},
};
use std::{
    ffi::c_void,
    fs,
    path::Path,
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};

const TITLE: &str = "MessageTags";
const DESCRIPTION: &str = "Saves messages as tags, each sent with a slash command of its own.";
/// Tags were once written in this file, in the plugin's data folder.
const FILE: &str = "tags.json";
const TAGS: &str = "tags";

const OPTIONS: &[Opt] = &[Opt::table(TAGS, "", &["Name", "Message"])];

const CREATE: &str = "tags-create";
const DELETE: &str = "tags-delete";
const LIST: &str = "tags-list";
const PREVIEW: &str = "tags-preview";

/// The commands that manage the tags: name, description, and options as
/// (name, description).
const MANAGE: &[(&str, &str, &[(&str, &str)])] = &[
    (CREATE, "Saves a message as a tag", &[("name", "The tag's name, used as its command"), ("message", "The message the tag sends")]),
    (LIST, "Lists your tags, shown to you alone", &[]),
    (PREVIEW, "Shows a tag's message to you alone", &[("name", "The tag's name")]),
    (DELETE, "Deletes a tag", &[("name", "The tag's name")]),
];

/// Phoenix takes 25 commands from a plugin; the rest are for tags.
const MOST_TAGS: usize = protoncord_phoenix_api::MAX_COMMANDS - MANAGE.len();

/// The longest message a tag keeps: what a command may send.
const MOST_TEXT: usize = protoncord_phoenix_api::MAX_COMMAND_REPLY;

/// A row of the table, as written.
type Written = Vec<String>;

#[derive(Clone, Debug, PartialEq, Eq)]
struct Tag {
    name: String,
    message: String,
}

/// The tags that can be sent, in the table's order.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Tags(Vec<Tag>);

impl Tags {
    /// The tags in the table, and each row that cannot be one, with why. A
    /// row with a cell still empty is one the user is writing.
    fn read(rows: &[Written]) -> (Self, Vec<(String, String)>) {
        let mut tags = Self::default();
        let mut problems = Vec::new();
        for row in rows {
            let cell = |at: usize| row.get(at).map(String::as_str).unwrap_or_default();
            let (name, message) = (tag_name(cell(0)), typed_message(cell(1)));
            if name.is_empty() || message.is_empty() {
                continue;
            }
            match tags.refuses(&name, &message) {
                Some(why) => problems.push((cell(0).trim().to_owned(), why)),
                None => tags.0.push(Tag { name, message }),
            }
        }
        (tags, problems)
    }

    /// Why a tag `name` that sends `message` cannot be added.
    fn refuses(&self, name: &str, message: &str) -> Option<String> {
        if MANAGE.iter().any(|(manage, ..)| *manage == name) {
            Some("That is one of the commands for tags themselves.".into())
        } else if !command_name(name) {
            Some("A name is up to 32 characters: a to z, 0 to 9, - and _.".into())
        } else if self.get(name).is_some() {
            Some("You have a tag of that name.".into())
        } else if message.len() > MOST_TEXT {
            Some("Its message is longer than one can be.".into())
        } else if self.0.len() >= MOST_TAGS {
            Some(format!("There can be {MOST_TAGS} tags."))
        } else {
            None
        }
    }

    fn get(&self, name: &str) -> Option<&Tag> {
        self.0.iter().find(|tag| tag.name == name)
    }

    /// The commands: the four that manage tags, then one per tag.
    fn commands(&self) -> Vec<OwnedCommand> {
        let manage = MANAGE.iter().map(|(name, description, options)| OwnedCommand {
            name: (*name).into(),
            description: (*description).into(),
            options: options
                .iter()
                .map(|(name, description)| OwnedOption { name: (*name).into(), description: (*description).into(), required: true })
                .collect(),
        });
        let tags = self.0.iter().map(|tag| OwnedCommand {
            name: tag.name.clone(),
            description: description(&tag.message),
            options: Vec::new(),
        });
        manage.chain(tags).collect()
    }
}

/// A tag's name as its command has it: `/Good Morning` is `good-morning`.
fn tag_name(written: &str) -> String {
    written.trim().trim_start_matches('/').to_lowercase().split_whitespace().collect::<Vec<_>>().join("-")
}

/// A tag command's description: the start of its message.
fn description(message: &str) -> String {
    let line = one_line(message, 60);
    format!("Sends: {line}")
}

/// A message as typed: a typed `\n` is a line break.
fn typed_message(text: &str) -> String {
    text.trim().replace("\\n", "\n")
}

/// The rows for the tags in a tags file.
fn from_file(text: &str) -> Option<Vec<[String; 2]>> {
    let file: Value = serde_json::from_str(text.strip_prefix('\u{feff}').unwrap_or(text)).ok()?;
    let tags = file.get("tags")?.as_array()?.iter();
    Some(
        tags.filter_map(|tag| {
            let text = |key: &str| tag.get(key).and_then(Value::as_str);
            Some([text("name")?.to_owned(), text("message")?.replace("\r\n", "\n").replace('\n', "\\n")])
        })
        .collect(),
    )
}

struct Shared {
    host: Host,
    commands: Commands,
    options: Options,
    set: CommandSet,
    /// The tags whose names Phoenix or another plugin has a command of.
    taken: Mutex<Vec<String>>,
    /// The commands to be set, after what the user is doing now.
    later: Mutex<Option<TaskHandle>>,
}

impl Shared {
    fn tags(&self) -> Tags {
        Tags::read(&self.options.rows(TAGS)).0
    }

    /// Puts `rows` in the table, from a command.
    fn write(self: &Arc<Self>, rows: &[Written], done: String) -> String {
        if self.options.set_text(TAGS, &table_text(rows)).is_err() {
            return "The tags could not be saved.".into();
        }
        // Phoenix is waiting on the command that changed them.
        self.sync_in(Duration::from_millis(500));
        done
    }

    fn run(self: &Arc<Self>, invocation: &Invocation) -> CommandReply {
        let name = tag_name(invocation.text("name").unwrap_or_default());
        match invocation.name.as_str() {
            CREATE => {
                let written = invocation.text("message").unwrap_or_default().trim().replace('\n', "\\n");
                let mut rows = self.options.rows(TAGS);
                if let Some(why) = refused(&Tags::read(&rows).0, &name, &typed_message(&written)) {
                    return CommandReply::Notice(why);
                }
                let done = format!("Saved the tag {name}. Send it with /{name}.");
                rows.push(vec![name, written]);
                CommandReply::Notice(self.write(&rows, done))
            }
            DELETE => {
                let mut rows = self.options.rows(TAGS);
                let before = rows.len();
                rows.retain(|row| row.first().is_none_or(|own| tag_name(own) != name));
                if rows.len() == before {
                    return CommandReply::Notice(format!("You have no tag named {name}."));
                }
                CommandReply::Notice(self.write(&rows, format!("Deleted the tag {name}.")))
            }
            LIST => CommandReply::Notice(list(&self.tags())),
            PREVIEW => CommandReply::Notice(match self.tags().get(&name) {
                Some(tag) => tag.message.clone(),
                None => format!("You have no tag named {name}."),
            }),
            other => match self.tags().get(other) {
                Some(tag) => CommandReply::Send(tag.message.clone()),
                None => CommandReply::Nothing,
            },
        }
    }

    fn sync_in(self: &Arc<Self>, delay: Duration) {
        let shared = Arc::clone(self);
        let task = self.host.tasks().and_then(|tasks| tasks.after(delay, move || shared.sync()));
        *self.later.lock().unwrap_or_else(PoisonError::into_inner) = task.ok();
    }

    /// Gives Phoenix the commands for the tags as they are now, if they
    /// changed, and names the tags that have none.
    fn sync(self: &Arc<Self>) {
        let (tags, mut problems) = Tags::read(&self.options.rows(TAGS));
        let handler = Arc::clone(self);
        match self.set.sync(self.commands, &tags.commands(), move |invocation| handler.run(invocation)) {
            None => {}
            Some(Ok(())) => self.taken.lock().unwrap_or_else(PoisonError::into_inner).clear(),
            Some(Err(CONFLICT)) => {
                let taken = self.set_those_free(&tags);
                *self.taken.lock().unwrap_or_else(PoisonError::into_inner) = taken;
            }
            Some(Err(status)) => {
                self.host.log(LogLevel::WARN, &format!("could not set the tags' commands ({status})"));
                self.sync_in(Duration::from_secs(10));
            }
        }
        let taken = self.taken.lock().unwrap_or_else(PoisonError::into_inner).clone();
        problems.extend(taken.into_iter().map(|name| (name, "Another command has that name.".to_owned())));
        let rows = problems.into_iter().take(MOST_TAGS).map(|(title, subtitle)| Row::Text { title: one_line(&title, 60), subtitle });
        let _ = self.options.set_extra(rows.collect());
    }

    /// Sets the commands of the tags whose names are free, and returns the
    /// names that are not.
    fn set_those_free(self: &Arc<Self>, tags: &Tags) -> Vec<String> {
        let set = |tags: &Tags| {
            let handler = Arc::clone(self);
            commands::set(self.commands, &tags.commands(), move |invocation| handler.run(invocation))
        };
        let mut free = Tags::default();
        let mut taken = Vec::new();
        for tag in &tags.0 {
            free.0.push(tag.clone());
            if set(&free) == Err(CONFLICT) {
                free.0.pop();
                taken.push(tag.name.clone());
            }
        }
        // The last set may have been refused.
        let _ = set(&free);
        taken
    }

    /// Takes the tags of the file an earlier version kept them in, once.
    fn import(&self, folder: &Path) {
        let file = folder.join(FILE);
        let Ok(text) = fs::read_to_string(&file) else { return };
        let Some(rows) = from_file(&text) else {
            self.host.log(LogLevel::WARN, "tags.json cannot be read; its tags are not used");
            return;
        };
        if self.options.rows(TAGS).is_empty() && !rows.is_empty() {
            let kept = that_fit(&rows);
            if self.options.set_text(TAGS, &table_text(kept)).is_err() {
                self.host.log(LogLevel::WARN, "the tags in tags.json could not be kept");
                return;
            }
            if kept.len() < rows.len() {
                self.options.set_notice(&format!("{} tags did not fit. tags.imported.json has them.", rows.len() - kept.len()));
            }
        }
        let _ = fs::rename(&file, folder.join("tags.imported.json"));
    }
}

/// Why `/tags-create` cannot make a tag, for the user.
fn refused(tags: &Tags, name: &str, message: &str) -> Option<String> {
    if name.is_empty() {
        return Some("A tag needs a name.".into());
    }
    if message.is_empty() {
        return Some("A tag needs a message.".into());
    }
    if tags.get(name).is_some() {
        return Some(format!("You already have a tag named {name}. Delete it with /{DELETE} first."));
    }
    tags.refuses(name, message)
}

fn list(tags: &Tags) -> String {
    if tags.0.is_empty() {
        return format!("You have no tags. Create one with /{CREATE}.");
    }
    tags.0.iter().map(|tag| format!("/{}: {}", tag.name, one_line(&tag.message, 80))).collect::<Vec<_>>().join("\n")
}

struct MessageTags {
    shared: Arc<Shared>,
}

impl Plugin for MessageTags {
    fn new(host: Host) -> Result<Self, Status> {
        let shared = Shared {
            host,
            commands: host.commands()?,
            options: Options::load(host, OPTIONS)?,
            set: CommandSet::default(),
            taken: Mutex::default(),
            later: Mutex::new(None),
        };
        Ok(Self { shared: Arc::new(shared) })
    }

    fn start(&mut self) -> Result<(), Status> {
        let shared = &self.shared;
        shared.import(&shared.host.data_dir()?);
        shared.options.publish(TITLE, DESCRIPTION)?;
        shared.sync();
        let user = (&raw const self.shared).cast_mut().cast();
        // SAFETY: the plugin instance, and the Arc in it, outlive the
        // registration; the host drains events before dropping it.
        unsafe { shared.options.settings().set_handler(Some(on_setting), user) }
    }

    fn stop(&mut self) -> Result<(), Status> {
        self.shared.later.lock().unwrap_or_else(PoisonError::into_inner).take();
        Ok(())
    }
}

unsafe extern "C" fn on_setting(user: *mut c_void, id: PcStr, _channel: u64, value: u8) {
    let _ = std::panic::catch_unwind(|| {
        // SAFETY: the user pointer is the plugin's `Arc<Shared>`.
        let shared = unsafe { &*user.cast::<Arc<Shared>>() };
        if let Ok(id) = unsafe { id.as_str() }
            && shared.options.handle(id, value) == Ok(true)
        {
            shared.sync();
        }
    });
}

export_plugin! {
    type: MessageTags,
    id: "protonncord.message-tags",
    name: "MessageTags",
    version: "0.1.0",
    capabilities: ["commands", "settings", "storage", "tasks"]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rows(rows: &[[&str; 2]]) -> Vec<Written> {
        rows.iter().map(|row| row.map(str::to_owned).to_vec()).collect()
    }

    fn tags(written: &[[&str; 2]]) -> Tags {
        Tags::read(&rows(written)).0
    }

    #[test]
    fn rows_become_tags() {
        let (tags, problems) = Tags::read(&rows(&[["/Good Morning", " good\\nmorning "], ["brb", "be right back"], ["half", ""], ["", "x"]]));
        assert!(problems.is_empty());
        let read: Vec<(&str, &str)> = tags.0.iter().map(|tag| (tag.name.as_str(), tag.message.as_str())).collect();
        assert_eq!(read, [("good-morning", "good\nmorning"), ("brb", "be right back")]);
    }

    #[test]
    fn rows_that_cannot_be_tags_say_why() {
        let long = "x".repeat(MOST_TEXT + 1);
        let (tags, problems) = Tags::read(&rows(&[["ok", "fine"], ["OK", "again"], ["é", "x"], ["tags-list", "x"], ["long", &long]]));
        assert_eq!(tags.0.len(), 1);
        assert_eq!(problems.iter().map(|(name, _)| name.as_str()).collect::<Vec<_>>(), ["OK", "é", "tags-list", "long"]);
        let many: Vec<Written> = (0..40).map(|index| vec![format!("t{index}"), "m".to_owned()]).collect();
        let (tags, problems) = Tags::read(&many);
        assert_eq!((tags.0.len(), problems.len()), (MOST_TAGS, 40 - MOST_TAGS));
    }

    #[test]
    fn an_earlier_file_becomes_rows() {
        let text = r#"{"tags":[{"name":"gm","message":"good\nmorning"},{"name":"nomessage"},{"name":"ok","message":"fine"}]}"#;
        let imported = from_file(text).unwrap();
        assert_eq!(imported, [["gm", "good\\nmorning"], ["ok", "fine"]]);
        let read: Vec<Written> = imported.into_iter().map(Vec::from).collect();
        assert_eq!(Tags::read(&read).0.get("gm").unwrap().message, "good\nmorning");
        assert_eq!(from_file("not json"), None);
    }

    #[test]
    fn each_tag_is_a_command_after_the_four() {
        let commands = tags(&[["brb", "be right back"]]).commands();
        let names: Vec<&str> = commands.iter().map(|command| command.name.as_str()).collect();
        assert_eq!(names, [CREATE, LIST, PREVIEW, DELETE, "brb"]);
        assert_eq!(commands[4].description, "Sends: be right back");
        assert!(commands[4].options.is_empty());
        assert_eq!(commands[0].options.len(), 2);
        assert!(commands.iter().all(|command| commands::command_description(&command.description)));
        let long = description(&"word ".repeat(40));
        assert!(commands::command_description(&long), "{long}");
    }

    #[test]
    fn a_new_tag_needs_a_free_name_and_a_message() {
        let two = tags(&[["brb", "be right back"], ["gm", "good morning"]]);
        assert_eq!(refused(&two, "new", "hello"), None);
        assert!(refused(&two, "gm", "again").unwrap().contains("already have a tag named gm"));
        assert_eq!(refused(&two, "", "x").as_deref(), Some("A tag needs a name."));
        assert_eq!(refused(&two, "new", "").as_deref(), Some("A tag needs a message."));
        assert!(refused(&two, "new!", "x").is_some());
    }

    #[test]
    fn the_list_names_each_tag() {
        assert_eq!(list(&Tags::default()), "You have no tags. Create one with /tags-create.");
        assert_eq!(list(&tags(&[["a", "one"], ["b", "two\\nlines"]])), "/a: one\n/b: two lines");
    }
}
