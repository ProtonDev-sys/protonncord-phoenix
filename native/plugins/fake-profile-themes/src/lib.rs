//! FakeProfileThemes: Vencord's plugin of the same name for Phoenix. Theme
//! colours hidden in a bio as invisible "3y3" text (`[#rrggbb,#rrggbb]`
//! written in Unicode tag characters) are shown as the profile's theme. The
//! settings page copies the text for your own colours.
//!
//! The account's own profile is never given to plugins, so you see your
//! colours only in other people's clients.

use protoncord_phoenix_api::{
    Host, LogLevel, PcStr, Plugin, Status, export_plugin,
    options::{Opt, Options, Row},
};
use std::{ffi::c_void, sync::Arc};

const DESCRIPTION: &str = "Profile theme colours without Nitro, hidden in the bio as invisible 3y3 text.";
const NITRO_FIRST: &str = "nitro_first";
const COLOURS: &str = "colours";
const COPY: &str = "copy";

const OPTIONS: &[Opt] = &[
    Opt::section("Profiles", "Colours hidden in a bio are shown as its theme"),
    Opt::switch(NITRO_FIRST, "Nitro colours first", "When a profile has both", true),
    Opt::section("Your colours", "Primary and accent, such as #5865f2,#eb459e"),
    Opt::text(COLOURS, "Colours", "", "#5865f2,#eb459e"),
];

/// Where Unicode's tag characters start: each stands for the ASCII
/// character at the same offset.
const TAGS: u32 = 0xe0000;

/// The invisible text for a primary and an accent colour, as Vencord writes
/// it: a space, then `[#rrggbb,#rrggbb]` in tag characters.
fn encode(primary: u32, accent: u32) -> String {
    let message = format!("[#{primary:06x},#{accent:06x}]");
    std::iter::once(' ').chain(message.chars().filter_map(|c| char::from_u32(TAGS + c as u32))).collect()
}

/// The colours hidden in `bio`, if it has any.
fn decode(bio: &str) -> Option<[u32; 2]> {
    let ascii: String =
        bio.chars().filter_map(|c| (c as u32).checked_sub(TAGS).filter(|&c| c <= 0x7f)).filter_map(char::from_u32).collect();
    ascii.match_indices("[#").find_map(|(at, _)| pair(&ascii[at + 1..]))
}

/// `#rgb,#rgb]` at the start of `text`, each one to six hex digits.
fn pair(text: &str) -> Option<[u32; 2]> {
    let (primary, rest) = colour(text)?;
    let (accent, rest) = colour(rest.strip_prefix(',')?)?;
    rest.starts_with(']').then_some([primary, accent])
}

fn colour(text: &str) -> Option<(u32, &str)> {
    let text = text.strip_prefix('#')?;
    let digits = text.chars().take(6).take_while(char::is_ascii_hexdigit).count();
    if digits == 0 {
        return None;
    }
    Some((u32::from_str_radix(&text[..digits], 16).ok()?, &text[digits..]))
}

/// The colours typed on the settings page: `#rrggbb,#rrggbb`.
fn typed(text: &str) -> Option<[u32; 2]> {
    let text: String = text.chars().filter(|c| !c.is_whitespace()).collect();
    let (primary, accent) = text.split_once(',')?;
    let read = |colour: &str| {
        let digits = colour.strip_prefix('#')?;
        (digits.len() == 6).then(|| u32::from_str_radix(digits, 16).ok()).flatten()
    };
    Some([read(primary)?, read(accent)?])
}

/// The hook's answer for a profile: its hidden colours as its theme.
fn answer(json: &str, nitro_first: bool) -> Option<String> {
    let profile: serde_json::Value = serde_json::from_str(json).ok()?;
    let own = &profile["user_profile"];
    if nitro_first && own["theme_colors"].as_array().is_some_and(|colours| colours.len() == 2) {
        return None;
    }
    let [primary, accent] = decode(own["bio"].as_str()?)?;
    Some(serde_json::json!({ "theme": [primary, accent] }).to_string())
}

struct Shared {
    host: Host,
    options: Options,
}

impl Shared {
    fn event(&self, id: &str, value: u8) {
        if id != COPY {
            let _ = self.options.handle(id, value);
            return;
        }
        let Some([primary, accent]) = typed(&self.options.text(COLOURS)) else {
            self.options.set_notice("The colours are not two hex colours, such as #5865f2,#eb459e.");
            return;
        };
        match self.host.desktop().and_then(|desktop| desktop.set_clipboard_text(&encode(primary, accent))) {
            Ok(()) => {
                self.options.set_notice("");
                self.host.log(LogLevel::INFO, "copied the 3y3 text");
            }
            Err(_) => self.options.set_notice("This plugin cannot copy: allow it to use the clipboard."),
        }
    }
}

struct FakeProfileThemes {
    shared: Arc<Shared>,
}

impl Plugin for FakeProfileThemes {
    fn new(host: Host) -> Result<Self, Status> {
        Ok(Self { shared: Arc::new(Shared { host, options: Options::load(host, OPTIONS)? }) })
    }

    fn start(&mut self) -> Result<(), Status> {
        let shared = &self.shared;
        shared.options.publish("FakeProfileThemes", DESCRIPTION)?;
        shared.options.set_extra(vec![Row::Button {
            id: COPY.into(),
            title: "Copy 3y3".into(),
            subtitle: "Paste it anywhere in your bio".into(),
            label: "Copy".into(),
        }])?;
        let user = (&raw const self.shared).cast_mut().cast();
        // SAFETY: the plugin instance, and the Arc in it, outlive the
        // registration; the host drains events before dropping it.
        unsafe { shared.options.settings().set_handler(Some(on_setting), user)? };
        let hook = Arc::clone(shared);
        shared.host.profiles()?.set(move |profile| answer(profile.json, hook.options.on(NITRO_FIRST)))?;
        shared.host.log(LogLevel::INFO, "active");
        Ok(())
    }
}

unsafe extern "C" fn on_setting(user: *mut c_void, id: PcStr, _channel: u64, value: u8) {
    let _ = std::panic::catch_unwind(|| {
        // SAFETY: the user pointer is the plugin's `Arc<Shared>`.
        let shared = unsafe { &*user.cast::<Arc<Shared>>() };
        if let Ok(id) = unsafe { id.as_str() } {
            shared.event(id, value);
        }
    });
}

export_plugin! {
    type: FakeProfileThemes,
    id: "protonncord.fake-profile-themes",
    name: "FakeProfileThemes",
    version: "0.1.0",
    capabilities: ["profiles", "settings", "storage", "desktop"]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colours_survive_being_hidden() {
        let hidden = encode(0xc02020, 0x2040c0);
        assert!(hidden.starts_with(' '));
        assert_eq!(hidden.chars().count(), 1 + "[#c02020,#2040c0]".len());
        assert!(hidden.chars().skip(1).all(|c| (0xe0000..=0xe007f).contains(&(c as u32))));
        assert_eq!(decode(&format!("Hello{hidden} there")), Some([0xc02020, 0x2040c0]));
    }

    #[test]
    fn short_colours_and_noise_are_read_as_vencord_reads_them() {
        let hide = |text: &str| text.chars().map(|c| char::from_u32(TAGS + c as u32).unwrap()).collect::<String>();
        assert_eq!(decode(&hide("[#fff,#0]")), Some([0xfff, 0]));
        assert_eq!(decode(&hide("x[#zz,#00][#123456,#abcdef]")), Some([0x123456, 0xabcdef]));
        assert_eq!(decode(&hide("[#1234567,#000000]")), None);
        assert_eq!(decode("[#123456,#abcdef]"), None, "visible text is not hidden colours");
        assert_eq!(decode("plain bio"), None);
    }

    #[test]
    fn typed_colours_need_two_full_hex_colours() {
        assert_eq!(typed("#5865f2,#eb459e"), Some([0x5865f2, 0xeb459e]));
        assert_eq!(typed(" #5865F2 , #EB459E "), Some([0x5865f2, 0xeb459e]));
        assert_eq!(typed("#5865f2"), None);
        assert_eq!(typed("5865f2,eb459e"), None);
        assert_eq!(typed("#fff,#000"), None);
    }

    #[test]
    fn a_hidden_theme_is_shown_unless_nitro_comes_first() {
        let bio = format!("bio{}", encode(1, 2)).replace('"', "");
        let plain = serde_json::json!({"user": {"id": "1"}, "user_profile": {"bio": bio}}).to_string();
        let nitro = serde_json::json!({"user": {"id": "1"}, "user_profile": {"bio": bio, "theme_colors": [3, 4]}}).to_string();
        assert_eq!(answer(&plain, true).as_deref(), Some(r#"{"theme":[1,2]}"#));
        assert_eq!(answer(&nitro, true), None);
        assert_eq!(answer(&nitro, false).as_deref(), Some(r#"{"theme":[1,2]}"#));
        let none = serde_json::json!({"user_profile": {"bio": "hi"}}).to_string();
        assert_eq!(answer(&none, false), None);
    }

    #[test]
    fn the_manifest_matches_the_published_page() {
        let manifest: serde_json::Value = serde_json::from_str(include_str!("../plugin.json")).unwrap();
        assert_eq!(manifest["description"], DESCRIPTION);
        assert_eq!(manifest["settings"]["description"], DESCRIPTION);
        let items = manifest["settings"]["items"].as_array().unwrap();
        assert_eq!(items[1]["id"], NITRO_FIRST);
        assert_eq!(items[2]["subtitle"], "Primary and accent, such as #5865f2,#eb459e");
        assert_eq!(items[3]["id"], "colours.change");
        assert_eq!(items[3]["subtitle"], "“#5865f2,#eb459e”");
        assert_eq!(items[4]["id"], COPY);
        assert_eq!(manifest["capabilities"], serde_json::json!(["profiles", "settings", "storage", "desktop"]));
        assert_eq!(manifest["tags"], serde_json::json!(["Appearance", "Customisation"]));
    }
}
