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

const ADDRESS: &str = "The address";
const SEARCH: &str = "What you search for";

const OPTIONS: &[Opt] = &[
    Opt::choice("engine", "Search engine", "", &["Google", "Bing", "DuckDuckGo", "Brave", "Ecosia", "Startpage"], "Google"),
    // Once a switch; its off is the first, its on the second.
    Opt::choice("hyperlink", "Link text", "", &[ADDRESS, SEARCH], SEARCH),
];

const COMMANDS: &[Command<'static>] = &[Command {
    name: "googlethat",
    description: "Sends a link to a web search",
    options: &[CommandOption::text("search", "What to search for", true)],
}];

/// The longest message Discord takes from everybody.
const LONGEST: usize = 2000;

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
/// text. Brackets in the text would end it early, so they are left out, and
/// Discord shows no link whose text is an address itself.
fn message(search: &str, engine_name: &str, hyperlink: bool) -> String {
    let search = search.split_whitespace().collect::<Vec<_>>().join(" ");
    let address = format!("{}{}", engine(engine_name), encoded(&search));
    let mut text = String::with_capacity(search.len());
    for character in search.chars().filter(|character| !matches!(character, '[' | ']')) {
        if matches!(character, '\\' | '*' | '_' | '~' | '`' | '|' | '<') {
            text.push('\\');
        }
        text.push(character);
    }
    if !hyperlink || text.trim().is_empty() || text.contains("://") { address } else { format!("[{text}](<{address}>)") }
}

/// What `/googlethat` answers.
fn reply(search: &str, engine_name: &str, hyperlink: bool) -> CommandReply {
    if search.trim().is_empty() {
        return CommandReply::Notice("Type what to search for.".into());
    }
    let mut message = message(search, engine_name, hyperlink);
    if message.len() > LONGEST {
        message = self::message(search, engine_name, false);
    }
    if message.len() > LONGEST { CommandReply::Notice("That search is too long.".into()) } else { CommandReply::Send(message) }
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
            let search = invocation.text("search").unwrap_or_default();
            reply(search, &options.text("engine"), options.text("hyperlink") == SEARCH)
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
        // Markdown in the search is shown as typed.
        assert_eq!(message("2*3*4", "Google", true), "[2\\*3\\*4](<https://www.google.com/search?q=2%2A3%2A4>)");
        // Neither of these can be a link's text.
        assert_eq!(message("[]", "Google", true), "https://www.google.com/search?q=%5B%5D");
        assert_eq!(message("https://a.b", "Google", true), "https://www.google.com/search?q=https%3A%2F%2Fa.b");
    }

    #[test]
    fn a_search_that_cannot_be_sent_is_said() {
        assert!(matches!(reply("  ", "Google", true), CommandReply::Notice(_)));
        assert!(matches!(reply(&"é".repeat(400), "Google", true), CommandReply::Notice(_)));
        // One too long as a link's text as well goes as the address.
        let long = "a".repeat(1200);
        assert_eq!(reply(&long, "Google", true), CommandReply::Send(message(&long, "Google", false)));
    }
}
