//! TextReplace: Vencord's plugin of the same name for Phoenix. The messages
//! you send, and edit if you like, are changed by your own find-and-replace
//! rules before they leave.
//!
//! The rules are a table on the settings page: what to find, what to put
//! there and, if anything, what a message must have for the rule to be used.
//! They run in order. What to find is text, or a regex written as JavaScript
//! writes it, `/pattern/flags`, with the flags `g` (every match, not only
//! the first), `i`, `m` and `s`. Replacements take JavaScript's `$1`,
//! `$<name>`, `$&` and `$$`, and a typed `\n` is a line break. Rules an
//! earlier version kept in `rules.json` are taken from there once.

mod rules;

use protoncord_phoenix_api::{
    Host, LogLevel, PcStr, Plugin, Status, export_plugin,
    options::{Opt, Options, Row, table_text},
};
use protonncord_plugin_kit::{edit_content, one_line, saved::that_fit};
use rules::Rules;
use std::{
    ffi::c_void,
    fs,
    path::Path,
    sync::{Arc, PoisonError, RwLock},
};

const OPTIONS: &[Opt] = &[
    Opt::table("rules", "", &["Find, or /regex/g", "Replace with", "Only in messages with"]),
    Opt::switch("edits", "Edited messages too", "", true),
];

/// Channels the original leaves alone, where people share and ask for
/// rules or for help: Vencord's rules channel, Equicord's requests channel,
/// and both support channels.
const EXEMPT_CHANNELS: &[u64] = &[1102784112584040479, 1419347113745059961, 1297590739911573585, 1026515880080842772];

struct Shared {
    host: Host,
    options: Options,
    rules: RwLock<Arc<Rules>>,
}

struct TextReplace {
    shared: Arc<Shared>,
}

impl Shared {
    fn rules(&self) -> Arc<Rules> {
        Arc::clone(&self.rules.read().unwrap_or_else(PoisonError::into_inner))
    }

    /// Uses the rules as the table has them now, and names those that
    /// cannot be.
    fn read(&self) {
        let rules = Rules::new(&self.options.rows("rules"));
        // The page is refused whole for a title that is too long.
        let problems = rules.problems.iter().map(|(find, why)| Row::Text { title: one_line(find, 48), subtitle: one_line(why, 120) }).collect();
        *self.rules.write().unwrap_or_else(PoisonError::into_inner) = Arc::new(rules);
        let _ = self.options.set_extra(problems);
    }

    /// Takes the rules of the file an earlier version kept them in, once.
    fn import(&self, folder: &Path) {
        let file = folder.join(rules::FILE);
        let Ok(text) = fs::read_to_string(&file) else { return };
        let Some(rows) = rules::from_file(&text) else {
            self.host.log(LogLevel::WARN, "rules.json cannot be read; its rules are not used");
            self.options.set_notice("Your rules.json cannot be read, so its rules are not used.");
            return;
        };
        if self.options.rows("rules").is_empty() && !rows.is_empty() {
            let kept = that_fit(&rows);
            if let Err(status) = self.options.set_text("rules", &table_text(kept)) {
                self.host.log(LogLevel::WARN, &format!("the rules in rules.json could not be taken over: status {status}"));
                return;
            }
            if kept.len() < rows.len() {
                self.options.set_notice(&format!("{} rules did not fit. rules.imported.json has them.", rows.len() - kept.len()));
            }
        }
        let _ = fs::rename(&file, folder.join("rules.imported.json"));
    }
}

impl Plugin for TextReplace {
    fn new(host: Host) -> Result<Self, Status> {
        let shared = Shared { host, options: Options::load(host, OPTIONS)?, rules: RwLock::new(Arc::new(Rules::default())) };
        Ok(Self { shared: Arc::new(shared) })
    }

    fn start(&mut self) -> Result<(), Status> {
        let shared = &self.shared;
        shared.options.publish("TextReplace", "Replaces text in the messages you send, by your own rules.")?;
        // A changed option is published at once, so the page is there first.
        if let Ok(folder) = shared.host.data_dir() {
            shared.import(&folder);
        }
        shared.read();
        let user = (&raw const self.shared).cast_mut().cast();
        // SAFETY: the plugin instance, and the Arc in it, outlive the
        // registration; the host drains events before dropping it.
        unsafe { shared.options.settings().set_handler(Some(on_event), user)? };
        let hook = Arc::clone(shared);
        shared.host.send_hooks()?.set(move |outgoing| {
            if EXEMPT_CHANNELS.contains(&outgoing.channel) || (outgoing.message != 0 && !hook.options.on("edits")) {
                return None;
            }
            let rules = hook.rules();
            if rules.active() == 0 {
                return None;
            }
            edit_content(outgoing.body, |content| rules.apply(content))
        })
    }

    fn stop(&mut self) -> Result<(), Status> {
        Ok(())
    }
}

unsafe extern "C" fn on_event(user: *mut c_void, id: PcStr, _channel: u64, value: u8) {
    let _ = std::panic::catch_unwind(|| {
        // SAFETY: the user pointer is the plugin's `Arc<Shared>`.
        let shared = unsafe { &*user.cast::<Arc<Shared>>() };
        if let Ok(id) = unsafe { id.as_str() }
            && shared.options.handle(id, value) == Ok(true)
            && id == "rules"
        {
            shared.read();
        }
    });
}

export_plugin! {
    type: TextReplace,
    id: "protonncord.text-replace",
    name: "TextReplace",
    version: "0.1.0",
    capabilities: ["send", "settings", "storage"]
}
