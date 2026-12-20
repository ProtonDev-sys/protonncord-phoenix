//! Installs a language server in the plugin's own folder, from its latest
//! release on GitHub, where the host finds it to run (`programs\<name>`):
//! luau-lsp with Roblox's types, clangd and rust-analyzer. Others come
//! from their own installers (npm) and are found on `PATH`.

use crate::lsp::Server;
use protoncord_phoenix_api::{Host, Request};
use serde_json::Value;
use std::{
    path::{Component, Path, PathBuf},
    time::Duration,
};

/// Roblox's type definitions and their documentation, for luau-lsp, in the
/// plugin's folder.
pub const ROBLOX_TYPES: &str = "globalTypes.d.luau";
pub const ROBLOX_DOCS: &str = "api-docs.json";
const ROBLOX_TYPES_URL: &str = "https://luau-lsp.pages.dev/type-definitions/globalTypes.None.d.luau";
const ROBLOX_DOCS_URL: &str = "https://luau-lsp.pages.dev/api-docs/en-us.json";

/// A GitHub repository, and which of its release's files is for Windows.
type Release = (&'static str, fn(&str) -> bool);

/// Where a server's release is, and which of its files is for Windows.
fn release(server: Server) -> Option<Release> {
    match server {
        Server::LuauLsp => Some(("JohnnyMorganz/luau-lsp", |name| name == "luau-lsp-win64.zip")),
        Server::Clangd => Some(("clangd/clangd", |name| name.starts_with("clangd-windows-") && name.ends_with(".zip"))),
        Server::RustAnalyzer => Some(("rust-lang/rust-analyzer", |name| name == "rust-analyzer-x86_64-pc-windows-msvc.zip")),
        Server::Pyright | Server::TypeScript => None,
    }
}

pub fn can_install(server: Server) -> bool {
    release(server).is_some()
}

/// Where the plugin keeps its copy of `server`.
pub fn home(folder: &Path, server: Server) -> PathBuf {
    folder.join("programs").join(server.program())
}

/// The version of the plugin's copy, if it has one.
pub fn installed(folder: &Path, server: Server) -> Option<String> {
    std::fs::read_to_string(home(folder, server).join("version.txt")).ok().map(|version| version.trim().to_owned())
}

fn get(host: Host, url: &str, most: usize) -> Result<Vec<u8>, String> {
    let headers = [("Accept", "application/vnd.github+json, */*")];
    let request = Request { headers: &headers, timeout: Duration::from_secs(120), max_response: most, ..Request::get(url) };
    match host.net().and_then(|net| net.request(&request)) {
        Ok((200, bytes)) => Ok(bytes),
        Ok((status, _)) => Err(format!("{url} answered HTTP {status}")),
        Err(status) => Err(format!("{url} could not be fetched (status {status})")),
    }
}

/// The latest release's version and the URL of its Windows file.
fn latest(host: Host, repository: &str, wanted: fn(&str) -> bool) -> Result<(String, String), String> {
    let bytes = get(host, &format!("https://api.github.com/repos/{repository}/releases/latest"), 4 << 20)?;
    let answer: Value = serde_json::from_slice(&bytes).map_err(|_| "GitHub's answer was not JSON".to_owned())?;
    let version = answer["tag_name"].as_str().unwrap_or("?").to_owned();
    let url = answer["assets"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|asset| asset["name"].as_str().is_some_and(wanted))
        .and_then(|asset| asset["browser_download_url"].as_str())
        .ok_or_else(|| format!("{repository} {version} has no file for Windows"))?;
    Ok((version, url.to_owned()))
}

fn u16_at(bytes: &[u8], at: usize) -> Option<usize> {
    Some(usize::from(u16::from_le_bytes(bytes.get(at..at + 2)?.try_into().ok()?)))
}

fn u32_at(bytes: &[u8], at: usize) -> Option<usize> {
    Some(u32::from_le_bytes(bytes.get(at..at + 4)?.try_into().ok()?) as usize)
}

/// The files a ZIP archive holds, by name, taken out and checked.
pub fn unzip(bytes: &[u8]) -> Result<Vec<(String, Vec<u8>)>, String> {
    let broken = || "the archive is damaged".to_owned();
    let lowest = bytes.len().saturating_sub(22 + 0xffff);
    let end = (lowest..=bytes.len().checked_sub(22).ok_or_else(broken)?)
        .rev()
        .find(|&at| u32_at(bytes, at) == Some(0x0605_4b50))
        .ok_or_else(broken)?;
    let count = u16_at(bytes, end + 10).ok_or_else(broken)?;
    let mut at = u32_at(bytes, end + 16).ok_or_else(broken)?;
    let mut files = Vec::new();
    for _ in 0..count {
        if u32_at(bytes, at) != Some(0x0201_4b50) {
            return Err(broken());
        }
        let field = |offset| u16_at(bytes, at + offset).ok_or_else(broken);
        let word = |offset| u32_at(bytes, at + offset).ok_or_else(broken);
        let (method, crc, packed, size) = (field(10)?, word(16)? as u32, word(20)?, word(24)?);
        let (name_length, extra, comment, local) = (field(28)?, field(30)?, field(32)?, word(42)?);
        let name = String::from_utf8_lossy(bytes.get(at + 46..at + 46 + name_length).ok_or_else(broken)?).into_owned();
        at += 46 + name_length + extra + comment;
        if name.ends_with('/') {
            continue;
        }
        if u32_at(bytes, local) != Some(0x0403_4b50) {
            return Err(broken());
        }
        let data = local + 30 + u16_at(bytes, local + 26).ok_or_else(broken)? + u16_at(bytes, local + 28).ok_or_else(broken)?;
        let stored = bytes.get(data..data + packed).ok_or_else(broken)?;
        let content = match method {
            0 => stored.to_vec(),
            8 => miniz_oxide::inflate::decompress_to_vec_with_limit(stored, size).map_err(|_| broken())?,
            _ => return Err(format!("{name} is packed in a way this cannot read")),
        };
        if content.len() != size || protonncord_plugin_kit::zip::crc32(&content) != crc {
            return Err(broken());
        }
        files.push((name, content));
    }
    Ok(files)
}

/// Where a file of the archive goes under `home`: its path without the
/// archive's own top folder when every file is in one, and never outside.
fn place(home: &Path, name: &str, top: Option<&str>) -> Option<PathBuf> {
    let name = match top {
        Some(top) => name.strip_prefix(top)?.strip_prefix('/')?,
        None => name,
    };
    let relative = Path::new(name);
    if name.is_empty() || !relative.components().all(|part| matches!(part, Component::Normal(_))) {
        return None;
    }
    Some(home.join(relative))
}

/// The one folder every file of the archive is in, if there is one.
fn top_folder(files: &[(String, Vec<u8>)]) -> Option<String> {
    let first = files.first()?.0.split('/').next()?.to_owned();
    files.iter().all(|(name, _)| name.starts_with(&format!("{first}/"))).then_some(first)
}

/// Installs `server` in the plugin's folder, in place of a copy it had.
/// `told` hears how it goes. The server must not be running.
pub fn install(host: Host, server: Server, roblox: bool, told: &dyn Fn(&str)) -> Result<String, String> {
    let (repository, wanted) = release(server).ok_or("the plugin cannot install this one")?;
    let folder = host.data_dir().map_err(|_| "the plugin's folder could not be found".to_owned())?;
    told("Finding the latest release");
    let (version, url) = latest(host, repository, wanted)?;
    told(&format!("Downloading {version}"));
    let archive = get(host, &url, 64 << 20)?;
    told("Unpacking");
    let files = unzip(&archive)?;
    let top = top_folder(&files);
    let home = home(&folder, server);
    let _ = std::fs::remove_dir_all(&home);
    for (name, content) in &files {
        let Some(path) = place(&home, name, top.as_deref()) else { continue };
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|error| format!("cannot make {}: {error}", parent.display()))?;
        }
        std::fs::write(&path, content).map_err(|error| format!("cannot write {}: {error}", path.display()))?;
    }
    let program = format!("{}.exe", server.program());
    if !home.join(&program).is_file() && !home.join("bin").join(&program).is_file() {
        let _ = std::fs::remove_dir_all(&home);
        return Err(format!("the release has no {program}"));
    }
    let _ = std::fs::write(home.join("version.txt"), &version);
    if server == Server::LuauLsp && roblox {
        roblox_types(host, told)?;
    }
    Ok(version)
}

/// Fetches Roblox's type definitions and documentation for luau-lsp.
pub fn roblox_types(host: Host, told: &dyn Fn(&str)) -> Result<(), String> {
    let folder = host.data_dir().map_err(|_| "the plugin's folder could not be found".to_owned())?;
    told("Downloading Roblox's types");
    let types = get(host, ROBLOX_TYPES_URL, 16 << 20)?;
    std::fs::write(folder.join(ROBLOX_TYPES), types).map_err(|error| error.to_string())?;
    let docs = get(host, ROBLOX_DOCS_URL, 48 << 20)?;
    std::fs::write(folder.join(ROBLOX_DOCS), docs).map_err(|error| error.to_string())?;
    Ok(())
}

/// Takes the plugin's copy of `server` away. The server must not be running.
pub fn remove(host: Host, server: Server) -> Result<(), String> {
    let folder = host.data_dir().map_err(|_| "the plugin's folder could not be found".to_owned())?;
    let home = home(&folder, server);
    if home.exists() {
        std::fs::remove_dir_all(&home).map_err(|error| format!("cannot remove it: {error}"))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn archives_are_unpacked_and_checked() {
        let files = vec![("tool/bin/tool.exe".to_owned(), b"MZ program".to_vec()), ("tool/lib/a.h".to_owned(), vec![7; 100])];
        let archive = protonncord_plugin_kit::zip::stored(&files).unwrap();
        assert_eq!(unzip(&archive).unwrap(), files);
        let mut damaged = archive.clone();
        // A byte of the first file's data, after its 30-byte header and name.
        damaged[30 + 17 + 2] ^= 1;
        assert!(unzip(&damaged).is_err());
        assert_eq!(top_folder(&files).as_deref(), Some("tool"));
        // A deflated file.
        let packed = miniz_oxide::deflate::compress_to_vec(&[b'x'; 1000], 6);
        let mut deflated = protonncord_plugin_kit::zip::stored(&[("x.txt", vec![b'x'; 1000])]).unwrap();
        // Rewrite the stored archive's one file as deflated: method, sizes, data.
        let local_end = 30 + 5;
        let central = local_end + 1000;
        let mut rebuilt = deflated[..local_end].to_vec();
        rebuilt[8] = 8;
        rebuilt[18..22].copy_from_slice(&(packed.len() as u32).to_le_bytes());
        rebuilt.extend_from_slice(&packed);
        let central_start = rebuilt.len();
        let mut directory = deflated[central..].to_vec();
        directory[10] = 8;
        directory[20..24].copy_from_slice(&(packed.len() as u32).to_le_bytes());
        let end = directory.len() - 22;
        directory[end + 16..end + 20].copy_from_slice(&(central_start as u32).to_le_bytes());
        rebuilt.extend_from_slice(&directory);
        deflated = rebuilt;
        assert_eq!(unzip(&deflated).unwrap(), [("x.txt".to_owned(), vec![b'x'; 1000])]);
    }

    #[test]
    fn files_stay_in_their_folder() {
        let home = Path::new(r"C:\data\programs\clangd");
        assert_eq!(place(home, "clangd_23/bin/clangd.exe", Some("clangd_23")), Some(home.join("bin").join("clangd.exe")));
        assert_eq!(place(home, "../evil.exe", None), None);
        assert_eq!(place(home, "a/../../evil.exe", None), None);
        assert_eq!(place(home, "C:/evil.exe", None), None);
        assert_eq!(place(home, "other/x", Some("clangd_23")), None);
    }
}
