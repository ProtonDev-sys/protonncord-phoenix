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
    Opt::switch("bots", "Bots", "", false),
    Opt::table("hidden", "Hidden roles", &["Role name"]),
];

/// What the options come to, worked out when they change.
#[derive(Default)]
struct Settings {
    bots: bool,
    /// Names, in small letters, and IDs of roles that are not shown.
    hidden: HashSet<String>,
}

impl Settings {
    fn read(options: &Options) -> Self {
        Self { bots: options.on("bots"), hidden: names(options.rows("hidden").iter().flatten()) }
    }
}

/// The names in `cells`. Several were typed in one before each had a row.
fn names<'a>(cells: impl Iterator<Item = &'a String>) -> HashSet<String> {
    cells
        .flat_map(|cell| std::iter::once(cell.as_str()).chain(cell.split([',', ';', '\n'])))
        .map(|name| name.trim().to_lowercase())
        .filter(|name| !name.is_empty())
        .collect()
}

/// Whether a role's name says anything: many servers have roles named with
/// lines or blanks, to part the others in the list.
fn says_something(name: &str) -> bool {
    name.chars().any(|letter| match letter {
        // Blanks that count as letters or symbols.
        '\u{115f}' | '\u{1160}' | '\u{2800}' | '\u{3164}' | '\u{ffa0}' => false,
        '\u{2600}'..='\u{27bf}' | '\u{1f000}'..='\u{1faff}' => true,
        letter => letter.is_alphanumeric(),
    })
}

/// The role to show on `line`: the author's highest one that is not hidden
/// and says more than the name it goes beside, as a bot's own role does not.
fn shown<'a>(line: &'a Headed, settings: &Settings) -> Option<&'a Role> {
    let author = &line.message.author;
    if author.bot && !settings.bots {
        return None;
    }
    line.roles.as_ref()?.iter().find(|role| {
        let name = role.name.trim();
        says_something(name)
            && !name.eq_ignore_ascii_case(line.name.trim())
            && !name.eq_ignore_ascii_case(author.username.trim())
            && !settings.hidden.contains(&name.to_lowercase())
            && !settings.hidden.contains(&role.id.to_string())
    })
}

struct ShowRolesInChat {
    host: Host,
    options: Options,
    settings: Arc<Mutex<Settings>>,
}

impl Plugin for ShowRolesInChat {
    fn new(host: Host) -> Result<Self, Status> {
        let options = Options::load(host, OPTIONS)?;
        let settings = Arc::new(Mutex::new(Settings::read(&options)));
        Ok(Self { host, options, settings })
    }

    fn start(&mut self) -> Result<(), Status> {
        self.options.publish("ShowRolesInChat", "Shows the author's highest server role on their messages.")?;
        // SAFETY: the plugin instance outlives the registration; the host
        // drains events before dropping it.
        unsafe { self.options.settings().set_handler(Some(on_event), (self as *mut Self).cast())? };
        let settings = Arc::clone(&self.settings);
        let host = self.host;
        // The first few roles shown, logged once each.
        let logged = Mutex::new(HashSet::new());
        self.host.header()?.set(move |line| {
            // Only servers have roles.
            if line.json.contains(r#""roles":null"#) || line.json.contains(r#""roles":[]"#) {
                return None;
            }
            let line = headed(line.json)?;
            let role = shown(&line, &settings.lock().unwrap_or_else(PoisonError::into_inner))?;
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
        {
            *plugin.settings.lock().unwrap_or_else(PoisonError::into_inner) = Settings::read(&plugin.options);
            if let Ok(header) = plugin.host.header() {
                let _ = header.refresh();
            }
        }
    });
}

export_plugin! {
    type: ShowRolesInChat,
    id: "protonncord.show-roles-in-chat",
    name: "ShowRolesInChat",
    version: "0.1.0",
    capabilities: ["header", "settings", "storage"]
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

    fn settings(bots: bool, hidden: &[&str]) -> Settings {
        let cells: Vec<String> = hidden.iter().map(|cell| (*cell).to_owned()).collect();
        Settings { bots, hidden: names(cells.iter()) }
    }

    #[test]
    fn the_highest_role_not_hidden_is_shown() {
        let roles = Some(vec![role(3, "Admins"), role(2, "Mods"), role(1, "Équipe")]);
        let name = |line: &Headed, bots, hide: &[&str]| shown(line, &settings(bots, hide)).map(|role| role.name.clone());
        let person = line(false, roles.clone());
        assert_eq!(name(&person, false, &[]).as_deref(), Some("Admins"));
        assert_eq!(name(&person, false, &["admins", "2"]).as_deref(), Some("Équipe"));
        assert_eq!(name(&person, false, &["admins", "mods", " équipe"]), None);
        // Typed in one field, in an earlier version.
        assert_eq!(name(&person, false, &["admins, 2"]).as_deref(), Some("Équipe"));
        let bot = line(true, roles);
        assert_eq!(name(&bot, false, &[]), None);
        assert_eq!(name(&bot, true, &[]).as_deref(), Some("Admins"));
    }

    #[test]
    fn a_role_that_says_nothing_is_passed_over() {
        let mut bot = line(true, Some(vec![role(4, "━━━━━━"), role(3, "\u{2800}"), role(2, "Helper Bot"), role(1, "Music")]));
        bot.message.author.username = "helper bot".into();
        assert_eq!(shown(&bot, &settings(true, &[])).map(|role| role.id), Some(1));
        assert!(says_something("🔥") && says_something("管理者") && says_something("-- Staff --") && !says_something("· · ·"));
    }

    #[test]
    fn nothing_is_shown_without_roles() {
        assert_eq!(shown(&line(false, None), &settings(true, &[])), None);
        assert_eq!(shown(&line(false, Some(Vec::new())), &settings(true, &[])), None);
        assert_eq!(shown(&line(false, Some(vec![role(1, " ")])), &settings(true, &[])), None);
    }
}
