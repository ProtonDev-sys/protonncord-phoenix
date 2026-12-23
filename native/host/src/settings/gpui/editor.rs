//! The theme editor: one theme's page, reached from its card on the Themes
//! page.
//!
//! It shows the theme as [`theme_editor`] holds it and changes it there:
//! a colour by its swatch, which opens sliders under it, or by typing it;
//! a number by a slider; a font, a fit or a shadow from a dropdown. What
//! is changed shows in Phoenix at once, and is saved when it is let go.

use super::*;
use crate::settings::{
    slider,
    theme_editor::{self, HEX, NUMBERS, Number, Picker},
};
use crate::theme::ThemeEntry;
use serde_json::{Map, Value};
use std::{sync::Arc, time::Instant};

/// The parts of the editor, one shown at a time.
const TABS: [&str; 4] = ["Colours", "Every colour", "Shape and text", "Background"];

/// The search over every colour, and the dropdown beside it.
pub(super) const TOKEN_SEARCH: &str = "theme-token-search";
const TOKEN_GROUP: &str = "theme-token-group";

/// What the dropdown beside the search lists the colours by.
const GROUPS: [&str; 17] = [
    "All colours",
    "Changed in this theme",
    "Backgrounds and panels",
    "Text and links",
    "Buttons and tabs",
    "Inputs and switches",
    "Borders and icons",
    "Chat and channels",
    "Badges",
    "Status and notices",
    "Profiles and accounts",
    "Quests",
    "Charts and code",
    "Mobile",
    "Accents and decoration",
    "Button overlays and alerts",
    "Other colours",
];
static GROUP: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Build expensive editor rows in batches, inside the existing scroll pane.
const BATCH: usize = 24;

struct TokenBrowse {
    theme: Option<&'static str>,
    query: String,
    limit: usize,
}

impl TokenBrowse {
    const fn new() -> Self {
        Self { theme: None, query: String::new(), limit: BATCH }
    }

    fn visible(&mut self, theme: &'static str, query: String, total: usize) -> (usize, bool) {
        let changed = self.theme != Some(theme) || self.query != query;
        if changed {
            *self = Self { theme: Some(theme), query, ..Self::new() };
        }
        (self.limit.min(total), changed)
    }

    fn show_more(&mut self) {
        self.limit = self.limit.saturating_add(BATCH);
    }
}

static BROWSE: Mutex<TokenBrowse> = Mutex::new(TokenBrowse::new());

pub(super) fn reset_token_browse() {
    *BROWSE.lock().unwrap_or_else(PoisonError::into_inner) = TokenBrowse::new();
}

pub(super) fn show_more_tokens() {
    BROWSE.lock().unwrap_or_else(PoisonError::into_inner).show_more();
}

/// How wide a slider is beside its words, and under a colour.
const SLIDER: f32 = 220.0;
const PICKER_SLIDER: f32 = 300.0;
/// How wide Discord's colour picker is.
const PICKER_WIDTH: f32 = 220.0;
/// How wide what a slider is at is written, and the room for Reset.
const VALUE: f32 = 64.0;
const RESET: f32 = 72.0;
/// How wide a colour's swatch and its field are.
const SWATCH: f32 = 64.0;
const HEX_FIELD: f32 = 128.0;
/// How wide a dropdown is beside its words, and the theme's name.
const CONTROL: f32 = 280.0;
const NAME_FIELD: f32 = 380.0;

/// The parts of Phoenix a person would name, each with the colour that
/// paints it.
const PARTS: [(&str, &str); 20] = [
    ("Window and sidebar", "background-base-lowest"),
    ("Chat", "background-base-lower"),
    ("Settings pages", "background-base-low"),
    ("Cards and menus", "background-surface-high"),
    ("Raised panels", "background-surface-higher"),
    ("Highest panels", "background-surface-highest"),
    ("Message box", "chat-background-default"),
    ("Text", "text-default"),
    ("Headings", "text-strong"),
    ("Quiet text", "text-muted"),
    ("Links", "text-link"),
    ("Buttons", "control-primary-background-default"),
    ("Text on buttons", "control-primary-text-default"),
    ("Accent fills", "background-brand"),
    ("Icons", "icon-default"),
    ("Borders", "border-subtle"),
    ("Focus ring", "border-focus"),
    ("Success", "status-positive"),
    ("Warning", "status-warning"),
    ("Danger", "status-danger"),
];

/// Which of [`GROUPS`], after the first two, a colour is listed under.
fn group_of(token: &str) -> usize {
    let mut parts = token.split('-');
    match parts.next().unwrap_or_default() {
        "background" | "bg" | "card" | "modal" | "home" | "panel" | "app" | "overlay" | "blur" => 0,
        "text" | "content" => 1,
        "control" => match parts.next() {
            Some("critical" | "overlay") => 13,
            Some("icon") => 4,
            _ => 2,
        },
        "button" | "togglebutton" | "chip" | "tab" | "tabs" => 2,
        "switch" | "checkbox" | "radio" | "slider" | "input" | "textbox" => 3,
        "border" | "icon" | "interactive" | "scrollbar" => 4,
        "chat" | "message" | "messages" | "mention" | "reaction" | "spoiler" | "embed" | "channeltextarea" | "channel"
        | "channels" | "thread" | "polls" | "voice" => 5,
        "badge" => 6,
        "status" | "notice" | "inlinenotice" | "toast" | "progressbar" => 7,
        "profile" | "user" | "guild" | "nitro" | "creator" | "collectibles" => 8,
        "quest" => 9,
        "chart" | "ansi" => 10,
        "mobile" | "android" => 11,
        "expressive" | "hexagon" | "global" => 12,
        _ => 14,
    }
}

/// What the editor holds, as the page is drawn.
struct View {
    manifest: Map<String, Value>,
    picker: Option<Picker>,
    tab: usize,
}

/// The colour drawn for `path` where the theme does not give one itself.
fn fallback(theme: &ThemeEntry, path: &str) -> Option<u32> {
    let token = |token: &str| {
        theme
            .colour(token)
            .or_else(|| theme.base.as_deref().and_then(crate::palette::builtin).and_then(|base| base.get(token).copied()))
            .or_else(|| crate::palette::base_color(token))
    };
    match path {
        "palette.background" | "panels" => token("background-base-lowest"),
        "palette.accent" => token("control-primary-background-default"),
        "palette.text" => token("text-default"),
        "shadows" => Some(0x0000_00cc),
        path => token(path.strip_prefix("colors.")?),
    }
}

/// The colour the editor shows for `path` now: the theme's own, or the
/// one it would have without.
pub(super) fn shown_colour(path: &str) -> Option<u32> {
    let id = theme_editor::editing()?;
    let own = theme_editor::with(|editing| theme_editor::colour_at(&editing.manifest, path)).flatten();
    own.or_else(|| fallback(catalog().theme_by_id(id)?, path))
}

/// The three colours a theme that names its own would be made from.
pub(super) fn main_colours() -> Option<(u32, u32, Option<u32>)> {
    let id = theme_editor::editing()?;
    let catalog = catalog();
    let theme = catalog.theme_by_id(id)?;
    Some((fallback(theme, "palette.background")?, fallback(theme, "palette.accent")?, theme.colour("text-default")))
}

/// The font families Windows has, read again now and then.
pub(super) fn families() -> Arc<Vec<String>> {
    static FAMILIES: Mutex<Option<(Instant, Arc<Vec<String>>)>> = Mutex::new(None);
    let mut known = FAMILIES.lock().unwrap_or_else(PoisonError::into_inner);
    match known.as_ref() {
        Some((read, families)) if read.elapsed().as_secs() < 20 => families.clone(),
        _ => {
            let families = Arc::new(crate::fonts::families());
            *known = Some((Instant::now(), families.clone()));
            families
        }
    }
}

/// What a dropdown of fonts offers: the names, empty for `none`, what each
/// is shown as, and which one `current` is. One that is chosen and that
/// Windows does not have is among them.
pub(super) fn fonts_from(families: &[String], current: &str, none: &str) -> (Vec<String>, Vec<String>, usize) {
    let current = current.trim();
    let mut names = vec![String::new()];
    let mut shown = vec![none.to_owned()];
    if !current.is_empty() && !families.iter().any(|family| family.eq_ignore_ascii_case(current)) {
        names.push(current.to_owned());
        shown.push(format!("{current} (not installed)"));
    }
    names.extend(families.iter().cloned());
    shown.extend(families.iter().cloned());
    let chosen = names.iter().position(|name| name.eq_ignore_ascii_case(current)).unwrap_or(0);
    (names, shown, chosen)
}

/// The dropdown that says which colours are listed chose `group`.
pub(super) fn set_group(group: usize) {
    GROUP.store(group.min(GROUPS.len() - 1), AtomicOrdering::Release);
    reset_token_browse();
}

/// What a slider's track shows.
pub(super) enum Track {
    /// How far along it is, filled.
    Level,
    /// The colours along it, each running into the next.
    Stops(Vec<[u32; 4]>),
}

impl Builders {
    /// A background that runs from one colour at the left to another at
    /// the right.
    fn paint_across(&self, div: &Div, from: [u32; 4], to: [u32; 4]) {
        // GPUI's repr(C) Background: tag LinearGradient (1), colour space
        // sRGB (0), the unused solid colour, the angle, then two stops,
        // each a colour and how far along it is.
        let mut background = [0u32; 18];
        background[0] = 1;
        background[6] = 90f32.to_bits();
        background[7..11].copy_from_slice(&from);
        background[11] = 0f32.to_bits();
        background[12..16].copy_from_slice(&to);
        background[16] = 1f32.to_bits();
        self.set_style(div, self.found.background, background);
    }

    /// Something laid over all of its parent, which takes no mouse.
    pub(super) fn over(&self, div: &Div) {
        const POSITION_ABSOLUTE: u8 = 1;
        self.set_style(div, self.found.position, POSITION_ABSOLUTE);
        self.set_style(div, self.found.inset, [0u64; 4]);
    }

    /// One of Phoenix's buttons with no words, as wide as what holds it:
    /// what takes the click for a thing drawn over it.
    fn under(&self, id: &str, action: Action) -> Button {
        // Mana's ButtonSize::Small.
        const SMALL: u8 = 1;
        let mut button = self.button(id, " ", action);
        if let Some(offset) = self.full_width {
            button.write(offset, 1u8);
        }
        if let Some(offset) = self.size {
            button.write(offset, SMALL);
        }
        button
    }

    /// A slider, `key` in [`slider`]: one of Phoenix's buttons `width`
    /// wide, with a line across it and a knob `along` the line (0 to 1).
    /// The button is what Phoenix lays out again when it is pressed and
    /// says was clicked when it is let go; it is also the slider's shape,
    /// and lights under the mouse as Phoenix's buttons do.
    fn slider(&self, key: &'static str, along: f32, width: f32, track: &Track) -> Div {
        const LINE: f32 = 6.0;
        const KNOB: f32 = slider::KNOB;
        let px = |pixels: f32| u64::from(pixels.to_bits()) << 32;
        let along = along.clamp(0.0, 1.0);
        let span = (width - 2.0 * slider::INSET).max(KNOB);
        let holder = self.column(0.0);
        self.fixed(&holder, width);
        self.place(&holder, What::Slider(key));
        let holder = self.child_button(holder, self.under(&format!("protonncord-slider-{key}"), Action::Slide { key }));
        // A layer over the button, whose children sit at its middle
        // height, after a gap `before` wide.
        let layer = |before: f32, what: Div| {
            let layer = self.row(0.0);
            self.over(&layer);
            let gap = self.div();
            self.fixed(&gap, before);
            let rest = self.div();
            self.fill(&rest);
            self.child(self.child(self.child(layer, gap), what), rest)
        };
        let line = self.map(self.flex, self.div());
        self.fixed(&line, span);
        self.size(&line, None, Some(LINE));
        // GPUI does not clip to round corners: the ends carry their own.
        // Top left, top right, bottom right, bottom left.
        let ends = |div: &Div, first: bool, last: bool| {
            let (left, right) = (if first { LINE / 2.0 } else { 0.0 }, if last { LINE / 2.0 } else { 0.0 });
            self.set_style(div, self.found.corner_radii, [px(left), px(right), px(right), px(left)]);
        };
        let line = match track {
            Track::Level => {
                let filled = self.div();
                self.fixed(&filled, along * (span - KNOB) + KNOB / 2.0);
                self.paint(&filled, tone::control());
                ends(&filled, true, false);
                let rest = self.div();
                self.fill(&rest);
                self.paint(&rest, hsla(0.0, 0.0, 0.5, 0.4));
                ends(&rest, false, true);
                self.child(self.child(line, filled), rest)
            }
            Track::Stops(stops) => {
                let last = stops.len().saturating_sub(2);
                stops.windows(2).enumerate().fold(line, |line, (index, pair)| {
                    let part = self.div();
                    self.fill(&part);
                    self.paint_across(&part, pair[0], pair[1]);
                    ends(&part, index == 0, index == last);
                    self.child(line, part)
                })
            }
        };
        let holder = self.child(holder, layer(slider::INSET, line));
        let knob = self.div();
        self.fixed(&knob, KNOB);
        self.size(&knob, None, Some(KNOB));
        self.set_edges(&knob, self.found.corner_radii, KNOB / 2.0);
        self.paint(&knob, hsla(0.0, 0.0, 1.0, 1.0));
        self.outline(&knob, 2.0, hsla(0.0, 0.0, 0.1, 0.85));
        self.child(holder, layer(slider::INSET + along * (span - KNOB), knob))
    }

    /// A slider for `key` at `value` between the ends of `range`, which
    /// ends with its step: Discord's own, or where that was not found the
    /// one drawn here.
    pub(super) fn scale(&self, key: &'static str, value: f32, range: (f32, f32, f32), width: f32, track: &Track, told: fn(&'static str, f32, bool)) -> Div {
        let native = || {
            let controls = crate::settings::native::controls()?;
            let child_any = controls.child_any()?;
            let mut slider = controls.slider(key, value, range, told)?;
            let holder = self.column(0.0);
            self.fixed(&holder, width);
            Some(self.child_any(child_any, holder, &mut slider))
        };
        let (low, high, _) = range;
        native().unwrap_or_else(|| self.slider(key, (value - low) / (high - low), width, track))
    }

    /// Discord's own colour picker, `key`, for a colour which is `colour`
    /// now: `told` hears of what is picked. `None` where it was not found
    /// in this Phoenix.
    pub(super) fn colour_picker(&self, key: &str, colour: u32, told: fn(&'static str, u32, bool)) -> Option<Div> {
        let controls = crate::settings::native::controls()?;
        let child_any = controls.child_any()?;
        let mut picker = controls.picker(intern(key), colour >> 8, told)?;
        Some(self.child_any(child_any, self.column(0.0), &mut picker))
    }

    /// A few words `width` wide: what a slider is at, beside it.
    pub(super) fn value(&self, text: &str, width: f32) -> Div {
        let holder = self.map(self.flex, self.div());
        self.fixed(&holder, width);
        self.child(holder, self.small(text))
    }

    /// A colour, called `path`, as a block that opens its picker with
    /// `press`: one of Phoenix's buttons under the colour itself.
    pub(super) fn swatch(&self, path: &'static str, colour: Option<u32>, open: bool, press: Action) -> Div {
        let holder = self.column(0.0);
        self.fixed(&holder, SWATCH);
        self.set_edges(&holder, self.found.corner_radii, 8.0);
        let holder = self.child_button(holder, self.under(&format!("protonncord-swatch-{path}"), press));
        let cover = |colour: [u32; 4]| {
            let cover = self.div();
            self.over(&cover);
            self.set_edges(&cover, self.found.corner_radii, 8.0);
            self.paint(&cover, colour);
            cover
        };
        // What a colour that is seen through is seen through to.
        let holder = self.child(holder, cover(tone::floating()));
        let face = cover(colour.map_or(hsla(0.0, 0.0, 0.5, 0.0), rgba_to_hsla));
        if open {
            self.outline(&face, 2.0, tone::chosen());
        } else {
            self.outline(&face, 1.0, hsla(0.0, 0.0, 0.5, 0.45));
        }
        self.child(holder, face)
    }

    /// A line of text of the editor, `key` in [`super::super::field`].
    fn theme_field(&self, key: &'static str, placeholder: &str, width: f32) -> Div {
        let field = self.field_with(key, placeholder, false, width, Action::ThemeField { key });
        self.fixed(&field, width);
        field
    }

    /// The room Reset has beside a control, with it there when the theme
    /// says something of its own at `path`.
    fn reset(&self, path: &'static str, set: bool) -> Div {
        // Taffy's JustifyContent::FlexEnd.
        const END: u8 = 3;
        let slot = self.map(self.flex, self.div());
        self.fixed(&slot, RESET);
        self.set_style(&slot, self.found.justify_content, END);
        if !set {
            return slot;
        }
        let reset = self.chip(&format!("protonncord-theme-reset-{path}"), "Reset", false, Action::ThemeSet { path, value: None });
        self.child(slot, reset)
    }
}

/// A slider with its name before it and what it is at after it.
fn picker_row(ui: &Builders, name: &str, at: &str, slider: Div) -> Div {
    // Taffy's AlignItems::Center.
    const CENTER: u8 = 4;
    let row = ui.map(ui.flex, ui.div());
    ui.gap(&row, 12.0);
    ui.align(&row, CENTER);
    let label = ui.map(ui.flex, ui.div());
    ui.fixed(&label, 88.0);
    let row = ui.child(row, ui.child(label, ui.small(name)));
    ui.child(ui.child(row, slider), ui.value(at, VALUE))
}

/// What a colour is picked with: Discord's own colour picker, with a
/// slider under it for how much of the colour is seen; where Phoenix has
/// none to give, a slider each for its hue, saturation and lightness.
/// `shown` is the colour to the last bit, where the theme has one.
fn picker(ui: &Builders, picker: &Picker, shown: Option<u32>) -> Div {
    let [hue, saturation, lightness] = picker.hsl;
    let block = ui.column(10.0);
    ui.set_edges(&block, ui.found.padding, 12.0);
    ui.set_edges(&block, ui.found.corner_radii, 8.0);
    ui.paint(&block, hsla(0.0, 0.0, 0.5, 0.08));
    let percent = |value: f32| format!("{:.0}%", value * 100.0);
    let seen = Track::Stops(vec![hsla(hue, saturation, lightness, 0.0), hsla(hue, saturation, lightness, 1.0)]);
    let opacity = || {
        let slider = ui.scale(theme_editor::PICKER[3], picker.alpha, (0.0, 1.0, 0.01), PICKER_SLIDER, &seen, theme_editor::slid_to);
        picker_row(ui, "Opacity", &percent(picker.alpha), slider)
    };
    if let Some(own) = ui.colour_picker(&format!("{}{}", theme_editor::PICKED, picker.path), shown.unwrap_or_else(|| picker.colour()), theme_editor::picked) {
        // Taffy's JustifyContent::FlexEnd.
        const END: u8 = 3;
        let block = ui.child(block, own);
        let block = if theme_editor::solid(picker.path) {
            block
        } else {
            // Its name and what it is at, over a slider as wide as the
            // picker.
            let head = ui.child(ui.child(ui.row(8.0), ui.small("Opacity")), ui.small(&percent(picker.alpha)));
            let slider = ui.scale(theme_editor::PICKER[3], picker.alpha, (0.0, 1.0, 0.01), PICKER_WIDTH, &seen, theme_editor::slid_to);
            ui.child(ui.child(block, head), slider)
        };
        // The card is as wide as the picker, under the swatch that opened
        // it.
        let line = ui.map(ui.flex, ui.div());
        ui.set_style(&line, ui.found.justify_content, END);
        return ui.child(line, block);
    }
    let hues = Track::Stops((0..=6).map(|step| hsla(step as f32 / 6.0, 1.0, 0.5, 1.0)).collect());
    let block = ui.child(
        block,
        picker_row(ui, "Hue", &format!("{:.0}°", hue * 360.0), ui.slider(theme_editor::PICKER[0], hue, PICKER_SLIDER, &hues)),
    );
    let saturations = Track::Stops(vec![hsla(hue, 0.0, lightness, 1.0), hsla(hue, 1.0, lightness, 1.0)]);
    let block = ui.child(
        block,
        picker_row(ui, "Saturation", &percent(saturation), ui.slider(theme_editor::PICKER[1], saturation, PICKER_SLIDER, &saturations)),
    );
    let lights = Track::Stops(vec![hsla(hue, saturation, 0.0, 1.0), hsla(hue, saturation, 0.5, 1.0), hsla(hue, saturation, 1.0, 1.0)]);
    let block = ui.child(
        block,
        picker_row(ui, "Lightness", &percent(lightness), ui.slider(theme_editor::PICKER[2], lightness, PICKER_SLIDER, &lights)),
    );
    if theme_editor::solid(picker.path) {
        return block;
    }
    ui.child(block, opacity())
}

/// A colour of the theme: what it is for, its swatch and its field, and
/// under them its sliders while it is the one being picked.
fn colour_row(ui: &Builders, view: &View, theme: &ThemeEntry, title: &str, detail: &str, path: &'static str) -> Div {
    let own = theme_editor::colour_at(&view.manifest, path);
    let shown = own.or_else(|| fallback(theme, path));
    let key = intern(&format!("{HEX}{path}"));
    // A field being typed in keeps what is typed.
    super::super::field::set_text(key, &shown.map(crate::theme_edit::hex).unwrap_or_default());
    let words = ui.words(title, detail);
    ui.fill(&words);
    let row = ui.child(ui.row(10.0), words);
    let row = ui.child(row, ui.reset(path, own.is_some() && theme_editor::optional(path)));
    let picked = view.picker.filter(|picker| picker.path == path);
    let row = ui.child(row, ui.swatch(path, shown, picked.is_some(), Action::PickColour { path }));
    let row = ui.child(row, ui.theme_field(key, "#rrggbb", HEX_FIELD));
    match picked {
        Some(picked) => ui.child(ui.child(ui.column(12.0), row), picker(ui, &picked, shown)),
        None => row,
    }
}

/// A number of the theme: what it is, its slider and what it is at.
fn number_row(ui: &Builders, view: &View, number: &Number, title: &str, detail: &str, at: &str) -> Div {
    let words = ui.words(title, detail);
    ui.fill(&words);
    let row = ui.child(ui.row(10.0), words);
    let set = crate::theme_edit::value(&view.manifest, number.path).is_some();
    let row = ui.child(row, ui.reset(number.path, set));
    let range = (number.low, number.high, number.step);
    let row = ui.child(row, ui.scale(number.key, number.value(&view.manifest), range, SLIDER, &Track::Level, theme_editor::slid_to));
    ui.child(row, ui.value(at, VALUE))
}

/// Words beside a dropdown, which sets `path` to what `values` gives the
/// option taken.
fn choice_row(ui: &Builders, title: &str, detail: &str, path: &'static str, options: &[String], chosen: usize, values: &[Option<String>]) -> Div {
    // Taffy's JustifyContent::FlexEnd.
    const END: u8 = 3;
    let select = Select { key: intern(&format!("theme-choice-{path}")), options, chosen: Some(chosen), width: CONTROL, floats: true };
    let take = |index: usize| Action::ThemeSet { path, value: values.get(index).cloned().flatten() };
    let words = ui.words(title, detail);
    ui.fill(&words);
    let row = ui.child(ui.row(16.0), words);
    match ui.select(&select, &take) {
        Some((button, None)) => ui.child(row, button),
        // Where it cannot float: under its button, at the row's end.
        Some((button, Some(list))) => {
            let line = ui.map(ui.flex, ui.div());
            ui.set_style(&line, ui.found.justify_content, END);
            ui.child(ui.child(ui.column(8.0), ui.child(row, button)), ui.child(line, list))
        }
        None => ui.child(row, ui.small(options.get(chosen).map_or("", String::as_str))),
    }
}

/// A question asked in a row's place: what would be done, the button that
/// does it and the one that does not.
fn asked_row(ui: &Builders, title: &str, label: &str, action: Action) -> Div {
    let words = ui.words(title, "");
    ui.fill(&words);
    let row = ui.child(ui.row(8.0), words);
    let keep = ui.button("protonncord-theme-keep", "Keep", Action::Keep);
    let row = ui.child(row, ui.child_button(ui.map(ui.flex, ui.div()), keep));
    let go = ui.primary("protonncord-theme-go", label, action);
    ui.child(row, ui.child_button(ui.map(ui.flex, ui.div()), go))
}

/// The theme's main colours, and the parts of Phoenix by name.
fn colours_tab(ui: &Builders, view: &View, theme: &ThemeEntry) -> Vec<Div> {
    let colour = |title: &str, detail: &str, path: &'static str| colour_row(ui, view, theme, title, detail, path);
    let main = if view.manifest.get("palette").is_some_and(Value::is_object) {
        // A background of middling lightness is used darker or lighter
        // than it was given: the row says so, with what it became.
        let given = theme_editor::colour_at(&view.manifest, "palette.background");
        let used = theme.colour("background-base-lowest");
        let moved = match (given, used) {
            (Some(given), Some(used)) if far_apart(given, used) => Some(format!(
                "Shown {}, as {}, so that text can be read on it",
                if lightness_of(used) < lightness_of(given) { "darker" } else { "lighter" },
                crate::theme_edit::hex(used | 0xff)
            )),
            _ => None,
        };
        let rows = vec![
            colour("Background", moved.as_deref().unwrap_or_default(), "palette.background"),
            colour("Accent", "", "palette.accent"),
            colour("Text", "", "palette.text"),
        ];
        section(ui, Some(("Main colours", "")), rows)
    } else {
        let row = if asked() == Some(Asked::Remake) {
            let title = match theme.colors.len() {
                1 => "Replace its one colour?".to_owned(),
                named => format!("Replace its {named} colours?"),
            };
            asked_row(ui, &title, "Replace", Action::RemakeTheme)
        } else {
            ui.header("Make it from three colours", "", ui.button("protonncord-theme-remake", "Remake", Action::Ask(Asked::Remake)))
        };
        section(ui, Some(("Main colours", "")), vec![row])
    };
    let mut parts: Vec<Div> = PARTS.iter().map(|(title, token)| colour(title, "", intern(&format!("colors.{token}")))).collect();
    parts.push(colour("Gradient theme panels", "", "panels"));
    vec![main, section(ui, Some(("Parts", "")), parts)]
}

/// A colour's lightness, 0 to 1: the mean of its strongest and weakest
/// channel.
fn lightness_of(colour: u32) -> f32 {
    let [red, green, blue, _] = colour.to_be_bytes();
    (f32::from(red.max(green).max(blue)) + f32::from(red.min(green).min(blue))) / 510.0
}

/// Whether two colours are further apart than a recipe's rounding puts
/// them: one of them was moved.
fn far_apart(one: u32, other: u32) -> bool {
    let (one, other) = (one.to_be_bytes(), other.to_be_bytes());
    (0..3).any(|channel| one[channel].abs_diff(other[channel]) > 6)
}

/// Every colour Phoenix has, searched and listed a few at a time.
fn every_tab(ui: &Builders, view: &mut View, theme: &ThemeEntry, id: &'static str) -> Vec<Div> {
    let search = ui.field(TOKEN_SEARCH, "Search every colour", false, false, SEARCH_WIDTH);
    ui.fill(&search);
    let top = ui.child(ui.row(12.0), search);
    let group = GROUP.load(AtomicOrdering::Acquire).min(GROUPS.len() - 1);
    let groups: Vec<String> = GROUPS.iter().map(|group| (*group).to_owned()).collect();
    let select = Select { key: TOKEN_GROUP, options: &groups, chosen: Some(group), width: 240.0, floats: true };
    let top = match ui.select(&select, |index| Action::TokenGroup(index as u8)) {
        Some((button, None)) => ui.child(top, button),
        // Where it cannot float: under the row.
        Some((button, Some(list))) => ui.child(ui.child(ui.column(8.0), ui.child(top, button)), list),
        None => top,
    };
    let query = super::super::field::text(TOKEN_SEARCH);
    let own = view.manifest.get("colors").and_then(Value::as_object);
    let mut tokens: BTreeSet<&str> = crate::palette::token_names().collect();
    tokens.extend(own.into_iter().flat_map(|own| own.keys()).map(String::as_str));
    let listed: Vec<&str> = tokens
        .into_iter()
        .filter(|token| match group {
            0 => true,
            1 => own.is_some_and(|own| own.contains_key(*token)),
            group => group_of(token) == group - 2,
        })
        .filter(|token| found_in(&[*token], &query))
        .collect();
    let total = listed.len();
    let (visible, changed) = BROWSE.lock().unwrap_or_else(PoisonError::into_inner).visible(id, query, total);
    if changed {
        view.picker = None;
        theme_editor::with(|editing| editing.picker = None);
    }
    if visible == 0 {
        return vec![top, ui.words("Nothing found", "")];
    }
    let rows = listed[..visible].iter().map(|token| colour_row(ui, view, theme, token, "", intern(&format!("colors.{token}")))).collect();
    let line = ui.small(&format!("Showing {visible} of {total}"));
    let footer = if total > BATCH {
        // Keep the button's identity when the last batch is shown so that
        // keyboard users do not lose focus when they reach the end.
        let (label, action) = if visible < total {
            ("Show more colours", Action::MoreTokens)
        } else {
            ("Show fewer colours", Action::FewerTokens)
        };
        let more = ui.button("theme-tokens-more", label, action);
        ui.child_button(ui.child(ui.row(12.0), line), more)
    } else {
        line
    };
    vec![top, section(ui, None, rows), footer]
}

/// Corners, shadows, the size of text and how strong colours are, and the
/// fonts.
fn shape_tab(ui: &Builders, view: &View, theme: &ThemeEntry) -> Vec<Div> {
    let manifest = &view.manifest;
    let percent = |number: &Number| format!("{:.0}%", number.value(manifest) * 100.0);
    let radius = &NUMBERS[theme_editor::RADIUS];
    let corners = match manifest.get("radius") {
        Some(Value::String(cap)) => format!("At most {cap}"),
        _ => {
            let scale = radius.value(manifest);
            if scale < 0.01 {
                "Square".to_owned()
            } else if (scale - 1.0).abs() < 0.01 {
                "Default".to_owned()
            } else {
                format!("× {scale:.2}")
            }
        }
    };
    let mut shape = vec![number_row(ui, view, radius, "Corners", "", &corners)];
    let shadows = match manifest.get("shadows") {
        None | Some(Value::Bool(true)) => 0,
        Some(Value::String(colour)) if !colour.eq_ignore_ascii_case("none") => 2,
        Some(_) => 1,
    };
    let options = ["Default", "None", "Coloured"].map(str::to_owned);
    let values = [None, Some("false".to_owned()), Some("\"#000000cc\"".to_owned())];
    shape.push(choice_row(ui, "Shadows", "", "shadows", &options, shadows, &values));
    if shadows == 2 {
        shape.push(colour_row(ui, view, theme, "Shadow colour", "", "shadows"));
    }
    let size = &NUMBERS[theme_editor::TEXT_SIZE];
    shape.push(number_row(ui, view, size, "Text size", "", &percent(size)));
    let saturation = &NUMBERS[theme_editor::SATURATION];
    shape.push(number_row(ui, view, saturation, "Saturation", "", &percent(saturation)));
    if !manifest.get("palette").is_some_and(Value::is_object) {
        let bases = ["The account's", "Dark", "Darker", "Midnight", "Light"].map(str::to_owned);
        let values = [None, Some("\"dark\""), Some("\"darker\""), Some("\"midnight\""), Some("\"light\"")].map(|value| value.map(str::to_owned));
        let chosen = match manifest.get("base").and_then(Value::as_str).map(str::to_ascii_lowercase).as_deref() {
            Some("dark") => 1,
            Some("darker") => 2,
            Some("midnight") => 3,
            Some("light") => 4,
            _ => 0,
        };
        shape.push(choice_row(ui, "Based on", "", "base", &bases, chosen, &values));
    }

    let families = families();
    let font = |title: &str, detail: &str, path: &'static str| {
        let current = crate::theme_edit::value(manifest, path).and_then(Value::as_str).unwrap_or_default();
        let (names, options, chosen) = fonts_from(&families, current, "Default");
        let values: Vec<Option<String>> = names.iter().map(|name| (!name.is_empty()).then(|| Value::from(name.as_str()).to_string())).collect();
        choice_row(ui, title, detail, path, &options, chosen, &values)
    };
    let fonts = vec![
        font("Text", "", "fonts.text"),
        font("Headings", "", "fonts.headings"),
        font("Code", "", "fonts.code"),
    ];
    vec![section(ui, None, shape), section(ui, Some(("Fonts", "")), fonts)]
}

/// The image behind Phoenix, and how it is shown.
fn background_tab(ui: &Builders, view: &View, theme: &ThemeEntry) -> Vec<Div> {
    let manifest = &view.manifest;
    let image = crate::theme_edit::value(manifest, "background.image").and_then(Value::as_str).filter(|image| !image.trim().is_empty());
    let failure = theme.background.as_ref().and_then(|background| crate::backdrop::failure(&background.path));
    let line = match (image, failure) {
        (None, _) => String::new(),
        (Some(image), Some(error)) => format!("{image} could not be shown: {error}"),
        (Some(image), None) => image.to_owned(),
    };
    let words = ui.words("Image", &line);
    ui.fill(&words);
    let row = ui.child(ui.row(8.0), words);
    let row = if image.is_some() {
        let remove = ui.button("protonncord-theme-image-remove", "Remove", Action::ThemeSet { path: "background", value: None });
        ui.child(row, ui.child_button(ui.map(ui.flex, ui.div()), remove))
    } else {
        row
    };
    let choose = ui.button("protonncord-theme-image-choose", if image.is_some() { "Change" } else { "Choose image" }, Action::ChooseImage);
    let mut rows = vec![ui.child(row, ui.child_button(ui.map(ui.flex, ui.div()), choose))];
    if image.is_some() {
        let fits = ["Cover", "Contain", "Stretch", "Tile"].map(str::to_owned);
        let values = [None, Some("\"contain\""), Some("\"stretch\""), Some("\"tile\"")].map(|value| value.map(str::to_owned));
        let fit = match crate::theme_edit::value(manifest, "background.fit").and_then(Value::as_str).map(str::to_ascii_lowercase).as_deref() {
            Some("contain") => 1,
            Some("stretch") => 2,
            Some("tile") => 3,
            _ => 0,
        };
        rows.push(choice_row(ui, "Fit", "", "background.fit", &fits, fit, &values));
        let percent = |number: &Number| format!("{:.0}%", number.value(manifest) * 100.0);
        let strength = &NUMBERS[theme_editor::IMAGE_OPACITY];
        rows.push(number_row(ui, view, strength, "Image opacity", "", &percent(strength)));
        let dim = &NUMBERS[theme_editor::IMAGE_DIM];
        rows.push(number_row(ui, view, dim, "Dim", "", &percent(dim)));
        let panels = &NUMBERS[theme_editor::IMAGE_SURFACES];
        rows.push(number_row(ui, view, panels, "Panel opacity", "", &percent(panels)));
    }
    vec![section(ui, None, rows)]
}

/// The editor for the theme `id`: Phoenix in it with its switch, as on a
/// plugin's page, then its parts, and last what is done with it as a whole.
pub(super) fn page(ui: &Builders, root: Rows, id: &'static str, catalog: &crate::settings::Catalog) -> Rows {
    const BACK: &str = "protonncord-theme-back";
    let top = |name: &str| page_top(ui, BACK, Page::Themes, name);
    if theme_editor::editing() != Some(id) {
        reset_token_browse();
        if let Err(error) = theme_editor::open(id) {
            // Of what is no theme, the list says what it is instead.
            let error = catalog.theme_by_id(id).and_then(|theme| theme.error.clone()).unwrap_or(error);
            let root = root.with(top(id)).with(problem_card(ui, ("", error, tone::problem())));
            // What was put in the folder and is not there to be edited.
            return if catalog.theme_by_id(id).is_some() { root.with(whole(ui, id, false)) } else { root };
        }
    }
    let view = theme_editor::with(|editing| View { manifest: editing.manifest.clone(), picker: editing.picker, tab: editing.tab.min(TABS.len() - 1) });
    let (Some(mut view), Some(theme)) = (view, catalog.theme_by_id(id)) else {
        return root.with(top(id)).with(ui.words("This theme is no longer installed", ""));
    };
    let name = view.manifest.get("name").and_then(Value::as_str).unwrap_or(id);
    super::super::field::set_text(theme_editor::NAME, name);
    let active = catalog.active_theme.as_deref() == Some(id);
    // Its name is the page's title, and is changed there.
    let field = ui.theme_field(theme_editor::NAME, "Name", NAME_FIELD);
    let room = ui.map(ui.flex, ui.div());
    ui.fill(&room);
    let back = ui.icon(BACK, "ArrowLargeLeft", "Back", Action::Show(Page::Themes));
    let mut top = [back, field, room].into_iter().fold(ui.top_row(8.0), |top, part| ui.child(top, part));
    // One that cannot be used can still be switched off.
    if active || theme.error.is_none() {
        top = ui.child(top, ui.toggle(&format!("protonncord-theme-{id}"), active, Action::ToggleTheme { id: id.to_owned() }));
    }
    let mut root = root.with(top);
    if let Some(error) = &theme.error {
        root = root.with(problem_card(ui, ("", error.clone(), tone::problem())));
    }
    if let Some(unknown) = unknown_colours(theme) {
        root = root.with(problem_card(ui, ("", unknown, tone::waiting())));
    }
    root = root.with(ui.preview(&Preview::of(Some(theme))));

    let tabs = ui.map(ui.flex, ui.div());
    ui.gap(&tabs, 8.0);
    let tabs = TABS.iter().enumerate().fold(tabs, |tabs, (index, label)| {
        ui.child(tabs, ui.chip(&format!("protonncord-theme-tab-{index}"), label, index == view.tab, Action::ThemeTab(index as u8)))
    });
    root = root.with(tabs);
    let shown = match view.tab {
        0 => colours_tab(ui, &view, theme),
        1 => every_tab(ui, &mut view, theme, id),
        2 => shape_tab(ui, &view, theme),
        _ => background_tab(ui, &view, theme),
    };
    shown.into_iter().fold(root, Rows::with).with(whole(ui, id, true))
}

/// The colours the theme names that Phoenix does not have: misspelt, most
/// likely.
fn unknown_colours(theme: &ThemeEntry) -> Option<String> {
    let unknown = crate::palette::unknown_tokens(theme.colors.keys());
    match unknown.as_slice() {
        [] => None,
        [one] => Some(format!("Discord has no colour called {one}")),
        some => Some(format!("Discord has no colours called {}", join(some))),
    }
}

/// What is done with the theme as a whole; one that could not be read is
/// only there to be looked at in its folder and removed.
fn whole(ui: &Builders, id: &'static str, readable: bool) -> Div {
    let row = ui.map(ui.flex, ui.div());
    ui.gap(&row, 8.0);
    let button = |row: Div, key: &str, label: &str, action: Action| ui.child_button(row, ui.button(&format!("protonncord-theme-{key}"), label, action));
    let row = if readable {
        let row = button(row, "duplicate", "Duplicate", Action::DuplicateTheme { id: id.to_owned() });
        button(row, "export", "Export", Action::ExportTheme { id: id.to_owned() })
    } else {
        row
    };
    let row = button(row, "folder", "Open folder", Action::OpenFolder(Folder::Theme(id)));
    button(row, "remove", "Move to Recycle Bin", Action::RemoveTheme { id: id.to_owned() })
}

#[cfg(test)]
mod tests {
    use super::{BATCH, TokenBrowse, fonts_from};

    #[test]
    fn a_font_that_is_gone_is_still_the_one_chosen() {
        let families = ["Arial", "Consolas"].map(str::to_owned);
        let (names, shown, chosen) = fonts_from(&families, "", "Default");
        assert_eq!((names[0].as_str(), shown[0].as_str(), names.len(), chosen), ("", "Default", 3, 0));
        let (names, _, chosen) = fonts_from(&families, " consolas ", "Default");
        assert_eq!(names[chosen], "Consolas");
        let (names, shown, chosen) = fonts_from(&families, "Old Font", "Default");
        assert_eq!((names[chosen].as_str(), shown[chosen].as_str()), ("Old Font", "Old Font (not installed)"));
    }

    #[test]
    fn browsing_expands_until_all_matches_fit_and_new_filters_start_over() {
        let mut browse = TokenBrowse::new();
        let total = 2 * BATCH + 1;
        assert_eq!(browse.visible("theme", String::new(), total), (BATCH, true));
        browse.show_more();
        assert_eq!(browse.visible("theme", String::new(), total), (2 * BATCH, false));
        browse.show_more();
        assert_eq!(browse.visible("theme", String::new(), total), (total, false));
        assert_eq!(browse.visible("theme", "chat".into(), total), (BATCH, true));
        browse.show_more();
        assert_eq!(browse.visible("another", "chat".into(), total), (BATCH, true));
    }
}
