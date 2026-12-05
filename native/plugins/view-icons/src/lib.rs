//! ViewIcons: Vencord's plugin of the same name for Phoenix. A user's menu
//! gets View Avatar and View Banner, and a server's menu View Icon and View
//! Banner, which show the image large in a window, with buttons to open it
//! at full size in the browser or copy its link.
//!
//! The image is fetched from Discord's CDN at 1024 pixels, as a still PNG,
//! which is what the window can show; the link the buttons give is the
//! full-size one, animated where the image is. A user's banner comes from
//! their profile, so it must have been opened since Phoenix started.

use protoncord_phoenix_api::{
    Dialog, DialogOutcome, Events, Host, LogLevel, MENU_GUILD, MENU_ICON_OPEN, MENU_USER, MenuClick, MenuItem, Menus,
    NAMED_GUILD, NAMED_USER, Plugin, Profiles, Request, SettingsItem, Status, export_plugin,
};
use protonncord_plugin_kit::{cdn, clicked_id, user_name};
use serde_json::Value;
use std::time::Duration;

const TITLE: &str = "ViewIcons";
const DESCRIPTION: &str = "Shows avatars, banners and server icons large, from their menus.";
const AVATAR: &str = "view-avatar";
const BANNER: &str = "view-banner";
const ICON: &str = "view-icon";
const GUILD_BANNER: &str = "view-server-banner";
/// The size shown in the window, and the size the buttons give.
const SHOWN: u32 = 1024;
const FULL: u32 = 4096;
/// The largest image the window takes.
const MOST_IMAGE: usize = 4 << 20;

/// An image to show: the window's title, what it is of, and the links to
/// show and to give.
#[derive(Debug, PartialEq, Eq)]
struct Shown {
    title: &'static str,
    of: String,
    still: String,
    full: String,
}

/// What a click shows: an image, or why there is none.
#[derive(Debug, PartialEq, Eq)]
enum Found {
    Image(Shown),
    None(&'static str, String),
}

fn avatar(id: u64, profile: Option<&Value>, user: Option<&Value>) -> Found {
    let (hash, discriminator, name) = match (profile, user) {
        (Some(profile), _) => {
            let (hash, _, discriminator) = cdn::profile_images(profile);
            (hash, discriminator, user_name(&profile["user"]))
        }
        (None, Some(user)) => (cdn::hash(&user["avatar"]), None, user["name"].as_str()),
        (None, None) => return Found::None("Avatar", "Phoenix has not been told about this user yet. Open their profile first.".into()),
    };
    Found::Image(Shown {
        title: "Avatar",
        of: name.unwrap_or("This user").to_owned(),
        still: cdn::avatar(id, hash, discriminator, SHOWN, true),
        full: cdn::avatar(id, hash, discriminator, FULL, false),
    })
}

fn banner(id: u64, profile: Option<&Value>) -> Found {
    let Some(profile) = profile else { return Found::None("Banner", "Open their profile first, so Phoenix has it.".into()) };
    let name = user_name(&profile["user"]).unwrap_or("This user").to_owned();
    match cdn::profile_images(profile).1 {
        Some(hash) => Found::Image(Shown {
            title: "Banner",
            of: name,
            still: cdn::banner(id, hash, SHOWN, true),
            full: cdn::banner(id, hash, FULL, false),
        }),
        None => Found::None("Banner", format!("{name} has no profile banner.")),
    }
}

fn server_image(id: u64, guild: Option<&Value>, icon: bool) -> Found {
    let title = if icon { "Server icon" } else { "Server banner" };
    let Some(guild) = guild else { return Found::None(title, "Phoenix has not been told about this server yet.".into()) };
    let name = guild["name"].as_str().unwrap_or("This server").to_owned();
    let hash = cdn::hash(&guild[if icon { "icon" } else { "banner" }]);
    match hash {
        Some(hash) if icon => Found::Image(Shown {
            title,
            of: name,
            still: cdn::guild_icon(id, hash, SHOWN, true),
            full: cdn::guild_icon(id, hash, FULL, false),
        }),
        Some(hash) => Found::Image(Shown {
            title,
            of: name,
            still: cdn::guild_banner(id, hash, SHOWN, true),
            full: cdn::guild_banner(id, hash, FULL, false),
        }),
        None => Found::None(title, format!("{name} has no {}.", if icon { "icon" } else { "banner" })),
    }
}

#[derive(Clone, Copy)]
struct Shared {
    host: Host,
    events: Events,
    profiles: Profiles,
}

fn json(text: Result<String, Status>) -> Option<Value> {
    text.ok().and_then(|text| serde_json::from_str(&text).ok())
}

impl Shared {
    fn found(&self, click: &MenuClick<'_>) -> Option<Found> {
        Some(match click.item {
            AVATAR | BANNER => {
                let id = clicked_id(click.target, "user")?;
                let profile = json(self.profiles.get(id));
                if click.item == AVATAR {
                    avatar(id, profile.as_ref(), json(self.events.lookup(NAMED_USER, id)).as_ref())
                } else {
                    banner(id, profile.as_ref())
                }
            }
            ICON | GUILD_BANNER => {
                let id = clicked_id(click.target, "guild")?;
                server_image(id, json(self.events.lookup(NAMED_GUILD, id)).as_ref(), click.item == ICON)
            }
            _ => return None,
        })
    }

    fn fetch(&self, link: &str) -> Option<Vec<u8>> {
        let request = Request { timeout: Duration::from_secs(20), max_response: MOST_IMAGE, ..Request::get(link) };
        match self.host.net().and_then(|net| net.request(&request)) {
            Ok((200, bytes)) => Some(bytes),
            Ok((status, _)) => {
                self.host.log(LogLevel::WARN, &format!("Discord's CDN answered {status} for an image"));
                None
            }
            Err(status) => {
                self.host.log(LogLevel::WARN, &format!("could not fetch an image: {status}"));
                None
            }
        }
    }

    fn clicked(&self, click: &MenuClick<'_>) {
        let Some(found) = self.found(click) else { return };
        let Ok(desktop) = self.host.desktop() else { return };
        let shown = match found {
            Found::Image(shown) => shown,
            Found::None(title, why) => {
                self.host.log(LogLevel::INFO, "had no image to show");
                let _ = desktop.show(&Dialog { title, body: &why, markdown: false, buttons: &[], image: None, active: None });
                return;
            }
        };
        let image = self.fetch(&shown.still);
        let body = match &image {
            Some(_) => shown.of.clone(),
            None => format!("{}\n\nThe image could not be loaded.", shown.of),
        };
        if image.is_some() {
            self.host.log(LogLevel::INFO, &format!("showing an image: {}", shown.title.to_lowercase()));
        }
        let buttons = ["Open in browser", "Copy link"];
        let dialog = Dialog { title: shown.title, body: &body, markdown: false, buttons: &buttons, image: image.as_deref(), active: None };
        let outcome = match desktop.show(&dialog) {
            Ok(outcome) => outcome,
            // An image the window cannot show: show the rest.
            Err(_) => match desktop.show(&Dialog { image: None, ..dialog }) {
                Ok(outcome) => outcome,
                Err(status) => {
                    self.host.log(LogLevel::WARN, &format!("could not show the image: {status}"));
                    return;
                }
            },
        };
        match outcome {
            DialogOutcome::Button(0) => match desktop.open_link(&shown.full) {
                Ok(()) => self.host.log(LogLevel::INFO, "opened an image in the browser"),
                Err(status) => self.host.log(LogLevel::WARN, &format!("could not open the image: {status}")),
            },
            DialogOutcome::Button(1) => match desktop.set_clipboard_text(&shown.full) {
                Ok(()) => self.host.log(LogLevel::INFO, "copied an image's link"),
                Err(status) => self.host.log(LogLevel::WARN, &format!("could not copy the image's link: {status}")),
            },
            _ => {}
        }
    }
}

struct ViewIcons {
    shared: Shared,
    menus: Menus,
}

impl Plugin for ViewIcons {
    fn new(host: Host) -> Result<Self, Status> {
        let shared = Shared { host, events: host.events()?, profiles: host.profiles()? };
        Ok(Self { shared, menus: host.menus()? })
    }

    fn start(&mut self) -> Result<(), Status> {
        let settings = self.shared.host.settings()?;
        settings.publish_page(TITLE, DESCRIPTION)?;
        settings.set_items(&[
            SettingsItem::Text { title: "View Avatar and View Banner", subtitle: "On a user's menu" },
            SettingsItem::Text { title: "View Icon and View Banner", subtitle: "On a server's menu" },
        ])?;
        let shared = self.shared;
        self.menus.set_handler(move |click| shared.clicked(click))?;
        self.menus.set_items(&[
            MenuItem { menu: MENU_USER, id: AVATAR, label: "View Avatar", flags: 0, icon: MENU_ICON_OPEN },
            MenuItem { menu: MENU_USER, id: BANNER, label: "View Banner", flags: 0, icon: MENU_ICON_OPEN },
            MenuItem { menu: MENU_GUILD, id: ICON, label: "View Icon", flags: 0, icon: MENU_ICON_OPEN },
            MenuItem { menu: MENU_GUILD, id: GUILD_BANNER, label: "View Banner", flags: 0, icon: MENU_ICON_OPEN },
        ])
    }
}

export_plugin! {
    type: ViewIcons,
    id: "protonncord.view-icons",
    name: "ViewIcons",
    version: "0.1.0",
    capabilities: ["menus", "events", "profiles", "net", "desktop", "settings"]
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn an_avatar_is_shown_still_and_given_full_size() {
        let profile = json!({"user": {"id": "80", "username": "eighty", "avatar": "a_moving"}});
        let Found::Image(shown) = avatar(80, Some(&profile), None) else { panic!() };
        assert_eq!(shown.of, "eighty");
        assert_eq!(shown.still, "https://cdn.discordapp.com/avatars/80/a_moving.png?size=1024");
        assert_eq!(shown.full, "https://cdn.discordapp.com/avatars/80/a_moving.gif?size=4096");
        let learned = json!({"id": "80", "name": "Eighty", "avatar": null});
        let Found::Image(shown) = avatar(80, None, Some(&learned)) else { panic!() };
        assert_eq!((shown.of.as_str(), shown.still.contains("embed/avatars")), ("Eighty", true));
        assert!(matches!(avatar(80, None, None), Found::None(..)));
    }

    #[test]
    fn banners_and_server_images() {
        let plain = json!({"user": {"id": "80", "username": "eighty"}});
        assert_eq!(banner(80, Some(&plain)), Found::None("Banner", "eighty has no profile banner.".into()));
        let guild = json!({"id": "9", "name": "Tea Room", "icon": "abc", "banner": null});
        let Found::Image(shown) = server_image(9, Some(&guild), true) else { panic!() };
        assert_eq!((shown.title, shown.full.as_str()), ("Server icon", "https://cdn.discordapp.com/icons/9/abc.png?size=4096"));
        assert_eq!(server_image(9, Some(&guild), false), Found::None("Server banner", "Tea Room has no banner.".into()));
    }

    #[test]
    fn the_manifest_matches_the_published_page() {
        let manifest: Value = serde_json::from_str(include_str!("../plugin.json")).unwrap();
        assert_eq!(manifest["description"], DESCRIPTION);
        assert_eq!(manifest["settings"]["description"], DESCRIPTION);
        assert_eq!(manifest["settings"]["items"][1]["subtitle"], "On a server's menu");
        assert_eq!(manifest["capabilities"], json!(["menus", "events", "profiles", "net", "desktop", "settings"]));
    }
}
