//! ShowMeYourName: Vencord's plugin of the same name for Phoenix. The
//! author line shows the username beside the display name or server
//! nickname.

use protoncord_phoenix_api::{
    Host, PcStr, Plugin, Status, export_plugin,
    options::{Opt, Options},
};
use protonncord_plugin_kit::{
    header::{Decoration, Headed, headed},
    saved::take_over,
};
use std::{ffi::c_void, sync::Arc};

const NAME_FIRST: &str = "Display Name (username)";
const USERNAME_FIRST: &str = "username (Display Name)";
const USERNAME_ONLY: &str = "username";

const OPTIONS: &[Opt] = &[Opt::choice("show", "Show names as", "", &[NAME_FIRST, USERNAME_FIRST, USERNAME_ONLY], NAME_FIRST)];

/// What the two switches of an earlier version come to.
fn switched(first: bool, only: bool) -> Option<&'static str> {
    if only { Some(USERNAME_ONLY) } else { first.then_some(USERNAME_FIRST) }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    /// `Display (username)`
    NameFirst,
    /// `username (Display)`
    UsernameFirst,
    UsernameOnly,
}

/// The name to show for `line`, or `None` when it already is the username.
fn shown(line: &Headed, mode: Mode) -> Option<String> {
    let username = line.message.author.username.as_str();
    let name = line.name.as_str();
    if username.is_empty() || name.is_empty() || name.eq_ignore_ascii_case(username) {
        return None;
    }
    Some(match mode {
        Mode::NameFirst => format!("{name} ({username})"),
        Mode::UsernameFirst => format!("{username} ({name})"),
        Mode::UsernameOnly => username.to_owned(),
    })
}

struct ShowMeYourName {
    host: Host,
    options: Arc<Options>,
}

impl ShowMeYourName {
    fn mode(options: &Options) -> Mode {
        match options.text("show").as_str() {
            USERNAME_ONLY => Mode::UsernameOnly,
            USERNAME_FIRST => Mode::UsernameFirst,
            _ => Mode::NameFirst,
        }
    }
}

impl Plugin for ShowMeYourName {
    fn new(host: Host) -> Result<Self, Status> {
        take_over(host, "show", &["username_first", "username_only"], |old| {
            let on = |id| old.on(id) == Some(true);
            switched(on("username_first"), on("username_only")).map(|show| ("show", show.to_owned())).into_iter().collect()
        });
        Ok(Self { host, options: Arc::new(Options::load(host, OPTIONS)?) })
    }

    fn start(&mut self) -> Result<(), Status> {
        self.options.publish("ShowMeYourName", "Shows usernames beside display names and nicknames.")?;
        // SAFETY: the plugin instance outlives the registration; the host
        // drains events before dropping it.
        unsafe { self.options.settings().set_handler(Some(on_event), (self as *mut Self).cast())? };
        let options = Arc::clone(&self.options);
        self.host.header()?.set(move |line| {
            let line = headed(line.json)?;
            Decoration { name: shown(&line, Self::mode(&options)), ..Decoration::default() }.answer()
        })?;
        Ok(())
    }
}

unsafe extern "C" fn on_event(user: *mut c_void, id: PcStr, _channel: u64, value: u8) {
    let _ = std::panic::catch_unwind(|| {
        // SAFETY: the user pointer is the plugin instance.
        let plugin = unsafe { &*user.cast::<ShowMeYourName>() };
        if let Ok(id) = unsafe { id.as_str() }
            && plugin.options.handle(id, value) == Ok(true)
            && let Ok(header) = plugin.host.header()
        {
            let _ = header.refresh();
        }
    });
}

export_plugin! {
    type: ShowMeYourName,
    id: "protonncord.show-me-your-name",
    name: "ShowMeYourName",
    version: "0.1.0",
    capabilities: ["header", "settings", "storage"]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(username: &str, name: &str) -> Headed {
        let mut line = Headed::default();
        line.message.author.username = username.into();
        line.name = name.into();
        line
    }

    #[test]
    fn the_username_goes_beside_the_name() {
        assert_eq!(shown(&line("someone", "Some One"), Mode::NameFirst).as_deref(), Some("Some One (someone)"));
        assert_eq!(shown(&line("someone", "Some One"), Mode::UsernameFirst).as_deref(), Some("someone (Some One)"));
        assert_eq!(shown(&line("someone", "Some One"), Mode::UsernameOnly).as_deref(), Some("someone"));
    }

    #[test]
    fn the_switches_of_before_are_taken_over() {
        assert_eq!((switched(false, false), switched(true, false)), (None, Some(USERNAME_FIRST)));
        assert_eq!((switched(false, true), switched(true, true)), (Some(USERNAME_ONLY), Some(USERNAME_ONLY)));
    }

    #[test]
    fn a_name_that_is_the_username_is_left() {
        assert_eq!(shown(&line("someone", "Someone"), Mode::NameFirst), None);
        assert_eq!(shown(&line("", "Some One"), Mode::NameFirst), None);
    }
}
