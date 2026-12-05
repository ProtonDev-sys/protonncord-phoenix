//! IrcColors: Vencord's plugin of the same name for Phoenix. Every user's
//! name gets a colour of its own, worked out from their user ID, as IRC
//! clients do.

use protoncord_phoenix_api::{
    Host, PcStr, Plugin, Status, export_plugin,
    options::{Opt, Options},
};
use protonncord_plugin_kit::header::{Decoration, Headed, headed};
use std::{ffi::c_void, sync::Arc};

const OPTIONS: &[Opt] = &[
    Opt::section("Colours", ""),
    Opt::text("lightness", "Lightness", "How light the colours are, from 10 to 90 percent", "70"),
    Opt::switch("over_roles", "Over role colours", "Also recolour names that have a role colour", false),
];

/// The 32-bit FNV-1a hash of `text`.
fn hash(text: &str) -> u32 {
    text.bytes().fold(0x811c_9dc5, |hash, byte| (hash ^ u32::from(byte)).wrapping_mul(0x0100_0193))
}

/// `hsl(hue, 100%, lightness%)` as `0xRRGGBB`.
fn hsl(hue: u32, lightness: u32) -> u32 {
    let l = lightness.clamp(10, 90) as f32 / 100.0;
    let c = (1.0 - (2.0 * l - 1.0).abs()) * 1.0;
    let h = (hue % 360) as f32 / 60.0;
    let x = c * (1.0 - (h % 2.0 - 1.0).abs());
    let (r, g, b) = match h as u32 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    let m = l - c / 2.0;
    let channel = |value: f32| ((value + m) * 255.0).round().clamp(0.0, 255.0) as u32;
    channel(r) << 16 | channel(g) << 8 | channel(b)
}

/// The colour of `line`'s name, unless it has a role colour that is kept.
fn colour(line: &Headed, lightness: u32, over_roles: bool) -> Option<u32> {
    if line.color.is_some() && !over_roles || line.message.author.id == 0 {
        return None;
    }
    Some(hsl(hash(&line.message.author.id.to_string()) % 360, lightness))
}

struct IrcColors {
    host: Host,
    options: Arc<Options>,
}

impl Plugin for IrcColors {
    fn new(host: Host) -> Result<Self, Status> {
        Ok(Self { host, options: Arc::new(Options::load(host, OPTIONS)?) })
    }

    fn start(&mut self) -> Result<(), Status> {
        self.options.publish("IrcColors", "Gives every user's name a colour of its own.")?;
        // SAFETY: the plugin instance outlives the registration; the host
        // drains events before dropping it.
        unsafe { self.options.settings().set_handler(Some(on_event), (self as *mut Self).cast())? };
        let options = Arc::clone(&self.options);
        self.host.header()?.set(move |line| {
            let line = headed(line.json)?;
            let lightness = options.text("lightness").trim().trim_end_matches('%').parse().unwrap_or(70);
            Decoration::color(colour(&line, lightness, options.on("over_roles"))?).answer()
        })?;
        Ok(())
    }
}

unsafe extern "C" fn on_event(user: *mut c_void, id: PcStr, _channel: u64, value: u8) {
    let _ = std::panic::catch_unwind(|| {
        // SAFETY: the user pointer is the plugin instance.
        let plugin = unsafe { &*user.cast::<IrcColors>() };
        if let Ok(id) = unsafe { id.as_str() }
            && plugin.options.handle(id, value) == Ok(true)
            && let Ok(header) = plugin.host.header()
        {
            let _ = header.refresh();
        }
    });
}

export_plugin! {
    type: IrcColors,
    id: "protonncord.irc-colors",
    name: "IrcColors",
    version: "0.1.0",
    capabilities: ["header", "settings", "storage", "desktop"]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(id: u64, color: Option<u32>) -> Headed {
        let mut line = Headed::default();
        line.message.author.id = id;
        line.color = color;
        line
    }

    #[test]
    fn hues_become_colours() {
        assert_eq!(hsl(0, 50), 0xff0000);
        assert_eq!(hsl(120, 50), 0x00ff00);
        assert_eq!(hsl(240, 50), 0x0000ff);
        assert_eq!(hsl(0, 70), 0xff6666);
    }

    #[test]
    fn each_user_keeps_one_colour() {
        let first = colour(&line(1, None), 70, false).unwrap();
        assert_eq!(colour(&line(1, None), 70, false), Some(first));
        assert_ne!(colour(&line(2, None), 70, false), Some(first));
        assert_eq!(colour(&line(1, Some(0x123456)), 70, false), None);
        assert_eq!(colour(&line(1, Some(0x123456)), 70, true), Some(first));
    }
}
