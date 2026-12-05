//! Slash commands a plugin makes at run time, from its own data: names and
//! descriptions it owns, set again whenever they change.

use protoncord_phoenix_api::{Command, CommandOption, CommandReply, Commands, Invocation, Status};
use std::sync::{Mutex, PoisonError};

/// A text option of an [`OwnedCommand`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OwnedOption {
    pub name: String,
    pub description: String,
    pub required: bool,
}

/// A command whose texts the plugin owns.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OwnedCommand {
    pub name: String,
    pub description: String,
    pub options: Vec<OwnedOption>,
}

/// Whether Phoenix takes `name` as a command's or an option's name: 1 to 32
/// of `a`-`z`, `0`-`9`, `-` and `_`.
pub fn command_name(name: &str) -> bool {
    (1..=32).contains(&name.len())
        && name.bytes().all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || b"-_".contains(&byte))
}

/// Whether Phoenix takes `text` as a description: 1 to 100 characters on
/// one line.
pub fn command_description(text: &str) -> bool {
    (1..=100).contains(&text.chars().count()) && !text.chars().any(char::is_control)
}

/// The commands last given to the host, so they are set again only when
/// they change, and a list the host refused is not offered again.
#[derive(Default)]
pub struct CommandSet {
    last: Mutex<Option<Vec<OwnedCommand>>>,
}

impl CommandSet {
    /// Sets `list` as the plugin's commands, run by `run`, unless it is the
    /// list last tried. `None` when nothing was tried.
    pub fn sync(
        &self,
        commands: Commands,
        list: &[OwnedCommand],
        run: impl Fn(&Invocation) -> CommandReply + Send + Sync + 'static,
    ) -> Option<Result<(), Status>> {
        let mut last = self.last.lock().unwrap_or_else(PoisonError::into_inner);
        if last.as_deref() == Some(list) {
            return None;
        }
        let result = if list.is_empty() { commands.clear() } else { set(commands, list, run) };
        // A list the host refused for a reason that lasts (a name that is
        // taken, say) is not tried again until it changes; one refused for
        // want of room is.
        if result != Err(protoncord_phoenix_api::ERROR) {
            *last = Some(list.to_vec());
        }
        Some(result)
    }

    /// Forgets the list last tried, so the next one is set whatever it is.
    pub fn forget(&self) {
        *self.last.lock().unwrap_or_else(PoisonError::into_inner) = None;
    }
}

/// Sets `list` as the plugin's commands, all run by `run`.
pub fn set(
    commands: Commands,
    list: &[OwnedCommand],
    run: impl Fn(&Invocation) -> CommandReply + Send + Sync + 'static,
) -> Result<(), Status> {
    let options: Vec<Vec<CommandOption<'_>>> = list
        .iter()
        .map(|command| {
            command
                .options
                .iter()
                .map(|option| CommandOption::text(&option.name, &option.description, option.required))
                .collect()
        })
        .collect();
    let records: Vec<Command<'_>> = list
        .iter()
        .zip(&options)
        .map(|(command, options)| Command { name: &command.name, description: &command.description, options })
        .collect();
    commands.set(&records, run)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_and_descriptions_are_phoenix_s() {
        assert!(command_name("tag_1-a"));
        assert!(!command_name(""));
        assert!(!command_name("Tag"));
        assert!(!command_name("two words"));
        assert!(!command_name(&"a".repeat(33)));
        assert!(command_description("Sends your tag"));
        assert!(!command_description(""));
        assert!(!command_description("two\nlines"));
        assert!(!command_description(&"a".repeat(101)));
    }
}
