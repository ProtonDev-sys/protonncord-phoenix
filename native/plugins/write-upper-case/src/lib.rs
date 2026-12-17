//! WriteUpperCase: Equicord's plugin of the same name for Phoenix. The
//! first letter of each sentence you send becomes a capital, unless the
//! sentence starts with one of the words left as they are. Code is left as
//! it is.

use protoncord_phoenix_api::{
    Host, PcStr, Plugin, Status, export_plugin,
    options::{Opt, Options},
};
use protonncord_plugin_kit::{edit_content, outside_code};
use std::{ffi::c_void, sync::Arc};

const OPTIONS: &[Opt] = &[
    Opt::section("Capitals", ""),
    Opt::text("blocked", "Left as they are", "Sentences starting with these, separated by commas", "http, https, ok"),
];

/// The words, lowercase, from a comma-separated list.
fn words(list: &str) -> Vec<String> {
    let mut words: Vec<String> =
        list.split(',').map(|word| word.trim().to_lowercase()).filter(|word| !word.is_empty()).collect();
    words.dedup();
    words
}

/// `text` with each sentence's first character a capital: the first one,
/// and each after `.`, `!` or `?` (and any closing quotes or brackets) and
/// whitespace.
fn capitalized(text: &str, blocked: &[String]) -> String {
    let mut out = String::with_capacity(text.len());
    let ascii = text.is_ascii();
    let mut start = true;
    let mut ended = false;
    for (at, ch) in text.char_indices() {
        if start && !ch.is_whitespace() {
            start = false;
            let rest = &text[at..];
            let skip = if blocked.is_empty() {
                false
            } else if ascii {
                blocked.iter().any(|word| rest.get(..word.len()).is_some_and(|s| s.eq_ignore_ascii_case(word)))
            } else {
                let lower = rest.to_lowercase();
                blocked.iter().any(|word| lower.starts_with(word.as_str()))
            };
            if !skip {
                out.extend(ch.to_uppercase());
                continue;
            }
        }
        out.push(ch);
        if matches!(ch, '.' | '!' | '?') {
            ended = true;
        } else if ended && matches!(ch, '\'' | '"' | ')' | ']') {
            // Closing quotes and brackets belong to the sentence that ended.
        } else if ended && ch.is_whitespace() {
            start = true;
            ended = false;
        } else {
            ended = false;
        }
    }
    out
}

struct WriteUpperCase {
    host: Host,
    options: Arc<Options>,
}

impl Plugin for WriteUpperCase {
    fn new(host: Host) -> Result<Self, Status> {
        Ok(Self { host, options: Arc::new(Options::load(host, OPTIONS)?) })
    }

    fn start(&mut self) -> Result<(), Status> {
        self.options.publish("WriteUpperCase", "Starts each sentence you send with a capital letter.")?;
        // SAFETY: the plugin instance outlives the registration; the host
        // drains events before dropping it.
        unsafe { self.options.settings().set_handler(Some(on_event), (self as *mut Self).cast())? };
        let options = Arc::clone(&self.options);
        self.host.send_hooks()?.set(move |outgoing| {
            if outgoing.message != 0 {
                return None;
            }
            let blocked = words(&options.text("blocked"));
            // Each code span splits the text, so a sentence after one is
            // judged on its own.
            edit_content(outgoing.body, |content| Some(outside_code(content, |part| capitalized(part, &blocked))))
        })?;
        Ok(())
    }
}

unsafe extern "C" fn on_event(user: *mut c_void, id: PcStr, _channel: u64, value: u8) {
    let _ = std::panic::catch_unwind(|| {
        // SAFETY: the user pointer is the plugin instance.
        let plugin = unsafe { &*user.cast::<WriteUpperCase>() };
        if let Ok(id) = unsafe { id.as_str() } {
            let _ = plugin.options.handle(id, value);
        }
    });
}

export_plugin! {
    type: WriteUpperCase,
    id: "protonncord.write-upper-case",
    name: "WriteUpperCase",
    version: "0.1.0",
    capabilities: ["send", "settings", "storage"]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sentences_start_with_capitals() {
        let blocked = words("http, https, ok");
        assert_eq!(capitalized("hello there. how are you? fine!  good", &blocked), "Hello there. How are you? Fine!  Good");
        assert_eq!(capitalized("he said \"hi.\" then left", &blocked), "He said \"hi.\" Then left");
        assert_eq!(capitalized("ok then. https://x.com is a link", &blocked), "ok then. https://x.com is a link");
        assert_eq!(capitalized("e.g. this", &blocked), "E.g. This");
        assert_eq!(capitalized("ünicode. ß", &blocked), "Ünicode. SS");
    }

    #[test]
    fn code_is_left_alone() {
        let blocked = words("");
        assert_eq!(outside_code("run `ls`. then go", |part| capitalized(part, &blocked)), "Run `ls`. then go");
    }
}
