//! ViewRaw: a message's menu gets **View Raw**, which shows the message's
//! text exactly as it was written, markdown and all, and what Phoenix knows
//! of it as JSON, with buttons that copy either.

use protoncord_phoenix_api::{
    Dialog, DialogOutcome, Host, LogLevel, MENU_ICON_DETAILS, MENU_MESSAGE, MenuClick, MenuItem, Plugin, Status, export_plugin,
};
use protonncord_plugin_kit::{clicked_message, serde_json};

const ITEM: &str = "view-raw";
const COPY_CONTENT: &str = "Copy Content";
const COPY_DATA: &str = "Copy Data";

/// What the window shows: the text as written, if there is any, then the
/// data.
fn body(content: &str, data: &str) -> String {
    if content.is_empty() { format!("Data:\n{data}") } else { format!("Content:\n{content}\n\nData:\n{data}") }
}

/// The copy buttons for what is shown.
fn buttons(content: &str) -> &'static [&'static str] {
    if content.is_empty() { &[COPY_DATA] } else { &[COPY_CONTENT, COPY_DATA] }
}

fn view(host: Host, click: &MenuClick<'_>) -> Result<(), Status> {
    if click.item != ITEM {
        return Ok(());
    }
    let Some(message) = clicked_message(click.target) else { return Ok(()) };
    let content = message.get("content").and_then(|content| content.as_str()).unwrap_or_default();
    // The keys come out sorted, as Vencord's sortKeys does.
    let data = serde_json::to_string_pretty(&message).unwrap_or_default();
    let desktop = host.desktop()?;
    host.log(LogLevel::INFO, &format!("showing a message's raw data ({} bytes of text)", content.len()));
    let buttons = buttons(content);
    let outcome = desktop.show(&Dialog {
        title: "Raw message",
        body: &body(content, &data),
        markdown: false,
        buttons,
        image: None,
        active: None,
    })?;
    let DialogOutcome::Button(place) = outcome else { return Ok(()) };
    desktop.set_clipboard_text(if buttons.get(place) == Some(&COPY_CONTENT) { content } else { &data })?;
    host.log(LogLevel::INFO, "copied from the raw message");
    Ok(())
}

struct ViewRaw {
    host: Host,
}

impl Plugin for ViewRaw {
    fn new(host: Host) -> Result<Self, Status> {
        Ok(Self { host })
    }

    fn start(&mut self) -> Result<(), Status> {
        let host = self.host;
        host.settings()?.publish_page("ViewRaw", "Shows a message's text as it was written, and its data.")?;
        let menus = host.menus()?;
        menus.set_handler(move |click| {
            if let Err(status) = view(host, click) {
                host.log(LogLevel::WARN, &format!("could not show the raw message: {status}"));
            }
        })?;
        menus.set_items(&[MenuItem { menu: MENU_MESSAGE, id: ITEM, label: "View Raw", flags: 0, icon: MENU_ICON_DETAILS }])
    }
}

export_plugin! {
    type: ViewRaw,
    id: "protonncord.view-raw",
    name: "ViewRaw",
    version: "0.1.0",
    capabilities: ["menus", "desktop", "settings"]
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_text_comes_before_the_data() {
        assert_eq!(super::body("**hi**", "{}"), "Content:\n**hi**\n\nData:\n{}");
        assert_eq!(super::body("", "{}"), "Data:\n{}");
        assert_eq!(super::buttons("**hi**"), ["Copy Content", "Copy Data"]);
        assert_eq!(super::buttons(""), ["Copy Data"]);
    }
}
