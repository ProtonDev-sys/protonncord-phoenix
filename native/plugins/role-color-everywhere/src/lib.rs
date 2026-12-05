//! RoleColorEverywhere: Vencord's plugin of the same name for Phoenix, on
//! author lines. A name Phoenix draws without a colour is drawn in the
//! colour of the author's highest role that has one.
//!
//! Vencord's plugin colours mentions, member list headers, voice users,
//! reactors, poll voters and message text; none of those can be coloured
//! from a plugin yet.

use protoncord_phoenix_api::{Host, LogLevel, Plugin, SettingsItem, Status, export_plugin};
use protonncord_plugin_kit::header::{Decoration, Headed, headed};
use std::sync::atomic::{AtomicU8, Ordering};

/// The colour of `line`'s author's highest coloured role.
fn top_colour(line: &Headed) -> Option<u32> {
    line.roles.as_ref()?.iter().find_map(|role| role.color)
}

/// The colour to draw `line`'s name in, if Phoenix leaves it plain.
fn colour(line: &Headed) -> Option<u32> {
    if line.color.is_some() {
        return None;
    }
    top_colour(line)
}

struct RoleColorEverywhere {
    host: Host,
}

impl Plugin for RoleColorEverywhere {
    fn new(host: Host) -> Result<Self, Status> {
        Ok(Self { host })
    }

    fn start(&mut self) -> Result<(), Status> {
        const DESCRIPTION: &str = "Draws author names in their top role's colour wherever Phoenix draws them plain.";
        let settings = self.host.settings()?;
        settings.publish_page("RoleColorEverywhere", DESCRIPTION)?;
        settings.set_items(&[SettingsItem::Text {
            title: "Where",
            subtitle: "Author lines only. Mentions, the member list, voice, reactions and polls are not coloured yet",
        }])?;
        let host = self.host;
        // What has been logged: 1 a name coloured, 2 a name whose own
        // colour is its top role's, 4 one whose colour is not.
        let logged = AtomicU8::new(0);
        let once = move |bit: u8, message: &str| {
            if logged.fetch_or(bit, Ordering::Relaxed) & bit == 0 {
                host.log(LogLevel::INFO, message);
            }
        };
        self.host.header()?.set(move |line| {
            let line = headed(line.json)?;
            match (line.color, top_colour(&line)) {
                (Some(own), Some(top)) if own == top => once(2, "a name's own colour is its top role's"),
                (Some(own), Some(top)) => once(4, &format!("a name's own colour #{own:06x} is not its top role's #{top:06x}")),
                _ => {}
            }
            let color = colour(&line)?;
            once(1, "coloured a plain name with its top role's colour");
            Decoration::color(color).answer()
        })
    }
}

export_plugin! {
    type: RoleColorEverywhere,
    id: "protonncord.role-color-everywhere",
    name: "RoleColorEverywhere",
    version: "0.1.0",
    capabilities: ["header", "settings"]
}

#[cfg(test)]
mod tests {
    use super::*;
    use protonncord_plugin_kit::header::Role;

    fn line(color: Option<u32>, roles: &[Option<u32>]) -> Headed {
        let mut line = Headed::default();
        line.color = color;
        line.roles = Some(roles.iter().map(|&color| Role { color, ..Role::default() }).collect());
        line
    }

    #[test]
    fn plain_names_take_the_top_coloured_role() {
        assert_eq!(colour(&line(None, &[None, Some(0x00ff00), Some(0x0000ff)])), Some(0x00ff00));
        assert_eq!(colour(&line(None, &[None])), None);
        assert_eq!(colour(&line(Some(0x123456), &[Some(0x00ff00)])), None);
        assert_eq!(colour(&Headed::default()), None);
    }
}
