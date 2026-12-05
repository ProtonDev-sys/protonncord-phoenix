//! CopyUserMediaUrls: Equicord's plugin of the same name for Phoenix. A
//! user's menu gets Copy Avatar URL and Copy Banner URL, which copy the
//! links to their avatar and profile banner at full size (4096 pixels).
//!
//! The avatar is known for anyone Phoenix has been told about: friends,
//! conversations, server members it loaded and authors of messages it
//! showed. The banner comes from their profile, so it must have been
//! opened since Phoenix started; without it, a window says so.

use protoncord_phoenix_api::{
    Desktop, Dialog, Events, Host, LogLevel, MENU_ICON_LINK, MENU_USER, MenuClick, MenuItem, Menus, NAMED_USER, Plugin,
    Profiles, SettingsItem, Status, export_plugin,
};
use protonncord_plugin_kit::{cdn, clicked_id};
use serde_json::Value;

const TITLE: &str = "CopyUserMediaUrls";
const DESCRIPTION: &str = "Adds Copy Avatar URL and Copy Banner URL to a user's menu.";
const AVATAR: &str = "copy-avatar-url";
const BANNER: &str = "copy-banner-url";
const SIZE: u32 = 4096;

/// What Phoenix has of a user: their profile, as Discord sent it, and what
/// the host learned of them elsewhere.
struct Known {
    profile: Option<Value>,
    user: Option<Value>,
}

/// What a click copies, or why it copies nothing.
#[derive(Debug, PartialEq, Eq)]
enum Found {
    Link(String),
    None(&'static str),
}

/// The link to the user's avatar: from their profile, else from what the
/// host learned of them.
fn avatar(id: u64, known: &Known) -> Found {
    if let Some(profile) = &known.profile {
        let (avatar, _, discriminator) = cdn::profile_images(profile);
        return Found::Link(cdn::avatar(id, avatar, discriminator, SIZE, false));
    }
    match &known.user {
        Some(user) => Found::Link(cdn::avatar(id, cdn::hash(&user["avatar"]), None, SIZE, false)),
        None => Found::None("Phoenix has not been told about this user yet. Open their profile first."),
    }
}

fn banner(id: u64, known: &Known) -> Found {
    match &known.profile {
        Some(profile) => match cdn::profile_images(profile).1 {
            Some(hash) => Found::Link(cdn::banner(id, hash, SIZE, false)),
            None => Found::None("They have no profile banner."),
        },
        None => Found::None("Open their profile first, so Phoenix has it."),
    }
}

#[derive(Clone, Copy)]
struct Shared {
    host: Host,
    events: Events,
    profiles: Profiles,
}

impl Shared {
    fn known(&self, id: u64) -> Known {
        let read = |text: Result<String, Status>| text.ok().and_then(|text| serde_json::from_str::<Value>(&text).ok());
        Known { profile: read(self.profiles.get(id)), user: read(self.events.lookup(NAMED_USER, id)) }
    }

    fn clicked(&self, click: &MenuClick<'_>) {
        let which = match click.item {
            AVATAR => "avatar",
            BANNER => "banner",
            _ => return,
        };
        let Some(id) = clicked_id(click.target, "user") else { return };
        let Ok(desktop) = self.host.desktop() else { return };
        let known = self.known(id);
        let found = if which == "avatar" { avatar(id, &known) } else { banner(id, &known) };
        match found {
            Found::Link(link) => match desktop.set_clipboard_text(&link) {
                Ok(()) => self.host.log(LogLevel::INFO, &format!("copied the {which} URL")),
                Err(status) => self.host.log(LogLevel::WARN, &format!("could not copy the {which} URL: {status}")),
            },
            Found::None(why) => {
                self.host.log(LogLevel::INFO, &format!("had no {which} URL to copy"));
                tell(desktop, why);
            }
        }
    }
}

fn tell(desktop: Desktop, body: &str) {
    let _ = desktop.show(&Dialog { title: "User media", body, markdown: false, buttons: &[], image: None, active: None });
}

struct CopyUserMediaUrls {
    shared: Shared,
    menus: Menus,
}

impl Plugin for CopyUserMediaUrls {
    fn new(host: Host) -> Result<Self, Status> {
        let shared = Shared { host, events: host.events()?, profiles: host.profiles()? };
        Ok(Self { shared, menus: host.menus()? })
    }

    fn start(&mut self) -> Result<(), Status> {
        let settings = self.shared.host.settings()?;
        settings.publish_page(TITLE, DESCRIPTION)?;
        settings.set_items(&[
            SettingsItem::Text { title: "Copy Avatar URL", subtitle: "On a user's menu: their avatar at full size" },
            SettingsItem::Text { title: "Copy Banner URL", subtitle: "Their profile banner, once their profile was opened" },
        ])?;
        let shared = self.shared;
        self.menus.set_handler(move |click| shared.clicked(click))?;
        self.menus.set_items(&[
            MenuItem { menu: MENU_USER, id: AVATAR, label: "Copy Avatar URL", flags: 0, icon: MENU_ICON_LINK },
            MenuItem { menu: MENU_USER, id: BANNER, label: "Copy Banner URL", flags: 0, icon: MENU_ICON_LINK },
        ])?;
        Ok(())
    }
}

export_plugin! {
    type: CopyUserMediaUrls,
    id: "protonncord.copy-user-media-urls",
    name: "CopyUserMediaUrls",
    version: "0.1.0",
    capabilities: ["menus", "events", "profiles", "desktop", "settings"]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn known(profile: Option<Value>, user: Option<Value>) -> Known {
        Known { profile, user }
    }

    #[test]
    fn the_profile_comes_first_then_what_the_host_learned() {
        let profile = serde_json::json!({"user": {"id": "80", "avatar": "a_new", "banner": "b1"}, "user_profile": {"banner": "b2"}});
        let learned = serde_json::json!({"id": "80", "avatar": "old"});
        assert_eq!(
            avatar(80, &known(Some(profile.clone()), Some(learned.clone()))),
            Found::Link("https://cdn.discordapp.com/avatars/80/a_new.gif?size=4096".into())
        );
        assert_eq!(avatar(80, &known(None, Some(learned))), Found::Link("https://cdn.discordapp.com/avatars/80/old.png?size=4096".into()));
        assert!(matches!(avatar(80, &known(None, None)), Found::None(_)));
        // The profile's own banner comes before the user object's.
        assert_eq!(banner(80, &known(Some(profile), None)), Found::Link("https://cdn.discordapp.com/banners/80/b2.png?size=4096".into()));
    }

    #[test]
    fn a_default_avatar_and_no_banner() {
        let learned = serde_json::json!({"id": "4194304", "avatar": null});
        assert_eq!(avatar(1 << 22, &known(None, Some(learned))), Found::Link("https://cdn.discordapp.com/embed/avatars/1.png".into()));
        let plain = serde_json::json!({"user": {"id": "80", "avatar": null}});
        assert_eq!(banner(80, &known(Some(plain), None)), Found::None("They have no profile banner."));
        assert!(matches!(banner(80, &known(None, None)), Found::None(_)));
    }

    #[test]
    fn the_manifest_matches_the_published_page() {
        let manifest: Value = serde_json::from_str(include_str!("../plugin.json")).unwrap();
        assert_eq!(manifest["description"], DESCRIPTION);
        assert_eq!(manifest["settings"]["description"], DESCRIPTION);
        assert_eq!(manifest["settings"]["items"][0]["title"], "Copy Avatar URL");
        assert_eq!(manifest["settings"]["items"][1]["subtitle"], "Their profile banner, once their profile was opened");
        assert_eq!(manifest["capabilities"], serde_json::json!(["menus", "events", "profiles", "desktop", "settings"]));
    }
}
