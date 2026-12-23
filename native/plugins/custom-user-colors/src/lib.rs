//! CustomUserColors: Vencord's plugin of the same name for Phoenix. In
//! chat, the names of the people you pick are drawn in the colours you give
//! them. Picking somebody, on the page or in their own menu, gives them one
//! to start with; each has a row on the page to change it.
//!
//! Colours an earlier version had typed as `name = #ff8800` are used still:
//! see the kit's `people`.

use protoncord_phoenix_api::{
    Host, PcStr, Plugin, Shape, Status, export_plugin,
    options::{Opt, Options, Row},
};
use protonncord_plugin_kit::{
    header::{Decoration, parse_color},
    people::{Found, People},
};
use std::{ffi::c_void, sync::Arc};

const TITLE: &str = "CustomUserColors";
const DESCRIPTION: &str = "Draws the names of people you pick in colours of your choice.";
const OPTIONS: &[Opt] = &[Opt::switch("over_roles", "Over role colours", "", true)];
/// What people are given to start with, one or another by their ID: the
/// colours Discord offers for roles.
const COLOURS: [&str; 8] = ["#1abc9c", "#2ecc71", "#3498db", "#e91e63", "#f1c40f", "#e67e22", "#e74c3c", "#9b59b6"];

fn first(user: u64) -> String {
    COLOURS[(user >> 22) as usize % COLOURS.len()].to_owned()
}

/// A colour typed or picked, as `#rrggbb`; nothing, for a field emptied to
/// take somebody off; `None` for what is neither.
fn written(typed: &str) -> Option<String> {
    let digits = typed.trim().trim_start_matches('#');
    let six: String = if digits.len() == 3 { digits.chars().flat_map(|digit| [digit, digit]).collect() } else { digits.to_owned() };
    if six.is_empty() { Some(six) } else { parse_color(&six).map(|colour| format!("#{colour:06x}")) }
}

/// The colour to draw the name of who was found in.
fn colour(found: &Found, over_roles: bool) -> Option<u32> {
    if found.line.color.is_some() && !over_roles {
        return None;
    }
    parse_color(&found.value)
}

struct Shared {
    host: Host,
    options: Options,
    people: People,
}

impl Shared {
    fn show(&self) -> Result<(), Status> {
        let rows = self.people.rows("Colour Their Name", |id, title, value| Row::Shaped {
            id,
            title,
            subtitle: String::new(),
            value: value.to_owned(),
            hint: String::new(),
            shape: Shape::Colour { optional: true },
        });
        self.options.set_rows(rows, Vec::new())
    }

    fn event(&self, id: &str, value: u8) {
        let settings = self.options.settings();
        let changed = match self.people.set(settings, id, first, || written(&settings.input_text(id, 0).ok()?)) {
            Some(changed) => {
                // Also where nothing did: the row goes back to its colour.
                let _ = self.show();
                changed
            }
            None => self.options.handle(id, value) == Ok(true),
        };
        if changed && let Ok(header) = self.host.header() {
            let _ = header.refresh();
        }
    }
}

struct CustomUserColors {
    shared: Arc<Shared>,
}

impl Plugin for CustomUserColors {
    fn new(host: Host) -> Result<Self, Status> {
        let shared = Shared { host, options: Options::load(host, OPTIONS)?, people: People::load(host, "colors", false) };
        Ok(Self { shared: Arc::new(shared) })
    }

    fn start(&mut self) -> Result<(), Status> {
        let shared = &self.shared;
        let settings = shared.options.settings();
        settings.publish_page(TITLE, DESCRIPTION)?;
        shared.show()?;
        let user = (&raw const self.shared).cast_mut().cast();
        // SAFETY: the plugin instance, and the Arc in it, outlive the
        // registration; the host drains events before dropping it.
        unsafe { settings.set_handler(Some(on_event), user)? };
        let decorating = Arc::clone(shared);
        shared.host.header()?.set(move |line| {
            let found = decorating.people.of(line.json)?;
            if found.met {
                let _ = decorating.show();
            }
            Decoration::color(colour(&found, decorating.options.on("over_roles"))?).answer()
        })
    }
}

unsafe extern "C" fn on_event(user: *mut c_void, id: PcStr, _channel: u64, value: u8) {
    let _ = std::panic::catch_unwind(|| {
        // SAFETY: the user pointer is the plugin's `Arc<Shared>`.
        let shared = unsafe { &*user.cast::<Arc<Shared>>() };
        if let Ok(id) = unsafe { id.as_str() } {
            shared.event(id, value);
        }
    });
}

export_plugin! {
    type: CustomUserColors,
    id: "protonncord.custom-user-colors",
    name: "CustomUserColors",
    version: "0.1.0",
    capabilities: ["header", "settings", "storage"]
}

#[cfg(test)]
mod tests {
    use super::*;
    use protonncord_plugin_kit::header::Headed;

    #[test]
    fn a_colour_is_kept_as_six_digits() {
        assert_eq!(written(" FF8800 ").as_deref(), Some("#ff8800"));
        assert_eq!(written("#f80").as_deref(), Some("#ff8800"));
        assert_eq!(written("").as_deref(), Some(""));
        assert_eq!(written("red"), None);
        assert!((0..20).all(|made| parse_color(&first(made << 22)).is_some()));
        assert_ne!(first(1 << 22), first(2 << 22));
    }

    #[test]
    fn role_colours_are_kept_when_asked() {
        let found = |color| Found { line: Headed { color, ..Headed::default() }, value: "#ff0000".into(), met: false };
        assert_eq!(colour(&found(None), false), Some(0xff0000));
        assert_eq!(colour(&found(Some(0x123456)), false), None);
        assert_eq!(colour(&found(Some(0x123456)), true), Some(0xff0000));
        // What an earlier version let be typed.
        assert_eq!(colour(&Found { value: "red".into(), ..found(None) }, true), None);
    }
}
