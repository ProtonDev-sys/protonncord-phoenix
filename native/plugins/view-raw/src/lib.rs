//! ViewRaw: a message's menu gets **View Raw**, which shows the message's
//! text exactly as it was written, markdown and all, and what Phoenix knows
//! of it as JSON, with buttons that copy either.

use protoncord_phoenix_api::{
    Dialog, DialogOutcome, Host, LogLevel, MENU_ICON_DETAILS, MENU_MESSAGE, MenuClick, MenuItem, PcStr, Plugin, Status, export_plugin,
    options::{Opt, Options},
};
use protonncord_plugin_kit::{clicked_message, serde_json};
use std::{ffi::c_void, sync::Arc};

const ITEM: &str = "view-raw";

const OPTIONS: &[Opt] = &[
    Opt::section("Window", "What View Raw shows"),
    Opt::switch("data", "The message's data", "As JSON, below its text", true),
];

/// What the window shows: the text as written, then the data, if wanted.
fn body(content: &str, data: Option<&str>) -> String {
    match (content.is_empty(), data) {
        (_, None) => format!("Content:\n{content}"),
        (true, Some(data)) => format!("Data:\n{data}"),
        (false, Some(data)) => format!("Content:\n{content}\n\nData:\n{data}"),
    }
}

/// The copy buttons for what is shown.
fn buttons(content: &str, data: bool) -> Vec<&'static str> {
    let mut buttons = Vec::new();
    if !content.is_empty() {
        buttons.push("Copy Content");
    }
    if data {
        buttons.push("Copy Data");
    }
    buttons
}

fn view(host: Host, options: &Options, click: &MenuClick<'_>) -> Result<(), Status> {
    if click.item != ITEM {
        return Ok(());
    }
    let Some(message) = clicked_message(click.target) else { return Ok(()) };
    let content = message.get("content").and_then(|content| content.as_str()).unwrap_or_default().to_owned();
    // The keys come out sorted, as Vencord's sortKeys does.
    let data = serde_json::to_string_pretty(&message).unwrap_or_default();
    let with_data = options.on("data");
    let desktop = host.desktop()?;
    host.log(LogLevel::INFO, &format!("showing a message's raw data ({} bytes of text)", content.len()));
    let buttons = buttons(&content, with_data);
    let outcome = desktop.show(&Dialog {
        title: "Raw message",
        body: &body(&content, with_data.then_some(data.as_str())),
        markdown: false,
        buttons: &buttons,
        image: None,
        active: None,
    })?;
    let copy = match outcome {
        DialogOutcome::Button(place) if buttons[place] == "Copy Content" => &content,
        DialogOutcome::Button(_) => &data,
        _ => return Ok(()),
    };
    desktop.set_clipboard_text(copy)?;
    host.log(LogLevel::INFO, "copied from the raw message");
    Ok(())
}

struct ViewRaw {
    host: Host,
    options: Arc<Options>,
}

impl Plugin for ViewRaw {
    fn new(host: Host) -> Result<Self, Status> {
        Ok(Self { host, options: Arc::new(Options::load(host, OPTIONS)?) })
    }

    fn start(&mut self) -> Result<(), Status> {
        self.options.publish("ViewRaw", "Shows a message's text as it was written, and its data.")?;
        // SAFETY: the plugin instance outlives the registration; the host
        // drains events before dropping it.
        unsafe { self.options.settings().set_handler(Some(on_event), (self as *mut Self).cast())? };
        let (host, options, menus) = (self.host, Arc::clone(&self.options), self.host.menus()?);
        menus.set_handler(move |click| {
            if let Err(status) = view(host, &options, click) {
                host.log(LogLevel::WARN, &format!("could not show the raw message: {status}"));
            }
        })?;
        menus.set_items(&[MenuItem { menu: MENU_MESSAGE, id: ITEM, label: "View Raw", flags: 0, icon: MENU_ICON_DETAILS }])
    }
}

unsafe extern "C" fn on_event(user: *mut c_void, id: PcStr, _channel: u64, value: u8) {
    let _ = std::panic::catch_unwind(|| {
        // SAFETY: the user pointer is the plugin instance.
        let plugin = unsafe { &*user.cast::<ViewRaw>() };
        if let Ok(id) = unsafe { id.as_str() } {
            let _ = plugin.options.handle(id, value);
        }
    });
}

export_plugin! {
    type: ViewRaw,
    id: "protonncord.view-raw",
    name: "ViewRaw",
    version: "0.1.0",
    capabilities: ["menus", "desktop", "settings", "storage"]
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_text_comes_before_the_data() {
        assert_eq!(super::body("**hi**", Some("{}")), "Content:\n**hi**\n\nData:\n{}");
        assert_eq!(super::body("", Some("{}")), "Data:\n{}");
        assert_eq!(super::body("**hi**", None), "Content:\n**hi**");
        assert_eq!(super::buttons("**hi**", true), ["Copy Content", "Copy Data"]);
        assert_eq!(super::buttons("", true), ["Copy Data"]);
        assert_eq!(super::buttons("**hi**", false), ["Copy Content"]);
    }
}
