//! How the list looks: Phoenix's own colours, corners, shadows and text
//! size, as the theme in use draws them, so the list reads as one of
//! Phoenix's menus in Discord's themes and in every theme of the user's.
//! A suggestion is coloured as a code block colours that kind of code.

use crate::{highlight::Role, words::Kind};
use protoncord_phoenix_api::Host;
use serde_json::Value;

#[derive(Clone, Debug, PartialEq)]
pub struct Look {
    pub surface: String,
    pub border: String,
    pub text: String,
    pub strong: String,
    pub muted: String,
    pub selected: String,
    pub scrollbar: String,
    keyword: String,
    function: String,
    property: String,
    event: String,
    variable: String,
    kind_type: String,
    module: String,
    constant: String,
    snippet: String,
    /// The most a corner of the list is rounded, in logical pixels.
    pub radius: f32,
    /// The shadow's colour, or none.
    pub shadow: Option<String>,
    /// Phoenix's text size, times its own.
    pub scale: f32,
}

impl Default for Look {
    /// Discord's dark theme, for when the theme cannot be read.
    fn default() -> Self {
        Self {
            surface: "#2b2d31".into(),
            border: "#ffffff14".into(),
            text: "#dbdee1".into(),
            strong: "#f2f3f5".into(),
            muted: "#949ba4".into(),
            selected: "#ffffff1a".into(),
            scrollbar: "#1a1b1e".into(),
            keyword: "#f47fff".into(),
            function: "#56b6c2".into(),
            property: "#e5c07b".into(),
            event: "#e5c07b".into(),
            variable: "#e06c75".into(),
            kind_type: "#e5c07b".into(),
            module: "#61afef".into(),
            constant: "#d19a66".into(),
            snippet: "#98c379".into(),
            radius: 8.0,
            shadow: Some("#0000003d".into()),
            scale: 1.0,
        }
    }
}

/// `0xRRGGBBAA` as `#rrggbbaa`.
fn hex(colour: u32) -> String {
    format!("#{colour:08x}")
}

impl Look {
    /// The look the theme in use gives the list now.
    pub fn read(host: Host) -> Self {
        let mut look = Self::default();
        let Ok(theme) = host.theme() else { return look };
        let token = |name: &str, into: &mut String| {
            if let Ok(colour) = theme.color(name) {
                *into = hex(colour);
            }
        };
        // Phoenix's menus and pop-outs.
        token("background-surface-higher", &mut look.surface);
        token("border-subtle", &mut look.border);
        token("text-default", &mut look.text);
        token("text-strong", &mut look.strong);
        token("text-muted", &mut look.muted);
        token("interactive-background-selected", &mut look.selected);
        token("scrollbar-thin-thumb", &mut look.scrollbar);
        // Code blocks' colours.
        token("text-code-keyword", &mut look.keyword);
        token("text-code-title", &mut look.function);
        token("text-code-property", &mut look.property);
        token("text-code-attribute", &mut look.event);
        token("text-code-variable", &mut look.variable);
        token("text-code-type", &mut look.kind_type);
        token("text-code-namespace", &mut look.module);
        token("text-code-number", &mut look.constant);
        token("text-code-string", &mut look.snippet);
        if let Some(report) = theme.read().ok().and_then(|json| serde_json::from_str::<Value>(&json).ok()) {
            look.shape(&report);
        }
        look
    }

    /// Corners, shadows and text size from the theme's report.
    fn shape(&mut self, report: &Value) {
        const PHOENIX: f32 = 8.0;
        self.radius = match &report["radius"] {
            Value::Number(scale) => (scale.as_f64().unwrap_or(1.0) as f32 * PHOENIX).clamp(0.0, 24.0),
            Value::String(pixels) => {
                pixels.trim().trim_end_matches("px").trim().parse::<f32>().map_or(PHOENIX, |most| most.clamp(0.0, PHOENIX))
            }
            _ => PHOENIX,
        };
        self.shadow = match &report["shadows"] {
            Value::Bool(false) => None,
            Value::String(none) if none.eq_ignore_ascii_case("none") => None,
            // A colour, its alpha times the shadow's own.
            Value::String(colour) => Some(scaled_alpha(colour, 0.24).unwrap_or_else(|| "#0000003d".into())),
            _ => Some("#0000003d".into()),
        };
        if let Some(size) = report["text-size"].as_f64() {
            self.scale = (size as f32).clamp(0.5, 2.0);
        }
    }

    /// The colour a kind of code is drawn in.
    pub fn kind(&self, kind: Kind) -> &str {
        match kind {
            Kind::Keyword => &self.keyword,
            Kind::Function | Kind::Method => &self.function,
            Kind::Property => &self.property,
            Kind::Event => &self.event,
            Kind::Variable => &self.variable,
            Kind::Type | Kind::Service => &self.kind_type,
            Kind::Module => &self.module,
            Kind::Constant => &self.constant,
            Kind::Snippet => &self.snippet,
            Kind::Word => &self.text,
        }
    }

    /// The colour a piece of a signature is drawn in.
    pub fn role(&self, role: Role) -> &str {
        match role {
            Role::Name => &self.variable,
            Role::Type => &self.kind_type,
            Role::Keyword => &self.keyword,
            Role::Value => &self.constant,
            Role::Punctuation => &self.muted,
        }
    }
}

/// `#rrggbb` or `#rrggbbaa` with its alpha times `times`.
pub fn scaled_alpha(colour: &str, times: f32) -> Option<String> {
    let digits = colour.strip_prefix('#')?;
    let (rgb, alpha) = match digits.len() {
        6 => (digits, 255),
        8 => (&digits[..6], u8::from_str_radix(&digits[6..], 16).ok()?),
        _ => return None,
    };
    u32::from_str_radix(rgb, 16).ok()?;
    Some(format!("#{rgb}{:02x}", (f32::from(alpha) * times).round() as u8))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_theme_shapes_the_list() {
        let mut look = Look::default();
        look.shape(&serde_json::json!({"radius": "6px", "shadows": "#07040fcc", "text-size": 1.1}));
        assert_eq!((look.radius, look.shadow.as_deref(), look.scale), (6.0, Some("#07040f31"), 1.1));
        look.shape(&serde_json::json!({"radius": 0.5, "shadows": false, "text-size": 1}));
        assert_eq!((look.radius, look.shadow.clone(), look.scale), (4.0, None, 1.0));
        look.shape(&serde_json::json!({"radius": null, "shadows": true}));
        assert_eq!((look.radius, look.shadow.as_deref()), (8.0, Some("#0000003d")));
        assert_eq!(hex(0x5865f2ff), "#5865f2ff");
    }
}
