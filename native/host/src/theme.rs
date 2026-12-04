//! Themes: folders under `%APPDATA%\ProtonnCord\themes`, each with a
//! `theme.json` that recolours Discord's design tokens.
//!
//! ```json
//! {
//!   "name": "Midnight Orchid",
//!   "description": "Deep purple surfaces",
//!   "version": "1.0.0",
//!   "authors": ["Protonn"],
//!   "colors": { "background-base-lowest": "#0f0b1a", "text-default": "#ece6ff" },
//!   "background": { "image": "sky.gif", "fit": "cover", "dim": 0.3, "surfaces": 0.7 }
//! }
//! ```
//!
//! `background` is optional: an image beside `theme.json` (PNG, JPEG, WebP,
//! BMP or an animated GIF) drawn behind Phoenix's UI, so colours with alpha
//! let it show through. `fit` is `cover`, `contain`, `stretch` or `tile`.
//! `surfaces` (default 0.75) is how opaque Phoenix's sidebars, chat and
//! panels stay over the image; the host lowers them itself, whatever the
//! base theme, so a theme need not list every surface colour.
//!
//! One theme is active at a time; its ID is kept in `themes\.active`.

use crate::{backdrop, palette, plugins};
use serde::Deserialize;
use std::{collections::BTreeMap, ffi::c_void, fs, io, path::Path, sync::Arc};

/// The file, beside the theme folders, naming the active theme.
const ACTIVE_FILE: &str = ".active";
/// Tokens a theme may set; Phoenix has about 750.
const MAX_COLORS: usize = 2048;

#[derive(Clone, Debug)]
pub(crate) struct ThemeEntry {
    pub(crate) id: String,
    pub(crate) name: String,
    pub(crate) description: String,
    /// Token name to packed `0xRRGGBBAA` colour (matching Phoenix's `Colors`).
    pub(crate) colors: Arc<BTreeMap<String, u32>>,
    /// The image drawn behind Phoenix, if the theme has one.
    pub(crate) background: Option<backdrop::Spec>,
    /// Why the theme cannot be applied, if it cannot.
    pub(crate) error: Option<String>,
}

#[derive(Deserialize)]
struct Manifest {
    name: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    colors: BTreeMap<String, String>,
    #[serde(default)]
    background: Option<BackgroundManifest>,
}

#[derive(Deserialize)]
struct BackgroundManifest {
    image: String,
    #[serde(default)]
    fit: Option<String>,
    #[serde(default)]
    opacity: Option<f32>,
    #[serde(default)]
    dim: Option<f32>,
    #[serde(default)]
    surfaces: Option<f32>,
    #[serde(default)]
    panels: Option<String>,
}

/// Image types WIC decodes on every supported Windows.
const IMAGE_TYPES: [&str; 6] = ["png", "jpg", "jpeg", "webp", "bmp", "gif"];

/// The background image inside `folder`, checked: a plain file name or
/// relative path that stays in the theme folder, of a known image type.
fn background(folder: &Path, manifest: &BackgroundManifest) -> Result<backdrop::Spec, String> {
    let relative = Path::new(manifest.image.trim());
    let inside = relative
        .components()
        .all(|part| matches!(part, std::path::Component::Normal(_)));
    if manifest.image.trim().is_empty() || !inside {
        return Err("background image must be a file in the theme folder".into());
    }
    let known = relative
        .extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| IMAGE_TYPES.contains(&extension.to_ascii_lowercase().as_str()));
    if !known {
        return Err("background image must be PNG, JPEG, WebP, BMP or GIF".into());
    }
    let path = folder.join(relative);
    if !path.is_file() {
        return Err(format!("background image {} is missing", relative.display()));
    }
    let fit = match manifest.fit.as_deref() {
        None => backdrop::Fit::Cover,
        Some(fit) => backdrop::Fit::parse(fit).ok_or("background fit must be cover, contain, stretch or tile")?,
    };
    let unit = |value: Option<f32>, default: f32| value.unwrap_or(default).clamp(0.0, 1.0);
    let panels = match manifest.panels.as_deref() {
        None => None,
        Some(colour) => {
            let rgba = parse_color(colour).ok_or_else(|| format!("background panels is not a colour: {colour}"))?;
            Some(backdrop::rgb_to_hsl([24, 16, 8].map(|shift| f32::from((rgba >> shift) as u8) / 255.0)))
        }
    };
    Ok(backdrop::Spec {
        path,
        fit,
        opacity: unit(manifest.opacity, 1.0),
        dim: unit(manifest.dim, 0.0),
        surfaces: unit(manifest.surfaces, 0.75),
        panels,
    })
}

/// `#rgb`, `#rgba`, `#rrggbb` or `#rrggbbaa` as packed `0xRRGGBBAA`.
pub(crate) fn parse_color(text: &str) -> Option<u32> {
    let hex = text.trim().strip_prefix('#')?;
    if !hex.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    let digit = |index: usize| u8::from_str_radix(&hex[index..=index], 16).ok();
    let pair = |index: usize| u8::from_str_radix(&hex[index..index + 2], 16).ok();
    let [r, g, b, a] = match hex.len() {
        3 | 4 => {
            let mut channels = [0xff; 4];
            for (index, channel) in channels.iter_mut().enumerate().take(hex.len()) {
                *channel = digit(index)? * 0x11;
            }
            channels
        }
        6 | 8 => {
            let mut channels = [0xff; 4];
            for (index, channel) in channels.iter_mut().enumerate().take(hex.len() / 2) {
                *channel = pair(index * 2)?;
            }
            channels
        }
        _ => return None,
    };
    Some(u32::from_be_bytes([r, g, b, a]))
}

/// Every theme folder with a readable `theme.json`, by name.
pub(crate) fn load(root: &Path) -> io::Result<Vec<ThemeEntry>> {
    fs::create_dir_all(root)?;
    let mut themes = Vec::new();
    for entry in fs::read_dir(root)?.filter_map(Result::ok) {
        if !entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            continue;
        }
        let id = entry.file_name().to_string_lossy().into_owned();
        if let Some(theme) = read_theme(&entry.path(), id) {
            themes.push(theme);
        }
    }
    themes.sort_by(|left, right| left.name.cmp(&right.name));
    Ok(themes)
}

fn read_theme(folder: &Path, id: String) -> Option<ThemeEntry> {
    let source = fs::read_to_string(folder.join("theme.json")).ok()?;
    let manifest: Manifest = serde_json::from_str(plugins::without_bom(&source)).ok()?;
    let name = manifest.name.trim();
    if name.is_empty() {
        return None;
    }
    let mut colors = BTreeMap::new();
    let mut invalid = Vec::new();
    for (token, value) in manifest.colors.iter().take(MAX_COLORS) {
        match parse_color(value) {
            Some(color) => {
                colors.insert(token.trim().to_owned(), color);
            }
            None if invalid.len() < 3 => invalid.push(token.as_str()),
            None => {}
        }
    }
    let background = manifest
        .background
        .as_ref()
        .map(|spec| background(folder, spec))
        .transpose();
    let error = match &background {
        Err(error) => Some(error.clone()),
        Ok(_) => (!invalid.is_empty())
            .then(|| format!("unreadable colour for {}", invalid.join(", "))),
    };
    Some(ThemeEntry {
        id,
        name: name.to_owned(),
        description: manifest.description.trim().to_owned(),
        colors: Arc::new(colors),
        background: background.ok().flatten(),
        error,
    })
}

/// Reads only the saved folder at startup. Use the catalog's directory type
/// check here too, since a symlink is not an installed theme folder.
pub(crate) fn load_saved(root: &Path, id: &str) -> Option<ThemeEntry> {
    if !is_folder_name(id) {
        return None;
    }
    let folder = root.join(id);
    if !fs::symlink_metadata(&folder).ok()?.is_dir() {
        return None;
    }
    // Windows accepts alternate spellings (including case and trailing dots)
    // when opening a path. Only the actual catalog ID selects a theme.
    #[cfg(windows)]
    if fs::canonicalize(&folder).ok()?.file_name()? != std::ffi::OsStr::new(id) {
        return None;
    }
    read_theme(&folder, id.to_owned())
}

fn is_folder_name(id: &str) -> bool {
    Path::new(id).file_name() == Some(std::ffi::OsStr::new(id))
}

/// The active theme's ID as saved, if any.
pub(crate) fn saved_active(root: &Path) -> io::Result<Option<String>> {
    let source = match fs::read_to_string(root.join(ACTIVE_FILE)) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        result => result?,
    };
    let id = source.trim();
    Ok((!id.is_empty()).then(|| id.to_owned()))
}

/// A saved selection requests the palette only while its installed folder exists.
#[cfg(test)]
pub(crate) fn has_saved_theme(root: &Path) -> bool {
    saved_active(root)
        .ok()
        .flatten()
        .is_some_and(|id| is_folder_name(&id) && root.join(id).join("theme.json").is_file())
}

/// Saves `id` (or none) as the active theme.
pub(crate) fn save_active(root: &Path, id: Option<&str>) -> io::Result<()> {
    let path = root.join(ACTIVE_FILE);
    match id {
        Some(id) => {
            // Written beside the file and renamed, so a reader never sees
            // half an ID.
            let partial = root.join(format!("{ACTIVE_FILE}.{}.partial", std::process::id()));
            fs::write(&partial, id)
                .and_then(|()| fs::rename(&partial, &path))
                .inspect_err(|_| {
                    let _ = fs::remove_file(&partial);
                })
        }
        None => match fs::remove_file(&path) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
            _ => Ok(()),
        },
    }
}

/// Notify windows after publishing colors and releasing the catalog lock.
/// Theme propagation on the UI thread can reenter settings rendering.
pub(crate) fn repaint(cx: Option<*mut c_void>) {
    if !cx.is_some_and(palette::reapply) {
        palette::request_reapply();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_hex_colours() {
        assert_eq!(parse_color("#fff"), Some(0xffff_ffff));
        assert_eq!(parse_color("#ff000080"), Some(0xff00_0080));
        assert_eq!(parse_color(" #0000ff "), Some(0x0000_ffff));
        assert_eq!(parse_color("#1234"), Some(0x1122_3344));
        for bad in ["fff", "#ff", "#ggg", "#12345", "#1234567", "#+12"] {
            assert!(parse_color(bad).is_none(), "{bad}");
        }
    }
}
