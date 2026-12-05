//! ClientTheme: Vencord's plugin of the same name for Phoenix. One colour
//! tints the whole client: Phoenix's surfaces take its hue and saturation,
//! each as much lighter or darker than it as in Phoenix's own dark or light
//! theme, and a light colour switches Phoenix to its light theme so the
//! text stays readable. Applied as a `protoncord.theme` layer.

use protoncord_phoenix_api::{
    Host, PcStr, Plugin, Status, export_plugin,
    options::{Opt, Options, Row},
};
use protonncord_plugin_kit::serde_json::{Map, Value, json};
use std::{ffi::c_void, sync::Arc};

const OPTIONS: &[Opt] = &[
    Opt::section("Colour", "Hex, such as #313338."),
    Opt::text("colour", "Colour", "", "#313338"),
];

/// Ready-made colours, as buttons after the option.
const PRESETS: &[(&str, &str)] = &[
    ("Discord", "#313338"),
    ("Midnight blue", "#1a2238"),
    ("Forest", "#1f2b22"),
    ("Plum", "#2b1f33"),
    ("Paper", "#f4f1ea"),
];

/// Phoenix's surface tokens with their lightness in its dark and light
/// themes, from Phoenix's built-in themes.
const SURFACES: &[(&str, f32, f32)] = &[
    ("app-frame-background", 15.5, 91.4),
    ("background-base-low", 22.7, 98.4),
    ("background-base-lower", 21.0, 98.4),
    ("background-base-lowest", 18.4, 95.5),
    ("background-secondary-alt", 15.1, 92.5),
    ("background-surface-high", 23.9, 100.0),
    ("background-surface-higher", 25.3, 100.0),
    ("background-surface-highest", 26.5, 100.0),
    ("bg-surface-raised", 23.9, 100.0),
    ("card-background-default", 23.9, 100.0),
    ("channel-background-default", 21.0, 98.4),
    ("chat-background", 21.0, 100.0),
    ("chat-background-default", 23.9, 100.0),
    ("home-background", 17.3, 98.4),
    ("modal-background", 23.9, 100.0),
    ("panel-bg", 21.0, 98.4),
    ("standalone-channel-content-background", 21.0, 98.4),
    ("tab-bar-background", 22.7, 98.4),
];

/// The surface the chosen colour becomes: the chat and channel list.
const REFERENCE: usize = 2;

/// Reads `#rgb`, `#rrggbb` or the same without `#`, as Vencord's colour
/// picker gives them, into red, green and blue from 0 to 1. Anything else
/// is left for the host to read.
fn hex(text: &str) -> Option<[f32; 3]> {
    let digits = text.trim().trim_start_matches('#');
    let value = u32::from_str_radix(digits, 16).ok()?;
    let [_, r, g, b] = match digits.len() {
        3 => {
            let expand = |nibble: u32| (nibble & 0xf) * 0x11;
            [0, expand(value >> 8), expand(value >> 4), expand(value)]
        }
        6 => [0, (value >> 16) & 0xff, (value >> 8) & 0xff, value & 0xff],
        _ => return None,
    };
    Some([r as f32 / 255.0, g as f32 / 255.0, b as f32 / 255.0])
}

fn to_hsl([r, g, b]: [f32; 3]) -> [f32; 3] {
    let (max, min) = (r.max(g).max(b), r.min(g).min(b));
    let lightness = (max + min) / 2.0;
    if max == min {
        return [0.0, 0.0, lightness];
    }
    let delta = max - min;
    let saturation = if lightness > 0.5 { delta / (2.0 - max - min) } else { delta / (max + min) };
    let hue = if max == r {
        (g - b) / delta + if g < b { 6.0 } else { 0.0 }
    } else if max == g {
        (b - r) / delta + 2.0
    } else {
        (r - g) / delta + 4.0
    };
    [hue * 60.0, saturation, lightness]
}

fn hsl_hex([hue, saturation, lightness]: [f32; 3]) -> String {
    let lightness = lightness.clamp(0.0, 1.0);
    let chroma = (1.0 - (2.0 * lightness - 1.0).abs()) * saturation;
    let section = hue / 60.0;
    let x = chroma * (1.0 - (section % 2.0 - 1.0).abs());
    let (r, g, b) = match section as u32 {
        0 => (chroma, x, 0.0),
        1 => (x, chroma, 0.0),
        2 => (0.0, chroma, x),
        3 => (0.0, x, chroma),
        4 => (x, 0.0, chroma),
        _ => (chroma, 0.0, x),
    };
    let m = lightness - chroma / 2.0;
    let byte = |channel: f32| ((channel + m).clamp(0.0, 1.0) * 255.0).round() as u8;
    format!("#{:02x}{:02x}{:02x}", byte(r), byte(g), byte(b))
}

/// The layer for `colour`, or why it cannot be one.
fn layer(colour: &str) -> Result<String, String> {
    let Some(rgb) = hex(colour) else {
        return Err(format!("{colour} is not a hex colour, such as #313338"));
    };
    let [hue, saturation, lightness] = to_hsl(rgb);
    let light = lightness >= 0.5;
    let reference = if light { SURFACES[REFERENCE].2 } else { SURFACES[REFERENCE].1 };
    let mut colors = Map::new();
    for &(token, dark_lightness, light_lightness) in SURFACES {
        let own = if light { light_lightness } else { dark_lightness };
        let shade = [hue, saturation, lightness + (own - reference) / 100.0];
        colors.insert(token.to_owned(), Value::from(hsl_hex(shade)));
    }
    Ok(json!({ "base": if light { "light" } else { "dark" }, "colors": colors }).to_string())
}

struct ClientTheme {
    host: Host,
    options: Arc<Options>,
}

impl ClientTheme {
    fn apply(&self) {
        let colour = self.options.text("colour");
        let result = layer(&colour).and_then(|layer| {
            let theme = self.host.theme().map_err(|_| "Phoenix's themes are not available".to_owned())?;
            theme.set_layer(&layer).map_err(|_| "Phoenix did not take the colour".to_owned())
        });
        self.options.set_notice(result.err().as_deref().unwrap_or(""));
    }

    fn presets(&self) {
        let rows = std::iter::once(Row::Section { title: "Ready-made".into(), subtitle: String::new() })
            .chain(PRESETS.iter().map(|&(name, colour)| Row::Button {
                id: format!("preset.{colour}"),
                title: name.into(),
                subtitle: colour.into(),
                label: "Use".into(),
            }))
            .collect();
        let _ = self.options.set_extra(rows);
    }

    fn event(&self, id: &str, value: u8) {
        if let Some(colour) = id.strip_prefix("preset.") {
            if self.options.set_text("colour", colour).unwrap_or(false) {
                self.apply();
            }
            return;
        }
        if self.options.handle(id, value).unwrap_or(false) {
            self.apply();
        }
    }
}

impl Plugin for ClientTheme {
    fn new(host: Host) -> Result<Self, Status> {
        Ok(Self { host, options: Arc::new(Options::load(host, OPTIONS)?) })
    }

    fn start(&mut self) -> Result<(), Status> {
        self.options.publish("ClientTheme", "One colour tints the whole client.")?;
        self.presets();
        // SAFETY: the plugin instance outlives the registration; the host
        // drains events before dropping it.
        unsafe { self.options.settings().set_handler(Some(on_event), (self as *mut Self).cast())? };
        self.apply();
        Ok(())
    }
}

unsafe extern "C" fn on_event(user: *mut c_void, id: PcStr, _channel: u64, value: u8) {
    let _ = std::panic::catch_unwind(|| {
        // SAFETY: the user pointer is the plugin instance.
        let plugin = unsafe { &*user.cast::<ClientTheme>() };
        if let Ok(id) = unsafe { id.as_str() } {
            plugin.event(id, value);
        }
    });
}

export_plugin! {
    type: ClientTheme,
    id: "protonncord.client-theme",
    name: "ClientTheme",
    version: "0.1.0",
    capabilities: ["theme", "settings", "storage", "desktop"]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parsed(colour: &str) -> Value {
        protonncord_plugin_kit::serde_json::from_str(&layer(colour).unwrap()).unwrap()
    }

    #[test]
    fn discords_own_colour_gives_discords_surfaces_back() {
        let value = parsed("#323339");
        assert_eq!(value["base"], "dark");
        assert_eq!(value["colors"]["background-base-lower"], "#323339");
        // Each surface keeps its distance from the chat's.
        assert_eq!(value["colors"]["background-base-lowest"], "#2c2d32");
        assert_eq!(value["colors"]["app-frame-background"], "#25262a");
    }

    #[test]
    fn a_light_colour_switches_to_the_light_theme() {
        let value = parsed("f4f1ea");
        assert_eq!(value["base"], "light");
        assert_eq!(value["colors"]["background-base-lower"], "#f4f1ea");
        assert_eq!(SURFACES.len(), value["colors"].as_object().unwrap().len());
    }

    #[test]
    fn a_colour_keeps_its_hue() {
        let value = parsed("#1f2b22");
        let lowest = hex(value["colors"]["background-base-lowest"].as_str().unwrap()).unwrap();
        let [hue, ..] = to_hsl(lowest);
        let [own, ..] = to_hsl(hex("#1f2b22").unwrap());
        // Eight-bit channels move a dark colour's hue a few degrees.
        assert!((hue - own).abs() < 6.0, "{hue} {own}");
    }

    #[test]
    fn other_text_is_refused() {
        assert!(layer("blue").is_err());
        assert!(layer("#12345").is_err());
    }
}
