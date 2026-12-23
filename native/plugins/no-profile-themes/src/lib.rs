//! NoProfileThemes: Vencord's plugin of the same name for Phoenix. Other
//! people's profiles are shown without their Nitro theme colours; the
//! account's own profile is never given to plugins, so it keeps them.

use protoncord_phoenix_api::{Host, LogLevel, Plugin, Status, export_plugin};

const DESCRIPTION: &str = "Show other people's profiles without their Nitro theme colours.";
/// The hook's answer: no theme colours.
const NO_THEME: &str = r#"{"theme":null}"#;

/// Whether a profile, as Discord sent it, has theme colours to take away:
/// its own, or those Phoenix makes of the avatar for Nitro without any.
fn has_theme(json: &str) -> bool {
    let Ok(profile) = serde_json::from_str::<serde_json::Value>(json) else { return false };
    profile["premium_type"].as_u64().is_some_and(|kind| kind > 0)
        || ["user_profile", "guild_member_profile"]
            .iter()
            .any(|part| profile[part]["theme_colors"].as_array().is_some_and(|colors| !colors.is_empty()))
}

struct NoProfileThemes {
    host: Host,
}

impl Plugin for NoProfileThemes {
    fn new(host: Host) -> Result<Self, Status> {
        Ok(Self { host })
    }

    fn start(&mut self) -> Result<(), Status> {
        let settings = self.host.settings()?;
        settings.publish_page("NoProfileThemes", DESCRIPTION)?;
        // The host drops the hook when the plugin unloads.
        self.host.profiles()?.set(|profile| has_theme(profile.json).then(|| NO_THEME.to_owned()))?;
        self.host.log(LogLevel::INFO, "active");
        Ok(())
    }
}

export_plugin! {
    type: NoProfileThemes,
    id: "protonncord.no-profile-themes",
    name: "NoProfileThemes",
    version: "0.1.0",
    capabilities: ["profiles", "settings"]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_profiles_with_colours_are_changed() {
        assert!(has_theme(r#"{"user":{"id":"1"},"user_profile":{"bio":"","theme_colors":[1,2]}}"#));
        assert!(has_theme(r#"{"user_profile":{"theme_colors":null},"guild_member_profile":{"theme_colors":[3,4]}}"#));
        // Nitro with no colours of its own.
        assert!(has_theme(r#"{"user_profile":{"theme_colors":null},"premium_type":2}"#));
        assert!(!has_theme(r#"{"user_profile":{"bio":"hi","theme_colors":null},"premium_type":0}"#));
        assert!(!has_theme(r#"{"user_profile":{"theme_colors":[]}}"#));
        assert!(!has_theme("not json"));
    }

    #[test]
    fn the_answer_takes_the_theme_away() {
        let answer: serde_json::Value = serde_json::from_str(NO_THEME).unwrap();
        assert_eq!(answer, serde_json::json!({"theme": null}));
    }

    #[test]
    fn the_manifest_matches_the_published_page() {
        let manifest: serde_json::Value = serde_json::from_str(include_str!("../plugin.json")).unwrap();
        assert_eq!(manifest["description"], DESCRIPTION);
        assert_eq!(manifest["settings"]["description"], DESCRIPTION);
        assert_eq!(manifest["capabilities"], serde_json::json!(["profiles", "settings"]));
        assert_eq!(manifest["tags"], serde_json::json!(["Appearance"]));
    }
}
