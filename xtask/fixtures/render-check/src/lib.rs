//! Test only: shows `cargo xtask plugin-check render-check` that a
//! renderer's answers reach chat. A line holding "render check" is drawn
//! with "render check drawn" in its place and a small line under it; a
//! line holding "hide check" is hidden. A line holding "late hide check"
//! is hidden once a later line holding "hide now check" has been drawn, so
//! that the check can reply to it first.

use protoncord_phoenix_api::{Host, LogLevel, Plugin, Status, export_plugin};
use protonncord_plugin_kit::render::{Change, message};
use std::{
    sync::atomic::{AtomicU64, Ordering},
    thread,
};

/// The ID of the latest line holding "hide now check" drawn so far.
static HIDE_NOW: AtomicU64 = AtomicU64::new(0);

struct RenderCheck {
    host: Host,
}

impl Plugin for RenderCheck {
    fn new(host: Host) -> Result<Self, Status> {
        Ok(Self { host })
    }

    fn start(&mut self) -> Result<(), Status> {
        let render = self.host.render()?;
        let host = self.host;
        render.set(move |shown| {
            let message = message(shown.json)?;
            if message.content.contains("hide now check") && HIDE_NOW.fetch_max(message.id, Ordering::AcqRel) < message.id {
                // The answers changed: asked again, away from this call.
                thread::spawn(move || {
                    let refreshed = render.refresh();
                    host.log(LogLevel::INFO, &format!("asked again after \"hide now check\": {refreshed:?}"));
                });
            }
            if message.content.contains("late hide check") {
                return (HIDE_NOW.load(Ordering::Acquire) > message.id).then(|| Change::hide().answer()).flatten();
            }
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
