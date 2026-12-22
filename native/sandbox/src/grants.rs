//! What a plugin asks to be allowed, in the words the user is shown, and
//! what the user has said yes to.
//!
//! A plugin's manifest lists its capabilities, each one an interface of the
//! plugin API, and under `permissions` what it asks to be allowed. The
//! permissions are general: reading messages, sending them, the network,
//! files, devices. None belongs to one plugin or one interface; every
//! function of the API checks the ones it needs, so an interface by itself
//! allows nothing that reaches past the plugin's own settings and data.
//! [`KINDS`] is all of them. A plugin runs only once the user has turned it
//! on with its permissions in front of them, and with the ones they left
//! on: each can be switched off, then and later. A plugin that later asks
//! for more waits until they have looked again.
//!
//! A plugin may also ask while it runs for one more program to run or site
//! to reach ([`ASKED_LATER`]), as when the user installs a tool with it.
//! The host asks the user then and there; what they allow is kept with the
//! rest ([`add`]), listed with the manifest's on the plugin's page, and can
//! be switched off there like the rest.

use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
    path::{Component, Path, PathBuf, Prefix},
    sync::{Mutex, PoisonError},
};

/// The host's own folder among the plugins' data folders.
pub const HOST_FOLDER: &str = "protoncord-host";
/// What a plugin may do with messages, each named under `messages`.
/// `read` is every message in the conversations the user opens;
/// `read_selected` only the ones they use the plugin on.
pub const MESSAGES: [&str; 8] = ["read", "read_selected", "send", "rewrite", "display", "hide", "files", "manage"];
/// What a plugin may learn of the account, each named under `account`.
pub const ACCOUNT: [&str; 7] = ["identity", "conversations", "profiles", "friends", "activity", "expressions", "sessions"];
/// The parts of Discord's API a plugin may use as the user, each named
/// under `api`. `any` is every request but the ones that sign in, change
/// what keeps the account the user's, or spend money.
pub const API: [&str; 2] = ["quests", "any"];
/// What a plugin may change of Discord itself, each named under `discord`.
pub const DISCORD: [&str; 4] = ["interface", "notifications", "connections", "requests"];
/// What a plugin may do with the desktop, each named under `desktop`.
/// `edit` opens only the plugin's own files and is not the user's to decide.
pub const DESKTOP: [&str; 6] = ["clipboard", "edit", "dialogs", "save", "protected", "links"];

/// The `permissions` of a manifest.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Scopes {
    /// What it may do with messages: any of [`MESSAGES`].
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub messages: Vec<String>,
    /// What it may learn of the account: any of [`ACCOUNT`].
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub account: Vec<String>,
    /// The parts of Discord's API it may use as the user: any of [`API`].
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub api: Vec<String>,
    /// What it may change of Discord itself: any of [`DISCORD`].
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub discord: Vec<String>,
    /// The hosts it may send HTTPS requests to.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub net: Vec<String>,
    /// What it may do with the desktop: any of [`DESKTOP`].
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub desktop: Vec<String>,
    /// Files and folders it may read. `%NAME%` stands for an environment
    /// variable; an entry naming one that is not set allows nothing.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub read: Vec<String>,
    /// Environment variables it is started with.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub environment: Vec<String>,
    /// The relying parties it may ask a security key to sign in to.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub security_key: Vec<String>,
    /// USB devices it may open, each `vendor:product` in hexadecimal.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub usb: Vec<String>,
    /// Programs on this PC it may run, by the name they are found by on
    /// `PATH`, as `claude`. They run as the user, outside the sandbox.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub run: Vec<String>,
}

/// `first` and then what of `more` it does not have.
fn joined(first: &[String], more: &[String]) -> Vec<String> {
    let mut out = first.to_vec();
    for entry in more {
        if !out.contains(entry) {
            out.push(entry.clone());
        }
    }
    out
}

impl Scopes {
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    /// These scopes and `more`'s, each entry once.
    pub fn with(&self, more: &Scopes) -> Scopes {
        Scopes {
            messages: joined(&self.messages, &more.messages),
            account: joined(&self.account, &more.account),
            api: joined(&self.api, &more.api),
            discord: joined(&self.discord, &more.discord),
            net: joined(&self.net, &more.net),
            desktop: joined(&self.desktop, &more.desktop),
            read: joined(&self.read, &more.read),
            environment: joined(&self.environment, &more.environment),
            security_key: joined(&self.security_key, &more.security_key),
            usb: joined(&self.usb, &more.usb),
            run: joined(&self.run, &more.run),
        }
    }

    /// Whether what is listed can be granted at all, given the plugin's
    /// capabilities.
    pub fn validate(&self, capabilities: &[String]) -> Result<(), String> {
        for (scope, list, capability) in [
            ("messages", &self.messages, None),
            ("account", &self.account, None),
            ("api", &self.api, None),
            ("discord", &self.discord, None),
            ("net", &self.net, Some("net")),
            ("desktop", &self.desktop, Some("desktop")),
            ("read", &self.read, Some("desktop")),
            // Any plugin may ask for some of its environment.
            ("environment", &self.environment, None),
            ("security_key", &self.security_key, Some("devices")),
            ("usb", &self.usb, Some("devices")),
            ("run", &self.run, Some("desktop")),
        ] {
            if let Some(capability) = capability
                && !list.is_empty()
                && !capabilities.iter().any(|held| held == capability)
            {
                return Err(format!("permissions.{scope} needs the {capability} capability"));
            }
            if list.iter().collect::<BTreeSet<_>>().len() != list.len() {
                return Err(format!("permissions.{scope} lists something twice"));
            }
        }
        // A name with a dot that is not an address: nothing on this PC or
        // its network by number.
        let public = |host: &&String| {
            valid_host(host) && host.rsplit_once('.').is_some_and(|(_, last)| !last.bytes().all(|byte| byte.is_ascii_digit()))
        };
        if let Some(host) = self.net.iter().find(|host| !public(host)) {
            return Err(format!("permissions.net: {host:?} is not a host's whole name"));
        }
        for (scope, list, known) in [
            ("messages", &self.messages, &MESSAGES[..]),
            ("account", &self.account, &ACCOUNT[..]),
            ("api", &self.api, &API[..]),
            ("discord", &self.discord, &DISCORD[..]),
            ("desktop", &self.desktop, &DESKTOP[..]),
        ] {
            if let Some(what) = list.iter().find(|what| !known.contains(&what.as_str())) {
                return Err(format!("permissions.{scope}: {what:?} is not one of {known:?}"));
            }
        }
        if let Some(path) = self.read.iter().find(|path| !valid_pattern(path)) {
            return Err(format!("permissions.read: {path:?} is not a whole path"));
        }
        if let Some(name) = self.environment.iter().find(|name| !valid_variable(name)) {
            return Err(format!("permissions.environment: {name:?} is not a variable's name"));
        }
        // What Windows itself gives the plugin's process, or finds programs by.
        const OWN: [&str; 5] = ["SYSTEMROOT", "LOCALAPPDATA", "TEMP", "TMP", "PATH"];
        if let Some(name) = self.environment.iter().find(|name| OWN.contains(&name.as_str())) {
            return Err(format!("permissions.environment: {name} is not a plugin's to ask for"));
        }
        if let Some(party) = self.security_key.iter().find(|party| !valid_host(party)) {
            return Err(format!("permissions.security_key: {party:?} is not a relying party"));
        }
        if let Some(device) = self.usb.iter().find(|device| usb_device(device).is_none()) {
            return Err(format!("permissions.usb: {device:?} is not vendor:product in hexadecimal"));
        }
        if let Some(program) = self.run.iter().find(|program| !valid_program(program)) {
            return Err(format!("permissions.run: {program:?} is not a program's name"));
        }
        Ok(())
    }

    /// Whether the plugin may send requests to `host`.
    pub fn allows_host(&self, host: &str) -> bool {
        self.net.iter().any(|allowed| allowed.eq_ignore_ascii_case(host))
    }

    /// The list a permission written `scope:what` is looked for in.
    fn named(&self, scope: &str) -> Option<&Vec<String>> {
        Some(match scope {
            "messages" => &self.messages,
            "account" => &self.account,
            "api" => &self.api,
            "discord" => &self.discord,
            "desktop" => &self.desktop,
            _ => return None,
        })
    }

    /// Whether the plugin has the permission written `scope:what`, as
    /// `messages:send`. Reading every message covers reading the ones the
    /// user picks.
    pub fn holds(&self, permission: &str) -> bool {
        let Some((scope, what)) = permission.split_once(':') else { return false };
        self.named(scope).is_some_and(|list| list.iter().any(|held| held == what))
            || (permission == "messages:read_selected" && self.holds("messages:read"))
    }

    pub fn allows_desktop(&self, what: &str) -> bool {
        self.desktop.iter().any(|allowed| allowed == what)
    }

    pub fn allows_relying_party(&self, party: &str) -> bool {
        self.security_key.iter().any(|allowed| allowed == party)
    }

    /// Whether the plugin may run the program called `name`.
    pub fn allows_run(&self, name: &str) -> bool {
        self.run.iter().any(|allowed| allowed == name)
    }

    pub fn allows_usb(&self, vendor: u16, product: u16) -> bool {
        self.usb.iter().filter_map(|device| usb_device(device)).any(|device| device == (vendor, product))
    }

    /// The files and folders the plugin may read, as they are on this PC.
    pub fn readable(&self) -> Vec<PathBuf> {
        self.read.iter().filter_map(|pattern| expand(pattern)).collect()
    }

    /// Whether the plugin may read `path`: one of its files, or a file in
    /// one of its folders. The path must be whole and plain: on a drive,
    /// with no `..` in it.
    pub fn allows_read(&self, path: &Path) -> bool {
        plain(path) && self.readable().iter().any(|allowed| path.starts_with(allowed))
    }

    /// The file a plugin means by `path`, if it may read it. A path may
    /// begin with `%NAME%` as the plugin's own entries do, so that a plugin
    /// need not be told where the user's folders are; only variables its
    /// entries name are filled in, so asking is no way to learn what any
    /// other holds. `Ok(None)` when the variable is not set: there is no
    /// such file.
    pub fn wanted(&self, path: &str) -> Result<Option<PathBuf>, Refused> {
        let variable = |text: &str| {
            text.strip_prefix('%').and_then(|rest| rest.split_once('%')).map(|(name, rest)| (name.to_owned(), rest.to_owned()))
        };
        let path = match variable(path) {
            Some((name, rest)) => {
                if !self.read.iter().any(|entry| variable(entry).is_some_and(|(own, _)| own == name)) {
                    return Err(Refused);
                }
                let Some(mut whole) = std::env::var_os(&name).filter(|value| !value.is_empty()) else {
                    return Ok(None);
                };
                whole.push(rest);
                PathBuf::from(whole)
            }
            None => PathBuf::from(path),
        };
        if self.allows_read(&path) { Ok(Some(path)) } else { Err(Refused) }
    }

    /// The variables the plugin is started with, of those that are set.
    pub fn environment(&self) -> Vec<(String, std::ffi::OsString)> {
        self.environment
            .iter()
            .filter_map(|name| Some((name.clone(), std::env::var_os(name)?)))
            .collect()
    }
}

/// The plugin was not approved for what it asked.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Refused;

fn valid_host(host: &str) -> bool {
    (1..=253).contains(&host.len())
        && host.split('.').all(|label| {
            (1..=63).contains(&label.len())
                && label.bytes().all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
                && !label.starts_with('-')
                && !label.ends_with('-')
        })
}

/// A program's bare name, as it is typed in a console: lowercase letters,
/// digits, `-`, `_` and `.` inside, no path and no extension Windows would
/// add (`.exe`, `.cmd`): the host finds it on `PATH`.
pub fn valid_program(name: &str) -> bool {
    (1..=64).contains(&name.len())
        && name.bytes().all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'-' | b'_' | b'.'))
        && name.as_bytes()[0].is_ascii_alphanumeric()
        && !name.ends_with('.')
        && !name.contains("..")
        && ![".exe", ".com", ".cmd", ".bat"].iter().any(|extension| name.ends_with(extension))
}

fn valid_variable(name: &str) -> bool {
    (1..=128).contains(&name.len())
        && name.bytes().all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit() || byte == b'_')
}

/// `%NAME%` or a drive, then plain folders and a name.
fn valid_pattern(pattern: &str) -> bool {
    let rest = match pattern.strip_prefix('%').and_then(|rest| rest.split_once('%')) {
        Some((name, rest)) if valid_variable(name) => rest,
        Some(_) => return false,
        None => match pattern.as_bytes() {
            [drive, b':', ..] if drive.is_ascii_alphabetic() => &pattern[2..],
            _ => return false,
        },
    };
    rest.is_empty()
        || (rest.starts_with(['\\', '/'])
            && rest[1..].split(['\\', '/']).all(|part| !part.is_empty() && part != "." && part != ".." && !part.contains(['%', ':', '*', '?', '"', '<', '>', '|'])))
}

fn expand(pattern: &str) -> Option<PathBuf> {
    let path = match pattern.strip_prefix('%').and_then(|rest| rest.split_once('%')) {
        Some((name, rest)) => {
            let mut path = std::env::var_os(name).filter(|value| !value.is_empty())?;
            path.push(rest);
            PathBuf::from(path)
        }
        None => PathBuf::from(pattern),
    };
    plain(&path).then_some(path)
}

/// On a drive, from its root, through named folders only.
fn plain(path: &Path) -> bool {
    let mut parts = path.components();
    matches!(parts.next(), Some(Component::Prefix(prefix)) if matches!(prefix.kind(), Prefix::Disk(_)))
        && matches!(parts.next(), Some(Component::RootDir))
        && parts.all(|part| matches!(part, Component::Normal(_)))
}

fn usb_device(text: &str) -> Option<(u16, u16)> {
    let (vendor, product) = text.split_once(':')?;
    let part = |text: &str| {
        (text.len() == 4 && text.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)))
            .then(|| u16::from_str_radix(text, 16).ok())
            .flatten()
    };
    Some((part(vendor)?, part(product)?))
}

/// The scopes a plugin may ask for more of while it runs: the programs it
/// runs and the sites it reaches. The host checks both each time they are
/// used, so what the user allows counts at once, without the plugin
/// starting again.
pub const ASKED_LATER: [&str; 2] = ["run", "net"];

/// Whether a plugin with `capabilities` may ask for `entry`, written
/// `scope:what` as [`requested`] writes it, while it runs.
pub fn askable(entry: &str, capabilities: &[String]) -> Result<(), String> {
    let (scope, _) = entry.split_once(':').ok_or_else(|| format!("{entry:?} is not written scope:what"))?;
    if !ASKED_LATER.contains(&scope) {
        return Err(format!("{scope} cannot be asked for while a plugin runs"));
    }
    scopes_of([entry]).validate(capabilities)
}

/// Entries written `scope:what`, of [`ASKED_LATER`]'s scopes, as scopes.
pub fn scopes_of<'a>(entries: impl IntoIterator<Item = &'a str>) -> Scopes {
    let mut scopes = Scopes::default();
    for (scope, what) in entries.into_iter().filter_map(|entry| entry.split_once(':')) {
        let list = match scope {
            "run" => &mut scopes.run,
            "net" => &mut scopes.net,
            _ => continue,
        };
        if !list.iter().any(|held| held == what) {
            list.push(what.to_owned());
        }
    }
    scopes
}

/// The scopes of a manifest by name, in the order they are written.
fn lists(scopes: &Scopes) -> [(&'static str, &Vec<String>); 11] {
    [
        ("messages", &scopes.messages),
        ("account", &scopes.account),
        ("api", &scopes.api),
        ("discord", &scopes.discord),
        ("net", &scopes.net),
        ("desktop", &scopes.desktop),
        ("read", &scopes.read),
        ("environment", &scopes.environment),
        ("security_key", &scopes.security_key),
        ("usb", &scopes.usb),
        ("run", &scopes.run),
    ]
}

/// Everything a plugin asks for, one entry each as `scope:what`: what the
/// user approves, and what is compared with what they approved before.
pub fn requested(scopes: &Scopes) -> BTreeSet<String> {
    lists(scopes).into_iter().flat_map(|(scope, list)| list.iter().map(move |entry| format!("{scope}:{entry}"))).collect()
}

/// One kind of thing a plugin can be allowed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Kind {
    /// What it is called in what the user decided: `scope:what` where the
    /// scope has a fixed set of words, and the scope alone where it holds a
    /// list the plugin names, as `net`.
    pub key: &'static str,
    /// The heading it is listed under.
    pub group: &'static str,
    pub title: &'static str,
    /// What it lets a plugin do, in a few words.
    pub detail: &'static str,
}

const fn kind(key: &'static str, group: &'static str, title: &'static str, detail: &'static str) -> Kind {
    Kind { key, group, title, detail }
}

/// Every permission there is, in the order they are shown. What is not
/// here every plugin may do: keep settings and data of its own, run in the
/// background, colour the window's border, open its own files in Notepad.
pub const KINDS: [Kind; 31] = [
    kind("messages:read", "Messages", "Read messages", "Read messages in the conversations you open"),
    kind("messages:read_selected", "Messages", "Read picked messages", "Read a message when you use it on one"),
    kind("messages:send", "Messages", "Send messages", "Send messages as you"),
    kind("messages:rewrite", "Messages", "Outgoing messages", "Change messages before they are sent"),
    kind("messages:display", "Messages", "Message display", "Change how messages are shown to you"),
    kind("messages:hide", "Messages", "Hide messages", "Hide messages in chat"),
    kind("messages:files", "Messages", "Attachments", "Read and send attachments"),
    kind("messages:manage", "Messages", "Manage messages", "Pin and unpin messages as you"),
    kind("account:identity", "Account", "Identity", "See which account is signed in"),
    kind("account:conversations", "Account", "Conversations", "See who is in your conversations"),
    kind("account:profiles", "Account", "Profiles", "See the profiles you open"),
    kind("account:friends", "Account", "Friends", "Make, see and revoke your friend invites"),
    kind("account:activity", "Account", "Activity", "See what you are listening to on Spotify"),
    kind("account:expressions", "Account", "Favourites", "See your favourite GIFs, emojis and stickers, and your servers' own"),
    kind("account:sessions", "Account", "Sessions", "See the devices signed in to your account"),
    kind("api", "Account", "Discord API", "Make requests as you"),
    kind("discord:interface", "Discord", "Interface", "Add to Discord's interface"),
    kind("discord:notifications", "Discord", "Notifications", "Show notifications and play sounds"),
    kind("discord:connections", "Discord", "Connections", "Change how linked accounts work"),
    kind("discord:requests", "Discord", "Requests", "Change or stop what Discord sends to its servers"),
    kind("net", "Network", "Internet", "Connect to these sites"),
    kind("desktop:clipboard", "This PC", "Clipboard", "Read and copy to the clipboard when you click its items or buttons"),
    kind("desktop:dialogs", "This PC", "Windows", "Show its own windows"),
    kind("desktop:save", "This PC", "Save files", "Save files where you choose"),
    kind("desktop:links", "This PC", "Open links", "Open web links in your browser when you click its items or buttons"),
    kind("read", "This PC", "Files", "Read these files"),
    kind("desktop:protected", "This PC", "Windows encryption", "Lock and unlock data with your Windows sign-in"),
    kind("environment", "This PC", "Environment", "Read these environment variables"),
    kind("run", "This PC", "Programs", "Run these programs outside the sandbox, yours or copies it installs"),
    kind("security_key", "Devices", "Security key", "Sign in to these sites with your security key"),
    kind("usb", "Devices", "USB", "Use these USB devices"),
];

/// The kind an entry of [`requested`] is of. `desktop:edit` is of none:
/// it reaches only the plugin's own files.
fn kind_of(entry: &str) -> Option<&'static Kind> {
    let scope = entry.split_once(':').map_or(entry, |(scope, _)| scope);
    KINDS.iter().find(|kind| kind.key == entry).or_else(|| KINDS.iter().find(|kind| kind.key == scope))
}

/// One thing a plugin asks to be allowed, which the user can switch off.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Permission {
    pub key: &'static str,
    pub group: &'static str,
    /// A word or two for it.
    pub title: &'static str,
    /// What it lets the plugin do.
    pub detail: &'static str,
    /// What exactly it is limited to, where that is a list: the sites,
    /// files, variables or devices the plugin named.
    pub items: Vec<String>,
    /// The entries of [`requested`] it stands for.
    pub entries: Vec<String>,
    /// Whether the plugin has it, as far as the user has said: until they
    /// have, what it would get if they turn it on as it is.
    pub allowed: bool,
}

/// What the plugin asks for, in the order of [`KINDS`].
pub fn describe(scopes: &Scopes) -> Vec<Permission> {
    let requested = requested(scopes);
    KINDS
        .iter()
        .filter_map(|kind| {
            let entries: Vec<String> =
                requested.iter().filter(|entry| kind_of(entry).is_some_and(|of| of.key == kind.key)).cloned().collect();
            // A list keeps the order the plugin gave it in.
            let items = lists(scopes).into_iter().find(|(scope, _)| *scope == kind.key).map(|(_, list)| list.clone());
            (!entries.is_empty()).then(|| Permission {
                key: kind.key,
                group: kind.group,
                title: kind.title,
                detail: kind.detail,
                items: items.unwrap_or_default(),
                entries,
                allowed: true,
            })
        })
        .collect()
}

/// `permissions`, as [`describe`] gives a manifest's, with `added`: what
/// the plugin asked for while it ran, in the permission of its kind.
pub fn listed_with(mut permissions: Vec<Permission>, added: &BTreeSet<String>) -> Vec<Permission> {
    for entry in added {
        let (Some(kind), Some((_, what))) = (kind_of(entry), entry.split_once(':')) else { continue };
        match permissions.iter_mut().find(|permission| permission.key == kind.key) {
            Some(permission) => {
                if !permission.entries.contains(entry) {
                    permission.entries.push(entry.clone());
                    permission.items.push(what.to_owned());
                }
            }
            None => permissions.push(Permission {
                key: kind.key,
                group: kind.group,
                title: kind.title,
                detail: kind.detail,
                items: vec![what.to_owned()],
                entries: vec![entry.clone()],
                allowed: true,
            }),
        }
    }
    permissions.sort_by_key(|permission| KINDS.iter().position(|kind| kind.key == permission.key));
    permissions
}

/// What the user has said about one plugin's permissions.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Decided {
    /// The entries they allowed.
    pub granted: BTreeSet<String>,
    /// The entries they switched off.
    pub denied: BTreeSet<String>,
    /// The entries that were in front of them when they turned it on.
    pub seen: BTreeSet<String>,
    /// The entries it asked for while it ran that they allowed then, which
    /// its manifest does not list.
    pub added: BTreeSet<String>,
    /// Whether they have ever turned it on.
    known: bool,
    everything: bool,
}

impl Decided {
    /// Everything allowed, whatever is asked: for a host that asks no one.
    pub fn everything() -> Self {
        Self { everything: true, ..Self::default() }
    }

    /// Whether the user turned the plugin on with all of this in front of
    /// them. A plugin they never turned on waits for them, as does one that
    /// asks for more than they saw.
    pub fn reviewed(&self, permissions: &[Permission]) -> bool {
        self.everything
            || (self.known
                && permissions.iter().flat_map(|permission| &permission.entries).all(|entry| self.seen.contains(entry)))
    }

    /// What it asked for while it ran and is still allowed: what it holds
    /// besides what its manifest lists.
    pub fn extra(&self) -> Scopes {
        scopes_of(self.added.iter().filter(|entry| self.granted.contains(*entry)).map(String::as_str))
    }

    /// Whether the plugin has the permission: every part of it was allowed.
    pub fn allows(&self, permission: &Permission) -> bool {
        self.everything || permission.entries.iter().all(|entry| self.granted.contains(entry))
    }

    /// `permissions` with each marked as the user has it: once they have
    /// reviewed them, what was allowed; before, everything they have not
    /// switched off.
    pub fn mark(&self, mut permissions: Vec<Permission>) -> Vec<Permission> {
        let reviewed = self.reviewed(&permissions);
        for permission in &mut permissions {
            permission.allowed = if reviewed {
                self.allows(permission)
            } else {
                !permission.entries.iter().any(|entry| self.denied.contains(entry))
            };
        }
        permissions
    }

    /// What is left of what a plugin asks for: the scopes it runs with. A
    /// permission that is off is taken out of them.
    pub fn limit(&self, scopes: &Scopes) -> Scopes {
        let mut left = scopes.clone();
        for permission in describe(scopes) {
            if self.allows(&permission) {
                continue;
            }
            let (scope, what) = permission.key.split_once(':').map_or((permission.key, None), |(scope, what)| (scope, Some(what)));
            let list = match scope {
                "messages" => &mut left.messages,
                "account" => &mut left.account,
                "api" => &mut left.api,
                "discord" => &mut left.discord,
                "net" => &mut left.net,
                "desktop" => &mut left.desktop,
                "read" => &mut left.read,
                "environment" => &mut left.environment,
                "security_key" => &mut left.security_key,
                "usb" => &mut left.usb,
                "run" => &mut left.run,
                other => unreachable!("{other} is not a scope"),
            };
            match what {
                Some(what) => list.retain(|held| held != what),
                None => list.clear(),
            }
        }
        left
    }
}

#[derive(Default, Deserialize, Serialize)]
struct Store {
    /// What the user allowed each plugin, by its ID.
    #[serde(default)]
    plugins: BTreeMap<String, BTreeSet<String>>,
    /// What they switched off.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    denied: BTreeMap<String, BTreeSet<String>>,
    /// What was in front of them when they turned it on.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    seen: BTreeMap<String, BTreeSet<String>>,
    /// What each asked for while it ran and they allowed then.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    added: BTreeMap<String, BTreeSet<String>>,
}

impl Store {
    fn of(&self, id: &str) -> Decided {
        let set = |sets: &BTreeMap<String, BTreeSet<String>>| sets.get(id).cloned().unwrap_or_default();
        let (granted, denied) = (set(&self.plugins), set(&self.denied));
        // A store written before permissions could be switched off one by
        // one holds only what was allowed, all of which was seen.
        let seen = self.seen.get(id).cloned().unwrap_or_else(|| granted.union(&denied).cloned().collect());
        let known = self.plugins.contains_key(id) || self.seen.contains_key(id);
        Decided { granted, denied, seen, added: set(&self.added), known, everything: false }
    }

    fn set(&mut self, id: &str, decided: Decided) {
        self.plugins.insert(id.to_owned(), decided.granted);
        self.denied.insert(id.to_owned(), decided.denied);
        self.seen.insert(id.to_owned(), decided.seen);
        self.added.insert(id.to_owned(), decided.added);
        self.denied.retain(|_, entries| !entries.is_empty());
        self.added.retain(|_, entries| !entries.is_empty());
    }
}

static STORE: Mutex<()> = Mutex::new(());

fn store(data: &Path) -> PathBuf {
    data.join(HOST_FOLDER).join("permissions.json")
}

/// The store; empty when there is none. A damaged one is `InvalidData`.
fn load(data: &Path) -> io::Result<Store> {
    match fs::read(store(data)) {
        Ok(bytes) => serde_json::from_slice(&bytes).map_err(|error| {
            io::Error::new(io::ErrorKind::InvalidData, format!("permissions.json is damaged: {error}"))
        }),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Store::default()),
        Err(error) => Err(error),
    }
}

/// What was decided for every plugin, read once for one scan of them. Never
/// kept for the next.
#[derive(Default)]
pub struct Snapshot(Store);

/// Reads what was decided for every plugin. A damaged store is an error of
/// kind `InvalidData`; any other may pass.
pub fn snapshot(data: &Path) -> io::Result<Snapshot> {
    let _store = STORE.lock().unwrap_or_else(PoisonError::into_inner);
    load(data).map(Snapshot)
}

impl Snapshot {
    pub fn decided(&self, id: &str) -> Decided {
        self.0.of(id)
    }
}

/// What the user has said about the plugin's permissions. `data` is the
/// folder that holds every plugin's data folder; this is kept in the host's
/// own folder there, which no plugin can reach. A store that cannot be read
/// allows nothing.
pub fn decided(data: &Path, id: &str) -> Decided {
    snapshot(data).unwrap_or_default().decided(id)
}

fn change(data: &Path, change: impl FnOnce(&mut Store)) -> io::Result<()> {
    let _store = STORE.lock().unwrap_or_else(PoisonError::into_inner);
    let path = store(data);
    let directory = path.parent().expect("a folder");
    fs::create_dir_all(directory)?;
    // The launcher, setup and every Phoenix running share the store.
    let lock = fs::File::options().read(true).write(true).create(true).truncate(false)
        .open(directory.join("permissions.lock"))?;
    lock.lock()?;
    // One that cannot be read now is not replaced by one with only this
    // change. A damaged one would stay so: it is kept beside a new one.
    let mut all = match load(data) {
        Err(error) if error.kind() == io::ErrorKind::InvalidData => {
            fs::copy(&path, path.with_file_name("permissions.damaged.json"))?;
            Store::default()
        }
        all => all?,
    };
    change(&mut all);
    let mut bytes = serde_json::to_vec_pretty(&all).map_err(io::Error::other)?;
    bytes.push(b'\n');
    let temporary = path.with_extension(format!("{}.tmp", std::process::id()));
    let write = || {
        use std::io::Write;
        let mut file = fs::File::create(&temporary)?;
        file.write_all(&bytes)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&temporary, &path)
    };
    write().inspect_err(|_| {
        let _ = fs::remove_file(&temporary);
    })
}

/// Records that the user allowed exactly `requested` for the plugin, with
/// all of it in front of them, and what they allowed it while it ran.
pub fn approve(data: &Path, id: &str, requested: &BTreeSet<String>) -> io::Result<()> {
    change(data, |all| {
        let before = all.of(id);
        let added: BTreeSet<String> = before.added.intersection(&before.granted).cloned().collect();
        let granted: BTreeSet<String> = requested.union(&added).cloned().collect();
        all.set(id, Decided { seen: granted.clone(), granted, added, ..Decided::default() });
    })
}

/// Records that the user turned the plugin on with `permissions` in front
/// of them: each is allowed, but for the ones they switched off.
pub fn settle(data: &Path, id: &str, permissions: &[Permission]) -> io::Result<()> {
    change(data, |all| {
        let mut decided = all.of(id);
        for permission in permissions {
            let off = permission.entries.iter().any(|entry| decided.denied.contains(entry));
            for entry in &permission.entries {
                decided.seen.insert(entry.clone());
                if off {
                    decided.granted.remove(entry);
                    decided.denied.insert(entry.clone());
                } else {
                    decided.granted.insert(entry.clone());
                }
            }
        }
        all.set(id, decided);
    })
}

/// Switches one of the plugin's permissions on or off.
pub fn decide(data: &Path, id: &str, permission: &Permission, allow: bool) -> io::Result<()> {
    change(data, |all| {
        let mut decided = all.of(id);
        // Until the plugin has been turned on with its permissions shown,
        // nothing is allowed: on only takes back an off.
        let reviewed = permission.entries.iter().all(|entry| decided.seen.contains(entry));
        for entry in &permission.entries {
            if allow {
                decided.denied.remove(entry);
                if reviewed {
                    decided.granted.insert(entry.clone());
                }
            } else {
                decided.granted.remove(entry);
                decided.denied.insert(entry.clone());
            }
        }
        all.set(id, decided);
    })
}

/// Records that the user allowed the plugin `entries` it asked for while
/// it ran: [`ASKED_LATER`]'s, checked with [`askable`].
pub fn add(data: &Path, id: &str, entries: &[String]) -> io::Result<()> {
    change(data, |all| {
        let mut decided = all.of(id);
        for entry in entries {
            decided.added.insert(entry.clone());
            decided.granted.insert(entry.clone());
            decided.seen.insert(entry.clone());
            decided.denied.remove(entry);
        }
        all.set(id, decided);
    })
}

/// Takes back what the plugin asked for while it ran and needs no longer,
/// as a program it installed and removed. What its manifest lists stays.
pub fn give_back(data: &Path, id: &str, entries: &[String]) -> io::Result<()> {
    change(data, |all| {
        let mut decided = all.of(id);
        for entry in entries {
            if decided.added.remove(entry) {
                decided.granted.remove(entry);
                decided.seen.remove(entry);
                decided.denied.remove(entry);
            }
        }
        all.set(id, decided);
    })
}

/// Forgets what was decided for the plugin.
pub fn forget(data: &Path, id: &str) -> io::Result<()> {
    change(data, |all| {
        all.plugins.remove(id);
        all.denied.remove(id);
        all.seen.remove(id);
        all.added.remove(id);
    })
}

/// Plugins that were renamed: the ID each had, and the one it has now. A
/// renamed plugin keeps what it had under its old ID: what the user allowed
/// it, its data and its sealed secrets. The list is kept here, and not in a
/// manifest, so that no plugin can claim another's.
pub const RENAMED: &[(&str, &str)] = &[("protonncord.grok-is-this-true", "protonncord.agents")];

/// The IDs the plugin `id` had before.
pub fn former_ids(id: &str) -> impl Iterator<Item = &'static str> + '_ {
    RENAMED.iter().filter(move |(_, now)| *now == id).map(|(before, _)| *before)
}

/// The ID the plugin that had `id` has now, if it was renamed.
pub fn renamed(id: &str) -> Option<&'static str> {
    RENAMED.iter().find(|(before, _)| *before == id).map(|(_, now)| *now)
}

/// Gives what was decided for the plugin `old` to `new`, the same plugin
/// renamed, unless something was decided for `new` already; whether it was
/// given. `old` keeps nothing.
pub fn adopt(data: &Path, old: &str, new: &str) -> io::Result<bool> {
    let due = |all: &Store| all.of(old).known && !all.of(new).known;
    {
        let _store = STORE.lock().unwrap_or_else(PoisonError::into_inner);
        match load(data) {
            Ok(all) if due(&all) => {}
            Err(error) if error.kind() != io::ErrorKind::InvalidData => return Err(error),
            _ => return Ok(false),
        }
    }
    let mut adopted = false;
    change(data, |all| {
        if due(all) {
            let decided = all.of(old);
            all.set(new, decided);
            all.plugins.remove(old);
            all.denied.remove(old);
            all.seen.remove(old);
            all.added.remove(old);
            adopted = true;
        }
    })?;
    Ok(adopted)
}

/// Approves what the manifest in `folder` asks for: for tools that install
/// a plugin on the user's say-so. What they had switched off stays off.
pub fn approve_manifest(data: &Path, folder: &Path) -> Result<(), String> {
    let text = fs::read_to_string(folder.join("plugin.json")).map_err(|error| error.to_string())?;
    approve_manifest_text(data, &text)
}

/// [`approve_manifest`] for a manifest that is not in a folder yet.
pub fn approve_manifest_text(data: &Path, manifest: &str) -> Result<(), String> {
    #[derive(Deserialize)]
    struct Asked {
        id: String,
        #[serde(default)]
        permissions: Scopes,
    }
    let asked: Asked = serde_json::from_str(manifest.strip_prefix('\u{feff}').unwrap_or(manifest))
        .map_err(|error| error.to_string())?;
    settle(data, &asked.id, &describe(&asked.permissions)).map_err(|error| error.to_string())
}

/// The name of the container a plugin's process runs in: the same for a
/// plugin every run.
pub fn container_name(id: &str) -> String {
    const PREFIX: &str = "protonncord.plugin.";
    if PREFIX.len() + id.len() <= 64 {
        return format!("{PREFIX}{id}");
    }
    // FNV-1a: stable across builds, unlike the standard library's hasher.
    let hash = id.bytes().fold(0xcbf2_9ce4_8422_2325u64, |hash, byte| (hash ^ u64::from(byte)).wrapping_mul(0x100_0000_01b3));
    format!("{PREFIX}{}.{hash:016x}", &id[..28])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scopes(json: &str) -> Scopes {
        serde_json::from_str(json).unwrap()
    }

    fn held(capabilities: &[&str]) -> Vec<String> {
        capabilities.iter().map(|&capability| capability.to_owned()).collect()
    }

    #[test]
    fn scopes_need_their_capability_and_well_formed_entries() {
        let net = scopes(r#"{"net":["api.example.com"]}"#);
        assert!(net.validate(&held(&["net"])).is_ok());
        assert!(net.validate(&held(&["settings"])).unwrap_err().contains("net capability"));
        for bad in [
            r#"{"net":["https://api.example.com"]}"#,
            r#"{"net":["*.example.com"]}"#,
            r#"{"net":["Example.com"]}"#,
            r#"{"net":["a.com","a.com"]}"#,
            r#"{"desktop":["everything"]}"#,
            r#"{"read":["relative\\file"]}"#,
            r#"{"read":["C:\\a\\..\\b"]}"#,
            r#"{"read":["%not a name%\\x"]}"#,
            r#"{"read":["\\\\server\\share\\x"]}"#,
            r#"{"environment":["lower"]}"#,
            r#"{"security_key":["Local Host"]}"#,
            r#"{"usb":["1209"]}"#,
            r#"{"usb":["1209:53C1"]}"#,
        ] {
            assert!(scopes(bad).validate(&held(&["net", "desktop", "devices"])).is_err(), "{bad}");
        }
        assert!(serde_json::from_str::<Scopes>(r#"{"everything":true}"#).is_err());
    }

    #[test]
    fn what_is_allowed_is_exactly_what_is_listed() {
        // SAFETY: the test's own variable, named for it alone.
        unsafe { std::env::set_var("PROTONCORD_GRANTS_TEST", r"C:\Users\someone\AppData\Roaming") };
        let scopes = scopes(
            r#"{"net":["api.example.com"],"desktop":["clipboard"],"usb":["1209:53c1"],"security_key":["localhost"],
                "read":["%PROTONCORD_GRANTS_TEST%\\App\\vault.bin","%PROTONCORD_GRANTS_UNSET%\\x","D:\\shared"]}"#,
        );
        assert!(scopes.validate(&held(&["net", "desktop", "devices"])).is_ok());
        assert!(scopes.allows_host("API.example.com") && !scopes.allows_host("example.com"));
        assert!(!scopes.allows_host("api.example.com.evil.net"));
        assert!(scopes.allows_desktop("clipboard") && !scopes.allows_desktop("dialogs"));
        assert!(scopes.allows_usb(0x1209, 0x53c1) && !scopes.allows_usb(0x1209, 0x53c2));
        assert!(scopes.allows_relying_party("localhost") && !scopes.allows_relying_party("example.com"));
        let programs: Scopes = serde_json::from_str(r#"{"run":["claude","codex"]}"#).unwrap();
        assert!(programs.validate(&held(&["desktop"])).is_ok());
        assert!(programs.validate(&held(&["net"])).is_err(), "running a program is carried by desktop");
        assert!(programs.allows_run("claude") && !programs.allows_run("Claude") && !programs.allows_run("cmd"));
        for bad in ["", "claude.exe", "codex.cmd", r"C:\x\claude", "../claude", "a/b", "Claude", "-x", "a..b", "a.", "a b"] {
            assert!(!valid_program(bad), "{bad}");
        }
        let read = |path: &str| scopes.allows_read(Path::new(path));
        assert!(read(r"C:\Users\someone\AppData\Roaming\App\vault.bin"));
        assert!(read(r"D:\shared\folder\file.txt"));
        assert!(!read(r"C:\Users\someone\AppData\Roaming\App\other.bin"));
        assert!(!read(r"C:\Users\someone\AppData\Roaming\App\vault.bin\..\other.bin"));
        assert!(!read(r"D:\shared\..\secret.txt"));
        assert!(!read(r"D:\sharedness\file.txt"));
        assert!(!read(r"\x"));
        assert!(!read(r"\\?\D:\shared\file.txt"));
        // A plugin may leave the variable for the host to fill in, but only
        // one its own entries name, and only to reach what they allow.
        let whole = PathBuf::from(r"C:\Users\someone\AppData\Roaming\App\vault.bin");
        assert_eq!(scopes.wanted(r"%PROTONCORD_GRANTS_TEST%\App\vault.bin"), Ok(Some(whole.clone())));
        assert_eq!(scopes.wanted(r"C:\Users\someone\AppData\Roaming\App\vault.bin"), Ok(Some(whole)));
        assert_eq!(scopes.wanted(r"%PROTONCORD_GRANTS_TEST%\App\other.bin"), Err(Refused));
        assert_eq!(scopes.wanted(r"%PROTONCORD_GRANTS_TEST%\App\..\App\vault.bin"), Err(Refused));
        assert_eq!(scopes.wanted(r"%PROTONCORD_GRANTS_UNSET%\x"), Ok(None));
        assert_eq!(scopes.wanted(r"%USERPROFILE%\x"), Err(Refused));
        assert_eq!(scopes.wanted(r"%PATH%"), Err(Refused));
    }

    #[test]
    fn a_plugin_waits_until_what_it_asks_for_has_been_seen() {
        let data = std::env::temp_dir().join(format!("protoncord-grants-{}", std::process::id()));
        let _ = fs::remove_dir_all(&data);
        let asks = describe(&scopes(r#"{"messages":["read"],"net":["api.example.com"]}"#));
        assert_eq!(asks.iter().map(|permission| permission.key).collect::<Vec<_>>(), ["messages:read", "net"]);
        assert_eq!(asks[1].entries, ["net:api.example.com"]);
        assert!(!decided(&data, "a.plugin").reviewed(&asks));
        settle(&data, "a.plugin", &asks).unwrap();
        let now = decided(&data, "a.plugin");
        assert!(now.reviewed(&asks) && asks.iter().all(|permission| now.allows(permission)));
        assert!(!decided(&data, "another.plugin").reviewed(&asks));
        // Asking for less is covered; asking for more is not.
        assert!(now.reviewed(&describe(&Scopes::default())));
        let more = describe(&scopes(r#"{"net":["api.example.com","evil.example"]}"#));
        assert!(!now.reviewed(&more) && !now.allows(&more[0]));
        let wider = describe(&scopes(r#"{"messages":["read","send"]}"#));
        assert!(!now.reviewed(&wider) && now.allows(&wider[0]) && !now.allows(&wider[1]));
        // One that asks for nothing past itself still waits to be turned on
        // the first time.
        let nothing = describe(&scopes(r#"{"desktop":["edit"]}"#));
        assert!(nothing.is_empty() && !decided(&data, "plain.plugin").reviewed(&nothing));
        settle(&data, "plain.plugin", &nothing).unwrap();
        assert!(decided(&data, "plain.plugin").reviewed(&nothing));
        // A plugin that replaces it is given what was decided, once.
        assert!(adopt(&data, "a.plugin", "renamed.plugin").unwrap());
        assert!(decided(&data, "renamed.plugin").reviewed(&asks) && !decided(&data, "a.plugin").known);
        assert!(!adopt(&data, "a.plugin", "renamed.plugin").unwrap());
        settle(&data, "a.plugin", &asks).unwrap();
        forget(&data, "renamed.plugin").unwrap();
        settle(&data, "renamed.plugin", &nothing).unwrap();
        assert!(!adopt(&data, "a.plugin", "renamed.plugin").unwrap(), "what it has of its own stays");
        assert!(!decided(&data, "renamed.plugin").reviewed(&asks));
        let first_scan = snapshot(&data).unwrap();
        forget(&data, "a.plugin").unwrap();
        assert!(first_scan.decided("a.plugin").reviewed(&asks));
        assert!(!snapshot(&data).unwrap().decided("a.plugin").reviewed(&asks));
        // What an earlier version stored as approved was all seen. The
        // interfaces it allowed then are no permissions now: a plugin
        // approved for "messaging" is asked again about messages.
        fs::write(store(&data), br#"{"plugins":{"a.plugin":["messaging","net","net:api.example.com","settings"]}}"#).unwrap();
        let earlier = decided(&data, "a.plugin");
        assert!(earlier.allows(&asks[1]) && !earlier.allows(&asks[0]) && !earlier.reviewed(&asks));
        assert!(earlier.reviewed(&asks[1..]));
        // A store that cannot be read allows nothing.
        fs::write(store(&data), b"{ not json").unwrap();
        assert!(!decided(&data, "a.plugin").reviewed(&asks));
        assert_eq!(snapshot(&data).err().map(|error| error.kind()), Some(io::ErrorKind::InvalidData));
        assert!(!adopt(&data, "a.plugin", "renamed.plugin").unwrap());
        // It is kept beside the new one that the next decision starts.
        settle(&data, "other", &asks).unwrap();
        assert!(decided(&data, "other").reviewed(&asks));
        assert_eq!(fs::read(store(&data).with_file_name("permissions.damaged.json")).unwrap(), b"{ not json");
        fs::remove_dir_all(&data).unwrap();
    }

    #[test]
    fn a_permission_that_is_off_takes_what_it_stands_for_away() {
        let data = std::env::temp_dir().join(format!("protoncord-grants-off-{}", std::process::id()));
        let _ = fs::remove_dir_all(&data);
        let asked = scopes(
            r#"{"messages":["read","send","files"],"account":["identity"],"api":["quests"],"discord":["interface","notifications"],
                "net":["api.example.com"],"desktop":["clipboard","dialogs","edit"],"read":["D:\\shared"],
                "environment":["A_KEY"],"security_key":["localhost"],"usb":["1209:53c1"]}"#,
        );
        assert!(asked.validate(&held(&["net", "desktop", "devices"])).is_ok());
        let asks = describe(&asked);
        let of = |key: &str| asks.iter().find(|permission| permission.key == key).unwrap();
        // Switched off before it was ever turned on: nothing is allowed yet,
        // and it stays off once the rest is.
        decide(&data, "a.plugin", of("net"), false).unwrap();
        decide(&data, "a.plugin", of("usb"), false).unwrap();
        decide(&data, "a.plugin", of("usb"), true).unwrap();
        let before = decided(&data, "a.plugin");
        assert!(!before.reviewed(&asks) && before.granted.is_empty());
        let shown: Vec<_> = before.mark(asks.clone()).into_iter().filter(|permission| !permission.allowed).map(|p| p.key).collect();
        assert_eq!(shown, ["net"]);
        settle(&data, "a.plugin", &asks).unwrap();
        let now = decided(&data, "a.plugin");
        assert!(now.reviewed(&asks) && !now.allows(of("net")) && now.allows(of("usb")) && now.allows(of("messages:read")));
        let limited = now.limit(&asked);
        assert!(limited.net.is_empty() && limited.usb == ["1209:53c1"] && limited.messages == asked.messages);
        // Each one by itself, and nothing else with it.
        for permission in &asks {
            if permission.key == "net" {
                continue;
            }
            decide(&data, "a.plugin", permission, false).unwrap();
            let limited = decided(&data, "a.plugin").limit(&asked);
            let gone: BTreeSet<String> = requested(&asked).difference(&requested(&limited)).cloned().collect();
            let expected: BTreeSet<String> =
                permission.entries.iter().cloned().chain(["net:api.example.com".to_owned()]).collect();
            assert_eq!(gone, expected, "{}", permission.key);
            decide(&data, "a.plugin", permission, true).unwrap();
        }
        // Its own files stay its own to open whatever is switched off.
        assert!(now.limit(&asked).allows_desktop("edit"));
        decide(&data, "a.plugin", of("net"), true).unwrap();
        assert_eq!(decided(&data, "a.plugin").limit(&asked), asked);
        assert_eq!(Decided::everything().limit(&asked), asked);
        fs::remove_dir_all(&data).unwrap();
    }

    #[test]
    fn permissions_are_general_and_a_plugin_is_shown_the_ones_it_asks_for() {
        let keys: BTreeSet<&str> = KINDS.iter().map(|kind| kind.key).collect();
        assert_eq!(keys.len(), KINDS.len());
        // Every word a manifest can use is a permission the user decides,
        // but for a plugin's own files.
        for (scope, words) in
            [("messages", &MESSAGES[..]), ("account", &ACCOUNT[..]), ("discord", &DISCORD[..]), ("desktop", &DESKTOP[..])]
        {
            for what in words {
                let key = format!("{scope}:{what}");
                assert_eq!(keys.contains(key.as_str()), key != "desktop:edit", "{key}");
            }
        }
        for scope in ["api", "net", "read", "environment", "security_key", "usb"] {
            assert!(keys.contains(scope), "{scope}");
        }
        assert!(KINDS.iter().all(|kind| !kind.title.is_empty() && !kind.detail.is_empty() && !kind.detail.ends_with('.')));
        let asked = scopes(
            r#"{"messages":["read_selected","display"],"net":["api.openai.com","api.deepl.com"],
                "desktop":["clipboard","edit"],"environment":["OPENAI_API_KEY"]}"#,
        );
        let told = describe(&asked);
        let shown: Vec<(&str, &str, Vec<&str>)> = told
            .iter()
            .map(|permission| (permission.group, permission.title, permission.items.iter().map(String::as_str).collect()))
            .collect();
        assert_eq!(
            shown,
            [
                ("Messages", "Read picked messages", vec![]),
                ("Messages", "Message display", vec![]),
                ("Network", "Internet", vec!["api.openai.com", "api.deepl.com"]),
                ("This PC", "Clipboard", vec![]),
                ("This PC", "Environment", vec!["OPENAI_API_KEY"]),
            ]
        );
        assert_eq!(describe(&scopes(r#"{"api":["quests"]}"#))[0].items, ["quests"]);
        assert!(describe(&Scopes::default()).is_empty());
    }

    #[test]
    fn a_permission_is_held_only_when_it_is_listed() {
        let some = scopes(r#"{"messages":["read","send"],"account":["identity"],"discord":["interface"],"desktop":["save"]}"#);
        for held in ["messages:read", "messages:send", "messages:read_selected", "account:identity", "discord:interface", "desktop:save"] {
            assert!(some.holds(held), "{held}");
        }
        for not in ["messages:files", "messages", "messages:", "account:conversations", "api:quests", "net:example.com", "read", ""] {
            assert!(!some.holds(not), "{not}");
        }
        // Picked messages are not every message.
        let picked = scopes(r#"{"messages":["read_selected"]}"#);
        assert!(picked.holds("messages:read_selected") && !picked.holds("messages:read"));
        for bad in [r#"{"messages":["everything"]}"#, r#"{"account":["token"]}"#, r#"{"api":["users"]}"#, r#"{"discord":["all"]}"#, r#"{"messages":["read","read"]}"#] {
            assert!(scopes(bad).validate(&[]).is_err(), "{bad}");
        }
    }

    #[test]
    fn container_names_fit_and_differ() {
        assert_eq!(container_name("a.b"), "protonncord.plugin.a.b");
        let long = "x".repeat(60);
        let other = format!("{}y", "x".repeat(59));
        assert!(container_name(&long).len() <= 64);
        assert_ne!(container_name(&long), container_name(&other));
    }

    #[test]
    fn what_a_plugin_asks_for_while_it_runs_is_kept_with_the_rest() {
        let held = held(&["desktop", "net"]);
        assert!(askable("run:gopls", &held).is_ok());
        assert!(askable("net:download.example.com", &held).is_ok());
        for bad in ["run:Gopls", "run:gopls.exe", "run:../x", "net:10.0.0.1", "messages:send", "read:C:\\x", "gopls"] {
            assert!(askable(bad, &held).is_err(), "{bad}");
        }
        assert!(askable("net:example.com", &self::held(&["desktop"])).is_err(), "net needs its capability");

        let data = std::env::temp_dir().join(format!("protoncord-grants-added-{}", std::process::id()));
        let _ = fs::remove_dir_all(&data);
        let manifest = scopes(r#"{"run":["luau-lsp"],"net":["github.com"]}"#);
        settle(&data, "x.plugin", &describe(&manifest)).unwrap();
        add(&data, "x.plugin", &["run:gopls".to_owned(), "net:dl.example.com".to_owned()]).unwrap();
        let decided = decided(&data, "x.plugin");
        assert!(decided.reviewed(&describe(&manifest)), "asking at run time needs no second look");
        assert_eq!(decided.extra().run, ["gopls"]);
        assert_eq!(decided.extra().net, ["dl.example.com"]);
        assert_eq!(decided.limit(&manifest), manifest, "the manifest's own are as they were");
        // The page lists them with the manifest's, as one permission each.
        let listed = decided.mark(listed_with(describe(&manifest), &decided.added));
        assert_eq!(listed_with(describe(&Scopes::default()), &decided.added).len(), 2, "a kind of its own when the manifest has none");
        let run = listed.iter().find(|permission| permission.key == "run").unwrap();
        assert_eq!((run.items.clone(), run.allowed), (vec!["luau-lsp".to_owned(), "gopls".to_owned()], true));
        // Switched off there, the added go with the rest.
        decide(&data, "x.plugin", run, false).unwrap();
        assert!(decided_after(&data).extra().run.is_empty());
        decide(&data, "x.plugin", run, true).unwrap();
        assert_eq!(decided_after(&data).extra().run, ["gopls"]);
        // Given back, they are gone; the manifest's stay.
        give_back(&data, "x.plugin", &["run:gopls".to_owned(), "run:luau-lsp".to_owned()]).unwrap();
        let after = decided_after(&data);
        assert!(after.extra().run.is_empty() && after.granted.contains("run:luau-lsp"));
        assert_eq!(after.extra().net, ["dl.example.com"]);
        forget(&data, "x.plugin").unwrap();
        assert!(decided_after(&data).added.is_empty());
        let _ = fs::remove_dir_all(&data);

        fn decided_after(data: &Path) -> Decided {
            super::decided(data, "x.plugin")
        }
    }
}
