//! GoogleThat: Vencord's plugin of the same name for Phoenix. `/googlethat`
//! sends a link to a web search for what you type, with the search engine
//! you choose.

use protoncord_phoenix_api::{
    Command, CommandOption, CommandReply, Host, PcStr, Plugin, Status, export_plugin,
    options::{Opt, Options},
};
use std::{ffi::c_void, sync::Arc};

const TITLE: &str = "GoogleThat";
const DESCRIPTION: &str = "Adds /googlethat, which sends a search link for what you type.";

const OPTIONS: &[Opt] = &[
    Opt::section("Search", ""),
    Opt::choice("engine", "Search engine", "", &["Google", "Bing", "DuckDuckGo", "Brave", "Ecosia", "Startpage"], "Google"),
    Opt::switch("hyperlink", "Link text", "Show what you searched for instead of the address", true),
];

const COMMANDS: &[Command<'static>] = &[Command {
    name: "googlethat",
    description: "Sends a link to a web search",
    options: &[CommandOption::text("search", "What to search for", true)],
}];

/// The engines, by name, with the address a search's words follow.
const ENGINES: &[(&str, &str)] = &[
    ("google", "https://www.google.com/search?q="),
    ("bing", "https://www.bing.com/search?q="),
    ("duckduckgo", "https://duckduckgo.com/?q="),
    ("brave", "https://search.brave.com/search?q="),
    ("ecosia", "https://www.ecosia.org/search?q="),
    ("startpage", "https://www.startpage.com/search?q="),
];

/// The address of `engine`'s search, Google's for a name it does not know.
fn engine(name: &str) -> &'static str {
    let name: String = name.chars().filter(|character| !character.is_whitespace()).collect::<String>().to_lowercase();
    ENGINES.iter().find(|(known, _)| *known == name).map_or(ENGINES[0].1, |(_, address)| address)
}

/// `text` for a query string: unreserved characters as they are, spaces
/// as `+`, everything else percent-encoded.
fn encoded(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(byte as char),
            b' ' => out.push('+'),
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

/// The message to send for `search`: a link, or the search as the link's
/// text. Brackets in the text would end it early, so they are left out.
fn message(search: &str, engine_name: &str, hyperlink: bool) -> String {
    let search = search.split_whitespace().collect::<Vec<_>>().join(" ");
    let address = format!("{}{}", engine(engine_name), encoded(&search));
    if !hyperlink {
        return address;
    }
    let text: String = search.chars().filter(|character| !matches!(character, '[' | ']')).collect();
    format!("[{text}](<{address}>)")
}

struct GoogleThat {
    host: Host,
    options: Arc<Options>,
}

impl Plugin for GoogleThat {
    fn new(host: Host) -> Result<Self, Status> {
        Ok(Self { host, options: Arc::new(Options::load(host, OPTIONS)?) })
    }

    fn start(&mut self) -> Result<(), Status> {
        self.options.publish(TITLE, DESCRIPTION)?;
        // SAFETY: the plugin instance outlives the registration; the host
        // drains events before dropping it.
        unsafe { self.options.settings().set_handler(Some(on_event), (self as *mut Self).cast())? };
        let options = Arc::clone(&self.options);
        self.host.commands()?.set(COMMANDS, move |invocation| {
            match invocation.text("search").map(str::trim).filter(|search| !search.is_empty()) {
                Some(search) => CommandReply::Send(message(search, &options.text("engine"), options.on("hyperlink"))),
                None => CommandReply::Notice("Type what to search for.".into()),
            }
        })
    }
}

unsafe extern "C" fn on_event(user: *mut c_void, id: PcStr, _channel: u64, value: u8) {
    let _ = std::panic::catch_unwind(|| {
        // SAFETY: the user pointer is the plugin instance.
        let plugin = unsafe { &*user.cast::<GoogleThat>() };
        if let Ok(id) = unsafe { id.as_str() } {
            let _ = plugin.options.handle(id, value);
        }
    });
}

export_plugin! {
    type: GoogleThat,
    id: "protonncord.google-that",
    name: "GoogleThat",
    version: "0.1.0",
    capabilities: ["commands", "settings", "storage"]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn searches_become_links() {
        assert_eq!(
            message("rust  borrow checker", "Google", false),
            "https://www.google.com/search?q=rust+borrow+checker"
        );
        assert_eq!(
            message("a&b [c]", " duck duck go ", true),
            "[a&b c](<https://duckduckgo.com/?q=a%26b+%5Bc%5D>)"
        );
        assert_eq!(message("é", "nothing known", false), "https://www.google.com/search?q=%C3%A9");
    }
}
