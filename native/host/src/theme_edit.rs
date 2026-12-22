//! Making, changing and removing themes from inside Phoenix: what the
//! Themes page and its editor do to the themes folder.
//!
//! A theme is its folder, so each of these is a change to a folder: a new
//! one with a `theme.json` made from two colours, a copy of one, one sent
//! to the Recycle Bin, one unpacked from a `.zip` or copied from wherever
//! its `theme.json` lies. The folder is watched (see `settings.rs`), so
//! the page shows each change without being told.
//!
//! The editor changes a theme's `theme.json` as JSON, key by key, and
//! writes it back with its keys in the order a person reads them and
//! whatever keys it does not know left as they were.

use serde_json::{Map, Value};
use std::{
    fs, io,
    path::{Path, PathBuf},
    sync::{Mutex, PoisonError},
};

/// The file a theme's settings are in.
pub(crate) const MANIFEST: &str = "theme.json";
/// The themes the user removed that an update would bring back: one ID a
/// line, read by the installer.
const REMOVED: &str = ".removed";
/// The most a theme brought in may be, and how many files.
const MAX_IMPORT: u64 = 256 << 20;
const MAX_FILES: usize = 64;

/// The order a `theme.json`'s keys are written in; others follow, by name,
/// and the long list of colours comes last.
const ORDER: [&str; 13] =
    ["name", "description", "version", "authors", "palette", "base", "saturation", "panels", "fonts", "radius", "shadows", "text-size", "background"];
const LAST: &str = "colors";

/// A folder's name for `name`: its letters and digits in lower case, with a
/// hyphen for whatever is between them.
pub(crate) fn slug(name: &str) -> String {
    let mut slug = String::new();
    for character in name.trim().chars() {
        if character.is_ascii_alphanumeric() {
            slug.push(character.to_ascii_lowercase());
        } else if !slug.is_empty() && !slug.ends_with('-') {
            slug.push('-');
        }
    }
    let slug = slug.trim_end_matches('-');
    if slug.is_empty() { "theme".to_owned() } else { slug.chars().take(48).collect() }
}

/// `wanted`, or `wanted-2` and so on: a name nothing in `root` has.
pub(crate) fn free_id(root: &Path, wanted: &str) -> String {
    (1..)
        .map(|count| if count == 1 { wanted.to_owned() } else { format!("{wanted}-{count}") })
        .find(|id| !root.join(id).exists())
        .expect("a number not yet used")
}

/// A name no theme in `taken` has: `wanted`, or `wanted 2` and so on.
pub(crate) fn free_name(taken: &[String], wanted: &str) -> String {
    (1..)
        .map(|count| if count == 1 { wanted.to_owned() } else { format!("{wanted} {count}") })
        .find(|name| !taken.iter().any(|taken| taken.eq_ignore_ascii_case(name)))
        .expect("a number not yet used")
}

/// `#rrggbb`, or `#rrggbbaa` for a colour that is seen through.
pub(crate) fn hex(colour: u32) -> String {
    if colour as u8 == 0xff { format!("#{:06x}", colour >> 8) } else { format!("#{colour:08x}") }
}

/// A `theme.json`'s text: its keys in the order a person reads them.
pub(crate) fn text_of(manifest: &Map<String, Value>) -> String {
    let place = |key: &str| match ORDER.iter().position(|known| *known == key) {
        Some(place) => place,
        None if key == LAST => usize::MAX,
        None => ORDER.len(),
    };
    let mut keys: Vec<&String> = manifest.keys().collect();
    keys.sort_by(|left, right| place(left).cmp(&place(right)).then_with(|| left.cmp(right)));
    let mut text = String::from("{");
    for (index, key) in keys.into_iter().enumerate() {
        let value = serde_json::to_string_pretty(&manifest[key]).unwrap_or_else(|_| "null".into());
        text.push_str(if index == 0 { "\n  " } else { ",\n  " });
        text.push_str(&Value::String(key.clone()).to_string());
        text.push_str(": ");
        text.push_str(&value.replace('\n', "\n  "));
    }
    text.push_str("\n}\n");
    text
}

/// The `theme.json` of the theme `id`, as JSON.
pub(crate) fn read(root: &Path, id: &str) -> Result<Map<String, Value>, String> {
    let path = root.join(id).join(MANIFEST);
    let source = fs::read_to_string(&path).map_err(|error| format!("theme.json cannot be read: {error}"))?;
    match serde_json::from_str(crate::plugins::without_bom(&source)) {
        Ok(Value::Object(manifest)) => Ok(manifest),
        Ok(_) => Err("theme.json is not a list of settings".into()),
        Err(error) => Err(format!("theme.json is not valid JSON: {error}")),
    }
}

/// Writes `text` as `path`, beside it first and then in its place, so a
/// reader never sees half a file.
fn replace(path: &Path, text: &str) -> io::Result<()> {
    let partial = path.with_extension(format!("{}.partial", std::process::id()));
    fs::write(&partial, text).and_then(|()| fs::rename(&partial, path)).inspect_err(|_| {
        let _ = fs::remove_file(&partial);
    })
}

/// Saves the theme `id`'s `theme.json`.
pub(crate) fn write(root: &Path, id: &str, manifest: &Map<String, Value>) -> Result<(), String> {
    replace(&root.join(id).join(MANIFEST), &text_of(manifest)).map_err(|error| format!("theme.json could not be saved: {error}"))
}

/// A new theme named `name`, every colour of it made from `background` and
/// `accent`. Returns its ID.
pub(crate) fn create(root: &Path, name: &str, background: u32, accent: u32) -> Result<String, String> {
    let id = free_id(root, &slug(name));
    let folder = root.join(&id);
    fs::create_dir_all(&folder).map_err(|error| format!("The theme's folder could not be made: {error}"))?;
    let manifest = serde_json::json!({
        "name": name,
        "version": "1.0.0",
        "palette": { "background": hex(background | 0xff), "accent": hex(accent | 0xff) },
    });
    let Value::Object(manifest) = manifest else { unreachable!("an object was written") };
    write(root, &id, &manifest).inspect_err(|_| {
        let _ = fs::remove_dir(&folder);
    })?;
    forget_removed(root, &id);
    Ok(id)
}

/// The plain files of a folder: a theme is one folder of files.
fn files(folder: &Path) -> io::Result<Vec<PathBuf>> {
    let mut files: Vec<PathBuf> =
        fs::read_dir(folder)?.filter_map(Result::ok).map(|entry| entry.path()).filter(|path| path.is_file()).collect();
    files.sort();
    Ok(files)
}

/// Copies a theme's files from one folder to a new one, which is removed
/// again if they do not all fit or cannot all be copied.
fn copy_theme(from: &Path, to: &Path) -> Result<(), String> {
    let files = files(from).map_err(|error| format!("{} cannot be read: {error}", from.display()))?;
    let size: u64 = files.iter().filter_map(|file| fs::metadata(file).ok()).map(|meta| meta.len()).sum();
    if files.len() > MAX_FILES || size > MAX_IMPORT {
        return Err(format!("{} holds more than a theme does ({} files, {} MB)", from.display(), files.len(), size >> 20));
    }
    fs::create_dir_all(to).map_err(|error| format!("The theme's folder could not be made: {error}"))?;
    for file in files {
        let name = file.file_name().expect("a file has a name");
        if let Err(error) = fs::copy(&file, to.join(name)) {
            let _ = fs::remove_dir_all(to);
            return Err(format!("{} could not be copied: {error}", file.display()));
        }
    }
    Ok(())
}

/// A copy of the theme `id` under a name of its own. Returns the copy's ID.
pub(crate) fn duplicate(root: &Path, id: &str, names: &[String]) -> Result<String, String> {
    let mut manifest = read(root, id)?;
    let name = manifest.get("name").and_then(Value::as_str).unwrap_or(id).trim().to_owned();
    let name = free_name(names, &format!("{name} copy"));
    let copy = free_id(root, &slug(&name));
    copy_theme(&root.join(id), &root.join(&copy))?;
    manifest.insert("name".to_owned(), Value::String(name));
    write(root, &copy, &manifest).inspect_err(|_| {
        let _ = fs::remove_dir_all(root.join(&copy));
    })?;
    Ok(copy)
}

/// Sends the theme `id`'s folder to the Recycle Bin, where it can be had
/// back from, and notes it as removed so an update does not bring a theme
/// that came with ProtonnCord back.
pub(crate) fn remove(root: &Path, id: &str) -> Result<(), String> {
    let folder = root.join(id);
    if Path::new(id).file_name() != Some(std::ffi::OsStr::new(id)) || id.starts_with('.') || !folder.exists() {
        return Err("The theme is no longer installed.".into());
    }
    // A file that was dropped in is no theme an update would bring back.
    let file = folder.is_file();
    recycle(&folder)?;
    if file {
        return Ok(());
    }
    let mut removed = removed(root);
    if !removed.iter().any(|known| known == id) {
        removed.push(id.to_owned());
        let _ = replace(&root.join(REMOVED), &(removed.join("\n") + "\n"));
    }
    Ok(())
}

fn removed(root: &Path) -> Vec<String> {
    fs::read_to_string(root.join(REMOVED))
        .unwrap_or_default()
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_owned)
        .collect()
}

/// A theme made or brought in under an ID that was removed is wanted again.
fn forget_removed(root: &Path, id: &str) {
    let removed = removed(root);
    if removed.iter().any(|known| known == id) {
        let kept: Vec<&str> = removed.iter().map(String::as_str).filter(|known| *known != id).collect();
        let _ = replace(&root.join(REMOVED), &(kept.join("\n") + if kept.is_empty() { "" } else { "\n" }));
    }
}

/// `path` as Windows' shell and its programs take one: without the `\\?\`
/// a path made canonical starts with, which they do not read.
pub(crate) fn plain(path: &Path) -> PathBuf {
    let text = path.to_string_lossy();
    match text.strip_prefix(r"\\?\UNC\") {
        Some(share) => PathBuf::from(format!(r"\\{share}")),
        None => text.strip_prefix(r"\\?\").map_or_else(|| path.to_path_buf(), PathBuf::from),
    }
}

#[cfg(windows)]
pub(crate) fn recycle(folder: &Path) -> Result<(), String> {
    use std::os::windows::ffi::OsStrExt;
    let folder = &plain(folder);
    use windows_sys::Win32::UI::Shell::{FO_DELETE, FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_NOERRORUI, FOF_SILENT, FOF_WANTNUKEWARNING, SHFILEOPSTRUCTW, SHFileOperationW};
    // The names end with an empty one.
    let from: Vec<u16> = folder.as_os_str().encode_wide().chain([0, 0]).collect();
    // SAFETY: a plain struct, every field of which may be zero.
    let mut operation: SHFILEOPSTRUCTW = unsafe { std::mem::zeroed() };
    operation.wFunc = FO_DELETE;
    operation.pFrom = from.as_ptr();
    // With the warning asked for, what cannot go to the Recycle Bin is
    // asked about, never destroyed in silence.
    operation.fFlags = (FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_NOERRORUI | FOF_SILENT | FOF_WANTNUKEWARNING) as u16;
    // SAFETY: the operation names one folder, in a list that ends as the
    // function asks, and shows no window.
    let failed = unsafe { SHFileOperationW(&raw mut operation) };
    if failed != 0 || operation.fAnyOperationsAborted != 0 || folder.exists() {
        return Err(format!("{} could not be sent to the Recycle Bin (error {failed})", folder.display()));
    }
    Ok(())
}

#[cfg(not(windows))]
pub(crate) fn recycle(folder: &Path) -> Result<(), String> {
    let removed = if folder.is_dir() { fs::remove_dir_all(folder) } else { fs::remove_file(folder) };
    removed.map_err(|error| format!("{} could not be removed: {error}", folder.display()))
}

/// Windows' own `tar`, which reads and writes zips, run without a window.
fn tar() -> Result<std::process::Command, String> {
    let windows = std::env::var_os("SystemRoot").ok_or("Windows' folder is not known")?;
    #[allow(unused_mut)]
    let mut tar = std::process::Command::new(Path::new(&windows).join("System32").join("tar.exe"));
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // CREATE_NO_WINDOW.
        tar.creation_flags(0x0800_0000);
    }
    Ok(tar)
}

/// Packs the theme `id` into the zip `zip`, as a folder of its name.
fn pack(root: &Path, id: &str, zip: &Path) -> Result<(), String> {
    if !root.join(id).join(MANIFEST).is_file() {
        return Err("The theme is no longer installed.".into());
    }
    let mut tar = tar()?;
    tar.arg("-a").arg("-c").arg("-f").arg(zip).arg("-C").arg(root).arg(id);
    let output = tar.output().map_err(|error| format!("The theme could not be packed: {error}"))?;
    if !output.status.success() || !zip.is_file() {
        let _ = fs::remove_file(zip);
        return Err(format!("The theme could not be packed into {}", zip.display()));
    }
    Ok(())
}

/// Packs the theme `id` into a zip in the Downloads folder, to be passed
/// on and brought in elsewhere. Returns the zip.
pub(crate) fn export(root: &Path, id: &str) -> Result<PathBuf, String> {
    let home = std::env::var_os("USERPROFILE").ok_or("The Downloads folder is not known.")?;
    let downloads = Path::new(&home).join("Downloads");
    fs::create_dir_all(&downloads).map_err(|error| format!("{} cannot be used: {error}", downloads.display()))?;
    let zip = (1..)
        .map(|count| downloads.join(if count == 1 { format!("{id}.zip") } else { format!("{id} ({count}).zip") }))
        .find(|zip| !zip.exists())
        .expect("a number not yet used");
    pack(root, id, &zip)?;
    Ok(zip)
}

/// Asks the user for a file of one of `kinds`, each a name and its
/// patterns, in a dialog over the window `owner`. It waits until they
/// have chosen or given up: not for Phoenix's UI thread.
#[cfg(windows)]
pub(crate) fn choose_file(owner: isize, title: &str, kinds: &[(&str, &str)]) -> Option<PathBuf> {
    use std::os::windows::ffi::OsStringExt;
    use windows_sys::Win32::UI::Controls::Dialogs::{
        GetOpenFileNameW, OFN_EXPLORER, OFN_FILEMUSTEXIST, OFN_HIDEREADONLY, OFN_NOCHANGEDIR, OFN_PATHMUSTEXIST, OPENFILENAMEW,
    };
    // Each kind's name and patterns end with a zero, and the list with
    // one more.
    let mut filter: Vec<u16> = Vec::new();
    for (name, patterns) in kinds {
        filter.extend(name.encode_utf16().chain([0]));
        filter.extend(patterns.encode_utf16().chain([0]));
    }
    filter.push(0);
    let title: Vec<u16> = title.encode_utf16().chain([0]).collect();
    let mut file = vec![0u16; 1024];
    // SAFETY: a plain struct, every field of which may be zero.
    let mut dialog: OPENFILENAMEW = unsafe { std::mem::zeroed() };
    dialog.lStructSize = size_of::<OPENFILENAMEW>() as u32;
    dialog.hwndOwner = owner as _;
    dialog.lpstrFilter = filter.as_ptr();
    dialog.lpstrFile = file.as_mut_ptr();
    dialog.nMaxFile = file.len() as u32;
    dialog.lpstrTitle = title.as_ptr();
    dialog.Flags = OFN_EXPLORER | OFN_FILEMUSTEXIST | OFN_PATHMUSTEXIST | OFN_NOCHANGEDIR | OFN_HIDEREADONLY;
    // SAFETY: every pointer is to a buffer that outlives the call, and
    // the file's buffer is as long as the dialog is told.
    if unsafe { GetOpenFileNameW(&raw mut dialog) } == 0 {
        return None;
    }
    let length = file.iter().position(|&unit| unit == 0).unwrap_or(file.len());
    Some(PathBuf::from(std::ffi::OsString::from_wide(&file[..length])))
}

#[cfg(not(windows))]
pub(crate) fn choose_file(_: isize, _: &str, _: &[(&str, &str)]) -> Option<PathBuf> {
    None
}

/// Waits until nothing is writing `file` any more, as a copy or a download
/// that is still going on is.
#[cfg(windows)]
pub(crate) fn settled(file: &Path) -> Result<(), String> {
    use std::{
        os::windows::fs::OpenOptionsExt,
        time::{Duration, Instant},
    };
    // FILE_SHARE_READ: it opens only where nobody has it open to write.
    const READERS_ONLY: u32 = 1;
    const LONGEST: Duration = Duration::from_secs(600);
    let started = Instant::now();
    loop {
        match fs::OpenOptions::new().read(true).share_mode(READERS_ONLY).open(file) {
            Ok(_) => return Ok(()),
            Err(error) if error.kind() == io::ErrorKind::NotFound || started.elapsed() > LONGEST => {
                return Err(format!("{} cannot be read: {error}", file.display()));
            }
            Err(_) => std::thread::sleep(Duration::from_millis(300)),
        }
    }
}

#[cfg(not(windows))]
pub(crate) fn settled(_: &Path) -> Result<(), String> {
    Ok(())
}

/// Brings in what is in `from`: the themes of a `.zip`, or a `theme.json`,
/// which comes with the image it names beside it. Returns their IDs; a
/// theme of the zip that is here already, file for file, is that one.
pub(crate) fn import(root: &Path, from: &Path) -> Result<Vec<String>, String> {
    // Two at once would unpack into the same folder.
    static ONE: Mutex<()> = Mutex::new(());
    let _one = ONE.lock().unwrap_or_else(PoisonError::into_inner);
    let extension = from.extension().map(|extension| extension.to_string_lossy().to_ascii_lowercase());
    let stem = from.file_stem().map(|stem| stem.to_string_lossy().into_owned()).unwrap_or_default();
    let size = fs::metadata(from).map_err(|error| format!("{} cannot be read: {error}", from.display()))?.len();
    if size > MAX_IMPORT {
        return Err(format!("{} is larger than a theme ({} MB)", from.display(), size >> 20));
    }
    let ids = match extension.as_deref() {
        Some("zip") => unzip(root, from, &stem)?,
        Some("json") => {
            let source = fs::read_to_string(from).map_err(|error| format!("{} cannot be read: {error}", from.display()))?;
            let manifest: Value = serde_json::from_str(crate::plugins::without_bom(&source))
                .map_err(|error| format!("{} is not a theme: {error}", from.display()))?;
            let name = manifest.get("name").and_then(Value::as_str).map(str::trim).filter(|name| !name.is_empty());
            let name = name.ok_or_else(|| format!("{} is not a theme: it has no name", from.display()))?;
            let id = free_id(root, &slug(name));
            let folder = root.join(&id);
            fs::create_dir_all(&folder).map_err(|error| format!("The theme's folder could not be made: {error}"))?;
            let copied = fs::copy(from, folder.join(MANIFEST)).map_err(|error| format!("{} could not be copied: {error}", from.display()));
            // The image it names, from beside it.
            let image = manifest.pointer("/background/image").and_then(Value::as_str).map(Path::new);
            let image = image.filter(|image| image.file_name() == Some(image.as_os_str()));
            let beside = image.and_then(|image| Some((from.parent()?.join(image), folder.join(image))));
            let copied = copied.and_then(|_| match beside.filter(|(image, _)| image.is_file()) {
                Some((image, to)) => fs::copy(&image, to).map(|_| ()).map_err(|error| format!("{} could not be copied: {error}", image.display())),
                None => Ok(()),
            });
            if let Err(error) = copied {
                let _ = fs::remove_dir_all(&folder);
                return Err(error);
            }
            vec![id]
        }
        _ => return Err("Choose a theme's .zip or its theme.json.".into()),
    };
    for id in &ids {
        forget_removed(root, id);
    }
    Ok(ids)
}

/// The theme in `root` that has the files of `folder`, each as it is there.
fn installed(root: &Path, folder: &Path) -> Option<String> {
    let wanted = files(folder).ok()?;
    let same = |theme: &Path| {
        let own = files(theme).unwrap_or_default();
        let size = |path: &Path| fs::metadata(path).ok().map(|meta| meta.len());
        own.len() == wanted.len()
            && own.iter().zip(&wanted).all(|(own, file)| {
                own.file_name() == file.file_name() && size(own) == size(file) && fs::read(own).ok() == fs::read(file).ok()
            })
    };
    let themes = fs::read_dir(root).ok()?.filter_map(Result::ok);
    let mut themes: Vec<String> = themes.map(|entry| entry.file_name().to_string_lossy().into_owned()).filter(|name| !name.starts_with('.')).collect();
    themes.sort();
    themes.into_iter().find(|theme| same(&root.join(theme)))
}

/// Unpacks each theme in a `.zip` into a folder of its own, with Windows'
/// own `tar`, which reads zips and leaves out whatever would land outside
/// the folder it unpacks into.
fn unzip(root: &Path, zip: &Path, stem: &str) -> Result<Vec<String>, String> {
    let unpacked = root.join(format!(".import-{}", std::process::id()));
    let _ = fs::remove_dir_all(&unpacked);
    fs::create_dir_all(&unpacked).map_err(|error| format!("The theme could not be unpacked: {error}"))?;
    let result = (|| {
        let mut tar = tar()?;
        tar.arg("-xf").arg(zip).arg("-C").arg(&unpacked);
        let output = tar.output().map_err(|error| format!("The theme could not be unpacked: {error}"))?;
        if !output.status.success() {
            return Err(format!("{} is not a zip that can be unpacked", zip.display()));
        }
        // The theme is the zip itself, or each folder in it is one.
        let mut folders = vec![unpacked.clone()];
        if !unpacked.join(MANIFEST).is_file() {
            folders = fs::read_dir(&unpacked).into_iter().flatten().filter_map(Result::ok).map(|entry| entry.path()).collect();
            folders.retain(|path| path.join(MANIFEST).is_file());
            folders.sort();
        }
        if folders.is_empty() {
            return Err(format!("{} has no theme.json in it", zip.display()));
        }
        let bring = |folder: PathBuf| {
            if let Some(id) = installed(root, &folder) {
                return Ok(id);
            }
            let named = if folder == unpacked { stem.to_owned() } else { folder.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default() };
            let id = free_id(root, &slug(&named));
            copy_theme(&folder, &root.join(&id)).map(|()| id)
        };
        folders.into_iter().map(bring).collect()
    })();
    let _ = fs::remove_dir_all(&unpacked);
    result
}

/// Copies the image `from` into the theme `id`'s folder, for its
/// background. Returns the name it has there.
pub(crate) fn add_image(root: &Path, id: &str, from: &Path) -> Result<String, String> {
    let name = from.file_name().ok_or("Choose an image file.")?.to_string_lossy().into_owned();
    let size = fs::metadata(from).map_err(|error| format!("{} cannot be read: {error}", from.display()))?.len();
    if size > 64 << 20 {
        return Err(format!("{name} is over 64 MB"));
    }
    let to = root.join(id).join(&name);
    if fs::canonicalize(from).ok() != fs::canonicalize(&to).ok() {
        fs::copy(from, &to).map_err(|error| format!("{name} could not be copied: {error}"))?;
    }
    Ok(name)
}

/// The value at `path` in a `theme.json`, a key or two keys with a dot
/// between them (`saturation`, `palette.accent`, `colors.text-default`).
pub(crate) fn value<'a>(manifest: &'a Map<String, Value>, path: &str) -> Option<&'a Value> {
    match path.split_once('.') {
        Some((group, key)) => manifest.get(group)?.as_object()?.get(key),
        None => manifest.get(path),
    }
}

/// Sets the value at `path`, or takes it out for `None`; a group left
/// empty goes with its last key.
pub(crate) fn set(manifest: &mut Map<String, Value>, path: &str, value: Option<Value>) {
    let Some((group, key)) = path.split_once('.') else {
        match value {
            Some(value) => manifest.insert(path.to_owned(), value),
            None => manifest.remove(path),
        };
        return;
    };
    match value {
        Some(value) => {
            let holder = manifest.entry(group.to_owned()).or_insert_with(|| Value::Object(Map::new()));
            if !holder.is_object() {
                *holder = Value::Object(Map::new());
            }
            holder.as_object_mut().expect("just made an object").insert(key.to_owned(), value);
        }
        None => {
            let emptied = manifest.get_mut(group).and_then(Value::as_object_mut).is_some_and(|holder| {
                holder.remove(key);
                holder.is_empty()
            });
            if emptied {
                manifest.remove(group);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder(name: &str) -> PathBuf {
        let folder = std::env::temp_dir().join(format!("protoncord-theme-edit-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&folder);
        fs::create_dir_all(&folder).unwrap();
        folder
    }

    #[test]
    fn a_path_is_given_to_the_shell_without_its_long_form() {
        assert_eq!(plain(Path::new(r"\\?\C:\Users\me\themes\dusk")), Path::new(r"C:\Users\me\themes\dusk"));
        assert_eq!(plain(Path::new(r"\\?\UNC\server\share\themes")), Path::new(r"\\server\share\themes"));
        assert_eq!(plain(Path::new(r"C:\themes\dusk")), Path::new(r"C:\themes\dusk"));
        assert_eq!(plain(Path::new("themes/dusk")), Path::new("themes/dusk"));
    }

    #[test]
    fn a_name_is_a_folder_name_and_one_not_taken() {
        assert_eq!(slug("  Midnight Orchid!  "), "midnight-orchid");
        assert_eq!(slug("Été — 2"), "t-2");
        assert_eq!(slug("../.."), "theme");
        assert_eq!(slug(""), "theme");
        let root = folder("slug");
        assert_eq!(free_id(&root, "aurora"), "aurora");
        fs::create_dir_all(root.join("aurora")).unwrap();
        fs::create_dir_all(root.join("aurora-2")).unwrap();
        assert_eq!(free_id(&root, "aurora"), "aurora-3");
        let names = ["Aurora copy".to_owned(), "aurora COPY 2".to_owned()];
        assert_eq!(free_name(&names, "Aurora copy"), "Aurora copy 3");
        assert_eq!(free_name(&names, "Dusk"), "Dusk");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_theme_json_is_written_in_the_order_it_is_read_in() {
        let manifest = serde_json::json!({
            "colors": { "text-default": "#ffffff" },
            "zebra": 1,
            "background": { "image": "sky.png", "dim": 0.3 },
            "palette": { "background": "#101020", "accent": "#ff8800" },
            "name": "Dusk \"two\"",
            "apple": [1, 2],
        });
        let Value::Object(manifest) = manifest else { unreachable!() };
        let text = text_of(&manifest);
        let places: Vec<usize> = ["\"name\"", "\"palette\"", "\"background\": {", "\"apple\"", "\"zebra\"", "\"colors\""].iter().map(|key| text.find(key).unwrap()).collect();
        assert!(places.windows(2).all(|pair| pair[0] < pair[1]), "{text}");
        assert!(text.starts_with("{\n  \"name\": \"Dusk \\\"two\\\"\",\n") && text.ends_with("\n}\n"), "{text}");
        // What is in a group is indented under it.
        assert!(text.contains("  \"palette\": {\n    \"accent\": \"#ff8800\",\n    \"background\": \"#101020\"\n  }"), "{text}");
        // It reads back as what was written.
        assert_eq!(serde_json::from_str::<Value>(&text).unwrap(), Value::Object(manifest));
        assert_eq!(text_of(&Map::new()), "{\n}\n");
    }

    #[test]
    fn a_value_is_set_and_taken_out_by_its_path() {
        let mut manifest = Map::new();
        set(&mut manifest, "saturation", Some(0.5.into()));
        set(&mut manifest, "palette.accent", Some("#ff8800".into()));
        set(&mut manifest, "colors.text-default", Some("#ffffff".into()));
        assert_eq!(value(&manifest, "saturation"), Some(&Value::from(0.5)));
        assert_eq!(value(&manifest, "palette.accent"), Some(&Value::from("#ff8800")));
        assert_eq!(value(&manifest, "palette.text"), None);
        assert_eq!(value(&manifest, "fonts.text"), None);
        // A group goes with its last key, and a key that is not there is
        // taken out without a word.
        set(&mut manifest, "colors.text-default", None);
        set(&mut manifest, "colors.text-muted", None);
        set(&mut manifest, "saturation", None);
        assert_eq!(Value::Object(manifest.clone()), serde_json::json!({ "palette": { "accent": "#ff8800" } }));
        // Something else where a group belongs is replaced by one.
        manifest.insert("fonts".to_owned(), Value::from(3));
        set(&mut manifest, "fonts.text", Some("Segoe UI".into()));
        assert_eq!(value(&manifest, "fonts.text"), Some(&Value::from("Segoe UI")));
        assert_eq!(hex(0x1020_30ff), "#102030");
        assert_eq!(hex(0x1020_3080), "#10203080");
    }

    #[test]
    fn a_theme_is_made_copied_and_brought_in() {
        let root = folder("made");
        let id = create(&root, "My Theme", 0x1014_20ff, 0xff88_0000).unwrap();
        assert_eq!(id, "my-theme");
        let manifest = read(&root, &id).unwrap();
        assert_eq!(value(&manifest, "name"), Some(&Value::from("My Theme")));
        assert_eq!(value(&manifest, "palette.background"), Some(&Value::from("#101420")));
        // A colour seen through is a solid one in a palette.
        assert_eq!(value(&manifest, "palette.accent"), Some(&Value::from("#ff8800")));
        assert_eq!(create(&root, "My Theme", 0, 0).unwrap(), "my-theme-2");

        // A copy has a name and a folder of its own, and the image.
        fs::write(root.join(&id).join("sky.png"), b"image").unwrap();
        let copy = duplicate(&root, &id, &["My Theme".to_owned()]).unwrap();
        assert_eq!(copy, "my-theme-copy");
        assert_eq!(value(&read(&root, &copy).unwrap(), "name"), Some(&Value::from("My Theme copy")));
        assert_eq!(fs::read(root.join(&copy).join("sky.png")).unwrap(), b"image");
        assert!(duplicate(&root, "missing", &[]).is_err());

        // A theme.json from elsewhere comes with the image it names, and
        // nothing else that lies beside it.
        let elsewhere = folder("elsewhere");
        fs::write(elsewhere.join("anything.json"), r#"{ "name": "From Afar", "background": { "image": "far.jpg" } }"#).unwrap();
        fs::write(elsewhere.join("far.jpg"), b"far").unwrap();
        fs::write(elsewhere.join("private.txt"), b"not a theme's").unwrap();
        let brought = import(&root, &elsewhere.join("anything.json")).unwrap();
        assert_eq!(brought, ["from-afar"]);
        let names: Vec<String> = files(&root.join(&brought[0])).unwrap().iter().map(|file| file.file_name().unwrap().to_string_lossy().into_owned()).collect();
        assert_eq!(names, ["far.jpg", "theme.json"]);
        // What is not a theme is not brought in, and leaves no folder.
        fs::write(elsewhere.join("nameless.json"), "{}").unwrap();
        fs::write(elsewhere.join("notes.txt"), "x").unwrap();
        assert!(import(&root, &elsewhere.join("nameless.json")).unwrap_err().contains("no name"));
        assert!(import(&root, &elsewhere.join("notes.txt")).is_err());
        assert!(import(&root, &elsewhere.join("missing.zip")).is_err());
        let mut left: Vec<String> = fs::read_dir(&root).unwrap().map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned()).collect();
        left.sort();
        assert_eq!(left, ["from-afar", "my-theme", "my-theme-2", "my-theme-copy"]);

        // A theme packed is one that can be brought in again, with its
        // image, under a name of its own.
        #[cfg(windows)]
        {
            let zip = elsewhere.join("Packed Theme.zip");
            pack(&root, &id, &zip).unwrap();
            assert!(pack(&root, "missing", &elsewhere.join("missing.zip")).is_err());
            // It is here already, so there is nothing to bring in.
            assert_eq!(import(&root, &zip).unwrap(), [id.clone()]);
            let packed = read(&root, &id).unwrap();
            fs::write(root.join(&id).join("sky.png"), b"other").unwrap();
            let unpacked = import(&root, &zip).unwrap();
            assert_eq!(unpacked, ["my-theme-3"]);
            assert_eq!(read(&root, "my-theme-3").unwrap(), packed);
            assert_eq!(fs::read(root.join("my-theme-3").join("sky.png")).unwrap(), b"image");
            fs::write(root.join(&id).join("sky.png"), b"image").unwrap();
            // A zip with the theme's files at its top is named after itself.
            let flat = elsewhere.join("Flat One.zip");
            let mut pack = tar().unwrap();
            pack.arg("-a").arg("-c").arg("-f").arg(&flat).arg("-C").arg(root.join(&id)).arg(MANIFEST);
            assert!(pack.output().unwrap().status.success());
            assert_eq!(import(&root, &flat).unwrap(), ["flat-one"]);
            // One with several brings in each.
            let several = elsewhere.join("several.zip");
            for name in ["First", "Second"] {
                fs::create_dir_all(elsewhere.join(name)).unwrap();
                fs::write(elsewhere.join(name).join(MANIFEST), format!(r#"{{ "name": "{name}" }}"#)).unwrap();
            }
            let mut pack = tar().unwrap();
            pack.arg("-a").arg("-c").arg("-f").arg(&several).arg("-C").arg(&elsewhere).args(["First", "Second", "notes.txt"]);
            assert!(pack.output().unwrap().status.success());
            assert_eq!(import(&root, &several).unwrap(), ["first", "second"]);
            assert_eq!(import(&root, &several).unwrap(), ["first", "second"]);
            assert!(settled(&several).is_ok() && settled(&elsewhere.join("missing.zip")).is_err());
            // And one with no theme in it brings nothing in.
            let empty = elsewhere.join("empty.zip");
            let mut pack = tar().unwrap();
            pack.arg("-a").arg("-c").arg("-f").arg(&empty).arg("-C").arg(&elsewhere).arg("notes.txt");
            assert!(pack.output().unwrap().status.success());
            assert!(import(&root, &empty).unwrap_err().contains("no theme.json"));
            assert!(!root.join(format!(".import-{}", std::process::id())).exists());
            fs::remove_dir_all(root.join("my-theme-3")).unwrap();
            for brought in ["flat-one", "first", "second"] {
                fs::remove_dir_all(root.join(brought)).unwrap();
            }
        }

        // An image for a theme's background is copied into its folder.
        assert_eq!(add_image(&root, &id, &elsewhere.join("far.jpg")).unwrap(), "far.jpg");
        assert_eq!(fs::read(root.join(&id).join("far.jpg")).unwrap(), b"far");
        assert_eq!(add_image(&root, &id, &root.join(&id).join("far.jpg")).unwrap(), "far.jpg");
        fs::remove_dir_all(root).unwrap();
        fs::remove_dir_all(elsewhere).unwrap();
    }

    #[test]
    fn a_removed_theme_is_noted_until_it_is_made_again() {
        let root = folder("removed");
        assert!(remove(&root, "missing").is_err());
        assert!(remove(&root, "..").is_err());
        assert!(remove(&root, ".removed").is_err());
        // The note itself, without the Recycle Bin.
        fs::write(root.join(REMOVED), "aurora\n\nmy-theme\n").unwrap();
        assert_eq!(removed(&root), ["aurora", "my-theme"]);
        create(&root, "My Theme", 0, 0).unwrap();
        assert_eq!(removed(&root), ["aurora"]);
        forget_removed(&root, "aurora");
        assert_eq!(fs::read_to_string(root.join(REMOVED)).unwrap(), "");
        fs::remove_dir_all(root).unwrap();
    }
}
