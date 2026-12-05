//! ShowRolesInChat: Equicord's plugin of the same name for Phoenix. A
//! message's author line shows the author's highest role in the server,
//! leaving out roles you hide.

use protoncord_phoenix_api::{
    Host, LogLevel, PcStr, Plugin, Status, export_plugin,
    options::{Opt, Options},
};
use protonncord_plugin_kit::header::{Decoration, Headed, Role, headed};
use std::{
    collections::HashSet,
    ffi::c_void,
    sync::{Arc, Mutex, PoisonError},
};

const OPTIONS: &[Opt] = &[
    Opt::section("Roles", ""),
    Opt::switch("bots", "Bots", "Show the highest role of bots too", false),
    Opt::text("hidden", "Hidden roles", "Role names or IDs never to show, separated by commas", ""),
];

/// Whether `role` is one of the `hidden` names or IDs.
fn hidden(role: &Role, hidden: &str) -> bool {
    let id = role.id.to_string();
    hidden.split([',', ';', '\n']).map(str::trim).any(|entry| entry == id || entry.eq_ignore_ascii_case(role.name.trim()))
}

/// The role to show on `line`: the author's highest one not hidden.
fn shown<'a>(line: &'a Headed, bots: bool, hide: &str) -> Option<&'a Role> {
    if line.message.author.bot && !bots {
        return None;
    }
    line.roles.as_ref()?.iter().find(|role| !role.name.trim().is_empty() && !hidden(role, hide))
}

struct ShowRolesInChat {
    host: Host,
    options: Arc<Options>,
}

impl Plugin for ShowRolesInChat {
    fn new(host: Host) -> Result<Self, Status> {
        Ok(Self { host, options: Arc::new(Options::load(host, OPTIONS)?) })
    }

    fn start(&mut self) -> Result<(), Status> {
        self.options.publish("ShowRolesInChat", "Shows the author's highest server role on their messages.")?;
        // SAFETY: the plugin instance outlives the registration; the host
        // drains events before dropping it.
        unsafe { self.options.settings().set_handler(Some(on_event), (self as *mut Self).cast())? };
        let options = Arc::clone(&self.options);
        let host = self.host;
        // The first few roles shown, logged once each.
        let logged = Mutex::new(HashSet::new());
        self.host.header()?.set(move |line| {
            let line = headed(line.json)?;
            let role = shown(&line, options.on("bots"), &options.text("hidden"))?;
            let mut logged = logged.lock().unwrap_or_else(PoisonError::into_inner);
            if logged.len() < 5 && logged.insert(role.id) {
                host.log(LogLevel::INFO, &format!("showed the role \"{}\" on an author line", role.name.trim()));
            }
            Decoration::tag(role.name.trim()).answer()
        })?;
        Ok(())
    }
}

unsafe extern "C" fn on_event(user: *mut c_void, id: PcStr, _channel: u64, value: u8) {
    let _ = std::panic::catch_unwind(|| {
        // SAFETY: the user pointer is the plugin instance.
        let plugin = unsafe { &*user.cast::<ShowRolesInChat>() };
        if let Ok(id) = unsafe { id.as_str() }
            && plugin.options.handle(id, value) == Ok(true)
            && let Ok(header) = plugin.host.header()
        {
            let _ = header.refresh();
        }
    });
}

export_plugin! {
    type: ShowRolesInChat,
    id: "protonncord.show-roles-in-chat",
    name: "ShowRolesInChat",
    version: "0.1.0",
    capabilities: ["header", "settings", "storage", "desktop"]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn role(id: u64, name: &str) -> Role {
        Role { id, name: name.into(), ..Role::default() }
    }

    fn line(bot: bool, roles: Option<Vec<Role>>) -> Headed {
        let mut line = Headed::default();
        line.message.author.bot = bot;
        line.roles = roles;
        line
    }

    #[test]
    fn the_highest_role_not_hidden_is_shown() {
        let roles = Some(vec![role(3, "Admins"), role(2, "Mods"), role(1, "Members")]);
        let name = |line: &Headed, bots, hide| shown(line, bots, hide).map(|role| role.name.clone());
        let person = line(false, roles.clone());
        assert_eq!(name(&person, false, "").as_deref(), Some("Admins"));
        assert_eq!(name(&person, false, "admins, 2").as_deref(), Some("Members"));
        assert_eq!(name(&person, false, "Admins;Mods\nMembers"), None);
        let bot = line(true, roles);
        assert_eq!(name(&bot, false, ""), None);
        assert_eq!(name(&bot, true, "").as_deref(), Some("Admins"));
    }

    #[test]
    fn nothing_is_shown_without_roles() {
        assert_eq!(shown(&line(false, None), true, ""), None);
        assert_eq!(shown(&line(false, Some(Vec::new())), true, ""), None);
        assert_eq!(shown(&line(false, Some(vec![role(1, " ")])), true, ""), None);
    }
}
