//! A whole theme from a few colours.
//!
//! Phoenix has about 750 colour tokens, and a theme reads as one thing only
//! when most of them agree. `palette` in a `theme.json` names two or three
//! colours instead, the `background`, the `accent` and, if wanted, the
//! `text`, and every token is worked out from those: this is what the
//! theme editor on the Themes page writes, and what the themes that come
//! with ProtonnCord were made by.
//!
//! The colours are worked out in OKLCH, where a step in lightness looks
//! the same size whatever the hue. The background gives six surfaces, each
//! a step above the last (below it and up to white for a light theme), a
//! sunken one and the colours of borders and of rows under the mouse. Text
//! comes in four strengths, each kept readable (4.5:1) on every surface,
//! on a sunken one and on a row that is lit. The accent is the colour of
//! buttons and switches, with whichever of a dark and a light colour
//! writes better on it; a readable shade of it is the colour of links and
//! of the accent used as text, and a deeper one lies under white text.
//!
//! Phoenix's own theme is the list of tokens and what each is for: a token
//! Phoenix has in a grey gets the grey of this theme that lies where
//! Phoenix's did among its surfaces and its text, one it has in its
//! blurple gets the accent at that lightness, and what is neither (the
//! green of Online, the red of a warning, syntax colours, Nitro's) keeps
//! Phoenix's colour, moved only as far as it takes to be read on this
//! theme's surfaces.

use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex, PoisonError},
};

/// The colours a theme is made from, each packed `0xRRGGBBAA`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Recipe {
    pub(crate) background: u32,
    pub(crate) accent: u32,
    pub(crate) text: Option<u32>,
}

/// Red, green and blue, each 0 to 255.
type Rgb = [f32; 3];
/// Lightness (0 to 1), chroma and hue (degrees), in OKLCH.
type Lch = [f32; 3];

/// A background at least this light makes a light theme.
const LIGHT_FROM: f32 = 0.62;
/// The lightest ground a dark theme has, and the darkest of a light one:
/// between them neither light nor dark text can be read on every surface.
const DARKEST_LIGHT: f32 = 0.74;
const LIGHTEST_DARK: f32 = 0.34;
/// How far each surface is above the ground.
const RISE_DARK: [f32; 6] = [0.0, 0.035, 0.063, 0.095, 0.127, 0.160];
const RISE_LIGHT: [f32; 6] = [0.0, 0.022, 0.03, 0.04, 0.048, 0.056];
/// The least a dark theme's surfaces are: over a ground near black a
/// raised one still has to show.
const FLOOR: [f32; 6] = [0.0, 0.0, 0.0, 0.13, 0.17, 0.20];
/// Text is this readable, and a shape that is not text this.
const TEXT: f32 = 4.5;
const SHAPE: f32 = 3.0;
/// A little over each, so that rounding to eight bits does not undo it.
const MARGIN: f32 = 1.03;

fn linear(channel: f32) -> f32 {
    let channel = channel / 255.0;
    if channel <= 0.04045 { channel / 12.92 } else { ((channel + 0.055) / 1.055).powf(2.4) }
}

fn encoded(linear: f32) -> f32 {
    let channel = if linear <= 0.003_130_8 { 12.92 * linear } else { 1.055 * linear.powf(1.0 / 2.4) - 0.055 };
    channel * 255.0
}

fn to_lch(rgb: Rgb) -> Lch {
    let [red, green, blue] = rgb.map(linear);
    let l = (0.412_221_46 * red + 0.536_332_55 * green + 0.051_445_995 * blue).cbrt();
    let m = (0.211_903_5 * red + 0.680_699_5 * green + 0.107_396_96 * blue).cbrt();
    let s = (0.088_302_46 * red + 0.281_718_85 * green + 0.629_978_7 * blue).cbrt();
    let lightness = 0.210_454_26 * l + 0.793_617_8 * m - 0.004_072_047 * s;
    let a = 1.977_998_5 * l - 2.428_592_2 * m + 0.450_593_7 * s;
    let b = 0.025_904_037 * l + 0.782_771_77 * m - 0.808_675_77 * s;
    [lightness, a.hypot(b), b.atan2(a).to_degrees().rem_euclid(360.0)]
}

/// The colour in sRGB; one sRGB has no room for loses chroma until it has.
fn from_lch([lightness, chroma, hue]: Lch) -> Rgb {
    let lightness = lightness.clamp(0.0, 1.0);
    let (sin, cos) = hue.to_radians().sin_cos();
    for step in 0..60 {
        let chroma = chroma * (1.0 - step as f32 / 60.0);
        let (a, b) = (chroma * cos, chroma * sin);
        let l = (lightness + 0.396_337_78 * a + 0.215_803_76 * b).powi(3);
        let m = (lightness - 0.105_561_346 * a - 0.063_854_17 * b).powi(3);
        let s = (lightness - 0.089_484_18 * a - 1.291_485_5 * b).powi(3);
        let linear = [
            4.076_741_7 * l - 3.307_711_6 * m + 0.230_969_94 * s,
            -1.268_438 * l + 2.609_757_4 * m - 0.341_319_38 * s,
            -0.004_196_086_3 * l - 0.703_418_6 * m + 1.707_614_7 * s,
        ];
        if linear.iter().all(|value| (-0.0005..=1.0005).contains(value)) {
            return linear.map(|value| encoded(value.clamp(0.0, 1.0)));
        }
    }
    [encoded(lightness.powi(3)); 3]
}

fn luminance(rgb: Rgb) -> f32 {
    let [red, green, blue] = rgb.map(linear);
    0.2126 * red + 0.7152 * green + 0.0722 * blue
}

/// How far apart two colours are to the eye, 1 (alike) to 21, as WCAG has
/// it.
pub(crate) fn contrast(one: Rgb, other: Rgb) -> f32 {
    let (one, other) = (luminance(one), luminance(other));
    (one.max(other) + 0.05) / (one.min(other) + 0.05)
}

pub(crate) fn rgb_of(rgba: u32) -> Rgb {
    [24, 16, 8].map(|shift| f32::from((rgba >> shift) as u8))
}

fn packed(rgb: Rgb, alpha: u8) -> u32 {
    let [red, green, blue] = rgb.map(|channel| channel.round().clamp(0.0, 255.0) as u32);
    red << 24 | green << 16 | blue << 8 | u32::from(alpha)
}

/// Hue (degrees), saturation and lightness (each 0 to 100) as CSS has them.
fn hsl(rgb: Rgb) -> [f32; 3] {
    let [red, green, blue] = rgb.map(|channel| channel / 255.0);
    let (most, least) = (red.max(green).max(blue), red.min(green).min(blue));
    let lightness = (most + least) / 2.0;
    let spread = most - least;
    if spread <= f32::EPSILON {
        return [0.0, 0.0, lightness * 100.0];
    }
    let saturation = spread / (1.0 - (2.0 * lightness - 1.0).abs());
    let hue = if most == red {
        ((green - blue) / spread).rem_euclid(6.0)
    } else if most == green {
        (blue - red) / spread + 2.0
    } else {
        (red - green) / spread + 4.0
    };
    [hue * 60.0, saturation * 100.0, lightness * 100.0]
}

/// `colour` a step lighter or darker at a time, until it is `ratio`
/// against every one of `grounds` or there is no lighter or darker.
fn readable(colour: Lch, grounds: &[Rgb], ratio: f32, lighter: bool) -> Lch {
    let [mut lightness, chroma, hue] = colour;
    for _ in 0..100 {
        let rgb = from_lch([lightness, chroma, hue]);
        if grounds.iter().all(|&ground| contrast(rgb, ground) >= ratio * MARGIN) {
            break;
        }
        lightness = (lightness + if lighter { 0.01 } else { -0.01 }).clamp(0.0, 1.0);
    }
    [lightness, chroma, hue]
}

/// `colour` moved away from `ground`'s lightness until it is `ratio`
/// against it, and the other way where that runs out first.
fn apart(colour: Lch, ground: Rgb, ratio: f32) -> Lch {
    let lighter = colour[0] >= to_lch(ground)[0];
    let moved = readable(colour, &[ground], ratio, lighter);
    if contrast(from_lch(moved), ground) >= ratio { moved } else { readable(colour, &[ground], ratio, !lighter) }
}

/// `top`, `share` of it seen, over `under`.
fn laid(top: Rgb, share: f32, under: Rgb) -> Rgb {
    [0, 1, 2].map(|channel| top[channel] * share + under[channel] * (1.0 - share))
}

/// The hue `share` of the way from one to another, the short way round.
fn between(from: f32, to: f32, share: f32) -> f32 {
    let turn = (to - from + 180.0).rem_euclid(360.0) - 180.0;
    (from + turn * share).rem_euclid(360.0)
}

/// The colours a theme has by name, before they are given to tokens.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Name {
    S0,
    S1,
    S2,
    S3,
    S4,
    S5,
    /// Lower than the ground: a box sunk into it.
    Sunk,
    /// What Phoenix has in black, and in white.
    Ink,
    Paper,
    /// Borders and rows under the mouse, which Phoenix sees through.
    Overlay,
    /// A scrollbar's thumb.
    Thumb,
    Text,
    Strong,
    Subtle,
    Muted,
    Placeholder,
    /// The accent as text and as a line: links, icons, the focus ring.
    Accent,
    /// Lighter still: the text of a mention.
    AccentSoft,
    Button,
    ButtonHover,
    ButtonActive,
    OnButton,
    /// The accent under the interface's white text.
    Fill,
    FillActive,
    Switch,
    Knob,
}

const NAMES: usize = Name::Knob as usize + 1;

/// A theme's named colours.
struct Named {
    colours: [Lch; NAMES],
    dark: bool,
    /// The accent's chroma and hue, for the shades of it between.
    brand: [f32; 2],
}

impl Named {
    fn lch(&self, name: Name) -> Lch {
        self.colours[name as usize]
    }

    fn rgb(&self, name: Name) -> Rgb {
        from_lch(self.lch(name))
    }
}

/// Whether the recipe makes a dark theme: one with light text.
pub(crate) fn dark(recipe: &Recipe) -> bool {
    to_lch(rgb_of(recipe.background))[0] < LIGHT_FROM
}

fn named(recipe: &Recipe) -> Named {
    use Name::*;
    let [lightness, chroma, hue] = to_lch(rgb_of(recipe.background));
    let dark = lightness < LIGHT_FROM;
    let chroma = chroma.min(0.10);
    let mut colours = [[0.0; 3]; NAMES];
    let mut set = |name: Name, colour: Lch| colours[name as usize] = colour;
    let surfaces: [Lch; 6] = if dark {
        let ground = lightness.min(LIGHTEST_DARK);
        set(Sunk, [(ground - 0.03).max(0.0), chroma * 0.9, hue]);
        set(Ink, [(ground - 0.09).max(0.0), chroma * 0.5, hue]);
        set(Overlay, [0.74, (chroma * 0.85).min(0.06), hue]);
        set(Thumb, [ground + 0.24, chroma, hue]);
        std::array::from_fn(|step| [(ground + RISE_DARK[step]).max(FLOOR[step]), chroma * (1.0 + 0.06 * step as f32), hue])
    } else {
        let ground = lightness.max(DARKEST_LIGHT);
        set(Sunk, [ground - 0.03, chroma, hue]);
        set(Ink, [0.14, chroma.min(0.02), hue]);
        set(Overlay, [0.60, (chroma * 0.85).min(0.05), hue]);
        set(Thumb, [ground - 0.33, chroma.min(0.04), hue]);
        std::array::from_fn(|step| [(ground + RISE_LIGHT[step]).min(1.0), chroma * (1.0 - 0.1 * step as f32), hue])
    };
    for (name, surface) in [S0, S1, S2, S3, S4, S5].into_iter().zip(surfaces) {
        set(name, surface);
    }
    let sunk = colours[Sunk as usize];
    let overlay = from_lch(colours[Overlay as usize]);
    let mut set = |name: Name, colour: Lch| colours[name as usize] = colour;
    // What text is written on: the surfaces, a sunken box, and a row under
    // the mouse or selected, in the sidebar and in the chat.
    let mut grounds: Vec<Rgb> = surfaces.iter().copied().chain([sunk]).map(from_lch).collect();
    grounds.extend([laid(overlay, 0.24, grounds[0]), laid(overlay, 0.24, grounds[1])]);

    let [written, text_chroma, text_hue] = match recipe.text {
        Some(text) => to_lch(rgb_of(text)),
        None => [if dark { 0.935 } else { 0.27 }, (chroma * 0.3).clamp(0.006, 0.02), hue],
    };
    // Fainter text is further towards the ground.
    let (fainter, steps) = if dark { (-1.0, [0.09, 0.19, 0.265]) } else { (1.0, [0.17, 0.25, 0.27]) };
    let text = readable([written, text_chroma, text_hue], &grounds, TEXT, dark);
    let written = text[0];
    let strong = if dark { (written + 0.05).min(0.985) } else { (written - 0.05).max(0.12) };
    set(Text, text);
    set(Strong, readable([strong, text_chroma * 0.5, text_hue], &grounds, TEXT, dark));
    set(Subtle, readable([written + fainter * steps[0], (text_chroma * 1.6).min(0.04), text_hue], &grounds, TEXT, dark));
    set(Muted, readable([written + fainter * steps[1], (text_chroma * 2.3).min(0.05), between(text_hue, hue, 0.5)], &grounds, TEXT, dark));
    set(Placeholder, readable([written + fainter * steps[2], (text_chroma * 2.3).min(0.05), hue], &grounds, TEXT, dark));
    let paper = if dark { [0.985, text_chroma * 0.4, text_hue] } else { [0.99, chroma.min(0.008), hue] };
    set(Paper, paper);
    let paper = from_lch(paper);

    let [bright, accent_chroma, accent_hue] = to_lch(rgb_of(recipe.accent));
    // A button is the accent itself, written on in whichever of a dark and
    // a light colour reads better there, and moved if neither does.
    let on_dark = [0.20, (accent_chroma * 0.3).min(0.045), accent_hue];
    let on_light = [0.985, (accent_chroma * 0.06).min(0.008), accent_hue];
    let accent = from_lch([bright, accent_chroma, accent_hue]);
    let dark_on_button = contrast(accent, from_lch(on_dark)) >= contrast(accent, from_lch(on_light));
    let on = if dark_on_button { on_dark } else { on_light };
    let on_rgb = [from_lch(on)];
    let button = readable([bright, accent_chroma, accent_hue], &on_rgb, TEXT, dark_on_button);
    set(OnButton, on);
    set(Button, button);
    if dark_on_button {
        set(ButtonHover, [(button[0] + 0.06).min(0.97), accent_chroma * 0.9, accent_hue]);
        set(ButtonActive, readable([button[0] - 0.07, accent_chroma, accent_hue], &on_rgb, TEXT, true));
    } else {
        set(ButtonHover, [button[0] - 0.05, accent_chroma, accent_hue]);
        set(ButtonActive, [button[0] - 0.10, accent_chroma, accent_hue]);
    }
    let as_text = readable([if dark { bright.max(0.78) } else { bright.min(0.50) }, accent_chroma, accent_hue], &grounds, TEXT, dark);
    set(Accent, as_text);
    // A mention is written on the accent, a quarter of it seen over the
    // chat.
    let mention = laid(from_lch(as_text), 0.24, grounds[1]);
    let soft = if dark { [0.93, (accent_chroma * 0.5).min(0.075), accent_hue] } else { [0.36, accent_chroma.min(0.12), accent_hue] };
    let on_mention: Vec<Rgb> = grounds.iter().copied().chain([mention]).collect();
    set(AccentSoft, readable(soft, &on_mention, TEXT, dark));
    let strong = from_lch(colours[Strong as usize]);
    let mut set = |name: Name, colour: Lch| colours[name as usize] = colour;
    let mut light_text = vec![paper, [255.0; 3]];
    if dark {
        light_text.push(strong);
    }
    let fill = readable([bright.min(0.52), accent_chroma * 0.9, accent_hue], &light_text, TEXT, false);
    set(Fill, fill);
    set(FillActive, [fill[0] - 0.06, fill[1], accent_hue]);
    // A switch that is on stands out from the card it is on, and its knob
    // from the switch.
    let switch = apart(button, from_lch(surfaces[3]), SHAPE);
    let switched = from_lch(switch);
    let knob = if contrast(from_lch(on), switched) >= SHAPE {
        on
    } else if contrast(from_lch(on_dark), switched) >= contrast(from_lch(on_light), switched) {
        on_dark
    } else {
        on_light
    };
    set(Switch, switch);
    set(Knob, knob);
    let thumb = readable(colours[Thumb as usize], &[from_lch(surfaces[0])], 2.0, dark);
    colours[Thumb as usize] = thumb;
    Named { colours, dark, brand: [accent_chroma, accent_hue] }
}

/// Tokens whose blue is not the brand's: Nitro, quests, charts by
/// category, syntax colours.
const KEEP: [&str; 16] = [
    "nitro-",
    "global-banner-nitro",
    "quest-home-tab-gradient-indigo",
    "quest-home-tab-gradient-bright-blue",
    "expressive-gradient-nitro",
    "ansi-",
    "chart-categorical",
    "premium-",
    "text-code",
    "steam-",
    "badge-premium",
    "redesign-button-premium",
    "badge-rare",
    "expressive-gradient-blue",
    "hexagon-campaign",
    "mobile-",
];

/// The shades of the accent: Phoenix's lightness of its blurple (0 to
/// 100), the lightness that stands for it and how much of the accent's
/// chroma it has.
const BRAND: [[f32; 3]; 15] = [
    [9.0, 0.22, 0.45],
    [14.0, 0.26, 0.5],
    [20.0, 0.30, 0.6],
    [31.0, 0.38, 0.75],
    [37.0, 0.42, 0.8],
    [43.0, 0.46, 0.85],
    [50.0, 0.52, 0.9],
    [54.0, 0.56, 0.95],
    [65.0, 0.66, 1.0],
    [67.0, 0.68, 1.0],
    [77.0, 0.78, 1.0],
    [80.0, 0.81, 0.95],
    [87.0, 0.87, 0.7],
    [90.0, 0.90, 0.55],
    [95.0, 0.94, 0.35],
];

/// The token of Phoenix's whose grey says where each named colour lies
/// among Phoenix's greys.
const ANCHORS: [(&str, Name); 13] = [
    ("background-secondary-alt", Name::Sunk),
    ("background-base-lowest", Name::S0),
    ("background-base-lower", Name::S1),
    ("background-base-low", Name::S2),
    ("background-surface-high", Name::S3),
    ("background-surface-higher", Name::S4),
    ("background-surface-highest", Name::S5),
    ("scrollbar-thin-thumb", Name::Thumb),
    ("input-placeholder-text-default", Name::Placeholder),
    ("text-muted", Name::Muted),
    ("text-subtle", Name::Subtle),
    ("text-default", Name::Text),
    ("text-strong", Name::Strong),
];

/// The six surfaces, lowest first.
pub(crate) const SURFACES: [&str; 6] = [
    "background-base-lowest",
    "background-base-lower",
    "background-base-low",
    "background-surface-high",
    "background-surface-higher",
    "background-surface-highest",
];

/// The tokens that are given a named colour whatever grey or blurple
/// Phoenix has them in.
const GIVEN: [(Name, &[&str]); 25] = [
    (Name::S0, &["background-base-lowest", "user-profile-gradient-background", "user-profile-note-background-focus", "scrollbar-auto-scrollbar-color-track"]),
    (Name::S1, &["background-base-lower", "chat-background", "channel-background-default", "panel-bg", "standalone-channel-content-background"]),
    (Name::S2, &["background-base-low", "tab-bar-background", "share-chat-input-background", "voice-channel-user-limit-background"]),
    (
        Name::S3,
        &[
            "background-surface-high",
            "bg-surface-raised",
            "chat-background-default",
            "card-background-default",
            "modal-background",
            "modal-footer-background",
            "embed-background",
            "embed-background-alternate",
            "chat-banner-bg",
            "channeltextarea-background",
        ],
    ),
    (Name::S4, &["background-surface-higher"]),
    (
        Name::S5,
        &[
            "background-surface-highest",
            "custom-status-bubble-bg",
            "user-profile-overlay-background",
            "user-profile-toolbar-background",
            "user-profile-activity-toolbar-background",
            "background-accent",
        ],
    ),
    (Name::Sunk, &["background-secondary-alt", "redesign-chat-input-background", "spoiler-revealed-background"]),
    (Name::Text, &["text-default", "icon-default", "input-text-default", "input-text-error-default"]),
    (
        Name::Strong,
        &[
            "text-strong",
            "icon-strong",
            "interactive-text-hover",
            "interactive-icon-hover",
            "interactive-text-active",
            "interactive-icon-active",
            "redesign-channel-name-text",
        ],
    ),
    (
        Name::Muted,
        &[
            "text-muted",
            "icon-muted",
            "channels-default",
            "channel-icon",
            "chat-text-muted",
            "redesign-channel-name-muted-text",
            "textbox-markdown-syntax",
            "text-code-comment",
        ],
    ),
    (Name::Subtle, &["text-subtle", "icon-subtle", "interactive-text-default", "interactive-icon-default"]),
    (Name::Placeholder, &["input-placeholder-text-default", "channel-text-area-placeholder"]),
    (
        Name::Accent,
        &[
            "text-link",
            "icon-link",
            "text-brand",
            "icon-brand",
            "tabs-indicator-default",
            "control-brand-foreground",
            "control-brand-foreground-new",
            "border-focus",
            "input-border-active",
            "slider-indicator-background",
            "progressbar-indicator-background",
            "activity-timebar-progress-background",
            "radio-foreground-active",
            "reaction-border-reacted-default",
            "togglebutton-border-selected",
            "redesign-input-control-selected",
        ],
    ),
    (Name::AccentSoft, &["mention-foreground", "reaction-text-reacted-default"]),
    (
        Name::Button,
        &[
            "switch-thumb-icon-active",
            "control-primary-background-default",
            "checkbox-background-selected-default",
            "radio-background-selected-default",
            "chat-input-send-button-active-background",
            "badge-primary-background",
            "badge-primary-border",
        ],
    ),
    (Name::Switch, &["switch-background-selected-default"]),
    (
        Name::ButtonHover,
        &[
            "control-primary-background-hover",
            "checkbox-background-selected-hover",
            "radio-background-selected-hover",
            "switch-background-selected-hover",
        ],
    ),
    (
        Name::ButtonActive,
        &["control-primary-background-active", "checkbox-background-active", "radio-background-active", "switch-background-active"],
    ),
    (
        Name::OnButton,
        &[
            "control-primary-text-default",
            "control-primary-text-hover",
            "control-primary-text-active",
            "control-primary-icon-default",
            "control-primary-icon-hover",
            "control-primary-icon-active",
            "checkbox-icon-active",
            "radio-thumb-background-active",
            "chat-input-send-button-icon-active-tint",
            "badge-primary-text",
        ],
    ),
    (Name::Knob, &["switch-thumb-background-selected-default"]),
    (
        Name::Fill,
        &[
            "background-brand",
            "interactive-accent-background-hover",
            "interactive-accent-background-selected",
            "button-outline-brand-background-hover",
        ],
    ),
    (Name::FillActive, &["interactive-accent-background-active", "button-outline-brand-border-active"]),
    (Name::Thumb, &["scrollbar-thin-thumb", "scrollbar-auto-thumb", "scrollbar-auto-scrollbar-color-thumb"]),
    // The accent, most of it seen.
    (Name::Accent, &["togglebutton-border-active"]),
    // Phoenix leaves it too faint to read: the theme's, whatever Phoenix
    // has there.
    (Name::Placeholder, &["channel-text-area-placeholder"]),
];

/// The value at `at` along `points`, each a place and the colour there.
fn along(points: &[(f32, Lch)], at: f32) -> Lch {
    let Some(&(first, start)) = points.first() else { return [0.0; 3] };
    if at <= first {
        return start;
    }
    for pair in points.windows(2) {
        let ((from, low), (to, high)) = (pair[0], pair[1]);
        if at <= to {
            let share = (at - from) / (to - from);
            return [low[0] + (high[0] - low[0]) * share, low[1] + (high[1] - low[1]) * share, between(low[2], high[2], share)];
        }
    }
    points[points.len() - 1].1
}

/// Every token of `reference`, one of Phoenix's own themes, in the colours
/// the recipe gives it.
pub(crate) fn colours(recipe: &Recipe, reference: &BTreeMap<String, u32>) -> BTreeMap<String, u32> {
    let named = named(recipe);
    let lightness = |token: &str| reference.get(token).map(|&colour| to_lch(rgb_of(colour))[0]);
    // Where each named grey lies among Phoenix's.
    let mut greys: Vec<(f32, Lch)> = vec![(0.0, named.lch(Name::Ink))];
    let anchored = ANCHORS.iter().filter_map(|&(token, name)| Some((lightness(token)?, named.lch(name))));
    for (at, colour) in anchored.chain([(1.0, named.lch(Name::Paper))]) {
        if greys.iter().all(|&(seen, _)| (at - seen).abs() > 0.004) {
            greys.push((at, colour));
        }
    }
    greys.sort_by(|left, right| left.0.total_cmp(&right.0));
    let [chroma, hue] = named.brand;
    let shades: Vec<(f32, Lch)> = BRAND.iter().map(|&[at, lightness, share]| (at, [lightness, chroma * share, hue])).collect();

    let mut made = BTreeMap::new();
    for (token, &colour) in reference {
        let (rgb, alpha) = (rgb_of(colour), colour as u8);
        let [hue, saturation, lightness] = hsl(rgb);
        let kept = KEEP.iter().any(|prefix| token.starts_with(prefix));
        let own = match colour >> 8 {
            0x00_0000 => named.rgb(Name::Ink),
            0xff_ffff => named.rgb(Name::Paper),
            0x97_979f => named.rgb(Name::Overlay),
            _ if saturation <= 12.0 => from_lch(along(&greys, to_lch(rgb)[0])),
            _ if (222.0..=246.0).contains(&hue) && saturation >= 40.0 && !kept => {
                // Seen through, it is a tint: the bright accent shows best.
                if alpha < 255 { named.rgb(Name::Accent) } else { from_lch(along(&shades, lightness)) }
            }
            _ => rgb,
        };
        made.insert(token.clone(), packed(own, alpha));
    }
    for (index, &(name, tokens)) in GIVEN.iter().enumerate() {
        // The last two are given whatever Phoenix has in their place.
        let always = index + 2 >= GIVEN.len();
        let anchor = ANCHORS.iter().find(|&&(_, anchored)| anchored == name).and_then(|&(token, _)| lightness(token));
        for &token in tokens {
            let Some(&was) = reference.get(token) else { continue };
            // A grey of Phoenix's is given the named one only where it is
            // the grey the name stands for: a light theme has some of
            // these tokens for something else.
            if let (Some(anchor), false) = (anchor, always)
                && (was as u8 != 255 || (to_lch(rgb_of(was))[0] - anchor).abs() > 0.09)
            {
                continue;
            }
            let alpha = if token == "togglebutton-border-active" { 0xd6 } else { 255 };
            made.insert(token.to_owned(), packed(named.rgb(name), alpha));
        }
    }
    settle(&mut made, reference, named.dark);
    made
}

/// Moves the text Phoenix writes on its surfaces in a colour of its own (a
/// status, a warning) until it can be read on this theme's, and the
/// message box's placeholder until it can be read in the box.
fn settle(made: &mut BTreeMap<String, u32>, reference: &BTreeMap<String, u32>, dark: bool) {
    let surfaces = |colours: &BTreeMap<String, u32>| -> Vec<Rgb> {
        SURFACES.iter().filter_map(|&token| colours.get(token)).map(|&colour| rgb_of(colour)).collect()
    };
    let (was, now) = (surfaces(reference), surfaces(made));
    for (token, colour) in made.iter_mut() {
        let Some(&before) = reference.get(token) else { continue };
        if !token.starts_with("text-") || *colour as u8 != 255 {
            continue;
        }
        // Text for somewhere else (over a picture, on a button) cannot be
        // read on Phoenix's own surfaces either.
        if was.iter().any(|&surface| contrast(rgb_of(before), surface) < 1.6) {
            continue;
        }
        // A status is written beside a dot of its colour.
        let ratio = if token.contains("status") { SHAPE } else { TEXT };
        *colour = packed(from_lch(readable(to_lch(rgb_of(*colour)), &now, ratio, dark)), 255);
    }
    let placeholder = "channel-text-area-placeholder";
    if let (Some(&written), Some(&box_colour)) = (made.get(placeholder), made.get("channeltextarea-background")) {
        let moved = readable(to_lch(rgb_of(written)), &[rgb_of(box_colour)], TEXT, dark);
        made.insert(placeholder.to_owned(), packed(from_lch(moved), 255));
    }
}

/// What of `colours` cannot be read: the text on its worst surface and the
/// words on a button, each with the contrast it has.
pub(crate) fn faults(colours: &BTreeMap<String, u32>) -> Vec<String> {
    let rgb = |token: &str| colours.get(token).map(|&colour| rgb_of(colour));
    let surfaces: Vec<Rgb> = SURFACES.iter().filter_map(|&token| rgb(token)).collect();
    let mut faults = Vec::new();
    let mut check = |what: &str, written: Option<Rgb>, grounds: &[Rgb], ratio: f32| {
        let Some(written) = written else { return };
        let worst = grounds.iter().map(|&ground| contrast(written, ground)).fold(f32::INFINITY, f32::min);
        if worst < ratio {
            faults.push(format!("{what} {worst:.2}"));
        }
    };
    for text in ["text-default", "text-strong", "text-subtle", "text-muted", "text-link", "text-brand", "channels-default", "interactive-text-default", "mention-foreground"] {
        check(text, rgb(text), &surfaces, TEXT);
    }
    for state in ["default", "hover", "active"] {
        let ground: Vec<Rgb> = rgb(&format!("control-primary-background-{state}")).into_iter().collect();
        check(&format!("control-primary-text-{state}"), rgb(&format!("control-primary-text-{state}")), &ground, TEXT);
    }
    let brand: Vec<Rgb> = rgb("background-brand").into_iter().collect();
    check("white on background-brand", rgb("white"), &brand, TEXT);
    let card: Vec<Rgb> = rgb("background-surface-high").into_iter().collect();
    check("a switch that is on", rgb("switch-background-selected-default"), &card, SHAPE);
    let switch: Vec<Rgb> = rgb("switch-background-selected-default").into_iter().collect();
    check("the knob of a switch that is on", rgb("switch-thumb-background-selected-default"), &switch, SHAPE);
    let chat: Vec<Rgb> = rgb("background-base-lower").into_iter().collect();
    check("border-focus", rgb("border-focus"), &chat, SHAPE);
    faults
}

/// The few colours a theme's card is drawn in, where Phoenix's own themes
/// are not to be had: the ground, the chat, the accent and the text.
fn few(recipe: &Recipe) -> BTreeMap<String, u32> {
    let named = named(recipe);
    let token = |token: &str, name: Name| (token.to_owned(), packed(named.rgb(name), 255));
    BTreeMap::from([
        token("background-base-lowest", Name::S0),
        token("background-base-lower", Name::S1),
        token("background-base-low", Name::S2),
        token("background-surface-high", Name::S3),
        token("background-surface-higher", Name::S4),
        token("background-surface-highest", Name::S5),
        token("text-default", Name::Text),
        token("text-strong", Name::Strong),
        token("text-subtle", Name::Subtle),
        token("text-muted", Name::Muted),
        token("background-brand", Name::Fill),
        token("control-primary-background-default", Name::Button),
        token("control-primary-text-default", Name::OnButton),
    ])
}

/// The recipes last made, with whether Phoenix's themes were to be had.
type Made = Vec<(Recipe, bool, Arc<BTreeMap<String, u32>>)>;

static MADE: Mutex<Made> = Mutex::new(Vec::new());
const KEPT: usize = 16;

/// The recipe's colours over Phoenix's own dark or light theme, whichever
/// it makes; before Phoenix's themes are known, only the few a card needs.
/// Kept, so a page that draws a theme's card does not make them again.
pub(crate) fn of(recipe: &Recipe) -> Arc<BTreeMap<String, u32>> {
    let reference = crate::palette::builtin(if dark(recipe) { "dark" } else { "light" });
    let mut made = MADE.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some((_, _, colours)) = made.iter().find(|(kept, whole, _)| kept == recipe && *whole == reference.is_some()) {
        return colours.clone();
    }
    let colours = Arc::new(match reference {
        Some(reference) => {
            let colours = colours(recipe, reference);
            let faults = faults(&colours);
            if !faults.is_empty() {
                crate::log("theme", "WARN", &format!("a theme made from a palette is hard to read: {}", faults.join(", ")));
            }
            colours
        }
        None => few(recipe),
    });
    if made.len() >= KEPT {
        made.remove(0);
    }
    made.push((*recipe, reference.is_some(), colours.clone()));
    colours
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(one: u32, other: u32) -> bool {
        (0..3).all(|channel| (rgb_of(one)[channel] - rgb_of(other)[channel]).abs() <= 1.0)
    }

    #[test]
    fn a_colour_comes_back_from_oklch_as_it_went() {
        for colour in [0x0000_00ff, 0xffff_ffff, 0x5865_f2ff, 0x35d6_c2ff, 0xff4d_6dff, 0x1234_56ff, 0x8080_80ff] {
            let back = packed(from_lch(to_lch(rgb_of(colour))), 255);
            assert!(close(back, colour), "{colour:08x} came back {back:08x}");
        }
        // Black, white and Discord's blurple, as OKLCH has them.
        assert!(to_lch([0.0; 3])[0].abs() < 0.001);
        assert!((to_lch([255.0; 3])[0] - 1.0).abs() < 0.001);
        let [lightness, chroma, hue] = to_lch(rgb_of(0x5865_f2ff));
        assert!((lightness - 0.577).abs() < 0.01 && (chroma - 0.21).abs() < 0.02 && (hue - 275.0).abs() < 3.0, "{lightness} {chroma} {hue}");
        assert!((contrast([0.0; 3], [255.0; 3]) - 21.0).abs() < 0.01);
    }

    /// The named colours of five recipes, as the generator the bundled
    /// themes were made with gives them.
    #[test]
    fn the_named_colours_are_those_the_themes_were_made_with() {
        use Name::*;
        const ORDER: [Name; 26] = [
            S0, S1, S2, S3, S4, S5, Sunk, Ink, Paper, Overlay, Thumb, Text, Strong, Subtle, Muted, Placeholder, Accent, AccentSoft, Button,
            ButtonHover, ButtonActive, OnButton, Fill, FillActive, Switch, Knob,
        ];
        #[rustfmt::skip]
        let cases: [(u32, u32, Option<u32>, bool, [u32; 26]); 5] = [
            (0x0f1a33ff, 0x28d2c1ff, None, true, [0x0f1a33, 0x16223e, 0x1c2947, 0x233151, 0x2a395c, 0x314267, 0x0a1329, 0x040712, 0xf8fafe, 0x9dabc7, 0x4a5976, 0xe4eaf4, 0xf8faff, 0xc4ccdd, 0xa8b3ca, 0xa9b4cc, 0x28d2c1, 0xb7f7ed, 0x28d2c1, 0x5fe3d3, 0x06baaa, 0x001b18, 0x067a6f, 0x02665d, 0x28d2c1, 0x001b18]),
            (0xf5e9d8ff, 0xc2410cff, None, false, [0xf5e9d8, 0xfbf0e1, 0xfdf3e6, 0xfff7ec, 0xfffaf3, 0xfffdfa, 0xebdfce, 0x0e0802, 0xfffbf6, 0x887f72, 0x8c8172, 0x292622, 0x1c1a19, 0x56524b, 0x5e574d, 0x5e574d, 0x9e2f00, 0x6d1e00, 0xc2410c, 0xac3602, 0x962d00, 0xfff8f6, 0xb03e14, 0x992f01, 0xc2410c, 0xfffbf6]),
            (0x000000ff, 0xff4d6dff, None, true, [0x000000, 0x000000, 0x010101, 0x070707, 0x0f0f0f, 0x161616, 0x000000, 0x000000, 0xfcf9fa, 0xababab, 0x424242, 0xede8e9, 0xfcf9fa, 0xd2cacc, 0xb4a9ac, 0x9d9295, 0xfe949d, 0xffdfe0, 0xff4d6d, 0xfe7b8a, 0xed3a5e, 0x270c0f, 0xbd1d44, 0xa50336, 0xff4d6d, 0x270c0f]),
            (0x1e1e2eff, 0xcba6f7ff, Some(0xcdd6f4ff), true, [0x1e1e2e, 0x262638, 0x2d2d40, 0x35354a, 0x3d3d53, 0x45465d, 0x171725, 0x0b0b12, 0xf8faff, 0xa8a9bb, 0x5c5c6f, 0xcdd6f4, 0xe2e7f6, 0xb1b9d5, 0xb2b8db, 0xb7b8dc, 0xcea9fa, 0xeee1ff, 0xcba6f7, 0xdbbeff, 0xb590df, 0x1a1223, 0x77589a, 0x664787, 0xcba6f7, 0x1a1223]),
            (0x5a5a66ff, 0x000000ff, Some(0x808080ff), false, [0x373742, 0x40404c, 0x474754, 0x50505d, 0x585867, 0x626171, 0x2f2f39, 0x212126, 0xfafafa, 0xa9aab5, 0x797986, 0xe4e4e4, 0xf5f5f5, 0xe4e4e4, 0xe4e4e4, 0xe3e3e3, 0xe4e4e4, 0xebebeb, 0x000000, 0x000000, 0x000000, 0xfafafa, 0x000000, 0x000000, 0xa1a1a1, 0x161616]),
        ];
        for (background, accent, text, dark_on_button, colours) in cases {
            let recipe = Recipe { background, accent, text };
            let named = named(&recipe);
            for (name, want) in ORDER.into_iter().zip(colours) {
                let got = packed(named.rgb(name), 255);
                // Two apart: where a colour was stepped until it could be
                // read, a rounding the other way is a step.
                let near = (0..3).all(|channel| (rgb_of(got)[channel] - rgb_of(want << 8)[channel]).abs() <= 3.0);
                assert!(near, "{background:08x} {accent:08x}: {name:?} is {got:08x}, not {want:06x}");
            }
            let on = luminance(named.rgb(OnButton));
            assert_eq!(on < 0.2, dark_on_button, "{background:08x} {accent:08x}");
        }
    }

    /// A few of Phoenix's dark theme's tokens, of every kind the recipe
    /// tells apart.
    fn reference() -> BTreeMap<String, u32> {
        [
            ("background-secondary-alt", 0x2424_29ff),
            ("background-base-lowest", 0x2c2d_32ff),
            ("background-base-lower", 0x3233_39ff),
            ("background-base-low", 0x3637_3eff),
            ("background-surface-high", 0x393a_41ff),
            ("background-surface-higher", 0x3c3d_45ff),
            ("background-surface-highest", 0x3f40_48ff),
            ("channeltextarea-background", 0x393a_41ff),
            ("channel-text-area-placeholder", 0x6c6d_76ff),
            ("input-placeholder-text-default", 0xa4a5_abff),
            ("scrollbar-thin-thumb", 0x7677_80ff),
            ("text-muted", 0xabac_b2ff),
            ("text-subtle", 0xc5c6_caff),
            ("text-default", 0xf3f3_f4ff),
            ("text-strong", 0xffff_ffff),
            ("text-link", 0x76af_f6ff),
            ("text-brand", 0x94a8_ffff),
            ("channels-default", 0x999a_a1ff),
            ("interactive-text-default", 0xc5c6_caff),
            ("mention-foreground", 0xcdd7_ffff),
            ("mention-background", 0x5865_f23d),
            ("border-subtle", 0x9797_9f1f),
            ("border-focus", 0x6aa8_f4ff),
            ("input-background-default", 0x0000_0014),
            ("white", 0xffff_ffff),
            ("black", 0x0000_00ff),
            ("background-brand", 0x5865_f2ff),
            ("control-primary-background-default", 0x5865_f2ff),
            ("control-primary-background-hover", 0x4452_bbff),
            ("control-primary-background-active", 0x3a48_a3ff),
            ("control-primary-text-default", 0xffff_ffff),
            ("control-primary-text-hover", 0xffff_ffff),
            ("control-primary-text-active", 0xffff_ffff),
            ("switch-background-selected-default", 0x5865_f2ff),
            ("switch-thumb-background-selected-default", 0xffff_ffff),
            ("text-status-dnd", 0xdc42_47ff),
            ("status-positive", 0x3d9e_60ff),
            ("text-overlay-dark", 0x0000_00ff),
            ("nitro-background", 0x5865_f2ff),
            ("background-mod-strong", 0x4f50_5aff),
            ("blurple-deep", 0x3a48_a3ff),
        ]
        .into_iter()
        .map(|(token, colour)| (token.to_owned(), colour))
        .collect()
    }

    #[test]
    fn every_token_gets_a_colour_and_what_is_not_grey_or_blurple_keeps_its_own() {
        let reference = reference();
        let recipe = Recipe { background: 0x0f1a_33ff, accent: 0x28d2_c1ff, text: None };
        let made = colours(&recipe, &reference);
        assert_eq!(made.keys().collect::<Vec<_>>(), reference.keys().collect::<Vec<_>>());
        // The ground is the colour asked for, and the button the accent.
        assert!(close(made["background-base-lowest"], 0x0f1a_33ff));
        assert!(close(made["control-primary-background-default"], 0x28d2_c1ff));
        // Seen through, a token is seen through as far.
        assert_eq!(made["border-subtle"] as u8, 0x1f);
        assert_eq!(made["mention-background"] as u8, 0x3d);
        assert_eq!(made["input-background-default"] as u8, 0x14);
        // A blurple seen through is the accent; a solid one a shade of it.
        let accent_hue = to_lch(rgb_of(0x28d2_c1ff))[2];
        for token in ["mention-background", "blurple-deep", "background-brand"] {
            let hue = to_lch(rgb_of(made[token]))[2];
            assert!((hue - accent_hue).abs() < 12.0, "{token} has hue {hue}");
        }
        assert!(to_lch(rgb_of(made["blurple-deep"]))[0] < to_lch(rgb_of(made["control-primary-background-default"]))[0]);
        // Nitro's blurple and a status's green are not the theme's to change.
        assert_eq!(made["nitro-background"], reference["nitro-background"]);
        assert_eq!(made["status-positive"], reference["status-positive"]);
        // A grey between two anchors lies between their colours.
        let between = to_lch(rgb_of(made["background-mod-strong"]))[0];
        let (highest, thumb) = (to_lch(rgb_of(made["background-surface-highest"]))[0], to_lch(rgb_of(made["scrollbar-thin-thumb"]))[0]);
        assert!(highest < between && between < thumb, "{highest} {between} {thumb}");
        // Text meant for a picture is left alone; a status is made readable.
        assert_eq!(made["text-overlay-dark"], packed(named(&recipe).rgb(Name::Ink), 255));
    }

    #[test]
    fn whatever_the_colours_the_theme_can_be_read() {
        let reference = reference();
        let grounds = [0x0000_00ff, 0x0b0d_12ff, 0x141a_2bff, 0x2b1d_1dff, 0x3a3a_3aff, 0x5a5a_66ff, 0x8a8a_8aff, 0xff00_00ff, 0x7a00_ffff];
        let accents = [0x5865_f2ff, 0x35d6_c2ff, 0xf2c9_4cff, 0xffff_ffff, 0x0000_00ff, 0x8080_80ff];
        let texts = [None, Some(0xff00_ffff), Some(0x8080_80ff), Some(0x0000_00ff)];
        for background in grounds {
            for accent in accents {
                for text in texts {
                    let recipe = Recipe { background, accent, text };
                    // The reference is a dark theme's.
                    if !dark(&recipe) {
                        continue;
                    }
                    let made = colours(&recipe, &reference);
                    assert_eq!(faults(&made), Vec::<String>::new(), "{background:08x} {accent:08x} {text:x?}");
                    let surfaces: Vec<Rgb> = SURFACES.iter().map(|&token| rgb_of(made[token])).collect();
                    let status = rgb_of(made["text-status-dnd"]);
                    assert!(surfaces.iter().all(|&surface| contrast(status, surface) >= SHAPE), "{background:08x}: a status cannot be read");
                    let placeholder = contrast(rgb_of(made["channel-text-area-placeholder"]), rgb_of(made["channeltextarea-background"]));
                    assert!(placeholder >= TEXT, "{background:08x}: the message box's placeholder is {placeholder}");
                }
            }
        }
    }

    #[test]
    fn a_light_ground_makes_a_light_theme_with_dark_text() {
        for (background, light) in [(0xffff_ffffu32, true), (0xf5e9_d8ff, true), (0xb0c4_deff, true), (0x8080_80ff, false), (0x1e1e_2eff, false)] {
            let recipe = Recipe { background, accent: 0x5865_f2ff, text: None };
            assert_eq!(!dark(&recipe), light, "{background:08x}");
            let named = named(&recipe);
            let (ground, text) = (luminance(named.rgb(Name::S0)), luminance(named.rgb(Name::Text)));
            assert_eq!(text < ground, light, "{background:08x}");
            // Raised surfaces go the way of the light: up, in both.
            assert!(named.lch(Name::S5)[0] >= named.lch(Name::S0)[0]);
            for name in [Name::Text, Name::Strong, Name::Subtle, Name::Muted, Name::Placeholder, Name::Accent] {
                for surface in [Name::S0, Name::S3, Name::S5, Name::Sunk] {
                    let ratio = contrast(named.rgb(name), named.rgb(surface));
                    assert!(ratio >= TEXT, "{background:08x}: {name:?} on {surface:?} is {ratio}");
                }
            }
        }
    }

    #[test]
    fn without_phoenixs_themes_a_card_still_has_its_colours() {
        let few = few(&Recipe { background: 0x0f1a_33ff, accent: 0x28d2_c1ff, text: None });
        assert!(close(few["background-base-lowest"], 0x0f1a_33ff));
        assert!(close(few["control-primary-background-default"], 0x28d2_c1ff));
        assert!(few.contains_key("text-default") && few.contains_key("text-muted") && few.contains_key("background-base-lower"));
    }
}
