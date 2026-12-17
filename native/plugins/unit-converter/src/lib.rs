//! UnitConverter: Equicord's plugin of the same name for Phoenix. Amounts
//! in the other system's units are converted into the user's own, in a
//! small line under the message.

use protoncord_phoenix_api::{
    Host, PcStr, Plugin, Status, export_plugin,
    options::{Opt, Options},
};
use protonncord_plugin_kit::render::{Change, message};
use regex::Regex;
use std::{
    ffi::c_void,
    sync::{Arc, LazyLock},
};

const OPTIONS: &[Opt] = &[
    Opt::section("Units", ""),
    Opt::switch("metric", "I use metric", "Imperial amounts are converted to metric; off, metric ones to imperial", false),
];

/// The most conversions shown under one message.
const MOST: usize = 6;

/// A unit and how to convert an amount in it: from the number, and the
/// second number of a pair such as feet and inches.
struct Unit {
    pattern: &'static str,
    convert: fn(f64, f64) -> String,
}

/// `value` with at most two decimals, and none it does not need.
fn number(value: f64) -> String {
    let text = format!("{value:.2}");
    let text = text.trim_end_matches('0').trim_end_matches('.');
    if text == "-0" { "0".to_owned() } else { text.to_owned() }
}

fn feet_and_inches(metres: f64) -> String {
    let inches = (metres / 0.0254).round();
    let (feet, inches) = ((inches / 12.0).floor(), inches % 12.0);
    if inches == 0.0 { format!("{} ft", number(feet)) } else { format!("{} ft {} in", number(feet), number(inches)) }
}

/// Imperial units, converted to metric, the longer forms first.
const IMPERIAL: &[Unit] = &[
    Unit { pattern: r#"(\d+)'\s?(\d+(?:\.\d+)?)(?:"|'')?"#, convert: |ft, inch| format!("{} m", number(ft * 0.3048 + inch * 0.0254)) },
    Unit {
        pattern: r"(\d+)\s*(?:ft|feet|foot)\s*(\d+(?:\.\d+)?)\s*(?:in|inch|inches)\b",
        convert: |ft, inch| format!("{} m", number(ft * 0.3048 + inch * 0.0254)),
    },
    Unit {
        pattern: r"(\d+(?:\.\d+)?)\s*(?:lbs?|pounds?)\s*(\d+(?:\.\d+)?)\s*(?:oz|ounces?)\b",
        convert: |lb, oz| format!("{} kg", number(lb * 0.453_592 + oz * 0.028_349_5)),
    },
    Unit { pattern: r"(-?\d+(?:\.\d+)?)(?:\s?°)?f\b", convert: |f, _| format!("{} °C", number((f - 32.0) * 5.0 / 9.0)) },
    Unit { pattern: r"(\d+(?:\.\d+)?)\s?(?:mph|miles per hour)\b", convert: |mph, _| format!("{} km/h", number(mph * 1.609_344)) },
    Unit { pattern: r"(\d+(?:\.\d+)?)\s*(?:mi|miles?)\b", convert: |mi, _| format!("{} km", number(mi * 1.609_344)) },
    Unit { pattern: r"(\d+(?:\.\d+)?)\s*(?:ft|feet|foot)\b", convert: |ft, _| format!("{} m", number(ft * 0.3048)) },
    Unit { pattern: r#"(\d+(?:\.\d+)?)(?:\s*inch(?:es)?\b|in\b|")"#, convert: |inch, _| format!("{} cm", number(inch * 2.54)) },
    Unit { pattern: r"(\d+(?:\.\d+)?)\s*(?:lbs?|pounds?)\b", convert: |lb, _| format!("{} kg", number(lb * 0.453_592)) },
    Unit { pattern: r"(\d+(?:\.\d+)?)\s*(?:oz|ounces?)\b", convert: |oz, _| format!("{} g", number(oz * 28.349_5)) },
];

/// Metric units, converted to imperial, the longer forms first.
const METRIC: &[Unit] = &[
    Unit {
        pattern: r"(\d+(?:\.\d+)?)\s?(?:km/h|kmh|kph|kmph|kilomet(?:er|re)s? per hour)\b",
        convert: |kmh, _| format!("{} mph", number(kmh / 1.609_344)),
    },
    Unit { pattern: r"(-?\d+(?:\.\d+)?)(?:\s?°)?c\b", convert: |c, _| format!("{} °F", number(c * 9.0 / 5.0 + 32.0)) },
    Unit { pattern: r"(\d+(?:\.\d+)?)\s?(?:km|kilomet(?:er|re)s?)\b", convert: |km, _| format!("{} mi", number(km / 1.609_344)) },
    Unit { pattern: r"(\d+(?:\.\d+)?)\s?(?:cm|centimet(?:er|re)s?)\b", convert: |cm, _| format!("{} in", number(cm / 2.54)) },
    Unit { pattern: r"(\d+(?:\.\d+)?)\s?(?:kg|kilos?|kilogra(?:m|mme)s?)\b", convert: |kg, _| format!("{} lb", number(kg / 0.453_592)) },
    Unit { pattern: r"(\d+(?:\.\d+)?)\s?(?:m|met(?:er|re)s?)\b", convert: |m, _| feet_and_inches(m) },
    Unit { pattern: r"(\d+(?:\.\d+)?)\s?(?:g|gra(?:m|mme)s?)\b", convert: |g, _| format!("{} oz", number(g / 28.349_5)) },
];

fn compile(units: &'static [Unit]) -> Vec<(Regex, fn(f64, f64) -> String)> {
    units
        .iter()
        .map(|unit| (Regex::new(&format!(r"(?i)(?:^|\b|[^\w-]|-){}", unit.pattern)).expect("unit pattern"), unit.convert))
        .collect()
}

static TO_METRIC: LazyLock<Vec<(Regex, fn(f64, f64) -> String)>> = LazyLock::new(|| compile(IMPERIAL));
static TO_IMPERIAL: LazyLock<Vec<(Regex, fn(f64, f64) -> String)>> = LazyLock::new(|| compile(METRIC));

/// Each amount in `text` in the units converted from, as written, with
/// what it is in the user's own, in the order they appear.
fn conversions(text: &str, metric: bool) -> Vec<(String, String)> {
    let units = if metric { &*TO_METRIC } else { &*TO_IMPERIAL };
    let mut found: Vec<(usize, usize, String)> = Vec::new();
    for (regex, convert) in units {
        for captures in regex.captures_iter(text) {
            let Some(first) = captures.get(1) else { continue };
            let whole = captures.get(0).expect("whole match");
            let (start, end) = (first.start(), whole.end());
            if found.iter().any(|&(taken, until, _)| start < until && taken < end) {
                continue;
            }
            let Ok(value) = first.as_str().parse::<f64>() else { continue };
            let second = captures.get(2).and_then(|second| second.as_str().parse().ok()).unwrap_or(0.0);
            found.push((start, end, convert(value, second)));
        }
    }
    found.sort_by_key(|&(start, ..)| start);
    found.into_iter().take(MOST).map(|(start, end, converted)| (text[start..end].trim().to_owned(), converted)).collect()
}

/// The small line showing `found`.
fn line(found: &[(String, String)]) -> String {
    found.iter().map(|(written, converted)| format!("{written} ≈ {converted}")).collect::<Vec<_>>().join(" · ")
}

/// `text` without code, where amounts are not prose.
fn without_code(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for (index, part) in text.split("```").enumerate() {
        if index % 2 == 0 {
            for (index, part) in part.split('`').enumerate() {
                if index % 2 == 0 {
                    out.push_str(part);
                }
                out.push(' ');
            }
        }
        out.push(' ');
    }
    out
}

struct UnitConverter {
    host: Host,
    options: Arc<Options>,
}

impl Plugin for UnitConverter {
    fn new(host: Host) -> Result<Self, Status> {
        Ok(Self { host, options: Arc::new(Options::load(host, OPTIONS)?) })
    }

    fn start(&mut self) -> Result<(), Status> {
        self.options.publish("UnitConverter", "Converts amounts into your own units, under the message.")?;
        // SAFETY: the plugin instance outlives the registration; the host
        // drains events before dropping it.
        unsafe { self.options.settings().set_handler(Some(on_event), (self as *mut Self).cast())? };
        let options = Arc::clone(&self.options);
        self.host.render()?.set(move |shown| {
            let message = message(shown.json)?;
            if !message.content.bytes().any(|byte| byte.is_ascii_digit()) {
                return None;
            }
            let text = message.content.as_str();
            let masked = text.contains('`').then(|| without_code(text));
            let found = conversions(masked.as_deref().unwrap_or(text), options.on("metric"));
            if found.is_empty() {
                return None;
            }
            Change::accessory(line(&found)).answer()
        })?;
        Ok(())
    }
}

unsafe extern "C" fn on_event(user: *mut c_void, id: PcStr, _channel: u64, value: u8) {
    let _ = std::panic::catch_unwind(|| {
        // SAFETY: the user pointer is the plugin instance.
        let plugin = unsafe { &*user.cast::<UnitConverter>() };
        if let Ok(id) = unsafe { id.as_str() }
            && plugin.options.handle(id, value) == Ok(true)
            && let Ok(render) = plugin.host.render()
        {
            let _ = render.refresh();
        }
    });
}

export_plugin! {
    type: UnitConverter,
    id: "protonncord.unit-converter",
    name: "UnitConverter",
    version: "0.1.0",
    capabilities: ["render", "settings", "storage"]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shown(text: &str, metric: bool) -> String {
        line(&conversions(text, metric))
    }

    #[test]
    fn metric_to_imperial() {
        assert_eq!(shown("(-10°C), temp-20°C", false), "-10°C ≈ 14 °F · -20°C ≈ -4 °F");
        assert_eq!(shown("it is 20°C and 5 km away", false), "20°C ≈ 68 °F · 5 km ≈ 3.11 mi");
        assert_eq!(shown("I am 1.8m tall, 75kg", false), "1.8m ≈ 5 ft 11 in · 75kg ≈ 165.35 lb");
        assert_eq!(shown("going 100 km/h", false), "100 km/h ≈ 62.14 mph");
        assert_eq!(shown("250 g of flour", false), "250 g ≈ 8.82 oz");
    }

    #[test]
    fn imperial_to_metric() {
        assert_eq!(shown("5'11\" and 160 lbs", true), "5'11\" ≈ 1.8 m · 160 lbs ≈ 72.57 kg");
        assert_eq!(shown("6 ft 2 in, 70°F", true), "6 ft 2 in ≈ 1.88 m · 70°F ≈ 21.11 °C");
        assert_eq!(shown("a 12in pizza, 3 miles", true), "12in ≈ 30.48 cm · 3 miles ≈ 4.83 km");
    }

    #[test]
    fn words_that_are_not_units() {
        assert_eq!(shown("5 more, 2 go, 3c4, 10 in the morning", false), "");
        assert_eq!(shown("10 in the morning, i have 2 friends", true), "");
        assert_eq!(shown("version 1.2m3", false), "");
        assert_eq!(without_code("a `5 km` b"), "a    b  ");
    }
}
