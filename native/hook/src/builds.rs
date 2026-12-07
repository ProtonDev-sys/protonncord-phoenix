//! Phoenix builds of every target kept on disk for offline checks.

use std::path::{Path, PathBuf};

/// Known Discord Phoenix executable names on Windows.
pub const WINDOWS_EXECUTABLES: &[&str] = &[
    "Discord.exe",
    "DiscordDevelopment.exe",
    "DiscordCanary.exe",
    "DiscordPTB.exe",
];

/// Resolves the installed Phoenix executable under `<local>\DiscordPhoenix\app`,
/// checking `discord-packaging.json`'s `runtime_executable` first (against the
/// allowlist of Phoenix executable names) and falling back to scanning the
/// known filenames.
pub fn installed_in(local: &Path) -> Option<PathBuf> {
    let app = local.join("DiscordPhoenix").join("app");
    if let Ok(text) = std::fs::read_to_string(app.join("discord-packaging.json"))
        && let Some(name) = runtime_executable(&text)
        && WINDOWS_EXECUTABLES.iter().any(|candidate| candidate.eq_ignore_ascii_case(name))
    {
        let candidate = app.join(name);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    WINDOWS_EXECUTABLES
        .iter()
        .map(|file| app.join(file))
        .find(|path| path.is_file())
}

/// The installed Discord Phoenix executable on this Windows machine, if present.
pub fn installed() -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA").and_then(|local| installed_in(Path::new(&local)))
}

fn runtime_executable(packaging_json: &str) -> Option<&str> {
    let key = "\"runtime_executable\"";
    let rest = packaging_json.split_once(key)?.1;
    let rest = rest.trim_start().strip_prefix(':')?.trim_start().strip_prefix('"')?;
    let end = rest.find('"')?;
    Some(&rest[..end])
}

/// `PROTONCORD_PHOENIX_BUILDS`, or `~/.protonncord/phoenix-builds`, holds
/// `<version>/<target>/<executable>`. Returns `(target, executable)` for the
/// newest version, or nothing when there are no builds.
pub fn all() -> Vec<(String, PathBuf)> {
    let root = std::env::var_os("PROTONCORD_PHOENIX_BUILDS")
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("USERPROFILE")
                .or_else(|| std::env::var_os("HOME"))
                .map(|home| PathBuf::from(home).join(".protonncord").join("phoenix-builds"))
        });
    let Some(version) = root
        .and_then(|root| std::fs::read_dir(root).ok())
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.is_dir())
        .max_by_key(|path| version_key(path.file_name().and_then(|name| name.to_str()).unwrap_or("")))
    else {
        eprintln!("no Phoenix builds on disk; skipping");
        return Vec::new();
    };
    let mut builds: Vec<(String, PathBuf)> = std::fs::read_dir(&version)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|target| {
            let name = target.file_name().into_string().ok()?;
            [
                "Discord.exe",
                "DiscordDevelopment.exe",
                "DiscordCanary.exe",
                "DiscordPTB.exe",
                "discord-phoenix",
                "Discord",
            ]
            .iter()
            .map(|file| target.path().join(file))
            .find(|path| path.is_file())
            .map(|path| (name, path))
        })
        .collect();
    builds.sort();
    builds
}

fn version_key(name: &str) -> Vec<u64> {
    name.split('.').map(|part| part.parse().unwrap_or(0)).collect()
}
