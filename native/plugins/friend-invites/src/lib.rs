//! FriendInvites: Vencord's plugin of the same name for Phoenix. Three
//! commands make, list and revoke friend invite links:
//! `/create-friend-invite`, `/view-friend-invites` and
//! `/revoke-friend-invites`, which revokes them all, or one when given its
//! code. The answers show in a window of their own, as Vencord shows them
//! to you alone; a new invite's window copies its link.
//!
//! Discord's answer takes a moment, and Phoenix waits on a command, so each
//! command asks on a task of the plugin's and shows the window when the
//! answer comes.

use protoncord_phoenix_api::{
    Actions, Command, CommandOption, CommandReply, Desktop, Dialog, DialogOutcome, ERROR, FRIEND_INVITES_CREATE, FRIEND_INVITES_LIST,
    FRIEND_INVITES_REVOKE, Host, Invocation, LogLevel, NOT_FOUND, Plugin, Status, export_plugin,
};
use protonncord_plugin_kit::{
    invites::{self, Invite},
    serde_json,
};
use std::sync::Arc;

const TITLE: &str = "FriendInvites";
const DESCRIPTION: &str = "Makes, lists and revokes friend invite links with slash commands.";
const WINDOW: &str = "Friend invites";

const COMMANDS: &[Command<'static>] = &[
    Command { name: "create-friend-invite", description: "Makes a friend invite link", options: &[] },
    Command { name: "view-friend-invites", description: "Lists your friend invite links", options: &[] },
    Command {
        name: "revoke-friend-invites",
        description: "Revokes your friend invite links",
        options: &[CommandOption::text("code", "Revoke only this one", false)],
    },
];

fn line(invite: &Invite) -> String {
    format!("discord.gg/{} · {}", invite.code, invite.about)
}

/// The window's text for the account's invites.
fn listed(found: &[Invite]) -> String {
    if found.is_empty() { "You have no friend invites.".into() } else { found.iter().map(line).collect::<Vec<_>>().join("\n") }
}

/// The code in what was typed after `/revoke-friend-invites`, which may be
/// the whole link; empty for nothing.
fn code_in(typed: &str) -> &str {
    let typed = typed.trim().trim_end_matches('/');
    typed.rsplit('/').next().unwrap_or(typed)
}

struct Shared {
    host: Host,
    actions: Actions,
    desktop: Desktop,
}

impl Shared {
    fn show(&self, body: &str, link: Option<&str>) {
        let buttons: &[&str] = if link.is_some() { &["Copy link"] } else { &[] };
        let outcome = self.desktop.show(&Dialog { title: WINDOW, body, markdown: false, buttons, image: None, active: None });
        if let (Ok(DialogOutcome::Button(0)), Some(link)) = (outcome, link)
            && self.desktop.set_clipboard_text(link).is_ok()
        {
            self.host.log(LogLevel::INFO, "copied a friend invite link");
        }
    }

    fn failed(&self, what: &str, status: Status) {
        self.host.log(LogLevel::WARN, &format!("could not {what}: status {status}"));
        self.show(&format!("Could not {what}. Discord did not answer as expected."), None);
    }

    fn run(&self, name: &str, code: &str) {
        match name {
            "create-friend-invite" => match self.actions.friend_invites(FRIEND_INVITES_CREATE, "") {
                Ok(answer) => {
                    let made = serde_json::from_str(&answer).ok().and_then(|answer| invites::invite(&answer, invites::now()));
                    let Some(made) = made else { return self.failed("make a friend invite", ERROR) };
                    self.host.log(LogLevel::INFO, "created a friend invite");
                    self.show(&line(&made), Some(&made.link()));
                }
                Err(status) => self.failed("make a friend invite", status),
            },
            "view-friend-invites" => match self.actions.friend_invites(FRIEND_INVITES_LIST, "") {
                Ok(answer) => {
                    let Some(found) = invites::list(&answer, invites::now()) else { return self.failed("list your friend invites", ERROR) };
                    self.host.log(LogLevel::INFO, &format!("listed your friend invites: {}", found.len()));
                    self.show(&listed(&found), None);
                }
                Err(status) => self.failed("list your friend invites", status),
            },
            "revoke-friend-invites" => {
                let code = code_in(code);
                let none = || self.show(&format!("You have no friend invite {code}."), None);
                if !code.is_empty() && !invites::is_code(code) {
                    return none();
                }
                match self.actions.friend_invites(FRIEND_INVITES_REVOKE, code) {
                    Ok(_) => {
                        self.host.log(LogLevel::INFO, "revoked friend invites");
                        let text = if code.is_empty() { "Revoked all your friend invites.".to_owned() } else { format!("Revoked discord.gg/{code}.") };
                        self.show(&text, None);
                    }
                    Err(NOT_FOUND) if !code.is_empty() => none(),
                    Err(status) => self.failed("revoke friend invites", status),
                }
            }
            _ => {}
        }
    }
}

struct FriendInvites {
    shared: Arc<Shared>,
}

impl Plugin for FriendInvites {
    fn new(host: Host) -> Result<Self, Status> {
        let shared = Shared { host, actions: host.actions()?, desktop: host.desktop()? };
        Ok(Self { shared: Arc::new(shared) })
    }

    fn start(&mut self) -> Result<(), Status> {
        let shared = &self.shared;
        shared.host.settings()?.publish_page(TITLE, DESCRIPTION)?;
        let commands = Arc::clone(shared);
        shared.host.commands()?.set(COMMANDS, move |invocation: &Invocation| {
            let (shared, name, code) = (Arc::clone(&commands), invocation.name.clone(), invocation.text("code").unwrap_or_default().to_owned());
            match commands.host.tasks().and_then(|tasks| tasks.spawn(move || shared.run(&name, &code))) {
                Ok(task) => task.detach(),
                Err(status) => commands.host.log(LogLevel::WARN, &format!("could not start /{}: status {status}", invocation.name)),
            }
            CommandReply::Nothing
        })
    }
}

export_plugin! {
    type: FriendInvites,
    id: "protonncord.friend-invites",
    name: "FriendInvites",
    version: "0.1.0",
    capabilities: ["commands", "actions", "desktop", "tasks", "settings"]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invites_read_as_lines() {
        let invite = |code: &str| Invite { code: code.into(), about: "Never expires · not used yet".into() };
        assert_eq!(listed(&[]), "You have no friend invites.");
        assert_eq!(listed(&[invite("AbC"), invite("x")]), "discord.gg/AbC · Never expires · not used yet\ndiscord.gg/x · Never expires · not used yet");
    }

    #[test]
    fn a_code_may_be_typed_as_its_link() {
        for typed in ["AbC", " https://discord.gg/AbC ", "discord.gg/AbC", "http://discord.com/invite/AbC/"] {
            assert_eq!(code_in(typed), "AbC");
        }
        assert_eq!(code_in("  "), "");
    }
}
