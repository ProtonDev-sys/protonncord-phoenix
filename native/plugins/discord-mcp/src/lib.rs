//! DiscordMCP: lets AI tools that speak MCP use the user's Discord.
//!
//! The MCP server is `protonncord-discord-mcp.exe`, a program installed
//! beside this plugin that the AI tool starts (`server/` in this folder);
//! the plugin answers what it asks through files in its data folder (see
//! `service/`, which the Agents plugin serves its agents with too).
//! Everything a tool does to Discord is a request the host makes as the
//! user (`actions.request`), which never signs in, touches the account's
//! security or spends money, and which the user allows kind by kind with
//! the switches on this plugin's page. A tool never sees the account's
//! token.

use protoncord_phoenix_api::{
    Host, LogLevel, PcStr, Plugin, Status, TaskHandle, export_plugin,
    options::{Opt, Options, Row},
};
use protonncord_discord_mcp_service::{Allowed, Clients, Need, Service, program, queue, secret};
use serde_json::json;
use std::{
    ffi::c_void,
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

const VERSION: &str = "0.4.11";
/// This plugin's ID, which names its folders.
const ID: &str = "protonncord.discord-mcp";
/// Where a tool is told the switches are.
const PLACE: &str = "ProtonnCord > Plugins > DiscordMCP";

const OPTIONS: &[Opt] = &[
    Opt::section("What tools may do", ""),
    Opt::switch("read", "Read", "Servers, channels, messages, members and profiles", true),
    Opt::switch("send", "Send messages", "Messages, replies, files, threads and polls", true),
    Opt::switch("pings", "Ping people", "While off, nothing a tool sends mentions anyone", false),
    Opt::switch(
        "own",
        "Your messages and reactions",
        "Edit, delete and pin; add and remove your reactions; vote in polls",
        true,
    ),
    Opt::switch("organise", "Organise", "Server folders, mutes, read marks, notes and your nickname", true),
    Opt::switch("friends", "Friends and DMs", "Friend requests, blocks, new DMs and group DMs", false),
    Opt::switch(
        "moderate",
        "Moderate and manage servers",
        "Members, roles, channels, invites, webhooks and other people's messages",
        false,
    ),
    Opt::switch("servers", "Join and leave servers", "Accept invites, and leave servers you are in", false),
    Opt::switch(
        "other",
        "Anything else",
        "Every other request, such as changing your profile or deleting a server you own",
        false,
    ),
];

/// How long a Copy button says it copied.
const COPIED: Duration = Duration::from_secs(2);
/// After how long without a request the page says no tool is connected.
const IDLE: Duration = Duration::from_secs(120);

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The page, and the one secret the tools the user connects ask with.
struct Page {
    options: Options,
    /// What the Copy buttons copy the path of.
    program: String,
    secret: String,
    connected: AtomicBool,
    /// The Copy button last pressed, which says so for a moment.
    copied: Mutex<Option<(String, Instant)>>,
}

impl Clients for Page {
    fn allowed(&self, secret: &str) -> Option<Allowed> {
        let on = Need::ALL.into_iter().filter(|need| self.options.on(need.option()));
        (secret == self.secret).then(|| Allowed::new(on, self.options.on("pings"), PLACE))
    }

    /// Keeps the page saying whether a tool is connected, and the Copy
    /// button saying it copied for a moment.
    fn look(&self, asked: Option<Instant>, waiting: bool) -> Option<Instant> {
        let connected = waiting || asked.is_some_and(|asked| asked.elapsed() <= IDLE);
        let stale = lock(&self.copied).take_if(|(_, at)| at.elapsed() > COPIED).is_some();
        if self.connected.swap(connected, Ordering::AcqRel) != connected || stale {
            let _ = self.options.set_extra(self.connection());
        }
        let copied = lock(&self.copied).as_ref().map(|(_, at)| *at + COPIED);
        let idle = asked.filter(|_| connected && !waiting).map(|asked| asked + IDLE);
        copied.into_iter().chain(idle).min()
    }
}

impl Page {
    /// Whether a tool has asked anything lately, as the page says it.
    fn connection(&self) -> Vec<Row> {
        let (state, next) = if self.connected.load(Ordering::Acquire) {
            ("A tool is connected", "Switch DiscordMCP off to cut it off")
        } else {
            ("No tool is connected", "Copy one of these into the tool, then ask it about your Discord")
        };
        let copied = lock(&self.copied).as_ref().map(|(id, _)| id.clone());
        let copy = |id: &str, title: &str, subtitle: String| Row::Button {
            id: id.into(),
            title: title.into(),
            subtitle,
            label: if copied.as_deref() == Some(id) { "Copied" } else { "Copy" }.into(),
        };
        vec![
            Row::Section { title: "Connect a tool".into(), subtitle: String::new() },
            Row::Text { title: state.into(), subtitle: next.into() },
            copy("copy.command", "Command", self.program.clone()),
            copy("copy.json", "JSON entry", "For a tool with an mcpServers file, such as Claude or Cursor".into()),
            copy("copy.toml", "TOML entry", "For Codex's config.toml".into()),
        ]
    }

    /// What the Copy buttons copy.
    fn entry(&self, kind: &str) -> Option<String> {
        let program = &self.program;
        match kind {
            // In quotes: the path has a space in it for most users.
            "copy.command" => Some(format!("\"{program}\"")),
            "copy.json" => serde_json::to_string_pretty(&json!({ "mcpServers": { "discord": { "command": program, "args": [] } } })).ok(),
            // A TOML literal string takes a Windows path as it is.
            "copy.toml" => Some(format!("[mcp_servers.discord]\ncommand = '{program}'\n")),
            _ => None,
        }
    }
}

struct Shared {
    host: Host,
    page: Arc<Page>,
    service: Arc<Service>,
}

impl Shared {
    fn setting(&self, id: &str, value: u8) {
        let page = &self.page;
        let Some(entry) = page.entry(id) else {
            let _ = page.options.handle(id, value);
            return;
        };
        match self.host.desktop().and_then(|desktop| desktop.set_clipboard_text(&entry)) {
            Ok(()) => {
                *lock(&page.copied) = Some((id.to_owned(), Instant::now()));
                page.options.set_notice("");
                let _ = page.options.set_extra(page.connection());
                // Its "Copied" goes back to "Copy" in a moment.
                self.service.ring();
            }
            Err(_) => page.options.set_notice("It could not be copied. Allow Clipboard under Permissions below."),
        }
    }
}

struct DiscordMcp {
    shared: Arc<Shared>,
    timer: Option<TaskHandle>,
}

impl Plugin for DiscordMcp {
    fn new(host: Host) -> Result<Self, Status> {
        let folder = host.data_dir()?;
        let failed = |error: std::io::Error| {
            host.log(LogLevel::WARN, &format!("could not make the folder tools talk through: {error}"));
            protoncord_phoenix_api::ERROR
        };
        let secret = queue::prepare(&folder, secret).map_err(failed)?;
        let page = Arc::new(Page {
            options: Options::load(host, OPTIONS)?,
            program: program(&folder, ID),
            secret,
            connected: AtomicBool::new(false),
            copied: Mutex::new(None),
        });
        let service = Service::new(host, folder, Box::new(Arc::clone(&page)), VERSION).map_err(failed)?;
        // Events go to the subscriptions tools made, the plugin's only ones.
        let weak = Arc::downgrade(&service);
        service.set_listener(move |kinds| {
            let events = host.events().map_err(|status| format!("Events cannot be had ({status})."))?;
            if kinds == 0 {
                return events.unsubscribe().map_err(|status| format!("Events could not be stopped ({status})."));
            }
            let weak = weak.clone();
            events
                .subscribe(kinds, move |event| {
                    if let Some(service) = weak.upgrade() {
                        service.event(event);
                    }
                })
                .map_err(|status| format!("Events could not be subscribed to ({status})."))
        });
        Ok(Self { shared: Arc::new(Shared { host, page, service }), timer: None })
    }

    fn start(&mut self) -> Result<(), Status> {
        let page = &self.shared.page;
        page.options.publish(
            "DiscordMCP",
            "AI tools use your Discord as you, through a local MCP server. They never see your token, and nothing signs in, changes your account's security or spends money.",
        )?;
        page.options.set_extra(page.connection())?;
        let user = (&raw const self.shared).cast_mut().cast();
        // SAFETY: the plugin instance, and the Arc in it, outlive the
        // registration; the host drains events before dropping it.
        unsafe { page.options.settings().set_handler(Some(on_setting), user)? };
        self.timer = self.shared.service.start()?;
        Ok(())
    }

    fn stop(&mut self) -> Result<(), Status> {
        self.timer = None;
        self.shared.service.stop("DiscordMCP was switched off.");
        Ok(())
    }
}

unsafe extern "C" fn on_setting(user: *mut c_void, id: PcStr, _channel: u64, value: u8) {
    let _ = std::panic::catch_unwind(|| {
        // SAFETY: the user pointer is the plugin's `Arc<Shared>`.
        let shared = unsafe { &*user.cast::<Arc<Shared>>() };
        if let Ok(id) = unsafe { id.as_str() } {
            shared.setting(id, value);
        }
    });
}

export_plugin! {
    type: DiscordMcp,
    id: "protonncord.discord-mcp",
    name: "DiscordMCP",
    version: "0.4.11",
    capabilities: ["actions", "events", "features", "navigation", "chat", "desktop", "tasks", "settings", "storage"]
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    #[test]
    fn the_page_and_the_manifest_offer_the_same_switches() {
        let manifest: Value = serde_json::from_str(include_str!("../plugin.json")).unwrap();
        let listed: Vec<(&str, bool)> = manifest["settings"]["items"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|item| item["kind"] == "switch")
            .map(|item| (item["id"].as_str().unwrap(), item["checked"] == Value::Bool(true)))
            .collect();
        let offered: Vec<(&str, bool)> = OPTIONS
            .iter()
            .filter_map(|option| match *option {
                Opt::Switch { id, default, .. } => Some((id, default)),
                _ => None,
            })
            .collect();
        assert_eq!(listed, offered);
        assert_eq!(manifest["version"], VERSION);
        // Every kind of action is one of the switches.
        for need in Need::ALL {
            assert!(offered.iter().any(|(id, _)| *id == need.option()), "{need:?}");
        }
    }
}
