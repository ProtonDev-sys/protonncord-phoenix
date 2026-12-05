//! MessageTags: Vencord's plugin of the same name for Phoenix. You save
//! messages as tags with `/tags-create`, and each tag becomes a slash
//! command of its own that sends its message. `/tags-list`,
//! `/tags-preview` and `/tags-delete` show and remove them, to you alone.
//!
//! The tags are kept in `tags.json` in the plugin's data folder.

use protoncord_phoenix_api::{
    CommandReply, Commands, Host, Invocation, LogLevel, Plugin, Status, TaskHandle, TimerAction, export_plugin,
    options::{Options, Row},
};
use protonncord_plugin_kit::{
    commands::{CommandSet, OwnedCommand, OwnedOption, command_name},
    one_line,
    serde_json::{self, Value, json},
};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};

const TITLE: &str = "MessageTags";
const DESCRIPTION: &str = "Saves messages as tags, each sent with a slash command of its own.";
const FILE: &str = "tags.json";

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

#[derive(Clone, Debug, PartialEq, Eq)]
struct Tag {
    name: String,
    message: String,
}

/// The tags, by name.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Tags(Vec<Tag>);

impl Tags {
    fn parse(text: &str) -> Self {
        let Ok(value) = serde_json::from_str::<Value>(text) else { return Self::default() };
        let mut tags = Self::default();
        for tag in value.get("tags").and_then(Value::as_array).into_iter().flatten() {
            if let (Some(name), Some(message)) =
                (tag.get("name").and_then(Value::as_str), tag.get("message").and_then(Value::as_str))
                && usable_name(name)
                && tags.get(name).is_none()
                && tags.0.len() < MOST_TAGS
            {
                tags.0.push(Tag { name: name.to_owned(), message: message.to_owned() });
            }
        }
        tags.0.sort_by(|a, b| a.name.cmp(&b.name));
        tags
    }

    fn text(&self) -> String {
        let tags: Vec<Value> = self.0.iter().map(|tag| json!({ "name": tag.name, "message": tag.message })).collect();
        serde_json::to_string_pretty(&json!({ "tags": tags })).unwrap_or_default()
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

/// A tag command's description: the start of its message.
fn description(message: &str) -> String {
    let line = one_line(message, 60);
    format!("Sends: {line}")
}

/// A tag's name the plugin takes: one Phoenix takes as a command's, other
/// than the four that manage tags.
fn usable_name(name: &str) -> bool {
    command_name(name) && !MANAGE.iter().any(|(manage, _, _)| *manage == name)
}

/// A message as typed: a typed `\n` is a line break.
fn typed_message(text: &str) -> String {
    text.trim().replace("\\n", "\n")
}

struct Shared {
    host: Host,
    commands: Commands,
    options: Options,
    path: PathBuf,
    tags: Mutex<Tags>,
    set: CommandSet,
    /// Why the tags' commands are not in Phoenix's list, if they are not.
    problem: Mutex<Option<String>>,
}

impl Shared {
    fn tags(&self) -> Tags {
        self.tags.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// Changes the tags by `change` and saves them, answering what it
    /// says. The commands follow on the timer: Phoenix is waiting on the
    /// command that changed them.
    fn change(&self, change: impl FnOnce(&Tags) -> Result<(Tags, String), String>) -> String {
        let mut tags = self.tags.lock().unwrap_or_else(PoisonError::into_inner);
        let (changed, answer) = match change(&tags) {
            Ok(changed) => changed,
            Err(answer) => return answer,
        };
        if save(&self.path, &changed).is_err() {
            return "The tags could not be saved.".into();
        }
        *tags = changed;
        answer
    }

    fn run(&self, invocation: &Invocation) -> CommandReply {
        let name = invocation.text("name").map(|name| name.trim().trim_start_matches('/').to_lowercase());
        let name = name.as_deref().unwrap_or_default();
        match invocation.name.as_str() {
            CREATE => {
                let message = typed_message(invocation.text("message").unwrap_or_default());
                CommandReply::Notice(self.change(|tags| create(tags, name, &message)))
            }
            DELETE => CommandReply::Notice(self.change(|tags| delete(tags, name))),
            LIST => CommandReply::Notice(list(&self.tags())),
            PREVIEW => CommandReply::Notice(match self.tags().get(name) {
                Some(tag) => tag.message.clone(),
                None => format!("You have no tag named {name}."),
            }),
            other => match self.tags().get(other) {
                Some(tag) => CommandReply::Send(tag.message.clone()),
                None => CommandReply::Nothing,
            },
        }
    }

    /// Gives Phoenix the commands for the tags as they are now, if they
    /// changed, and shows the tags on the settings page.
    fn sync(self: &Arc<Self>) {
        let tags = self.tags();
        let handler = Arc::clone(self);
        let tried = self.set.sync(self.commands, &tags.commands(), move |invocation| handler.run(invocation));
        match tried {
            None => return,
            Some(Ok(())) => self.set_problem(None),
            Some(Err(protoncord_phoenix_api::CONFLICT)) => {
                // A tag has the name of a command Phoenix or another
                // plugin has: the others still work.
                self.set_problem(Some(
                    "A tag has the name of another command, so the tags are not in the list. Delete it with /tags-delete.",
                ));
                let manage = Tags::default();
                let handler = Arc::clone(self);
                let _ = protonncord_plugin_kit::commands::set(self.commands, &manage.commands(), move |invocation| {
                    handler.run(invocation)
                });
            }
            Some(Err(status)) => {
                self.host.log(LogLevel::WARN, &format!("could not set the tags' commands ({status})"));
                return;
            }
        }
        self.show(&tags);
    }

    fn set_problem(&self, problem: Option<&str>) {
        *self.problem.lock().unwrap_or_else(PoisonError::into_inner) = problem.map(str::to_owned);
    }

    fn show(&self, tags: &Tags) {
        let mut rows = vec![Row::Section { title: "Tags".into(), subtitle: String::new() }];
        if let Some(problem) = &*self.problem.lock().unwrap_or_else(PoisonError::into_inner) {
            rows.push(Row::Text { title: "Not in the list".into(), subtitle: problem.clone() });
        }
        if tags.0.is_empty() {
            rows.push(Row::Text { title: "No tags yet".into(), subtitle: format!("Create one with /{CREATE}") });
        }
        rows.extend(tags.0.iter().map(|tag| Row::Text { title: format!("/{}", tag.name), subtitle: one_line(&tag.message, 80) }));
        rows.push(Row::Section { title: "Commands".into(), subtitle: String::new() });
        rows.extend(MANAGE.iter().map(|(name, description, _)| Row::Text {
            title: format!("/{name}"),
            subtitle: (*description).to_owned(),
        }));
        let _ = self.options.set_extra(rows);
    }
}

/// `tags` with a new tag, and what to tell the user; or why not.
fn create(tags: &Tags, name: &str, message: &str) -> Result<(Tags, String), String> {
    if !usable_name(name) {
        return Err(format!(
            "\"{name}\" cannot be a tag's name. Use 1 to 32 small letters, digits, - and _, other than {CREATE}, {LIST}, {PREVIEW} and {DELETE}."
        ));
    }
    if message.is_empty() {
        return Err("A tag needs a message.".into());
    }
    if message.len() > MOST_TEXT {
        return Err(format!("A tag's message can be at most {MOST_TEXT} bytes."));
    }
    if tags.get(name).is_some() {
        return Err(format!("You already have a tag named {name}. Delete it with /{DELETE} first."));
    }
    if tags.0.len() >= MOST_TAGS {
        return Err(format!("You have {MOST_TAGS} tags, the most there can be. Delete one with /{DELETE} first."));
    }
    let mut changed = tags.clone();
    changed.0.push(Tag { name: name.to_owned(), message: message.to_owned() });
    changed.0.sort_by(|a, b| a.name.cmp(&b.name));
    Ok((changed, format!("Saved the tag {name}. Send it with /{name}.")))
}

/// `tags` without the tag `name`, and what to tell the user; or why not.
fn delete(tags: &Tags, name: &str) -> Result<(Tags, String), String> {
    if tags.get(name).is_none() {
        return Err(format!("You have no tag named {name}."));
    }
    let mut changed = tags.clone();
    changed.0.retain(|tag| tag.name != name);
    Ok((changed, format!("Deleted the tag {name}.")))
}

fn list(tags: &Tags) -> String {
    if tags.0.is_empty() {
        return format!("You have no tags. Create one with /{CREATE}.");
    }
    tags.0.iter().map(|tag| format!("/{}: {}", tag.name, one_line(&tag.message, 80))).collect::<Vec<_>>().join("\n")
}

fn load(path: &Path) -> Tags {
    fs::read_to_string(path).map(|text| Tags::parse(&text)).unwrap_or_default()
}

fn save(path: &Path, tags: &Tags) -> std::io::Result<()> {
    if let Some(folder) = path.parent() {
        fs::create_dir_all(folder)?;
    }
    // Written beside and then moved over, so a crash leaves the old file.
    let partial = path.with_extension("json.partial");
    fs::write(&partial, tags.text())?;
    fs::rename(&partial, path)
}

struct MessageTags {
    shared: Arc<Shared>,
    timer: Option<TaskHandle>,
}

impl Plugin for MessageTags {
    fn new(host: Host) -> Result<Self, Status> {
        let path = host.data_dir()?.join(FILE);
        let shared = Shared {
            host,
            commands: host.commands()?,
            options: Options::load(host, &[])?,
            tags: Mutex::new(load(&path)),
            path,
            set: CommandSet::default(),
            problem: Mutex::new(None),
        };
        Ok(Self { shared: Arc::new(shared), timer: None })
    }

    fn start(&mut self) -> Result<(), Status> {
        let shared = &self.shared;
        shared.options.publish(TITLE, DESCRIPTION)?;
        shared.show(&shared.tags());
        shared.sync();
        let timer = Arc::clone(shared);
        self.timer = Some(shared.host.tasks()?.every(Duration::from_secs(1), Duration::from_secs(1), move || {
            timer.sync();
            TimerAction::Continue
        })?);
        Ok(())
    }

    fn stop(&mut self) -> Result<(), Status> {
        self.timer = None;
        Ok(())
    }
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

    fn tags(names: &[(&str, &str)]) -> Tags {
        Tags(names.iter().map(|(name, message)| Tag { name: (*name).into(), message: (*message).into() }).collect())
    }

    #[test]
    fn tags_are_read_back_as_written() {
        let written = tags(&[("brb", "be right back"), ("gm", "good\nmorning")]);
        assert_eq!(Tags::parse(&written.text()), written);
    }

    #[test]
    fn unusable_tags_in_the_file_are_left_out() {
        let text = r#"{"tags":[{"name":"ok","message":"fine"},{"name":"Bad Name","message":"x"},
            {"name":"tags-list","message":"x"},{"name":"ok","message":"again"},{"name":"nomessage"}]}"#;
        assert_eq!(Tags::parse(text), tags(&[("ok", "fine")]));
        assert_eq!(Tags::parse("not json"), Tags::default());
        let many: Vec<String> = (0..40).map(|index| format!(r#"{{"name":"t{index}","message":"m"}}"#)).collect();
        assert_eq!(Tags::parse(&format!(r#"{{"tags":[{}]}}"#, many.join(","))).0.len(), MOST_TAGS);
    }

    #[test]
    fn each_tag_is_a_command_after_the_four() {
        let commands = tags(&[("brb", "be right back")]).commands();
        let names: Vec<&str> = commands.iter().map(|command| command.name.as_str()).collect();
        assert_eq!(names, [CREATE, LIST, PREVIEW, DELETE, "brb"]);
        assert_eq!(commands[4].description, "Sends: be right back");
        assert!(commands[4].options.is_empty());
        assert_eq!(commands[0].options.len(), 2);
        assert!(commands.iter().all(|command| protonncord_plugin_kit::commands::command_description(&command.description)));
        let long = description(&"word ".repeat(40));
        assert!(protonncord_plugin_kit::commands::command_description(&long), "{long}");
    }

    #[test]
    fn names_and_messages_are_taken_as_typed() {
        assert!(usable_name("brb"));
        assert!(!usable_name("tags-create"));
        assert!(!usable_name("two words"));
        assert_eq!(typed_message("  one\\ntwo "), "one\ntwo");
    }

    #[test]
    fn tags_are_created_and_deleted() {
        let (one, answer) = create(&Tags::default(), "gm", "good morning").unwrap();
        assert_eq!(answer, "Saved the tag gm. Send it with /gm.");
        let (two, _) = create(&one, "brb", "be right back").unwrap();
        assert_eq!(two, tags(&[("brb", "be right back"), ("gm", "good morning")]));
        assert!(create(&two, "gm", "again").unwrap_err().contains("already have a tag named gm"));
        assert!(create(&two, "Bad", "x").unwrap_err().contains("cannot be a tag's name"));
        assert_eq!(create(&two, "new", "").unwrap_err(), "A tag needs a message.");
        assert!(create(&two, "long", &"x".repeat(MOST_TEXT + 1)).is_err());
        let full = Tags((0..MOST_TAGS).map(|index| Tag { name: format!("t{index}"), message: "m".into() }).collect());
        assert!(create(&full, "more", "m").unwrap_err().contains("the most there can be"));
        let (left, answer) = delete(&two, "gm").unwrap();
        assert_eq!((left, answer.as_str()), (tags(&[("brb", "be right back")]), "Deleted the tag gm."));
        assert_eq!(delete(&two, "none").unwrap_err(), "You have no tag named none.");
    }

    #[test]
    fn the_list_names_each_tag() {
        assert_eq!(list(&Tags::default()), "You have no tags. Create one with /tags-create.");
        assert_eq!(list(&tags(&[("a", "one"), ("b", "two\nlines")])), "/a: one\n/b: two lines");
    }
}
