//! Phoenix builds of every target kept on disk for offline checks.

use std::path::{Path, PathBuf};

/// Known Discord Phoenix executable names on Windows.
pub const WINDOWS_EXECUTABLES: &[&str] = crate::location::EXECUTABLES;

/// The installed Phoenix executable under `local` (`%LOCALAPPDATA%`); see
/// [`crate::location`].
pub fn installed_in(local: &Path) -> Option<PathBuf> {
    crate::location::installed_in(local)
}

/// The installed Discord Phoenix executable on this Windows machine, if present.
pub fn installed() -> Option<PathBuf> {
    crate::location::installed()
}

fn home() -> Option<PathBuf> {
    std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(|home| PathBuf::from(home).join(".protonncord"))
}

fn root() -> Option<PathBuf> {
    std::env::var_os("PROTONCORD_PHOENIX_BUILDS")
        .map(PathBuf::from)
        .or_else(|| Some(home()?.join("phoenix-builds")))
}

fn versions(root: &Path) -> Vec<PathBuf> {
    let mut folders: Vec<_> = std::fs::read_dir(root)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            Some((crate::location::version_key(&name)?, entry.path()))
        })
        .collect();
    folders.sort_unstable();
    folders.into_iter().rev().map(|(_, path)| path).collect()
}

fn newest(root: &Path) -> Vec<(String, PathBuf)> {
    let mut builds = std::collections::BTreeMap::new();
    for version in versions(root) {
        for target in std::fs::read_dir(&version).into_iter().flatten().flatten() {
            let Ok(name) = target.file_name().into_string() else {
                continue;
            };
            if builds.contains_key(&name) {
                continue;
            }
            let path = WINDOWS_EXECUTABLES
                .iter()
                .copied()
                .chain(["discord-phoenix", "Discord"])
                .map(|file| target.path().join(file))
                .find(|path| path.metadata().is_ok_and(|m| m.is_file() && m.len() != 0));
            if let Some(path) = path {
                builds.insert(name, path);
            }
        }
    }
    builds.into_iter().collect()
}

/// Newest available build of *each* target under
/// `<version>/<target>/<executable>`. A partial version cannot silently remove
/// all the other architectures from the test matrix.
pub fn all() -> Vec<(String, PathBuf)> {
    root().map(|root| newest(&root)).unwrap_or_default()
}

/// Additional Windows x64 releases for the offline upgrade/rollback check.
/// Other tests need only the newest per target. Never start these programs.
pub fn windows_history() -> Vec<(String, PathBuf)> {
    let mut builds = Vec::new();
    if let Some(root) = root() {
        for version in versions(&root) {
            if let Some(image) = crate::location::executable_in(&version.join("win-x64")) {
                builds.push((version.file_name().unwrap().to_string_lossy().into_owned(), image));
            }
        }
    }
    if std::env::var_os("PROTONCORD_PHOENIX_BUILDS").is_none()
        && let Some(home) = home()
    {
        for entry in std::fs::read_dir(home.join("phoenix-backup"))
            .into_iter()
            .flatten()
            .flatten()
        {
            let Ok(name) = entry.file_name().into_string() else {
                continue;
            };
            let version = name.split_once('-').map_or(name.as_str(), |(version, _)| version);
            if crate::location::version_key(version).is_some()
                && let Some(image) = crate::location::executable_in(&entry.path())
            {
                builds.push((name, image));
            }
        }
    }
    builds.sort();
    builds
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn partial_updates_do_not_shrink_the_offline_matrix() {
        let root = std::env::temp_dir().join(format!("pc-builds-{}", std::process::id()));
        for (path, contents) in [
            ("2.0.9/win-x64/Discord.exe", "old"),
            ("2.0.10/win-x64/DiscordCanary.exe", "current"),
            ("2.0.11/win-x64/Discord.exe", ""),
            ("2.0.11.partial/win-x64/Discord.exe", "ignored"),
            ("2.0.9/linux-arm64/discord-phoenix", "other target"),
        ] {
            let path = root.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, contents).unwrap();
        }
        assert_eq!(
            newest(&root),
            [
                ("linux-arm64".to_owned(), root.join("2.0.9/linux-arm64/discord-phoenix")),
                ("win-x64".to_owned(), root.join("2.0.10/win-x64/DiscordCanary.exe")),
            ]
        );
        std::fs::remove_dir_all(root).unwrap();
    }
}
