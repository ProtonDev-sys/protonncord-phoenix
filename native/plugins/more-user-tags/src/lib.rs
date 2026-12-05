//! MoreUserTags: Vencord's plugin of the same name for Phoenix. A message's
//! author line is tagged Webhook, Owner, Admin, Staff, Mod, VC Mod or Chat
//! Mod, from the server's owner and the author's permissions: the first
//! that fits.
//!
//! Permissions are the server-wide ones (`@everyone`'s and the author's
//! roles'); the channel's overwrites are not counted, as Vencord does.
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
    Opt::section("Tags", "The text of each tag. Empty hides it"),
    Opt::text("webhook", "Webhook", "Messages sent by webhooks", "Webhook"),
    Opt::text("owner", "Owner", "Owns the server", "Owner"),
    Opt::text("admin", "Admin", "Has the Administrator permission", "Admin"),
    Opt::text("staff", "Staff", "Can manage the server, channels or roles", "Staff"),
    Opt::text("mod", "Mod", "Can manage messages, or kick or ban people", "Mod"),
    Opt::text("voice_mod", "VC Mod", "Can move, mute or deafen people in voice", "VC Mod"),
    Opt::text("chat_mod", "Chat Mod", "Can time people out", "Chat Mod"),
    Opt::section("Who", ""),
    Opt::switch("skip_bots", "Not on bots", "Tag no bots, other than webhooks", false),
    Opt::switch("followed", "Followed channels", "Tag webhook messages from followed channels too", false),
    Opt::switch("member_list", "Member list", "Tag people in the member list too", true),
];

/// A message crossposted from a followed channel.
const CROSSPOSTED: u64 = 1 << 1;
/// Message types of an app's replies to its commands, which carry the app's
/// webhook but are not sent by a webhook.
const COMMAND_REPLIES: [u8; 2] = [20, 23];

/// What the tags are set to.
struct Settings<'a> {
    /// The text of each of `TAGS`, empty when hidden.
    text: &'a dyn Fn(&str) -> String,
    skip_bots: bool,
    followed: bool,
}

/// The tag for `line`, if one fits.
fn tag(line: &Headed, settings: &Settings) -> Option<String> {
    let webhook = line.webhook != 0;
    if line.message.author.bot && settings.skip_bots && !webhook {
        return None;
    }
    // Discord gives the owner and admins every permission.
    let permissions = match line.permissions {
        _ if line.owner => u64::MAX,
        Some(permissions) if permissions & ADMINISTRATOR != 0 => u64::MAX,
        permissions => permissions.unwrap_or(0),
    };
    for &(id, earned) in TAGS {
        let text = (settings.text)(id).trim().to_owned();
        // With the owner's tag hidden, the owner gets none: every other
        // would fit.
        if line.owner && earned != Earned::Owner && (settings.text)("owner").trim().is_empty() {
            return None;
        }
        let fits = match earned {
            Earned::Webhook => {
                webhook && !COMMAND_REPLIES.contains(&line.message.kind) && (settings.followed || line.message.flags & CROSSPOSTED == 0)
            }
            Earned::Owner => line.owner,
            Earned::Permissions(any) => permissions & any != 0,
        };
        if fits && !text.is_empty() {
            return Some(text);
        }
    }
    None
}

/// A member list row as the line of a message they sent: only who they
/// are counts there.
fn as_line(member: &Listed) -> Headed {
    let mut line = Headed { owner: member.owner, permissions: member.permissions, ..Headed::default() };
    line.message.author.bot = member.bot;
    line
}

struct MoreUserTags {
    host: Host,
    options: Arc<Options>,
}

impl Plugin for MoreUserTags {
    fn new(host: Host) -> Result<Self, Status> {
        Ok(Self { host, options: Arc::new(Options::load(host, OPTIONS)?) })
    }

    fn start(&mut self) -> Result<(), Status> {
        self.options.publish("MoreUserTags", "Tags webhooks, server owners, admins and moderators on their messages and in the member list.")?;
        // SAFETY: the plugin instance outlives the registration; the host
        // drains events before dropping it.
        unsafe { self.options.settings().set_handler(Some(on_event), (self as *mut Self).cast())? };
        let options = Arc::clone(&self.options);
        let host = self.host;
        // Each tag shown, logged once.
        let logged = Mutex::new(HashSet::new());
        self.host.header()?.set(move |line| {
            let line = headed(line.json)?;
            let text = |id: &str| options.text(id);
            let settings = Settings { text: &text, skip_bots: options.on("skip_bots"), followed: options.on("followed") };
            let tag = tag(&line, &settings)?;
            if logged.lock().unwrap_or_else(PoisonError::into_inner).insert(tag.clone()) {
                host.log(LogLevel::INFO, &format!("tagged an author line \"{tag}\""));
            }
            Decoration::tag(tag).answer()
        })?;
        let options = Arc::clone(&self.options);
        let logged = Mutex::new(HashSet::new());
        let tagging = self.host.member_list().and_then(|members| {
            members.set(move |row| {
                if !options.on("member_list") {
                    return None;
                }
                let member = listed(row.json)?;
                let text = |id: &str| options.text(id);
                let settings = Settings { text: &text, skip_bots: options.on("skip_bots"), followed: options.on("followed") };
                let tag = tag(&as_line(&member), &settings)?;
                if logged.lock().unwrap_or_else(PoisonError::into_inner).insert(tag.clone()) {
                    host.log(LogLevel::INFO, &format!("tagged a member row \"{tag}\""));
                }
                Decoration::tag(tag).answer()
            })
        });
        if let Err(status) = tagging {
            self.host.log(LogLevel::WARN, &format!("the member list is not tagged: status {status}"));
        }
        Ok(())
    }
}

unsafe extern "C" fn on_event(user: *mut c_void, id: PcStr, _channel: u64, value: u8) {
    let _ = std::panic::catch_unwind(|| {
        // SAFETY: the user pointer is the plugin instance.
        let plugin = unsafe { &*user.cast::<MoreUserTags>() };
        if let Ok(id) = unsafe { id.as_str() }
            && plugin.options.handle(id, value) == Ok(true)
        {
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
    capabilities: ["header", "member_list", "settings", "storage", "desktop"]
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The tag `line` gets with the default texts, less the `hidden` ones.
    fn tagged(line: &Headed, hidden: &[&str], skip_bots: bool, followed: bool) -> Option<String> {
        let text = |id: &str| {
            if hidden.contains(&id) {
                return String::new();
            }
            OPTIONS
                .iter()
                .find_map(|opt| match *opt {
                    Opt::Text { id: option, default, .. } if option == id => Some(default.to_owned()),
                    _ => None,
                })
                .unwrap_or_default()
        };
        tag(line, &Settings { text: &text, skip_bots, followed })
    }

    fn member(permissions: u64) -> Headed {
        let mut line = Headed::default();
        line.permissions = Some(permissions);
        line
    }

    #[test]
    fn the_first_tag_that_fits_is_shown() {
        assert_eq!(tagged(&member(0), &[], false, false), None);
        assert_eq!(tagged(&Headed::default(), &[], false, false), None);
        assert_eq!(tagged(&member(ADMINISTRATOR), &[], false, false).as_deref(), Some("Admin"));
        assert_eq!(tagged(&member(MANAGE_ROLES | MANAGE_MESSAGES), &[], false, false).as_deref(), Some("Staff"));
        assert_eq!(tagged(&member(BAN_MEMBERS), &[], false, false).as_deref(), Some("Mod"));
        assert_eq!(tagged(&member(MUTE_MEMBERS), &[], false, false).as_deref(), Some("VC Mod"));
        assert_eq!(tagged(&member(MODERATE_MEMBERS), &[], false, false).as_deref(), Some("Chat Mod"));
        // An admin has every permission: with Admin hidden, Staff fits.
        assert_eq!(tagged(&member(ADMINISTRATOR), &["admin"], false, false).as_deref(), Some("Staff"));
        assert_eq!(tagged(&member(BAN_MEMBERS), &["mod"], false, false), None);
    }

    #[test]
    fn owners_and_webhooks() {
        let mut owner = member(0);
        owner.owner = true;
        assert_eq!(tagged(&owner, &[], false, false).as_deref(), Some("Owner"));
        assert_eq!(tagged(&owner, &["owner"], false, false), None);
        let mut webhook = Headed::default();
        webhook.webhook = 7;
        webhook.message.author.bot = true;
        assert_eq!(tagged(&webhook, &[], true, false).as_deref(), Some("Webhook"));
        // A bot's reply to its slash command carries its webhook.
        webhook.message.kind = 20;
        assert_eq!(tagged(&webhook, &[], false, false), None);
        webhook.message.kind = 0;
        webhook.message.flags = CROSSPOSTED;
        assert_eq!(tagged(&webhook, &[], false, false), None);
        assert_eq!(tagged(&webhook, &[], false, true).as_deref(), Some("Webhook"));
        let mut bot = member(ADMINISTRATOR);
        bot.message.author.bot = true;
        assert_eq!(tagged(&bot, &[], false, false).as_deref(), Some("Admin"));
        assert_eq!(tagged(&bot, &[], true, false), None);
    }

    #[test]
    fn member_rows_are_tagged_as_their_messages() {
        let mut owner = Listed { owner: true, ..Listed::default() };
        assert_eq!(tagged(&as_line(&owner), &[], false, false).as_deref(), Some("Owner"));
        owner.owner = false;
        owner.permissions = Some(KICK_MEMBERS);
        assert_eq!(tagged(&as_line(&owner), &[], false, false).as_deref(), Some("Mod"));
        owner.bot = true;
        assert_eq!(tagged(&as_line(&owner), &[], true, false), None);
    }
}
