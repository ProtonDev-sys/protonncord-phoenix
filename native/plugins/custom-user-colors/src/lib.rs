//! CustomUserColors: Vencord's plugin of the same name for Phoenix. Names
//! of the users you list are drawn in the colours you give them.

use protoncord_phoenix_api::{
    Host, PcStr, Plugin, Status, export_plugin,
    options::{Opt, Options},
};
use protonncord_plugin_kit::header::{Decoration, Headed, assigned, assignments, headed, parse_color};
use std::{ffi::c_void, sync::Arc};

const OPTIONS: &[Opt] = &[
    Opt::section("Colours", ""),
    Opt::text(
        "colors",
        "Users and colours",
        "User ID, username or display name, then = and a colour, e.g. 123456789012345678=#ff8800. Separate them with commas",
        "",
    ),
    Opt::switch("over_roles", "Over role colours", "Also recolour names that have a role colour", true),
];

/// The colour to draw `line`'s name in, if its author is listed.
fn colour(line: &Headed, colors: &str, over_roles: bool) -> Option<u32> {
    if line.color.is_some() && !over_roles {
        return None;
    }
    assigned(&assignments(colors), line).and_then(parse_color)
}

struct CustomUserColors {
    host: Host,
    options: Arc<Options>,
}

impl Plugin for CustomUserColors {
    fn new(host: Host) -> Result<Self, Status> {
        Ok(Self { host, options: Arc::new(Options::load(host, OPTIONS)?) })
    }

    fn start(&mut self) -> Result<(), Status> {
        self.options.publish("CustomUserColors", "Draws the names of users you list in colours you pick.")?;
        // SAFETY: the plugin instance outlives the registration; the host
        // drains events before dropping it.
        unsafe { self.options.settings().set_handler(Some(on_event), (self as *mut Self).cast())? };
        let options = Arc::clone(&self.options);
        self.host.header()?.set(move |line| {
            let line = headed(line.json)?;
            let color = colour(&line, &options.text("colors"), options.on("over_roles"))?;
            Decoration::color(color).answer()
        })?;
        Ok(())
    }
}

unsafe extern "C" fn on_event(user: *mut c_void, id: PcStr, _channel: u64, value: u8) {
    let _ = std::panic::catch_unwind(|| {
        // SAFETY: the user pointer is the plugin instance.
        let plugin = unsafe { &*user.cast::<CustomUserColors>() };
        if let Ok(id) = unsafe { id.as_str() }
            && plugin.options.handle(id, value) == Ok(true)
            && let Ok(header) = plugin.host.header()
        {
            let _ = header.refresh();
        }
    });
}

export_plugin! {
    type: CustomUserColors,
    id: "protonncord.custom-user-colors",
    name: "CustomUserColors",
    version: "0.1.0",
    capabilities: ["header", "settings", "storage", "desktop"]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(id: u64, name: &str, color: Option<u32>) -> Headed {
        let mut line = Headed::default();
        line.message.author.id = id;
        line.message.author.username = "someone".into();
        line.name = name.into();
        line.color = color;
        line
    }

    #[test]
    fn listed_users_get_their_colour() {
        let colors = "56=#ff0000, Other=#00ff00, someone=#0000ff";
        assert_eq!(colour(&line(56, "Some One", None), colors, true), Some(0xff0000));
        assert_eq!(colour(&line(7, "Some One", None), colors, true), Some(0x0000ff));
        assert_eq!(colour(&line(7, "other", None), "Other=#00ff00", true), Some(0x00ff00));
        assert_eq!(colour(&line(7, "Nobody", None), "Other=#00ff00", true), None);
        assert_eq!(colour(&line(56, "x", None), "56=red", true), None);
    }

    #[test]
    fn role_colours_are_kept_when_asked() {
        assert_eq!(colour(&line(56, "x", Some(0x123456)), "56=#ff0000", false), None);
        assert_eq!(colour(&line(56, "x", Some(0x123456)), "56=#ff0000", true), Some(0xff0000));
    }
}
