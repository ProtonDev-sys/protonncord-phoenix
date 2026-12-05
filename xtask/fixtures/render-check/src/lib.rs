//! Test only: shows `cargo xtask plugin-check render-check` that a
//! renderer's answers reach chat. A line holding "render check" is drawn
//! with "render check drawn" in its place and a small line under it; a
//! line holding "hide check" is hidden.

use protoncord_phoenix_api::{Host, Plugin, Status, export_plugin};
use protonncord_plugin_kit::render::{Change, message};

struct RenderCheck {
    host: Host,
}

impl Plugin for RenderCheck {
    fn new(host: Host) -> Result<Self, Status> {
        Ok(Self { host })
    }

    fn start(&mut self) -> Result<(), Status> {
        self.host.render()?.set(|shown| {
            let message = message(shown.json)?;
            if message.content.contains("hide check") {
                return Change::hide().answer();
            }
            if !message.content.contains("render check") {
                return None;
            }
            Change {
                content: Some(message.content.replace("render check", "render check drawn")),
                accessories: vec!["render accessory check".into()],
                ..Change::default()
            }
            .answer()
        })
    }
}

export_plugin! {
    type: RenderCheck,
    id: "protoncord.render-check",
    name: "Render check",
    version: "0.1.0",
    capabilities: ["render"]
}
