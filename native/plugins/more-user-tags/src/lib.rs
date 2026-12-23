//! MoreUserTags: Vencord's plugin of the same name for Phoenix. A message's
//! author line is tagged Webhook, Owner, Admin, Staff, Mod, VC Mod or Chat
//! Mod, from the server's owner and the author's permissions: the first
//! that fits.
//!
//! Permissions are those the author's own roles give in the whole server:
//! what `@everyone` may do makes nobody a moderator, and a channel's
//! overwrites are not counted.
//!
//! The same tag goes after people's names in the member list, unless the
//! "Member list" switch is off.

use protoncord_phoenix_api::{
    Host, LogLevel, PcStr, Plugin, Status, export_plugin,
    options::{Opt, Options},
};
use protonncord_plugin_kit::{
    header::{Decoration, Headed, headed, permission::*},
    member_list::{Listed, listed},
};
use std::{
    collections::HashSet,
    ffi::c_void,
    sync::{Arc, Mutex, PoisonError},
};

const DESCRIPTION: &str = "Tags webhooks, server owners, admins and moderators beside their names.";

/// What earns a tag.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Earned {
    Webhook,
    Owner,
    /// Any of these permissions.
    Permissions(u64),
}

/// The tags, in the order they are tried: the option holding each one's
/// text, and what earns it.
const TAGS: &[(&str, Earned)] = &[
    ("webhook", Earned::Webhook),
    ("owner", Earned::Owner),
    ("admin", Earned::Permissions(ADMINISTRATOR)),
    ("staff", Earned::Permissions(MANAGE_GUILD | MANAGE_CHANNELS | MANAGE_ROLES)),
    ("mod", Earned::Permissions(MANAGE_MESSAGES | KICK_MEMBERS | BAN_MEMBERS)),
    ("voice_mod", Earned::Permissions(MOVE_MEMBERS | MUTE_MEMBERS | DEAFEN_MEMBERS)),
    ("chat_mod", Earned::Permissions(MODERATE_MEMBERS)),
];

const OPTIONS: &[Opt] = &[
    Opt::switch("member_list", "Member list", "", true),
    // It was a switch, "Not on bots".
    Opt::choice("skip_bots", "Bots", "", &["Tagged", NOT_TAGGED], "Tagged"),
    Opt::section("Tags", ""),
    Opt::field("webhook", "Webhooks", "No tag", "Webhook"),
    Opt::field("owner", "Server owner", "No tag", "Owner"),
    Opt::field("admin", "Administrators", "No tag", "Admin"),
    Opt::field("staff", "Manages the server, channels or roles", "No tag", "Staff"),
    Opt::field("mod", "Manages messages, kicks or bans", "No tag", "Mod"),
    Opt::field("voice_mod", "Moves, mutes or deafens in voice", "No tag", "VC Mod"),
    Opt::field("chat_mod", "Times people out", "No tag", "Chat Mod"),
];
const NOT_TAGGED: &str = "Not tagged";

/// A message crossposted from a followed channel, which a webhook brings but
/// did not write.
const CROSSPOSTED: u64 = 1 << 1;
/// Message types of an app's replies to its commands, which carry the app's
/// webhook but are not sent by a webhook.
const COMMAND_REPLIES: [u8; 2] = [20, 23];

/// What the options come to, worked out when they change.
struct Settings {
    /// The text of each of `TAGS`, empty for no tag.
    texts: [String; TAGS.len()],
    skip_bots: bool,
    member_list: bool,
}

impl Settings {
    fn read(options: &Options) -> Self {
        Self {
            texts: std::array::from_fn(|at| options.text(TAGS[at].0).trim().to_owned()),
            skip_bots: options.text("skip_bots") == NOT_TAGGED,
            member_list: options.on("member_list"),
        }
    }
}

/// The options as they are now, for the decorators.
#[derive(Clone)]
struct Current(Arc<Mutex<Arc<Settings>>>);

impl Current {
    fn get(&self) -> Arc<Settings> {
        Arc::clone(&self.0.lock().unwrap_or_else(PoisonError::into_inner))
    }

    fn set(&self, settings: Settings) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = Arc::new(settings);
    }
}

/// The tag for `line`, if one fits.
fn tag(line: &Headed, settings: &Settings) -> Option<String> {
    let webhook = line.webhook != 0;
    if line.message.author.bot && settings.skip_bots && !webhook {
        return None;
    }
    let given = line.roles.iter().flatten().fold(0, |all, role| all | role.permissions);
    // An administrator may do everything.
    let permissions = if given & ADMINISTRATOR != 0 { u64::MAX } else { given };
    TAGS.iter().zip(&settings.texts).find_map(|(&(_, earned), text)| {
        let fits = match earned {
            Earned::Webhook => {
                webhook && !COMMAND_REPLIES.contains(&line.message.kind) && line.message.flags & CROSSPOSTED == 0
            }
            Earned::Owner => line.owner,
            // With no tag of their own, the owner gets none: every other
            // would fit.
            Earned::Permissions(any) => !line.owner && permissions & any != 0,
        };
        (fits && !text.is_empty()).then(|| text.clone())
    })
}

/// Whether the author line in `json` is in a direct message, where nobody
/// is any of these.
fn direct(json: &str) -> bool {
    json.contains(r#""guild_id":null"#)
}

/// A member list row as the line of a message they sent: only who they
/// are counts there.
fn as_line(member: &Listed) -> Headed {
    let mut line = Headed { owner: member.owner, roles: member.roles.clone(), ..Headed::default() };
    line.message.author.bot = member.bot;
    line
}

struct MoreUserTags {
    host: Host,
    options: Options,
    current: Current,
}

impl Plugin for MoreUserTags {
    fn new(host: Host) -> Result<Self, Status> {
        let options = Options::load(host, OPTIONS)?;
        let current = Current(Arc::new(Mutex::new(Arc::new(Settings::read(&options)))));
        Ok(Self { host, options, current })
    }

    fn start(&mut self) -> Result<(), Status> {
        self.options.publish("MoreUserTags", DESCRIPTION)?;
        // SAFETY: the plugin instance outlives the registration; the host
        // drains events before dropping it.
        unsafe { self.options.settings().set_handler(Some(on_event), (self as *mut Self).cast())? };
        let current = self.current.clone();
        let host = self.host;
        // Each tag shown, logged once.
        let logged = Mutex::new(HashSet::new());
        let messages = self.host.header().and_then(|header| {
            header.set(move |line| {
                if direct(line.json) {
                    return None;
                }
                let tag = tag(&headed(line.json)?, &current.get())?;
                if logged.lock().unwrap_or_else(PoisonError::into_inner).insert(tag.clone()) {
                    host.log(LogLevel::INFO, &format!("tagged an author line \"{tag}\""));
                }
                Decoration::tag(tag).answer()
            })
        });
        let current = self.current.clone();
        let logged = Mutex::new(HashSet::new());
        let members = self.host.member_list().and_then(|members| {
            members.set(move |row| {
                let settings = current.get();
                if !settings.member_list {
                    return None;
                }
                let tag = tag(&as_line(&listed(row.json)?), &settings)?;
                if logged.lock().unwrap_or_else(PoisonError::into_inner).insert(tag.clone()) {
                    host.log(LogLevel::INFO, &format!("tagged a member row \"{tag}\""));
                }
                Decoration::tag(tag).answer()
            })
        });
        // Either is worth having without the other.
        for (what, set) in [("messages are", messages), ("the member list is", members)] {
            if let Err(status) = set {
                self.host.log(LogLevel::WARN, &format!("{what} not tagged: status {status}"));
            }
        }
        messages.or(members)
    }
}

unsafe extern "C" fn on_event(user: *mut c_void, id: PcStr, _channel: u64, value: u8) {
    let _ = std::panic::catch_unwind(|| {
        // SAFETY: the user pointer is the plugin instance.
        let plugin = unsafe { &*user.cast::<MoreUserTags>() };
        if let Ok(id) = unsafe { id.as_str() }
            && plugin.options.handle(id, value) == Ok(true)
        {
            plugin.current.set(Settings::read(&plugin.options));
            if let Ok(header) = plugin.host.header() {
                let _ = header.refresh();
            }
            if let Ok(members) = plugin.host.member_list() {
                let _ = members.refresh();
            }
        }
    });
}

export_plugin! {
    type: MoreUserTags,
    id: "protonncord.more-user-tags",
    name: "MoreUserTags",
    version: "0.1.0",
    capabilities: ["header", "member_list", "settings", "storage"]
}

#[cfg(test)]
mod tests {
    use super::*;
    use protonncord_plugin_kit::header::Role;

    /// The tag `line` gets with the default texts, less the `hidden` ones.
    fn tagged(line: &Headed, hidden: &[&str], skip_bots: bool) -> Option<String> {
        let texts = std::array::from_fn(|at| {
            let id = TAGS[at].0;
            let default = OPTIONS.iter().find_map(|opt| match *opt {
                Opt::Field { id: option, default, .. } if option == id => Some(default),
                _ => None,
            });
            if hidden.contains(&id) { String::new() } else { default.unwrap().to_owned() }
        });
        tag(line, &Settings { texts, skip_bots, member_list: true })
    }

    fn roles(permissions: u64) -> Option<Vec<Role>> {
        Some(vec![Role { permissions, ..Role::default() }, Role::default()])
    }

    fn member(permissions: u64) -> Headed {
        Headed { roles: roles(permissions), ..Headed::default() }
    }

    #[test]
    fn the_first_tag_that_fits_is_shown() {
        assert_eq!(tagged(&member(0), &[], false), None);
        assert_eq!(tagged(&Headed::default(), &[], false), None);
        assert_eq!(tagged(&member(ADMINISTRATOR), &[], false).as_deref(), Some("Admin"));
        assert_eq!(tagged(&member(MANAGE_ROLES | MANAGE_MESSAGES), &[], false).as_deref(), Some("Staff"));
        assert_eq!(tagged(&member(BAN_MEMBERS), &[], false).as_deref(), Some("Mod"));
        assert_eq!(tagged(&member(MUTE_MEMBERS), &[], false).as_deref(), Some("VC Mod"));
        assert_eq!(tagged(&member(MODERATE_MEMBERS), &[], false).as_deref(), Some("Chat Mod"));
        // An admin has every permission: with no tag for them, Staff fits.
        assert_eq!(tagged(&member(ADMINISTRATOR), &["admin"], false).as_deref(), Some("Staff"));
        assert_eq!(tagged(&member(BAN_MEMBERS), &["mod"], false), None);
    }

    #[test]
    fn what_everyone_may_do_is_no_tag() {
        // A server where everybody may move people in voice.
        let line = Headed { permissions: Some(MOVE_MEMBERS), ..member(0) };
        assert_eq!(tagged(&line, &[], false), None);
    }

    #[test]
    fn owners_and_webhooks() {
        let mut owner = member(ADMINISTRATOR);
        owner.owner = true;
        assert_eq!(tagged(&owner, &[], false).as_deref(), Some("Owner"));
        assert_eq!(tagged(&owner, &["owner"], false), None);
        let mut webhook = Headed { webhook: 7, ..Headed::default() };
        webhook.message.author.bot = true;
        assert_eq!(tagged(&webhook, &[], true).as_deref(), Some("Webhook"));
        // A bot's reply to its slash command carries its webhook.
        webhook.message.kind = 20;
        assert_eq!(tagged(&webhook, &[], false), None);
        webhook.message.kind = 0;
        webhook.message.flags = CROSSPOSTED;
        assert_eq!(tagged(&webhook, &[], false), None);
        let mut bot = member(ADMINISTRATOR);
        bot.message.author.bot = true;
        assert_eq!(tagged(&bot, &[], false).as_deref(), Some("Admin"));
        assert_eq!(tagged(&bot, &[], true), None);
    }

    #[test]
    fn member_rows_are_tagged_as_their_messages() {
        let mut owner = Listed { owner: true, ..Listed::default() };
        assert_eq!(tagged(&as_line(&owner), &[], false).as_deref(), Some("Owner"));
        owner.owner = false;
        owner.roles = roles(KICK_MEMBERS);
        assert_eq!(tagged(&as_line(&owner), &[], false).as_deref(), Some("Mod"));
        owner.bot = true;
        assert_eq!(tagged(&as_line(&owner), &[], true), None);
    }
}
