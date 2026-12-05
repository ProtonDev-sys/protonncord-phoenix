//! PlatformIndicators: Vencord's plugin of the same name for Phoenix. A
//! member list row is tagged with the kinds of device the person is on:
//! desktop, mobile, web or a console, from the presence Discord sends.
//!
//! Phoenix's member list takes no icons from plugins, so the devices are
//! symbols (or words) after the name; they are not coloured by the status
//! on each device as Vencord's are.

use protoncord_phoenix_api::{
    Host, LogLevel, PcStr, Plugin, Status, export_plugin,
    options::{Opt, Options},
};
use protonncord_plugin_kit::{
    header::Decoration,
    member_list::{Listed, listed},
};
use std::{
    collections::HashSet,
    ffi::c_void,
    sync::{Arc, Mutex, PoisonError},
};

const TITLE: &str = "PlatformIndicators";
const DESCRIPTION: &str = "Shows which devices people are on in the member list.";

/// Each device Discord names in a presence, its symbol and its word, in the
/// order they are shown.
const DEVICES: &[(&str, &str, &str)] = &[
    ("desktop", "🖥️", "Desktop"),
    ("mobile", "📱", "Mobile"),
    ("web", "🌐", "Web"),
    ("embedded", "🎮", "Console"),
];

const OPTIONS: &[Opt] = &[
    Opt::switch("words", "Words", "Desktop, Mobile, Web or Console in place of 🖥️ 📱 🌐 🎮", false),
    Opt::switch("bots", "Bots", "Show bots' devices too", false),
];

/// The tag for `member`, if Discord says they are on any device.
fn platforms(member: &Listed, words: bool, bots: bool) -> Option<String> {
    if member.bot && !bots {
        return None;
    }
    let presence = member.presence.as_ref()?;
    if matches!(presence.status.as_str(), "offline" | "invisible") {
        return None;
    }
    let shown: Vec<&str> = DEVICES
        .iter()
        .filter(|(device, ..)| {
            presence.client_status.iter().any(|(on, status)| on == device && !matches!(status.as_str(), "offline" | "invisible"))
        })
        .map(|&(_, symbol, word)| if words { word } else { symbol })
        .collect();
    (!shown.is_empty()).then(|| shown.join(" "))
}

struct PlatformIndicators {
    host: Host,
    options: Arc<Options>,
}

impl Plugin for PlatformIndicators {
    fn new(host: Host) -> Result<Self, Status> {
        Ok(Self { host, options: Arc::new(Options::load(host, OPTIONS)?) })
    }

    fn start(&mut self) -> Result<(), Status> {
        self.options.publish(TITLE, DESCRIPTION)?;
        // SAFETY: the plugin instance outlives the registration; the host
        // drains events before dropping it.
        unsafe { self.options.settings().set_handler(Some(on_event), (self as *mut Self).cast())? };
        let options = Arc::clone(&self.options);
        let host = self.host;
        // Each tag shown, logged once.
        let logged = Mutex::new(HashSet::new());
        self.host.member_list()?.set(move |row| {
            let member = listed(row.json)?;
            let tag = platforms(&member, options.on("words"), options.on("bots"))?;
            if logged.lock().unwrap_or_else(PoisonError::into_inner).insert(tag.clone()) {
                host.log(LogLevel::INFO, &format!("showed the devices \"{tag}\""));
            }
            Decoration::tag(tag).answer()
        })?;
        Ok(())
    }
}

unsafe extern "C" fn on_event(user: *mut c_void, id: PcStr, _channel: u64, value: u8) {
    let _ = std::panic::catch_unwind(|| {
        // SAFETY: the user pointer is the plugin instance.
        let plugin = unsafe { &*user.cast::<PlatformIndicators>() };
        if let Ok(id) = unsafe { id.as_str() }
            && plugin.options.handle(id, value) == Ok(true)
            && let Ok(members) = plugin.host.member_list()
        {
            let _ = members.refresh();
        }
    });
}

export_plugin! {
    type: PlatformIndicators,
    id: "protonncord.platform-indicators",
    name: "PlatformIndicators",
    version: "0.1.0",
    capabilities: ["member_list", "settings", "storage"]
}

#[cfg(test)]
mod tests {
    use super::*;
    use protonncord_plugin_kit::member_list::Presence;

    fn on(devices: &[(&str, &str)]) -> Listed {
        Listed {
            presence: Some(Presence {
                status: "online".into(),
                client_status: devices.iter().map(|&(device, status)| (device.into(), status.into())).collect(),
                activities: Vec::new(),
            }),
            ..Listed::default()
        }
    }

    #[test]
    fn devices_are_shown_in_order() {
        let member = on(&[("web", "online"), ("desktop", "idle")]);
        assert_eq!(platforms(&member, false, false).as_deref(), Some("🖥️ 🌐"));
        assert_eq!(platforms(&member, true, false).as_deref(), Some("Desktop Web"));
        assert_eq!(platforms(&on(&[("embedded", "dnd")]), true, false).as_deref(), Some("Console"));
    }

    #[test]
    fn nobody_offline_or_unknown_is_tagged() {
        assert_eq!(platforms(&Listed::default(), false, false), None);
        assert_eq!(platforms(&on(&[]), false, false), None);
        let mut offline = on(&[("mobile", "online")]);
        offline.presence.as_mut().unwrap().status = "offline".into();
        assert_eq!(platforms(&offline, false, false), None);
        let mut bot = on(&[("web", "online")]);
        bot.bot = true;
        assert_eq!(platforms(&bot, false, false), None);
        assert_eq!(platforms(&bot, false, true).as_deref(), Some("🌐"));
    }

    #[test]
    fn the_manifest_matches_the_published_page() {
        let manifest: serde_json::Value = serde_json::from_str(include_str!("../plugin.json")).unwrap();
        assert_eq!(manifest["description"], DESCRIPTION);
        assert_eq!(manifest["settings"]["description"], DESCRIPTION);
        let items = manifest["settings"]["items"].as_array().unwrap();
        for (item, option) in items.iter().zip(OPTIONS) {
            let Opt::Switch { id, title, subtitle, default } = *option else { panic!() };
            assert_eq!((&item["id"], &item["title"], &item["subtitle"], &item["checked"]), (&id.into(), &title.into(), &subtitle.into(), &default.into()));
        }
        assert_eq!(items.len(), OPTIONS.len());
        assert_eq!(manifest["capabilities"], serde_json::json!(["member_list", "settings", "storage"]));
    }
}
