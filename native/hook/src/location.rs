//! Where Discord Phoenix is installed on Windows.
//!
//! Discord's own installer (stable, PTB and Canary) keeps each Phoenix build
//! in a folder of its own beside the launcher:
//!
//! ```text
//! %LOCALAPPDATA%\Discord\Discord.exe                 the launcher, updated in place
//! %LOCALAPPDATA%\Discord\phoenix-2.0.101321\Discord.exe
//! %LOCALAPPDATA%\Discord\install-state\phoenix.toml  next = "2.0.101321"
//! ```
//!
//! The launcher starts the build `install-state\phoenix.toml` names, so an
//! update puts Phoenix at a new path. The standalone development build
//! (`%LOCALAPPDATA%\DiscordPhoenix\app`) keeps one folder and is still found
//! when no integrated Phoenix is installed.
//!
//! Standard library only: the launcher and setup program use it too.

use std::path::{Path, PathBuf};

/// Known Discord Phoenix executable names on Windows.
pub const EXECUTABLES: &[&str] = &[
    "Discord.exe",
    "DiscordDevelopment.exe",
    "DiscordCanary.exe",
    "DiscordPTB.exe",
];

/// Discord's own install folders under `%LOCALAPPDATA%`, in the order they
/// are preferred, with the launcher each keeps at its root.
pub const INTEGRATED: &[(&str, &str)] = &[
    ("Discord", "Discord.exe"),
    ("DiscordPTB", "DiscordPTB.exe"),
    ("DiscordCanary", "DiscordCanary.exe"),
];

const STANDALONE: [&str; 2] = ["DiscordPhoenix", "app"];

/// Whether `name` is one of the Phoenix executable names.
pub fn is_executable(name: &str) -> bool {
    EXECUTABLES.iter().any(|candidate| candidate.eq_ignore_ascii_case(name))
}

/// The installed Phoenix executable under `local` (`%LOCALAPPDATA%`): the
/// build Discord's launcher starts, else the standalone development build.
pub fn installed_in(local: &Path) -> Option<PathBuf> {
    INTEGRATED
        .iter()
        .find_map(|(root, _)| integrated_in(&local.join(root)))
        .or_else(|| executable_in(&local.join(STANDALONE[0]).join(STANDALONE[1])))
}

/// The installed Phoenix executable on this machine, if there is one.
pub fn installed() -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA").and_then(|local| installed_in(Path::new(&local)))
}

/// The Phoenix build an integrated install's launcher starts: the one
/// `install-state\phoenix.toml` names, else the newest `phoenix-*` folder.
pub fn integrated_in(root: &Path) -> Option<PathBuf> {
    let named = std::fs::read_to_string(root.join("install-state").join("phoenix.toml"))
        .ok()
        .and_then(|text| toml_string(&text, "next").map(str::to_owned))
        .filter(|version| is_version(version))
        .and_then(|version| executable_in(&root.join(format!("phoenix-{version}"))));
    named.or_else(|| {
        std::fs::read_dir(root)
            .ok()?
            .flatten()
            .filter_map(|entry| {
                let name = entry.file_name().into_string().ok()?;
                let version = name.strip_prefix("phoenix-").filter(|version| is_version(version))?;
                Some((version_key(version), entry.path()))
            })
            .filter(|(_, folder)| folder.is_dir())
            .collect::<Vec<_>>()
            .into_iter()
            .max_by(|a, b| a.0.cmp(&b.0))
            .and_then(|(_, folder)| executable_in(&folder))
    })
}

/// The Phoenix executable in one build's folder: the one
/// `discord-packaging.json` names, else the first known name present.
pub fn executable_in(folder: &Path) -> Option<PathBuf> {
    if let Ok(text) = std::fs::read_to_string(folder.join("discord-packaging.json"))
        && let Some(name) = json_string(&text, "runtime_executable")
        && is_executable(name)
    {
        let candidate = folder.join(name);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    EXECUTABLES.iter().map(|name| folder.join(name)).find(|path| path.is_file())
}

/// Whether `image` has the shape of an installed Phoenix: a known executable
/// in `<Discord install>\phoenix-<version>` or in `DiscordPhoenix\app`.
pub fn is_phoenix_image(image: &Path) -> bool {
    let parts: Vec<String> = image
        .components()
        .rev()
        .take(3)
        .map(|part| part.as_os_str().to_string_lossy().into_owned())
        .collect();
    let [exe, folder, root] = parts.as_slice() else {
        return false;
    };
    if !is_executable(exe) {
        return false;
    }
    let standalone = folder.eq_ignore_ascii_case(STANDALONE[1]) && root.eq_ignore_ascii_case(STANDALONE[0]);
    let integrated = INTEGRATED.iter().any(|(name, _)| root.eq_ignore_ascii_case(name))
        && folder
            .get(..8)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case("phoenix-"))
        && is_version(&folder[8..]);
    standalone || integrated
}

/// The launcher of the integrated install a Phoenix image belongs to
/// (`<root>\phoenix-<version>\Discord.exe` gives `<root>\Discord.exe`), if
/// it is one and the launcher is there.
pub fn launcher_for(image: &Path) -> Option<PathBuf> {
    launcher_path_for(image).filter(|path| path.is_file())
}

/// Where the launcher of the integrated install a Phoenix image belongs to
/// is, or was: [`launcher_for`] without asking whether it is there.
pub fn launcher_path_for(image: &Path) -> Option<PathBuf> {
    if !is_phoenix_image(image) {
        return None;
    }
    let root = image.parent()?.parent()?;
    let name = root.file_name()?.to_str()?;
    let (_, launcher) = INTEGRATED.iter().find(|(folder, _)| folder.eq_ignore_ascii_case(name))?;
    Some(root.join(launcher))
}

/// Whether `image` is the launcher at the root of an integrated install.
pub fn is_launcher_image(image: &Path) -> bool {
    let mut parts = image.components().rev().map(|part| part.as_os_str().to_string_lossy().into_owned());
    let (Some(exe), Some(root)) = (parts.next(), parts.next()) else {
        return false;
    };
    INTEGRATED
        .iter()
        .any(|(folder, launcher)| root.eq_ignore_ascii_case(folder) && exe.eq_ignore_ascii_case(launcher))
}

fn is_version(text: &str) -> bool {
    !text.is_empty()
        && text.split('.').all(|part| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit()))
}

fn version_key(text: &str) -> Vec<u64> {
    text.split('.').map(|part| part.parse().unwrap_or(0)).collect()
}

/// `key = "value"` on a line of its own, as Discord's install-state writes it.
fn toml_string<'a>(text: &'a str, key: &str) -> Option<&'a str> {
    text.lines().find_map(|line| {
        let rest = line.trim().strip_prefix(key)?.trim_start().strip_prefix('=')?.trim();
        rest.strip_prefix('"')?.split_once('"').map(|(value, _)| value)
    })
}

fn json_string<'a>(text: &'a str, key: &str) -> Option<&'a str> {
    let rest = text.split_once(&format!("\"{key}\""))?.1;
    let rest = rest.trim_start().strip_prefix(':')?.trim_start().strip_prefix('"')?;
    rest.split_once('"').map(|(value, _)| value)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("protoncord-location-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn touch(path: &Path) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, b"MZ").unwrap();
    }

    #[test]
    fn finds_the_build_the_launcher_starts() {
        let local = scratch("named");
        let root = local.join("Discord");
        touch(&root.join("Discord.exe"));
        touch(&root.join("phoenix-2.0.100863").join("Discord.exe"));
        touch(&root.join("phoenix-2.0.101321").join("Discord.exe"));
        touch(&root.join("phoenix-2.0.99999").join("Discord.exe"));
        std::fs::create_dir_all(root.join("install-state")).unwrap();
        std::fs::write(root.join("install-state").join("phoenix.toml"), "next = \"2.0.100863\"\n").unwrap();
        assert_eq!(installed_in(&local), Some(root.join("phoenix-2.0.100863").join("Discord.exe")));
        // Without install-state, or when it names a build that is gone, the newest.
        std::fs::write(root.join("install-state").join("phoenix.toml"), "next = \"2.0.1\"\n").unwrap();
        assert_eq!(installed_in(&local), Some(root.join("phoenix-2.0.101321").join("Discord.exe")));
        std::fs::remove_dir_all(&local).unwrap();
    }

    #[test]
    fn prefers_discords_install_to_the_standalone_build() {
        let local = scratch("prefer");
        let standalone = local.join("DiscordPhoenix").join("app");
        touch(&standalone.join("DiscordDevelopment.exe"));
        std::fs::write(standalone.join("discord-packaging.json"), r#"{"runtime_executable": "DiscordDevelopment.exe"}"#).unwrap();
        assert_eq!(installed_in(&local), Some(standalone.join("DiscordDevelopment.exe")));
        // Discord's install without Phoenix (the Electron client only) is not one.
        touch(&local.join("Discord").join("app-1.0.9273").join("Discord.exe"));
        assert_eq!(installed_in(&local), Some(standalone.join("DiscordDevelopment.exe")));
        touch(&local.join("Discord").join("phoenix-2.0.101321").join("Discord.exe"));
        assert_eq!(installed_in(&local), Some(local.join("Discord").join("phoenix-2.0.101321").join("Discord.exe")));
        std::fs::remove_dir_all(&local).unwrap();
    }

    #[test]
    fn knows_phoenix_and_launcher_images() {
        let local = Path::new(r"C:\Users\me\AppData\Local");
        assert!(is_phoenix_image(&local.join(r"Discord\phoenix-2.0.101321\Discord.exe")));
        assert!(is_phoenix_image(&local.join(r"discordptb\Phoenix-2.0.1\Discord.exe")));
        assert!(is_phoenix_image(&local.join(r"DiscordPhoenix\app\DiscordDevelopment.exe")));
        assert!(!is_phoenix_image(&local.join(r"Discord\app-1.0.9273\Discord.exe")));
        assert!(!is_phoenix_image(&local.join(r"Discord\phoenix-\Discord.exe")));
        assert!(!is_phoenix_image(&local.join(r"Discord\phoenix-2.0.x\Discord.exe")));
        assert!(!is_phoenix_image(&local.join(r"Discord\phoenix-2.0.1\Update.exe")));
        assert!(!is_phoenix_image(&local.join(r"Elsewhere\phoenix-2.0.1\Discord.exe")));
        assert!(is_launcher_image(&local.join(r"Discord\Discord.exe")));
        assert!(is_launcher_image(&local.join(r"DiscordCanary\DiscordCanary.exe")));
        assert!(!is_launcher_image(&local.join(r"Discord\phoenix-2.0.1\Discord.exe")));
        assert!(!is_launcher_image(&local.join(r"DiscordPhoenix\app\Discord.exe")));
        assert_eq!(
            launcher_path_for(&local.join(r"DiscordPTB\phoenix-2.0.1\DiscordPTB.exe")),
            Some(local.join(r"DiscordPTB\DiscordPTB.exe"))
        );
        assert_eq!(launcher_path_for(&local.join(r"DiscordPhoenix\app\DiscordDevelopment.exe")), None);
    }
}
