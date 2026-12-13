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

use std::{
    fs::File,
    io::Read,
    path::{Path, PathBuf},
};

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

/// The launcher can select an older build on rollback. When install-state
/// is missing or being rewritten, skip incomplete folders left by an update.
pub fn integrated_in(root: &Path) -> Option<PathBuf> {
    if let Some(state) = manifest(&root.join("install-state").join("phoenix.toml"))
        && let Some(version) = toml_string(&state, "next").filter(|value| version_key(value).is_some())
        && let Some(image) = executable_in(&root.join(format!("phoenix-{version}")))
    {
        return Some(image);
    }

    let mut folders: Vec<_> = std::fs::read_dir(root)
        .ok()?
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            Some((version_key(version_suffix(&name)?)?, entry.path()))
        })
        .collect();
    folders.sort_unstable();
    folders.into_iter().rev().find_map(|(_, folder)| executable_in(&folder))
}

/// Install-state and packaging are small hints, never required to start.
fn manifest(path: &Path) -> Option<String> {
    const LIMIT: u64 = 64 * 1024;
    let mut text = String::new();
    File::open(path).ok()?.take(LIMIT + 1).read_to_string(&mut text).ok()?;
    (text.len() <= LIMIT as usize).then_some(text)
}

/// Check a bounded header, never read a whole Phoenix binary merely to
/// decide which build the setup program should show.
fn has_image(path: &Path) -> bool {
    let Ok(file) = File::open(path) else { return false };
    let Ok(meta) = file.metadata() else { return false };
    let mut headers = Vec::new();
    meta.is_file() && file.take(64 * 1024).read_to_end(&mut headers).is_ok()
        && crate::formats::pe_file_extent(&headers).is_ok_and(|end| end <= meta.len())
}

/// The Phoenix executable in one build's folder: the one
/// `discord-packaging.json` names, else the first known name present.
pub fn executable_in(folder: &Path) -> Option<PathBuf> {
    if let Some(text) = manifest(&folder.join("discord-packaging.json"))
        && let Some(name) = json_string(&text, "runtime_executable")
        && is_executable(name)
    {
        let candidate = folder.join(name);
        if has_image(&candidate) {
            return Some(candidate);
        }
    }
    EXECUTABLES.iter().map(|name| folder.join(name)).find(|path| has_image(path))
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
        && version_suffix(folder).and_then(version_key).is_some();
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

fn version_suffix(folder: &str) -> Option<&str> {
    folder.get(..8)?.eq_ignore_ascii_case("phoenix-").then(|| &folder[8..])
}

/// The running build's version, independent of any update pending in install-state.
pub fn integrated_version(image: &Path) -> Option<&str> {
    let version = version_suffix(image.parent()?.file_name()?.to_str()?)?;
    version_key(version).map(|_| version)
}

pub(crate) fn version_key(text: &str) -> Option<Vec<u64>> {
    text.split('.')
        .map(|part| {
            if part.bytes().all(|byte| byte.is_ascii_digit()) { part.parse().ok() } else { None }
        })
        .collect()
}

/// A quoted version on a line of its own, with an optional TOML comment.
fn toml_string<'a>(text: &'a str, key: &str) -> Option<&'a str> {
    text.trim_start_matches('\u{feff}').lines().find_map(|line| {
        let rest = line.trim().strip_prefix(key)?.trim_start().strip_prefix('=')?.trim();
        let quote = rest.chars().next().filter(|c| matches!(c, '"' | '\''))?;
        let (value, tail) = rest[1..].split_once(quote)?;
        (tail.trim().is_empty() || tail.trim_start().starts_with('#')).then_some(value)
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
        // One section and a short certificate after it.
        let mut bytes = [0u8; 0x420];
        bytes[..2].copy_from_slice(b"MZ");
        bytes[0x3c] = 0x40;
        bytes[0x40..0x48].copy_from_slice(b"PE\0\0\x64\x86\x01\0");
        bytes[0x54] = 0xf0;
        let optional = 0x58;
        bytes[optional..optional + 2].copy_from_slice(&0x20bu16.to_le_bytes());
        bytes[optional + 0x6c] = 16;
        bytes[optional + 0x90..optional + 0x94].copy_from_slice(&0x400u32.to_le_bytes());
        bytes[optional + 0x94] = 0x20;
        let section = optional + 0xf0;
        bytes[section + 16..section + 20].copy_from_slice(&0x200u32.to_le_bytes());
        bytes[section + 20..section + 24].copy_from_slice(&0x200u32.to_le_bytes());
        bytes[section + 39] = 0x20;
        std::fs::write(path, bytes).unwrap();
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
    fn skips_partial_updates_then_honours_a_rollback() {
        let local = scratch("rolling");
        let root = local.join("DiscordPTB");
        let image = |version: &str| root.join(format!("phoenix-{version}")).join("DiscordPTB.exe");
        for version in ["2.0.9", "2.0.10", "2.0.11", "2.0..99", "2.0.99.partial", "3.18446744073709551616"] {
            touch(&image(version));
        }
        std::fs::write(image("2.0.11"), []).unwrap();
        std::fs::create_dir_all(image("2.0.12").parent().unwrap()).unwrap();
        let state = root.join("install-state").join("phoenix.toml");
        std::fs::create_dir_all(state.parent().unwrap()).unwrap();
        for hint in ["next = \"2.0.11\"", "next = \"2.0.9\"junk", "next = \"2.0.", "next = '../2.0.9'"] {
            std::fs::write(&state, hint).unwrap();
            assert_eq!(installed_in(&local), Some(image("2.0.10")), "{hint}");
        }
        touch(&image("2.0.11"));
        assert_eq!(installed_in(&local), Some(image("2.0.11")));
        std::fs::write(&state, "\u{feff}next = '2.0.9' # rollback\r\n").unwrap();
        assert_eq!(installed_in(&local), Some(image("2.0.9")));
        assert_eq!(integrated_version(&image("2.0.11")), Some("2.0.11"));
        assert_eq!(integrated_version(&image("2.0.11.partial")), None);
        std::fs::remove_dir_all(&local).unwrap();
    }

    #[test]
    fn install_state_does_not_promote_a_half_written_image() {
        let root = scratch("truncated");
        let current = root.join("phoenix-2.0.5/Discord.exe");
        let next = root.join("phoenix-2.0.6/Discord.exe");
        touch(&current);
        touch(&next);
        std::fs::create_dir_all(root.join("install-state")).unwrap();
        std::fs::write(root.join("install-state/phoenix.toml"), "next = \"2.0.6\"").unwrap();
        assert_eq!(integrated_in(&root).as_deref(), Some(next.as_path()));
        for length in [0x410, 0x300, 0x80, 2, 0] {
            File::options().write(true).open(&next).unwrap().set_len(length).unwrap();
            assert_eq!(integrated_in(&root).as_deref(), Some(current.as_path()));
        }
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn skips_incomplete_channels_and_unrecognised_package_paths() {
        let local = scratch("channels");
        touch(&local.join("Discord").join("phoenix-1").join("Update.exe"));
        let folder = local.join("DiscordCanary").join("Phoenix-3.1");
        touch(&folder.join("DiscordCanary.exe"));
        touch(&folder.join("helper.exe"));
        std::fs::write(folder.join("discord-packaging.json"), r#"{"runtime_executable":"helper.exe"}"#).unwrap();
        assert_eq!(installed_in(&local), Some(folder.join("DiscordCanary.exe")));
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
