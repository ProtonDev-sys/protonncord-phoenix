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
//! `base` names the Phoenix theme the colours it leaves out come from,
//! `saturation` (0 to 1) lowers every colour's saturation, and `panels` is
//! one colour for a gradient client theme's panels. `radius`, `shadows`
//! and `text-size` change corners, shadows and the size of text.
//! docs/themes.md has every key. A folder whose `theme.json` cannot be used is still listed,
//! with why.
//!
//! One theme is active at a time; its ID is kept in `themes\.active`.

use crate::{
    backdrop,
    fonts::Fonts,
    palette, plugins,
    shapes::{self, Radius, Shadows, Shapes},
    text_size,
};
use serde::Deserialize;
use std::{
    collections::BTreeMap,
    ffi::c_void,
    fs, io,
    path::Path,
    sync::{Arc, Mutex, PoisonError},
};

/// The token a theme colours the keyboard focus ring with.
const FOCUS: &str = "border-focus";

/// What Phoenix is given to draw with: the active theme's colours over
/// those of the Phoenix theme it is based on, its saturation and its
/// background.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Look {
    pub(crate) colors: BTreeMap<String, u32>,
    pub(crate) saturation: f32,
    pub(crate) background: Option<backdrop::Spec>,
    /// How the panels of a gradient client theme are painted, where the
    /// theme colours its panels.
    pub(crate) recolour: Option<backdrop::Recolour>,
    /// Installed fonts only.
    pub(crate) fonts: Fonts,
    /// The focus ring's colour, where the theme or a layer sets
    /// `border-focus`: Phoenix draws the ring in a colour of its own.
    pub(crate) focus: Option<u32>,
    /// Corner radii and shadows.
    pub(crate) shapes: Shapes,
    /// How large all text is, 1 as Phoenix draws it.
    pub(crate) text_size: f32,
}

impl Look {
    /// What `theme` asks for, Discord's own look without one, with the
    /// plugins' layers over it, later ones over earlier.
    pub(crate) fn of(theme: Option<&ThemeEntry>, layers: &[Layer]) -> Self {
        // A layer's base replaces the theme's, under the theme's colours.
        let base = layers
            .iter()
            .rev()
            .find_map(|layer| layer.base.as_deref())
            .or_else(|| theme.and_then(|theme| theme.base.as_deref()));
        let mut colors = base.and_then(palette::builtin).cloned().unwrap_or_default();
        if let Some(theme) = theme {
            // What its palette makes, under the colours it names itself.
            if let Some(recipe) = &theme.recipe {
                colors.extend(crate::recipe::of(recipe).iter().map(|(token, &colour)| (token.clone(), colour)));
            }
            colors.extend(theme.colors.iter().map(|(token, &colour)| (token.clone(), colour)));
        }
        let mut saturation = theme.and_then(|theme| theme.saturation).unwrap_or(1.0);
        let mut panels = theme.and_then(|theme| theme.panels);
        let mut fonts = theme.map(|theme| theme.fonts.clone()).unwrap_or_default();
        let mut shapes = theme.map(|theme| theme.shapes).unwrap_or_default();
        let mut text_size = theme.and_then(|theme| theme.text_size);
        for layer in layers {
            colors.extend(layer.colors.iter().map(|(token, &colour)| (token.clone(), colour)));
            saturation = layer.saturation.unwrap_or(saturation);
            panels = layer.panels.or(panels);
            fonts = layer.fonts.clone().over(&fonts);
            shapes = Shapes { radius: layer.shapes.radius.or(shapes.radius), shadows: layer.shapes.shadows.or(shapes.shadows) };
            text_size = layer.text_size.or(text_size);
        }
        Self {
            colors,
            saturation,
            background: theme
                .and_then(|theme| theme.background.clone())
                .filter(|background| backdrop::failure(&background.path).is_none()),
            recolour: None,
            fonts: fonts.installed(),
            focus: layers
                .iter()
                .rev()
                .find_map(|layer| layer.colors.get(FOCUS).copied())
                .or_else(|| theme.and_then(|theme| theme.colour(FOCUS))),
            shapes,
            text_size: text_size.unwrap_or(1.0),
        }
        .with_recolour(panels)
    }

    /// Works out how the panels of a gradient client theme are painted:
    /// in `panels`, in the surface colours this look gives, and at its
    /// saturation. Their colours are not tokens, so nothing else reaches
    /// them.
    pub(crate) fn with_recolour(mut self, panels: Option<u32>) -> Self {
        let surfaces = self.colors.keys().any(|token| palette::is_surface(token));
        let base = |token: &str| self.colors.get(token).map(|&colour| hsl_of(colour));
        let [lowest, lower] = [base("background-base-lowest"), base("background-base-lower")];
        // Each hue and saturation once: a theme that sets every surface
        // has more surfaces than there are slots, many of them alike.
        let mut own = [None; backdrop::OWN_KEPT];
        let mut kept = 0;
        for (_, &colour) in self.colors.iter().filter(|(token, _)| palette::is_surface(token)) {
            let [hue, saturation, _] = hsl_of(colour);
            let known = own[..kept]
                .iter()
                .flatten()
                .any(|[h, s]: &[f32; 2]| (h - hue).abs() <= 0.002 && (s - saturation).abs() <= 0.002);
            if !known && kept < own.len() {
                own[kept] = Some([hue, saturation]);
                kept += 1;
            }
        }
        self.recolour = (surfaces || panels.is_some() || self.saturation < 1.0).then(|| backdrop::Recolour {
            panels: panels.map(hsl_of),
            surfaces,
            saturation: self.saturation,
            bare: [lowest.or(lower), lower.or(lowest)],
            own,
        });
        self
    }

    /// How opaque Phoenix's surfaces stay: lowered only for a background.
    pub(crate) fn surfaces(&self) -> f32 {
        self.background.as_ref().map_or(1.0, |background| background.surfaces)
    }
}

/// What a plugin lays over the active theme through `protoncord.theme`.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Layer {
    pub(crate) base: Option<String>,
    pub(crate) colors: BTreeMap<String, u32>,
    pub(crate) saturation: Option<f32>,
    pub(crate) panels: Option<u32>,
    pub(crate) fonts: Fonts,
    pub(crate) shapes: Shapes,
    pub(crate) text_size: Option<f32>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LayerManifest {
    #[serde(default)]
    base: Option<String>,
    #[serde(default)]
    colors: BTreeMap<String, String>,
    #[serde(default)]
    saturation: Option<f32>,
    #[serde(default)]
    panels: Option<String>,
    #[serde(default)]
    fonts: FontsManifest,
    #[serde(default)]
    radius: Option<serde_json::Value>,
    #[serde(default)]
    shadows: Option<serde_json::Value>,
    #[serde(default, rename = "text-size")]
    text_size: Option<serde_json::Value>,
}

impl Layer {
    /// A layer from its JSON: `base`, `colors`, `saturation`, `panels`,
    /// `fonts`, `radius`, `shadows` and `text-size` as in `theme.json`.
    /// Empty text is an empty layer.
    pub(crate) fn parse(json: &str) -> Result<Self, String> {
        if json.trim().is_empty() {
            return Ok(Self::default());
        }
        let manifest: LayerManifest = serde_json::from_str(json).map_err(|error| error.to_string())?;
        if manifest.colors.len() > MAX_COLORS {
            return Err(format!("more than {MAX_COLORS} colours"));
        }
        let mut colors = BTreeMap::new();
        for (token, value) in &manifest.colors {
            let colour = parse_color(value).ok_or_else(|| format!("{token} is not a colour: {value}"))?;
            colors.insert(token.trim().to_owned(), colour);
        }
        let saturation = manifest.saturation;
        if saturation.is_some_and(|saturation| !(0.0..=1.0).contains(&saturation)) {
            return Err("saturation must be from 0 to 1".into());
        }
        let panels = manifest
            .panels
            .as_deref()
            .map(|colour| parse_color(colour).ok_or_else(|| format!("panels is not a colour: {colour}")))
            .transpose()?;
        let base = manifest.base.as_deref().map(str::trim).map(str::to_ascii_lowercase);
        if let Some(base) = base.as_deref().filter(|base| !BASES.contains(base)) {
            return Err(format!("base must be dark, darker, midnight or light, not {base}"));
        }
        let shapes = read_shapes(manifest.radius.as_ref(), manifest.shadows.as_ref())?;
        let text_size = manifest.text_size.as_ref().map(read_text_size).transpose()?;
        Ok(Self { base, colors, saturation, panels, fonts: manifest.fonts.read()?, shapes, text_size })
    }
}

/// Each plugin's layer, in the order they were first set.
static LAYERS: Mutex<Vec<(u64, Layer)>> = Mutex::new(Vec::new());

/// Sets, or with an empty layer removes, `owner`'s layer. Returns whether
/// the layers changed.
pub(crate) fn set_layer(owner: u64, layer: Layer) -> bool {
    let mut layers = LAYERS.lock().unwrap_or_else(PoisonError::into_inner);
    let at = layers.iter().position(|(known, _)| *known == owner);
    match (at, layer == Layer::default()) {
        (Some(at), true) => {
            layers.remove(at);
            true
        }
        (Some(at), false) if layers[at].1 != layer => {
            layers[at].1 = layer;
            true
        }
        (None, false) => {
            layers.push((owner, layer));
            true
        }
        _ => false,
    }
}

/// The plugins' layers, earliest first.
pub(crate) fn layers() -> Vec<Layer> {
    LAYERS.lock().unwrap_or_else(PoisonError::into_inner).iter().map(|(_, layer)| layer.clone()).collect()
}

/// The file, beside the theme folders, naming the active theme.
pub(crate) const ACTIVE_FILE: &str = ".active";
/// Tokens a theme may set; Phoenix has about 750.
const MAX_COLORS: usize = 2048;
/// The largest `theme.json` read. A theme that sets every colour is under
/// 40 KB.
const MAX_MANIFEST: u64 = 1 << 20;

#[derive(Clone, Debug, Default)]
pub(crate) struct ThemeEntry {
    pub(crate) id: String,
    pub(crate) name: String,
    pub(crate) description: String,
    /// Token name to packed `0xRRGGBBAA` colour (matching Phoenix's `Colors`).
    pub(crate) colors: Arc<BTreeMap<String, u32>>,
    /// The few colours every token it does not name is made from, where
    /// it has a `palette`.
    pub(crate) recipe: Option<crate::recipe::Recipe>,
    /// The image drawn behind Phoenix, if the theme has one.
    pub(crate) background: Option<backdrop::Spec>,
    /// Which of Phoenix's own themes the colours the theme does not set
    /// come from; none keeps the one the account uses.
    pub(crate) base: Option<String>,
    /// How saturated Phoenix's colours are, 0 (grey) to 1, on top of the
    /// account's own Saturation setting.
    pub(crate) saturation: Option<f32>,
    /// One colour for the panels of a gradient client theme.
    pub(crate) panels: Option<u32>,
    /// The fonts it draws Phoenix's text in.
    pub(crate) fonts: Fonts,
    /// Its corner radii and shadows.
    pub(crate) shapes: Shapes,
    /// How large it draws all text, 1 as Phoenix does.
    pub(crate) text_size: Option<f32>,
    /// Those of its fonts Windows does not have, as of when it was read.
    pub(crate) missing_fonts: Vec<String>,
    /// Why the theme cannot be applied, if it cannot.
    pub(crate) error: Option<String>,
}

impl ThemeEntry {
    /// The colour the theme gives `token`: the one it names, or the one
    /// its palette makes.
    pub(crate) fn colour(&self, token: &str) -> Option<u32> {
        self.colors.get(token).copied().or_else(|| crate::recipe::of(self.recipe.as_ref()?).get(token).copied())
    }
}

/// `palette`: the colours a whole theme is made from (see `recipe.rs`).
#[derive(Deserialize)]
struct PaletteManifest {
    #[serde(default)]
    background: Option<String>,
    #[serde(default)]
    accent: Option<String>,
    #[serde(default)]
    text: Option<String>,
}

impl PaletteManifest {
    fn read(&self) -> Result<crate::recipe::Recipe, String> {
        // A palette's colours are solid: what is seen through one is not
        // a ground to work the others out from.
        let colour = |name: &str, value: &Option<String>| {
            let read = |text: &str| parse_color(text).map(|colour| colour | 0xff).ok_or_else(|| format!("palette.{name} is not a colour: {text}"));
            value.as_deref().map(read).transpose()
        };
        let needs = || "palette needs a background and an accent".to_owned();
        Ok(crate::recipe::Recipe {
            background: colour("background", &self.background)?.ok_or_else(needs)?,
            accent: colour("accent", &self.accent)?.ok_or_else(needs)?,
            text: colour("text", &self.text)?,
        })
    }
}

#[derive(Deserialize)]
struct Manifest {
    #[serde(default)]
    name: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    palette: Option<PaletteManifest>,
    #[serde(default)]
    colors: BTreeMap<String, serde_json::Value>,
    #[serde(default)]
    background: Option<BackgroundManifest>,
    #[serde(default)]
    base: Option<String>,
    #[serde(default)]
    saturation: Option<f32>,
    #[serde(default)]
    panels: Option<String>,
    #[serde(default)]
    fonts: FontsManifest,
    #[serde(default)]
    radius: Option<serde_json::Value>,
    #[serde(default)]
    shadows: Option<serde_json::Value>,
    #[serde(default, rename = "text-size")]
    text_size: Option<serde_json::Value>,
}

#[derive(Default, Deserialize)]
pub(crate) struct FontsManifest {
    #[serde(default)]
    pub(crate) text: Option<String>,
    #[serde(default)]
    pub(crate) code: Option<String>,
    #[serde(default)]
    pub(crate) headings: Option<String>,
}

impl FontsManifest {
    /// The families named, checked.
    pub(crate) fn read(&self) -> Result<Fonts, String> {
        let slot = |name: &Option<String>| name.as_deref().map_or(Ok(None), crate::fonts::family);
        Ok(Fonts { text: slot(&self.text)?, code: slot(&self.code)?, headings: slot(&self.headings)? })
    }
}

#[derive(Deserialize)]
struct BackgroundManifest {
    #[serde(default)]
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
fn background(folder: &Path, manifest: &BackgroundManifest, panels: Option<u32>) -> Result<backdrop::Spec, String> {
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
    let unit = |what: &str, value: Option<f32>, default: f32| match value {
        Some(value) if !(0.0..=1.0).contains(&value) => Err(format!("background {what} must be from 0 to 1")),
        value => Ok(value.unwrap_or(default)),
    };
    // `panels` inside `background` is how themes said it first.
    let panels = match manifest.panels.as_deref() {
        None => panels,
        Some(colour) => Some(parse_color(colour).ok_or_else(|| format!("background panels is not a colour: {colour}"))?),
    };
    Ok(backdrop::Spec {
        path,
        fit,
        opacity: unit("opacity", manifest.opacity, 1.0)?,
        dim: unit("dim", manifest.dim, 0.0)?,
        surfaces: unit("surfaces", manifest.surfaces, 0.75)?,
        panels: panels.map(hsl_of),
    })
}

/// An `0xRRGGBBAA` colour's hue, saturation and lightness, each 0 to 1.
pub(crate) fn hsl_of(rgba: u32) -> [f32; 3] {
    backdrop::rgb_to_hsl([24, 16, 8].map(|shift| f32::from((rgba >> shift) as u8) / 255.0))
}

/// A colour as packed `0xRRGGBBAA`: `#rgb`, `#rgba`, `#rrggbb`,
/// `#rrggbbaa`, CSS's `rgb()`, `rgba()`, `hsl()` and `hsla()` (with commas
/// or spaces, the alpha after a comma or a slash), or `transparent`.
pub(crate) fn parse_color(text: &str) -> Option<u32> {
    let text = text.trim();
    if text.eq_ignore_ascii_case("transparent") {
        return Some(0);
    }
    if let Some(open) = text.find('(') {
        return parse_function(&text[..open], text[open + 1..].strip_suffix(')')?);
    }
    parse_hex(text)
}

/// `rgb(…)`, `rgba(…)`, `hsl(…)` or `hsla(…)`, given the name and what is
/// between the brackets.
fn parse_function(name: &str, arguments: &str) -> Option<u32> {
    let name = name.trim().to_ascii_lowercase();
    let parts: Vec<&str> = arguments
        .split([',', ' ', '/'])
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .collect();
    if !(3..=4).contains(&parts.len()) {
        return None;
    }
    // A number, or a percentage of `whole`.
    let number = |text: &str, whole: f32| -> Option<f32> {
        let value = match text.strip_suffix('%') {
            Some(percent) => percent.parse::<f32>().ok()? / 100.0 * whole,
            None => text.parse::<f32>().ok()?,
        };
        value.is_finite().then_some(value)
    };
    let alpha = match parts.get(3) {
        Some(alpha) => number(alpha, 1.0)?.clamp(0.0, 1.0),
        None => 1.0,
    };
    let [red, green, blue] = match name.as_str() {
        "rgb" | "rgba" => {
            let mut channels = [0.0; 3];
            for (channel, part) in channels.iter_mut().zip(&parts) {
                *channel = (number(part, 255.0)? / 255.0).clamp(0.0, 1.0);
            }
            channels
        }
        "hsl" | "hsla" => {
            let hue = number(parts[0].trim_end_matches("deg"), 1.0)? / 360.0;
            let saturation = number(parts[1], 1.0)?.clamp(0.0, 1.0);
            let lightness = number(parts[2], 1.0)?.clamp(0.0, 1.0);
            if !parts[1].ends_with('%') || !parts[2].ends_with('%') {
                return None;
            }
            backdrop::hsl_to_rgb([hue.rem_euclid(1.0), saturation, lightness])
        }
        _ => return None,
    };
    let byte = |value: f32| (value.clamp(0.0, 1.0) * 255.0).round() as u8;
    Some(u32::from_be_bytes([byte(red), byte(green), byte(blue), byte(alpha)]))
}

/// `#rgb`, `#rgba`, `#rrggbb` or `#rrggbbaa`.
fn parse_hex(text: &str) -> Option<u32> {
    let hex = text.strip_prefix('#')?;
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

/// Whether the catalogue considers this name at the themes root.
pub(crate) fn visible_root_entry(name: &str) -> bool {
    !name.starts_with('.')
}

/// Every theme in the themes folder, by name: each folder with a
/// `theme.json`, whether it can be used or not, and what was dropped in
/// that is not a theme but looks meant as one, with why.
pub(crate) fn load(root: &Path) -> io::Result<Vec<ThemeEntry>> {
    fs::create_dir_all(root)?;
    let mut themes = Vec::new();
    for entry in fs::read_dir(root)?.filter_map(Result::ok) {
        let id = entry.file_name().to_string_lossy().into_owned();
        if !visible_root_entry(&id) {
            continue;
        }
        let theme = if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            read_theme(&entry.path(), id)
        } else {
            not_a_theme(&id)
        };
        themes.extend(theme);
    }
    themes.sort_by(|left, right| {
        left.name.to_lowercase().cmp(&right.name.to_lowercase()).then_with(|| left.id.cmp(&right.id))
    });
    Ok(themes)
}

/// A file in the themes folder that someone meant as a theme: a
/// stylesheet for Discord's web app, or a theme still in its zip.
fn not_a_theme(file: &str) -> Option<ThemeEntry> {
    let lower = file.to_ascii_lowercase();
    let error = if lower.ends_with(".css") {
        "a CSS theme is for Discord's web app. Phoenix themes are a folder with a theme.json"
    } else if lower.ends_with(".zip") {
        "there is no theme in it that can be unpacked"
    } else if lower == "theme.json" {
        "theme.json goes in a folder of its own, inside the themes folder"
    } else {
        return None;
    };
    Some(ThemeEntry {
        id: file.to_owned(),
        name: file.to_owned(),
        error: Some(error.to_owned()),
        ..ThemeEntry::default()
    })
}

/// The theme in `folder`, or why it cannot be used. A folder with no
/// `theme.json` is not a theme, unless it holds a stylesheet.
fn read_theme(folder: &Path, id: String) -> Option<ThemeEntry> {
    let broken = |error: String| ThemeEntry {
        name: id.clone(),
        id: id.clone(),
        error: Some(error),
        ..ThemeEntry::default()
    };
    let path = folder.join("theme.json");
    let size = match fs::metadata(&path) {
        Ok(meta) => meta.len(),
        Err(_) => {
            let css = fs::read_dir(folder).into_iter().flatten().filter_map(Result::ok).any(|file| {
                file.file_name().to_string_lossy().to_ascii_lowercase().ends_with(".css")
            });
            return css.then(|| {
                broken("this is a CSS theme, for Discord's web app. Phoenix themes have a theme.json".into())
            });
        }
    };
    if size > MAX_MANIFEST {
        return Some(broken("theme.json is over 1 MB".into()));
    }
    let bytes = match fs::read(&path) {
        Ok(bytes) => bytes,
        Err(error) => return Some(broken(format!("theme.json cannot be read: {error}"))),
    };
    let Ok(source) = String::from_utf8(bytes) else {
        return Some(broken("theme.json is not saved as UTF-8 text".into()));
    };
    Some(parse_theme(folder, id, &source))
}

/// The theme whose `theme.json` reads `source`, in `folder`, or why it
/// cannot be used: what the file on disk gives, and what the theme editor
/// shows before it saves.
pub(crate) fn parse_theme(folder: &Path, id: String, source: &str) -> ThemeEntry {
    let broken = |error: String| ThemeEntry {
        name: id.clone(),
        id: id.clone(),
        error: Some(error),
        ..ThemeEntry::default()
    };
    let manifest: Manifest = match serde_json::from_str(plugins::without_bom(source)) {
        Ok(manifest) => manifest,
        Err(error) => return broken(format!("theme.json {}", json_error(&error))),
    };
    let name = manifest.name.trim();
    if name.is_empty() {
        return broken("theme.json has no name".into());
    }
    let recipe = manifest.palette.as_ref().map(PaletteManifest::read).transpose();
    let mut colors = BTreeMap::new();
    let mut invalid = Vec::new();
    for (token, value) in manifest.colors.iter().take(MAX_COLORS) {
        match value.as_str().and_then(parse_color) {
            Some(color) => {
                colors.insert(token.trim().to_owned(), color);
            }
            None => invalid.push(token.as_str()),
        }
    }
    let panels = manifest
        .panels
        .as_deref()
        .map(|colour| parse_color(colour).ok_or_else(|| format!("panels is not a colour: {colour}")))
        .transpose();
    let background = manifest
        .background
        .as_ref()
        .map(|spec| background(folder, spec, panels.clone().ok().flatten()))
        .transpose();
    let base = manifest.base.as_deref().map(str::trim).map(str::to_ascii_lowercase);
    let fonts = manifest.fonts.read();
    let shapes = read_shapes(manifest.radius.as_ref(), manifest.shadows.as_ref());
    let text_size = manifest.text_size.as_ref().map(read_text_size).transpose();
    let errors = [
        recipe.as_ref().err().cloned(),
        fonts.as_ref().err().map(|error| format!("fonts: {error}")),
        background.as_ref().err().cloned(),
        panels.as_ref().err().cloned(),
        base.as_ref()
            .filter(|base| !BASES.contains(&base.as_str()))
            .map(|base| format!("base must be dark, darker, midnight or light, not {base}")),
        manifest
            .saturation
            .filter(|saturation| !(0.0..=1.0).contains(saturation))
            .map(|_| "saturation must be from 0 to 1".to_owned()),
        shapes.as_ref().err().cloned(),
        text_size.as_ref().err().cloned(),
        (!invalid.is_empty()).then(|| unreadable(&invalid)),
    ];
    ThemeEntry {
        id,
        name: name.to_owned(),
        description: manifest.description.trim().to_owned(),
        colors: Arc::new(colors),
        recipe: recipe.ok().flatten(),
        background: background.ok().flatten(),
        base,
        saturation: manifest.saturation,
        panels: panels.ok().flatten(),
        missing_fonts: fonts.as_ref().map(|fonts| fonts.missing().into_iter().map(str::to_owned).collect()).unwrap_or_default(),
        fonts: fonts.unwrap_or_default(),
        shapes: shapes.unwrap_or_default(),
        text_size: text_size.ok().flatten(),
        error: errors.into_iter().flatten().next(),
    }
}

/// What `radius` says: a number scales every rounded corner, from 0
/// (square) to 3; pixels, such as `"4px"`, are the most any corner is
/// rounded, from 0 to 64.
pub(crate) fn read_radius(value: &serde_json::Value) -> Result<Radius, String> {
    let wrong = || {
        format!(
            "radius must be a scale from 0 to {}, such as 0.5, or pixels from 0px to {}px, such as \"4px\"",
            shapes::MAX_SCALE,
            shapes::MAX_CAP
        )
    };
    match value {
        serde_json::Value::Number(number) => {
            let scale = number.as_f64().ok_or_else(wrong)? as f32;
            (0.0..=shapes::MAX_SCALE).contains(&scale).then_some(Radius::Scale(scale)).ok_or_else(wrong)
        }
        serde_json::Value::String(text) => {
            let pixels: f32 = text.trim().strip_suffix("px").ok_or_else(wrong)?.trim().parse().map_err(|_| wrong())?;
            (0.0..=shapes::MAX_CAP).contains(&pixels).then_some(Radius::Cap(pixels)).ok_or_else(wrong)
        }
        _ => Err(wrong()),
    }
}

/// What `shadows` says: `false` or `"none"` turns them off, a colour paints
/// them in it, its alpha times their own, and `true` leaves them be.
pub(crate) fn read_shadows(value: &serde_json::Value) -> Result<Option<Shadows>, String> {
    let wrong = || "shadows must be false, \"none\" or a colour".to_owned();
    match value {
        serde_json::Value::Bool(false) => Ok(Some(Shadows::Off)),
        serde_json::Value::Bool(true) => Ok(None),
        serde_json::Value::String(text) if text.trim().eq_ignore_ascii_case("none") => Ok(Some(Shadows::Off)),
        serde_json::Value::String(text) => {
            let colour = parse_color(text).ok_or_else(|| format!("shadows is not a colour: {text}"))?;
            Ok(Some(Shadows::Colour { hsl: hsl_of(colour), alpha: f32::from((colour & 0xff) as u8) / 255.0 }))
        }
        _ => Err(wrong()),
    }
}

fn read_shapes(radius: Option<&serde_json::Value>, shadows: Option<&serde_json::Value>) -> Result<Shapes, String> {
    Ok(Shapes {
        radius: radius.map(read_radius).transpose()?,
        shadows: shadows.map(read_shadows).transpose()?.flatten(),
    })
}

/// What `text-size` says: a scale for all text, from 0.5 to 2.
pub(crate) fn read_text_size(value: &serde_json::Value) -> Result<f32, String> {
    let wrong = || format!("text-size must be from {} to {}", text_size::RANGE.start(), text_size::RANGE.end());
    let scale = value.as_f64().ok_or_else(wrong)? as f32;
    text_size::RANGE.contains(&scale).then_some(scale).ok_or_else(wrong)
}

/// Phoenix's own themes, which a theme can name as its `base`.
pub(crate) const BASES: [&str; 4] = ["dark", "darker", "midnight", "light"];

/// Where a `theme.json` stopped parsing, and why, in plain words.
fn json_error(error: &serde_json::Error) -> String {
    use serde_json::error::Category;
    let at = format!("line {}, column {}", error.line(), error.column());
    match error.classify() {
        Category::Eof => format!("ends too early, at {at}: a bracket or quote is not closed"),
        Category::Syntax => format!("is not valid JSON at {at}: {}", without_position(error)),
        Category::Data => format!("has a wrong value at {at}: {}", without_position(error)),
        Category::Io => format!("cannot be read: {error}"),
    }
}

/// serde_json's message without the position it ends with.
fn without_position(error: &serde_json::Error) -> String {
    let text = error.to_string();
    match text.rfind(" at line ") {
        Some(at) => text[..at].to_owned(),
        None => text,
    }
}

/// The colours that could not be read, by token, a few of them.
fn unreadable(tokens: &[&str]) -> String {
    let shown: Vec<&str> = tokens.iter().take(3).copied().collect();
    let more = tokens.len() - shown.len();
    let list = shown.join(", ");
    match (tokens.len(), more) {
        (1, _) => format!("{list} is not a colour"),
        (_, 0) => format!("{list} are not colours"),
        _ => format!("{list} and {more} more are not colours"),
    }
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

    /// The themes in the repository's `themes` folder each load, set every
    /// surface, and keep their text readable on all of them: 4.5 to 1 for
    /// body and muted text, as WCAG AA asks.
    #[test]
    fn the_themes_that_come_with_it_are_whole_and_readable() {
        fn luminance(rgba: u32) -> f32 {
            let channel = |shift: u32| {
                let value = ((rgba >> shift) & 0xff) as f32 / 255.0;
                if value <= 0.04045 { value / 12.92 } else { ((value + 0.055) / 1.055).powf(2.4) }
            };
            0.2126 * channel(24) + 0.7152 * channel(16) + 0.0722 * channel(8)
        }
        let contrast = |a: u32, b: u32| {
            let (a, b) = (luminance(a), luminance(b));
            (a.max(b) + 0.05) / (a.min(b) + 0.05)
        };
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("..").join("themes");
        let themes = load(&root).unwrap();
        for id in ["aurora", "christmas-cat", "midnight-orchid"] {
            let theme = themes.iter().find(|theme| theme.id == id).unwrap_or_else(|| panic!("no {id}"));
            assert_eq!(theme.error, None, "{id}");
            assert_eq!(theme.base.as_deref(), Some("dark"), "{id}");
            assert!(theme.colors.len() >= 700, "{id} sets {} colours", theme.colors.len());
            let colour = |token: &str| *theme.colors.get(token).unwrap_or_else(|| panic!("{id} has no {token}"));
            let surfaces = [
                "background-base-lowest",
                "background-base-lower",
                "background-base-low",
                "background-surface-high",
                "background-surface-higher",
                "background-surface-highest",
            ]
            .map(colour);
            for (lower, higher) in surfaces.iter().zip(&surfaces[1..]) {
                assert!(luminance(*higher) > luminance(*lower), "{id}: its surfaces do not rise");
            }
            for text in ["text-default", "text-strong", "text-subtle", "text-muted", "text-link", "channels-default"] {
                for surface in surfaces {
                    let ratio = contrast(colour(text), surface);
                    assert!(ratio >= 4.5, "{id}: {text} is {ratio:.2} to 1 on {surface:08x}");
                }
            }
            // A primary button's label on the button, and the interface's
            // own light text on the fills painted under it.
            assert!(contrast(colour("control-primary-text-default"), colour("control-primary-background-default")) >= 4.5, "{id}");
            assert!(contrast(colour("white"), colour("background-brand")) >= 4.5, "{id}");
        }
    }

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

    #[test]
    fn parses_css_colours() {
        assert_eq!(parse_color("rgb(255, 0, 128)"), Some(0xff00_80ff));
        assert_eq!(parse_color("rgba(255,0,128,0.5)"), Some(0xff00_8080));
        assert_eq!(parse_color("rgb(100% 0% 0% / 50%)"), Some(0xff00_0080));
        assert_eq!(parse_color("hsl(120, 100%, 50%)"), Some(0x00ff_00ff));
        assert_eq!(parse_color("HSLA(240deg 100% 50% / 1)"), Some(0x0000_ffff));
        assert_eq!(parse_color("transparent"), Some(0));
        for bad in ["rgb(1, 2)", "rgb(a, b, c)", "hsl(120, 1, 0.5)", "cmyk(1, 2, 3, 4)", "rgb(1, 2, 3", "white"] {
            assert!(parse_color(bad).is_none(), "{bad}");
        }
    }

    /// A themes folder of its own under the temp folder, with `themes` in it.
    fn folder(name: &str, themes: &[(&str, &str, &[u8])]) -> std::path::PathBuf {
        let root = std::env::temp_dir().join(format!("protoncord-theme-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        for (folder, file, bytes) in themes {
            let path = if folder.is_empty() { root.clone() } else { root.join(folder) };
            fs::create_dir_all(&path).unwrap();
            fs::write(path.join(file), bytes).unwrap();
        }
        fs::create_dir_all(&root).unwrap();
        root
    }

    #[test]
    fn lists_broken_themes_with_why() {
        let root = folder(
            "broken",
            &[
                ("good", "theme.json", br##"{ "name": "Good", "colors": { "text-default": "rgb(1, 2, 3)" } }"##),
                ("unclosed", "theme.json", br#"{ "name": "Unclosed", "#),
                ("syntax", "theme.json", b"{ name: 1 }"),
                ("nameless", "theme.json", br#"{ "description": "no name" }"#),
                ("typed", "theme.json", br#"{ "name": "Typed", "colors": [] }"#),
                ("colours", "theme.json", br##"{ "name": "Colours", "colors": { "a": "white", "b": 3, "c": "#fff" } }"##),
                ("based", "theme.json", br#"{ "name": "Based", "base": "sepia" }"#),
                ("grey", "theme.json", br#"{ "name": "Grey", "saturation": 1.5 }"#),
                ("dim", "theme.json", br#"{ "name": "Dim", "background": { "image": "x.png", "dim": 2 } }"#),
                ("dim", "x.png", b"png"),
                ("utf16", "theme.json", b"\xff\xfe{\0}\0"),
                ("web", "style.theme.css", b"body {}"),
                ("empty", "readme.txt", b"not a theme"),
                ("", "loose.theme.css", b"body {}"),
                ("", "zipped.zip", b"PK"),
                ("", "notes.txt", b"text"),
            ],
        );
        let themes = load(&root).unwrap();
        let error = |id: &str| {
            let theme = themes.iter().find(|theme| theme.id == id).unwrap_or_else(|| panic!("{id} is not listed"));
            theme.error.clone().unwrap_or_default()
        };
        assert_eq!(error("good"), "");
        assert!(error("unclosed").starts_with("theme.json ends too early, at line 1"), "{}", error("unclosed"));
        assert!(error("syntax").starts_with("theme.json is not valid JSON at line 1, column 3"), "{}", error("syntax"));
        assert_eq!(error("nameless"), "theme.json has no name");
        assert!(error("typed").starts_with("theme.json has a wrong value"), "{}", error("typed"));
        assert_eq!(error("colours"), "a, b are not colours");
        assert!(error("based").starts_with("base must be"), "{}", error("based"));
        assert_eq!(error("grey"), "saturation must be from 0 to 1");
        assert_eq!(error("dim"), "background dim must be from 0 to 1");
        assert_eq!(error("utf16"), "theme.json is not saved as UTF-8 text");
        assert!(error("web").contains("CSS theme"));
        assert!(error("loose.theme.css").contains("CSS theme"));
        assert!(error("zipped.zip").contains("no theme in it"));
        // A broken theme is shown under its folder's name.
        assert_eq!(themes.iter().find(|theme| theme.id == "unclosed").unwrap().name, "unclosed");
        for absent in ["empty", "notes.txt"] {
            assert!(themes.iter().all(|theme| theme.id != absent), "{absent}");
        }
        assert_eq!(themes.iter().find(|theme| theme.id == "colours").unwrap().colors["c"], 0xffff_ffff);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn a_look_recolours_gradient_panels_only_when_the_theme_colours_them() {
        let theme = |colors: &[(&str, u32)], saturation: Option<f32>, panels: Option<u32>| ThemeEntry {
            id: "t".into(),
            name: "T".into(),
            colors: Arc::new(colors.iter().map(|&(token, colour)| (token.to_owned(), colour)).collect()),
            saturation,
            panels,
            ..ThemeEntry::default()
        };
        assert_eq!(Look::of(None, &[]).recolour, None);
        assert_eq!(Look::of(None, &[]).saturation, 1.0);
        assert_eq!(Look::of(Some(&theme(&[("text-default", 0xffff_ffff)], None, None)), &[]).recolour, None);
        let surfaces = Look::of(Some(&theme(&[("background-base-low", 0x0055_00ff)], None, None)), &[]);
        let mut own = [None; backdrop::OWN_KEPT];
        own[0] = Some([1.0 / 3.0, 1.0]);
        let recolour = surfaces.recolour.unwrap();
        assert_eq!((recolour.panels, recolour.surfaces, recolour.saturation, recolour.bare), (None, true, 1.0, [None, None]));
        assert!(recolour.own.iter().zip(own).all(|(got, want)| match (got, want) {
            (Some(got), Some(want)) => got.iter().zip(want).all(|(a, b)| (a - b).abs() < 1e-4),
            (got, want) => got.is_none() && want.is_none(),
        }));
        let grey = Look::of(Some(&theme(&[], Some(0.0), None)), &[]);
        assert_eq!(
            grey.recolour,
            Some(backdrop::Recolour { panels: None, surfaces: false, saturation: 0.0, bare: [None, None], own: [None; backdrop::OWN_KEPT] })
        );
        // The panels Phoenix paints in the client theme's fills alone take
        // the theme's base colours, each standing in for the other.
        let lower = Look::of(Some(&theme(&[("background-base-lower", 0x0044_00ff)], None, None)), &[]).recolour.unwrap();
        assert_eq!(lower.bare, [Some(hsl_of(0x0044_00ff)); 2]);
        let panels = Look::of(Some(&theme(&[], None, Some(0xff00_00ff))), &[]).recolour.unwrap();
        assert_eq!(panels.panels, Some([0.0, 1.0, 0.5]));
        assert_eq!(surfaces.surfaces(), 1.0);
        // Surfaces of one hue and saturation take one slot between them,
        // so a theme that sets every surface still names each of its own.
        let alike: Vec<(String, u32)> = (0..20)
            .map(|index| (format!("background-surface-{index:02}"), 0x0055_00ff))
            .chain([("chat-background".to_owned(), 0x5500_00ff)])
            .collect();
        let alike: Vec<(&str, u32)> = alike.iter().map(|(token, colour)| (token.as_str(), *colour)).collect();
        let own = Look::of(Some(&theme(&alike, None, None)), &[]).recolour.unwrap().own;
        assert_eq!(own.iter().flatten().count(), 2);
        assert!(own.iter().flatten().any(|[hue, _]| hue.abs() < 1e-4));
    }

    #[test]
    fn plugin_layers_go_over_the_theme_in_order() {
        let theme = ThemeEntry {
            colors: Arc::new([("text-default".to_owned(), 0x1111_11ff), ("text-muted".to_owned(), 0x2222_22ff)].into()),
            saturation: Some(0.5),
            fonts: Fonts { text: Some("Theme Sans".into()), code: Some("Theme Mono".into()), headings: None },
            ..ThemeEntry::default()
        };
        let first = Layer::parse(r##"{"colors": {"text-default": "#333333"}, "saturation": 0.2, "fonts": {"text": "First"}}"##).unwrap();
        let second = Layer::parse(r##"{"colors": {"text-default": "#444444", "text-link": "#555555"}}"##).unwrap();
        let look = Look::of(Some(&theme), &[first, second]);
        assert_eq!(look.colors["text-default"], 0x4444_44ff);
        assert_eq!(look.colors["text-muted"], 0x2222_22ff);
        assert_eq!(look.colors["text-link"], 0x5555_55ff);
        assert_eq!(look.saturation, 0.2);
        // Layers count without a theme too.
        let alone = Look::of(None, &[Layer::parse(r##"{"panels": "#ff0000"}"##).unwrap()]);
        assert!(alone.recolour.is_some_and(|recolour| recolour.panels.is_some()));
    }

    #[test]
    fn the_focus_ring_follows_border_focus_only_where_it_is_set() {
        // A base's own border-focus is not the ring's colour in Phoenix.
        let based = ThemeEntry { base: Some("light".into()), ..ThemeEntry::default() };
        assert_eq!(Look::of(Some(&based), &[]).focus, None);
        let theme = ThemeEntry {
            colors: Arc::new([(FOCUS.to_owned(), 0x4fe3_c1ff)].into()),
            ..ThemeEntry::default()
        };
        assert_eq!(Look::of(Some(&theme), &[]).focus, Some(0x4fe3_c1ff));
        let layer = Layer::parse(r##"{"colors": {"border-focus": "#ff0000"}}"##).unwrap();
        assert_eq!(Look::of(Some(&theme), &[layer]).focus, Some(0xff00_00ff));
    }

    #[test]
    fn reads_radius_shadows_and_text_size() {
        let json = |text: &str| serde_json::from_str::<serde_json::Value>(text).unwrap();
        assert_eq!(read_radius(&json("0.5")), Ok(Radius::Scale(0.5)));
        assert_eq!(read_radius(&json("0")), Ok(Radius::Scale(0.0)));
        assert_eq!(read_radius(&json(r#"" 4px ""#)), Ok(Radius::Cap(4.0)));
        for wrong in ["-1", "3.5", r#""4""#, r#""65px""#, r#""-2px""#, "true", "[]"] {
            assert!(read_radius(&json(wrong)).unwrap_err().starts_with("radius must be"), "{wrong}");
        }
        assert_eq!(read_shadows(&json("false")), Ok(Some(Shadows::Off)));
        assert_eq!(read_shadows(&json(r#""None""#)), Ok(Some(Shadows::Off)));
        assert_eq!(read_shadows(&json("true")), Ok(None));
        let Ok(Some(Shadows::Colour { hsl, alpha })) = read_shadows(&json(r##""#ff000080""##)) else { panic!() };
        assert_eq!(hsl, [0.0, 1.0, 0.5]);
        assert!((alpha - 128.0 / 255.0).abs() < 1e-6);
        assert_eq!(read_shadows(&json(r#""soft""#)), Err("shadows is not a colour: soft".into()));
        assert!(read_shadows(&json("0")).is_err());
        assert_eq!(read_text_size(&json("1.25")), Ok(1.25));
        for wrong in ["0.4", "2.5", r#""1.2""#] {
            assert_eq!(read_text_size(&json(wrong)), Err("text-size must be from 0.5 to 2".into()), "{wrong}");
        }
    }

    #[test]
    fn a_theme_card_says_which_size_is_wrong_and_layers_win() {
        let root = std::env::temp_dir().join(format!("protoncord-theme-sizes-{}", std::process::id()));
        let write = |id: &str, json: &str| {
            fs::create_dir_all(root.join(id)).unwrap();
            fs::write(root.join(id).join("theme.json"), json).unwrap();
            read_theme(&root.join(id), id.to_owned()).unwrap()
        };
        let good = write("good", r#"{ "name": "Good", "radius": "2px", "shadows": "none", "text-size": 1.1 }"#);
        assert_eq!(good.error, None);
        assert_eq!(good.shapes, Shapes { radius: Some(Radius::Cap(2.0)), shadows: Some(Shadows::Off) });
        assert_eq!(good.text_size, Some(1.1));
        let big = write("big", r#"{ "name": "Big", "text-size": 3 }"#);
        assert_eq!(big.error.as_deref(), Some("text-size must be from 0.5 to 2"));
        let round = write("round", r#"{ "name": "Round", "radius": 9 }"#);
        assert!(round.error.as_deref().is_some_and(|error| error.starts_with("radius must be")));
        let look = Look::of(Some(&good), &[]);
        assert_eq!((look.shapes, look.text_size), (good.shapes, 1.1));
        assert_eq!(Look::of(None, &[]).text_size, 1.0);
        let layer = Layer::parse(r#"{"radius": 0, "text-size": 1.5}"#).unwrap();
        let look = Look::of(Some(&good), &[layer]);
        assert_eq!(look.shapes, Shapes { radius: Some(Radius::Scale(0.0)), shadows: Some(Shadows::Off) });
        assert_eq!(look.text_size, 1.5);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn a_layer_is_checked_like_a_theme() {
        assert_eq!(Layer::parse("").unwrap(), Layer::default());
        assert_eq!(Layer::parse(" {} ").unwrap(), Layer::default());
        assert!(Layer::parse(r#"{"colours": {}}"#).is_err());
        assert!(Layer::parse(r#"{"colors": {"text-default": "white"}}"#).is_err());
        assert!(Layer::parse(r#"{"saturation": 2}"#).is_err());
        assert!(Layer::parse(r#"{"base": "sepia"}"#).is_err());
        assert_eq!(Layer::parse(r#"{"base": " Light "}"#).unwrap().base.as_deref(), Some("light"));
        assert!(Layer::parse(r#"{"fonts": {"text": "a\nb"}}"#).is_err());
        assert!(Layer::parse(r#"{"radius": 4}"#).is_err());
        assert!(Layer::parse(r#"{"shadows": 1}"#).is_err());
        assert!(Layer::parse(r#"{"text-size": 0.1}"#).is_err());
        assert_eq!(Layer::parse(r#"{"shadows": false}"#).unwrap().shapes.shadows, Some(Shadows::Off));
    }

    #[test]
    fn layers_are_kept_per_plugin() {
        let colour = Layer::parse(r##"{"colors": {"text-default": "#000000"}}"##).unwrap();
        assert!(set_layer(901, colour.clone()));
        assert!(!set_layer(901, colour));
        assert!(set_layer(902, Layer::parse(r#"{"saturation": 0}"#).unwrap()));
        let mine = |layers: Vec<Layer>| layers.into_iter().filter(|layer| *layer != Layer::default()).count();
        assert!(mine(layers()) >= 2);
        assert!(set_layer(901, Layer::default()));
        assert!(!set_layer(901, Layer::default()));
        assert!(set_layer(902, Layer::default()));
    }
}
