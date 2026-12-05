//! CopyProfileColors: Equicord's plugin of the same name for Phoenix. A
//! user's menu gets Copy Profile Colors, which copies the two theme colours
//! of their profile as `#rrggbb,#rrggbb`, primary first: the form
//! FakeProfileThemes takes.
//!
//! The colours come from the profile Phoenix last received for the user,
//! so their profile must have been opened since Phoenix started. A server
//! profile's own colours are copied when the user's profile has none.

use protoncord_phoenix_api::{
    Desktop, Dialog, Host, LogLevel, MENU_ICON_COPY, MENU_USER, MenuClick, MenuItem, Menus, NOT_FOUND, Plugin, Profiles,
    SettingsItem, Status, export_plugin,
};
use protonncord_plugin_kit::{clicked_id, user_name};
use serde_json::Value;

const TITLE: &str = "CopyProfileColors";
const DESCRIPTION: &str = "Adds Copy Profile Colors to a user's menu.";
const ITEM: &str = "copy-profile-colors";
const ROW_SUBTITLE: &str = "On a user's menu: their profile's two theme colours, as #rrggbb,#rrggbb";

/// The colours of a theme as copied: primary, then accent.
fn shown(colours: &[u64]) -> Option<String> {
    match colours {
        [primary, accent] if *primary <= 0xff_ffff && *accent <= 0xff_ffff => Some(format!("#{primary:06x},#{accent:06x}")),
        _ => None,
    }
}

fn theme(part: &Value) -> Option<String> {
    let colours: Vec<u64> = part.get("theme_colors")?.as_array()?.iter().filter_map(Value::as_u64).collect();
    shown(&colours)
}

/// What a click copies, or why it copies nothing.
#[derive(Debug, PartialEq, Eq)]
enum Found {
    Colours(String),
    None(String),
}

/// The colours of a profile as Discord sent it: the user's own, else the
/// server profile's.
fn colours(profile: &str) -> Found {
    let Ok(profile) = serde_json::from_str::<Value>(profile) else { return Found::None("Their profile could not be read.".into()) };
    if let Some(colours) = theme(&profile["user_profile"]).or_else(|| theme(&profile["guild_member_profile"])) {
        return Found::Colours(colours);
    }
    let name = user_name(&profile["user"]).unwrap_or("They");
    Found::None(format!("{name} has no profile colours."))
}

struct CopyProfileColors {
    host: Host,
    menus: Menus,
}

fn tell(desktop: Desktop, body: &str) {
    let _ = desktop.show(&Dialog { title: "Profile colours", body, markdown: false, buttons: &[], image: None, active: None });
}

fn clicked(host: Host, profiles: Profiles, click: &MenuClick<'_>) {
    if click.item != ITEM {
        return;
    }
    let Some(user) = clicked_id(click.target, "user") else { return };
    let Ok(desktop) = host.desktop() else { return };
    let found = match profiles.get(user) {
        Ok(profile) => colours(&profile),
        Err(NOT_FOUND) => Found::None("Open their profile first, so Phoenix has it.".into()),
        Err(status) => {
            host.log(LogLevel::WARN, &format!("could not read the profile: {status}"));
            return;
        }
    };
    match found {
        Found::Colours(text) => match desktop.set_clipboard_text(&text) {
            Ok(()) => host.log(LogLevel::INFO, "copied profile colours"),
            Err(status) => host.log(LogLevel::WARN, &format!("could not copy the profile colours: {status}")),
        },
        Found::None(why) => {
            host.log(LogLevel::INFO, "had no profile colours to copy");
            tell(desktop, &why);
        }
    }
}

impl Plugin for CopyProfileColors {
    fn new(host: Host) -> Result<Self, Status> {
        Ok(Self { host, menus: host.menus()? })
    }

    fn start(&mut self) -> Result<(), Status> {
        let settings = self.host.settings()?;
        settings.publish_page(TITLE, DESCRIPTION)?;
        settings.set_items(&[SettingsItem::Text { title: "Copy Profile Colors", subtitle: ROW_SUBTITLE }])?;
        let (host, profiles) = (self.host, self.host.profiles()?);
        self.menus.set_handler(move |click| clicked(host, profiles, click))?;
        self.menus.set_items(&[MenuItem { menu: MENU_USER, id: ITEM, label: "Copy Profile Colors", flags: 0, icon: MENU_ICON_COPY }])?;
        Ok(())
    }
}

export_plugin! {
    type: CopyProfileColors,
    id: "protonncord.copy-profile-colors",
    name: "CopyProfileColors",
    version: "0.1.0",
    capabilities: ["menus", "profiles", "desktop", "settings"]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copies_the_users_colours_first() {
        let profile = r#"{"user":{"id":"1","username":"one"},"user_profile":{"theme_colors":[12591136,2113728]},
            "guild_member_profile":{"theme_colors":[1,2]}}"#;
        assert_eq!(colours(profile), Found::Colours("#c02020,#2040c0".into()));
        let server = r#"{"user":{"id":"1"},"user_profile":{"theme_colors":null},"guild_member_profile":{"theme_colors":[255,0]}}"#;
        assert_eq!(colours(server), Found::Colours("#0000ff,#000000".into()));
    }

    #[test]
    fn says_who_has_none() {
        let profile = r#"{"user":{"id":"1","username":"one","global_name":"One"},"user_profile":{"bio":""}}"#;
        assert_eq!(colours(profile), Found::None("One has no profile colours.".into()));
        assert_eq!(shown(&[1]), None);
        assert_eq!(shown(&[0x100_0000, 0]), None);
    }

    #[test]
    fn the_manifest_matches_the_published_page() {
        let manifest: Value = serde_json::from_str(include_str!("../plugin.json")).unwrap();
        assert_eq!(manifest["description"], DESCRIPTION);
        assert_eq!(manifest["settings"]["title"], TITLE);
        assert_eq!(manifest["settings"]["description"], DESCRIPTION);
        assert_eq!(manifest["settings"]["items"][0]["subtitle"], ROW_SUBTITLE);
        assert_eq!(manifest["capabilities"], serde_json::json!(["menus", "profiles", "desktop", "settings"]));
    }
}
