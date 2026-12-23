//! The theme the editor has open, and what the Themes page does to the
//! themes folder.
//!
//! The editor holds the theme's `theme.json` as JSON and changes it key by
//! key. Each change is shown at once: the JSON is read as the file would
//! be and takes the theme's place among the themes, so Phoenix is drawn
//! with it. A change is saved when it is done, which for a slider is when
//! it is let go; while one is dragged only what is shown changes, and that
//! no more often than Phoenix can redraw.
//!
//! The file belongs to whoever changed it last. While nothing waits to be
//! saved, a `theme.json` changed by hand is what the editor shows next.

use crate::{theme, theme_edit};
use serde_json::{Map, Value};
use std::{
    path::{Path, PathBuf},
    sync::{
        Mutex, MutexGuard, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

/// The fields of the editor, among [`super::field`]'s; a colour's is
/// [`HEX`] and then where the colour is in the `theme.json`.
pub(crate) const NAME: &str = "theme-name";
pub(crate) const HEX: &str = "theme-hex:";

/// The sliders a colour is picked with: hue, saturation, lightness and how
/// much of it is seen.
pub(crate) const PICKER: [&str; 4] = ["theme-hue", "theme-saturation-of", "theme-lightness", "theme-opacity"];

/// What Discord's colour picker is called for the colour at a path: the
/// path follows.
pub(crate) const PICKED: &str = "theme-picked:";

/// How often a slider being dragged changes what Phoenix is drawn with.
const SHOWN_EVERY: Duration = Duration::from_millis(30);

/// A colour being picked: where it is in the `theme.json`, and what the
/// sliders say. The sliders are kept, not read back from the colour: grey
/// has no hue, and black no saturation, to be read back.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Picker {
    pub(crate) path: &'static str,
    pub(crate) hsl: [f32; 3],
    pub(crate) alpha: f32,
}

impl Picker {
    pub(crate) fn of(path: &'static str, colour: u32) -> Self {
        Self { path, hsl: theme::hsl_of(colour), alpha: f32::from(colour as u8) / 255.0 }
    }

    /// The colour the sliders make, `0xRRGGBBAA`.
    pub(crate) fn colour(&self) -> u32 {
        let byte = |value: f32| (value.clamp(0.0, 1.0) * 255.0).round() as u8;
        let [red, green, blue] = crate::backdrop::hsl_to_rgb(self.hsl).map(byte);
        let alpha = if solid(self.path) { 0xff } else { byte(self.alpha) };
        u32::from_be_bytes([red, green, blue, alpha])
    }
}

/// Whether the colour at `path` is never seen through: a palette's are
/// what the other colours are worked out from.
pub(crate) fn solid(path: &str) -> bool {
    path.starts_with("palette.")
}

/// Whether the colour at `path` may be left out.
pub(crate) fn optional(path: &str) -> bool {
    !matches!(path, "palette.background" | "palette.accent")
}

/// A number of the `theme.json` that a slider sets.
pub(crate) struct Number {
    /// The slider's name.
    pub(crate) key: &'static str,
    pub(crate) path: &'static str,
    pub(crate) low: f32,
    pub(crate) high: f32,
    pub(crate) step: f32,
    /// What it is when the theme does not say: set to this, it is left out.
    pub(crate) usual: f32,
}

pub(crate) const SATURATION: usize = 0;
pub(crate) const TEXT_SIZE: usize = 1;
pub(crate) const RADIUS: usize = 2;
pub(crate) const IMAGE_OPACITY: usize = 3;
pub(crate) const IMAGE_DIM: usize = 4;
pub(crate) const IMAGE_SURFACES: usize = 5;

pub(crate) const NUMBERS: [Number; 6] = [
    Number { key: "theme-saturation", path: "saturation", low: 0.0, high: 1.0, step: 0.01, usual: 1.0 },
    Number { key: "theme-text-size", path: "text-size", low: 0.75, high: 1.5, step: 0.05, usual: 1.0 },
    Number { key: "theme-radius", path: "radius", low: 0.0, high: 3.0, step: 0.05, usual: 1.0 },
    Number { key: "theme-image-opacity", path: "background.opacity", low: 0.0, high: 1.0, step: 0.01, usual: 1.0 },
    Number { key: "theme-image-dim", path: "background.dim", low: 0.0, high: 1.0, step: 0.01, usual: 0.0 },
    Number { key: "theme-image-surfaces", path: "background.surfaces", low: 0.0, high: 1.0, step: 0.01, usual: 0.75 },
];

impl Number {
    /// What the theme has it at.
    pub(crate) fn value(&self, manifest: &Map<String, Value>) -> f32 {
        let own = theme_edit::value(manifest, self.path).and_then(Value::as_f64);
        own.map_or(self.usual, |value| (value as f32).clamp(self.low, self.high))
    }

    /// The value `along` its slider, in whole steps.
    fn at(&self, along: f32) -> f32 {
        let value = self.low + along.clamp(0.0, 1.0) * (self.high - self.low);
        ((value / self.step).round() * self.step).clamp(self.low, self.high)
    }

    fn set(&self, manifest: &mut Map<String, Value>, value: f32) {
        let usual = (value - self.usual).abs() < self.step / 2.0;
        // Two places, as a person would write it.
        let written = (f64::from(value) * 100.0).round() / 100.0;
        theme_edit::set(manifest, self.path, (!usual).then(|| Value::from(written)));
    }
}

/// The theme the editor has open.
pub(crate) struct Editing {
    pub(crate) id: &'static str,
    pub(crate) manifest: Map<String, Value>,
    /// The `theme.json` as it was last read or saved, written out as
    /// [`theme_edit::text_of`] does.
    synced: String,
    pub(crate) picker: Option<Picker>,
    /// Which part of the editor is shown.
    pub(crate) tab: usize,
    /// When what Phoenix is drawn with last followed the editor.
    shown: Instant,
}

static EDITING: Mutex<Option<Editing>> = Mutex::new(None);

fn lock() -> MutexGuard<'static, Option<Editing>> {
    EDITING.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The theme the editor has open, by its ID.
pub(crate) fn editing() -> Option<&'static str> {
    lock().as_ref().map(|editing| editing.id)
}

/// Opens the theme `id` in the editor.
pub(crate) fn open(id: &'static str) -> Result<(), String> {
    let root = super::themes_folder().ok_or("The themes folder is unavailable.")?;
    let manifest = theme_edit::read(&root, id)?;
    let synced = theme_edit::text_of(&manifest);
    let now = Instant::now();
    *lock() = Some(Editing { id, manifest, synced, picker: None, tab: 0, shown: now.checked_sub(SHOWN_EVERY).unwrap_or(now) });
    super::slider::watch(super::slid);
    Ok(())
}

/// Closes the editor. What it changed is saved as it is changed.
pub(crate) fn close() {
    *lock() = None;
}

/// Reads or changes what the editor holds besides the theme itself: the
/// colour being picked, the part shown.
pub(crate) fn with<T>(f: impl FnOnce(&mut Editing) -> T) -> Option<T> {
    lock().as_mut().map(f)
}

/// Changes the theme being edited and shows it; saves it too when the
/// change is `done`. A change that is not done is shown only if the last
/// one was a while ago.
pub(crate) fn change(done: bool, f: impl FnOnce(&mut Editing)) {
    let Some(root) = super::themes_folder() else { return };
    let shown = {
        let mut guard = lock();
        let Some(editing) = guard.as_mut() else { return };
        f(editing);
        if !done && editing.shown.elapsed() < SHOWN_EVERY {
            return;
        }
        editing.shown = Instant::now();
        let text = theme_edit::text_of(&editing.manifest);
        let entry = theme::parse_theme(&root.join(editing.id), editing.id.to_owned(), &text);
        if done && text != editing.synced {
            match theme_edit::write(&root, editing.id, &editing.manifest) {
                Ok(()) => editing.synced = text,
                Err(error) => {
                    crate::log("theme", "ERROR", &format!("{}: {error}", editing.id));
                    super::set_action_error(Some(error));
                }
            }
        }
        entry
    };
    // Without the editor's lock: the themes are read under their own, by
    // a thread that then asks the editor what it holds.
    super::show_theme(shown);
}

/// The themes were read from the folder at `root`: the one being edited is
/// as the editor has it while a change waits to be saved, and otherwise
/// the editor has it as the file does.
pub(crate) fn overlay(themes: &mut [theme::ThemeEntry], root: &Path) {
    let mut guard = lock();
    let Some(editing) = guard.as_mut() else { return };
    let text = theme_edit::text_of(&editing.manifest);
    if text == editing.synced {
        if let Ok(manifest) = theme_edit::read(root, editing.id) {
            let read = theme_edit::text_of(&manifest);
            if read != text {
                editing.manifest = manifest;
                editing.synced = read;
                editing.picker = None;
            }
        }
        return;
    }
    if let Some(known) = themes.iter_mut().find(|theme| theme.id == editing.id) {
        *known = theme::parse_theme(&root.join(editing.id), editing.id.to_owned(), &text);
    }
}

/// The colour the theme itself gives `path`.
pub(crate) fn colour_at(manifest: &Map<String, Value>, path: &str) -> Option<u32> {
    theme_edit::value(manifest, path)?.as_str().and_then(theme::parse_color)
}

/// A slider of the editor moved: `along` its track, and let go or not.
/// Runs on Phoenix's UI thread.
pub(super) fn slid(key: &'static str, along: f32, done: bool) {
    // A press on a list that lies over a slider is the list's.
    if super::gpui::select_is_open() {
        return;
    }
    change(done, |editing| {
        let part = PICKER.iter().position(|known| *known == key);
        if let (Some(part), Some(picker)) = (part, editing.picker.as_mut()) {
            match part {
                // The far end of the hues is the near end again.
                0 => picker.hsl[0] = along.min(0.999),
                3 => picker.alpha = along,
                part => picker.hsl[part] = along,
            }
            let (path, mut colour) = (picker.path, picker.colour());
            // How much of a colour is seen says nothing of the colour: it
            // stays as it was picked, to the last bit.
            if let (3, Some(held)) = (part, colour_at(&editing.manifest, path)) {
                colour = (held & !0xff) | (colour & 0xff);
            }
            theme_edit::set(&mut editing.manifest, path, Some(Value::String(theme_edit::hex(colour))));
        } else if let Some(number) = NUMBERS.iter().find(|number| number.key == key) {
            number.set(&mut editing.manifest, number.at(along));
        }
    });
    crate::palette::refresh_windows_ui();
    crate::window::refresh();
}

/// One of Discord's own sliders in the editor was moved to `value`, and
/// let go or not. Runs on Phoenix's UI thread.
pub(crate) fn slid_to(key: &'static str, value: f32, done: bool) {
    let along = NUMBERS.iter().find(|number| number.key == key).map_or(value, |number| (value - number.low) / (number.high - number.low));
    slid(key, along, done);
}

/// Discord's own colour picker, named `key`, was moved to `colour`
/// (`0xRRGGBB`), and let go or not. Runs on Phoenix's UI thread.
pub(crate) fn picked(key: &'static str, colour: u32, done: bool) {
    change(done, |editing| {
        let Some(picker) = editing.picker.as_mut().filter(|picker| key.strip_prefix(PICKED) == Some(picker.path)) else { return };
        let alpha = if solid(picker.path) { 0xff } else { (picker.alpha.clamp(0.0, 1.0) * 255.0).round() as u32 };
        let colour = (colour << 8) | alpha;
        picker.hsl = theme::hsl_of(colour);
        let path = picker.path;
        theme_edit::set(&mut editing.manifest, path, Some(Value::String(theme_edit::hex(colour))));
    });
    crate::palette::refresh_windows_ui();
    crate::window::refresh();
}

/// A field of the editor was left with new text. Runs on Phoenix's UI
/// thread, and the page is drawn again after it.
pub(crate) fn commit(key: &str, text: &str) {
    let text = text.trim();
    let mut error = None;
    change(true, |editing| match key {
        // The field goes back to the name it has.
        NAME if text.is_empty() => {}
        NAME => theme_edit::set(&mut editing.manifest, "name", Some(text.into())),
        key => {
            let Some(path) = key.strip_prefix(HEX) else { return };
            let colour = match theme::parse_color(text) {
                Some(colour) if solid(path) => Some(colour | 0xff),
                Some(colour) => Some(colour),
                None if text.is_empty() && optional(path) => None,
                None => {
                    error = Some(format!("“{text}” is not a colour like #5865f2"));
                    return;
                }
            };
            theme_edit::set(&mut editing.manifest, path, colour.map(|colour| Value::String(theme_edit::hex(colour))));
            // The sliders follow what was typed.
            editing.picker = match (editing.picker, colour) {
                (Some(picker), Some(colour)) if picker.path == path => Some(Picker::of(picker.path, colour)),
                (Some(picker), None) if picker.path == path => None,
                (picker, _) => picker,
            };
        }
    });
    super::set_action_error(error);
}

/// Sets, or for `None` takes out, the value at `path` of the theme being
/// edited: what a dropdown of the editor chose, as JSON.
pub(crate) fn set(path: &str, value: Option<&str>) {
    let value = value.map(|json| serde_json::from_str::<Value>(json).unwrap_or_else(|_| Value::String(json.to_owned())));
    change(true, |editing| {
        theme_edit::set(&mut editing.manifest, path, value);
        if editing.picker.is_some_and(|picker| picker.path == path) {
            editing.picker = None;
        }
    });
}

/// Makes the theme being edited from three colours: its own colours go,
/// and `background`, `accent` and `text` make every one.
pub(crate) fn remake(background: u32, accent: u32, text: Option<u32>) {
    change(true, |editing| {
        let manifest = &mut editing.manifest;
        manifest.remove("colors");
        manifest.remove("base");
        manifest.remove("palette");
        theme_edit::set(manifest, "palette.background", Some(theme_edit::hex(background | 0xff).into()));
        theme_edit::set(manifest, "palette.accent", Some(theme_edit::hex(accent | 0xff).into()));
        if let Some(text) = text {
            theme_edit::set(manifest, "palette.text", Some(theme_edit::hex(text | 0xff).into()));
        }
        editing.picker = None;
    });
}

/// Runs `job` off Phoenix's UI thread, then has the Themes page show what
/// it did, or why it could not. `false` if the job could not be started.
fn work(what: &'static str, job: impl FnOnce() -> Result<bool, String> + Send + 'static) -> bool {
    let spawned = std::thread::Builder::new().name("protoncord-theme-work".into()).spawn(move || {
        // `false` is nothing done: the user gave up choosing a file.
        let result = job();
        match &result {
            Ok(true) => crate::log("theme", "INFO", &format!("{what}: done")),
            Ok(false) => {}
            Err(error) => crate::log("theme", "ERROR", &format!("{what}: {error}")),
        }
        super::set_action_error(result.err());
        // At once, not when the folder's watcher gets to it.
        let _ = super::reload_theme_catalog();
        crate::palette::request_refresh_windows();
        crate::window::refresh();
    });
    if let Err(error) = &spawned {
        super::set_action_error(Some(format!("Could not start: {error}")));
    }
    spawned.is_ok()
}

/// The themes folder, as Windows' shell and `tar` take a path.
fn root() -> Result<PathBuf, String> {
    let folder = super::themes_folder().ok_or_else(|| "The themes folder is unavailable.".to_owned())?;
    Ok(theme_edit::plain(&folder))
}

fn names() -> Vec<String> {
    super::catalog().themes.into_iter().map(|theme| theme.name).collect()
}

/// A new theme, made from the colours Phoenix is drawn in now, and chosen:
/// what is changed in it then shows. Returns its ID.
pub(crate) fn create() -> Result<String, String> {
    let root = root()?;
    let colour = |token: &str, fallback: u32| super::colour(token).unwrap_or(fallback) | 0xff;
    let background = colour("background-base-lowest", 0x1213_17ff);
    let accent = colour("control-primary-background-default", 0x5865_f2ff);
    let id = theme_edit::create(&root, &theme_edit::free_name(&names(), "My theme"), background, accent)?;
    super::reload_theme_catalog()?;
    super::set_theme_enabled(&id, true, None)?;
    crate::log("theme", "INFO", &format!("made the theme {id}"));
    Ok(id)
}

/// Makes a copy of the theme `id`. Returns the copy's ID.
pub(crate) fn duplicate(id: &str) -> Result<String, String> {
    let copy = theme_edit::duplicate(&root()?, id, &names())?;
    super::reload_theme_catalog()?;
    crate::log("theme", "INFO", &format!("copied the theme {id} as {copy}"));
    Ok(copy)
}

/// Sends the theme `id` to the Recycle Bin; Discord's own colours are back
/// if it was the one chosen.
pub(crate) fn remove(id: String) {
    if super::catalog().active_theme.as_deref() == Some(id.as_str()) {
        let _ = super::set_theme_enabled(&id, false, None);
    }
    if editing() == Some(id.as_str()) {
        close();
    }
    let _ = work("removing a theme", move || theme_edit::remove(&root()?, &id).map(|()| true));
}

/// The zips being unpacked.
static UNPACKING: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// Whether `file`, in the themes folder, is a zip being unpacked: there is
/// nothing to say of it yet.
pub(super) fn unpacking(file: &str) -> bool {
    UNPACKING.lock().unwrap_or_else(PoisonError::into_inner).iter().any(|zip| zip == file)
}

/// Unpacks each theme's `.zip` that was dropped in the themes folder, and
/// puts the zip in the Recycle Bin. `folder` is what is in it now: a zip
/// that could not be unpacked is tried again once it has changed.
pub(super) fn unpack_dropped(folder: &[super::FolderEntry]) {
    static TRIED: Mutex<Vec<super::FolderEntry>> = Mutex::new(Vec::new());
    let mut tried = TRIED.lock().unwrap_or_else(PoisonError::into_inner);
    tried.retain(|zip| folder.contains(zip));
    let zips = folder.iter().filter(|entry| entry.0.to_ascii_lowercase().ends_with(".zip"));
    let new: Vec<_> = zips.filter(|entry| !tried.contains(entry) && !unpacking(&entry.0)).cloned().collect();
    if new.is_empty() {
        return;
    }
    tried.extend(new.iter().cloned());
    drop(tried);
    let files: Vec<String> = new.into_iter().map(|(file, ..)| file).collect();
    UNPACKING.lock().unwrap_or_else(PoisonError::into_inner).extend(files.iter().cloned());
    let done = {
        let files = files.clone();
        move || UNPACKING.lock().unwrap_or_else(PoisonError::into_inner).retain(|zip| !files.contains(zip))
    };
    let finished = done.clone();
    let started = work("unpacking a theme", move || {
        // Each of them, then why the first that failed did.
        let unpacked = root().and_then(|root| {
            let one = |file: &String| {
                let zip = root.join(file);
                theme_edit::settled(&zip)?;
                theme_edit::import(&root, &zip)?;
                theme_edit::recycle(&zip)
            };
            files.iter().map(one).collect::<Vec<_>>().into_iter().collect::<Result<(), _>>()
        });
        finished();
        unpacked.map(|()| true)
    });
    if !started {
        done();
    }
}

/// One file dialog at a time.
static CHOOSING: AtomicBool = AtomicBool::new(false);

/// Asks for a file, off Phoenix's UI thread, and gives it to `job`.
fn choose(
    what: &'static str,
    title: &'static str,
    kinds: &'static [(&'static str, &'static str)],
    job: impl FnOnce(PathBuf) -> Result<(), String> + Send + 'static,
) {
    if CHOOSING.swap(true, Ordering::AcqRel) {
        return;
    }
    let started = work(what, move || {
        let chosen = theme_edit::choose_file(crate::window::handle() as isize, title, kinds);
        CHOOSING.store(false, Ordering::Release);
        match chosen {
            Some(file) => job(file).map(|()| true),
            None => Ok(false),
        }
    });
    if !started {
        CHOOSING.store(false, Ordering::Release);
    }
}

/// Asks for a theme's `.zip` or `theme.json`, and brings it in.
pub(crate) fn import() {
    choose("importing a theme", "Import a theme", &[("Themes (*.zip, theme.json)", "*.zip;*.json")], |file| {
        theme_edit::import(&root()?, &file).map(drop)
    });
}

/// Asks for an image, and makes it the background of the theme being
/// edited.
pub(crate) fn choose_image() {
    let Some(id) = editing() else { return };
    choose("choosing a theme's image", "Choose a background image", &[("Images", "*.png;*.jpg;*.jpeg;*.webp;*.bmp;*.gif")], move |file| {
        let name = theme_edit::add_image(&root()?, id, &file)?;
        if editing() == Some(id) {
            change(true, |editing| theme_edit::set(&mut editing.manifest, "background.image", Some(name.into())));
        }
        Ok(())
    });
}

/// Packs the theme `id` into a `.zip` in the Downloads folder, and shows
/// it there.
pub(crate) fn export(id: String) {
    let _ = work("packing a theme", move || {
        let zip = theme_edit::export(&root()?, &id)?;
        let _ = std::process::Command::new("explorer.exe").arg(format!("/select,{}", zip.display())).spawn();
        Ok(true)
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_number_is_set_in_steps_and_left_out_when_it_is_the_usual() {
        let size = &NUMBERS[TEXT_SIZE];
        let mut manifest = Map::new();
        assert_eq!(size.value(&manifest), 1.0);
        size.set(&mut manifest, size.at(1.0));
        assert_eq!(manifest["text-size"], Value::from(1.5));
        size.set(&mut manifest, size.at(0.47));
        assert_eq!(manifest["text-size"], Value::from(1.1));
        // What Phoenix does anyway is not written down.
        size.set(&mut manifest, size.at(0.34));
        assert!(manifest.is_empty());
        // A value from outside the slider is shown at its end.
        manifest.insert("text-size".into(), Value::from(2.0));
        assert_eq!(size.value(&manifest), 1.5);
        let dim = &NUMBERS[IMAGE_DIM];
        dim.set(&mut manifest, dim.at(0.333));
        assert_eq!(manifest["background"]["dim"], Value::from(0.33));
        dim.set(&mut manifest, dim.at(0.0));
        assert!(manifest.get("background").is_none());
        // A radius given in pixels is not a place on the slider.
        manifest.insert("radius".into(), Value::from("6px"));
        assert_eq!(NUMBERS[RADIUS].value(&manifest), 1.0);
    }

    #[test]
    fn a_picker_keeps_what_a_colour_cannot_say() {
        let mut picker = Picker::of("colors.text-default", 0x3366_cc80);
        assert_eq!(picker.colour(), 0x3366_cc80);
        // Down to black and back, the hue and saturation are still there.
        let [hue, saturation, lightness] = picker.hsl;
        picker.hsl[2] = 0.0;
        assert_eq!(picker.colour(), 0x0000_0080);
        picker.hsl[2] = lightness;
        assert_eq!((picker.hsl[0], picker.hsl[1]), (hue, saturation));
        assert_eq!(picker.colour(), 0x3366_cc80);
        // A palette's colours are solid whatever the slider says.
        let palette = Picker { path: "palette.accent", alpha: 0.2, ..picker };
        assert_eq!(palette.colour(), 0x3366_ccff);
        assert!(solid("palette.text") && !solid("colors.text-default") && !solid("panels"));
        assert!(optional("palette.text") && !optional("palette.accent") && optional("shadows"));
        let mut manifest = Map::new();
        theme_edit::set(&mut manifest, "colors.text-default", Some("rgb(255 0 0 / 50%)".into()));
        theme_edit::set(&mut manifest, "shadows", Some(false.into()));
        assert_eq!(colour_at(&manifest, "colors.text-default"), Some(0xff00_0080));
        assert_eq!(colour_at(&manifest, "shadows"), None);
        assert_eq!(colour_at(&manifest, "panels"), None);
    }
}
