//! Unindent: Vencord's plugin of the same name for Phoenix. Code blocks
//! lose the indentation every line shares, in messages shown and in the
//! messages you send.

use protoncord_phoenix_api::{
    Host, PcStr, Plugin, Status, export_plugin,
    options::{Opt, Options},
};
use protonncord_plugin_kit::{edit_content, render::change_content};
use std::{ffi::c_void, sync::Arc};

const OPTIONS: &[Opt] = &[
    Opt::section("Code blocks", ""),
    Opt::switch("shown", "In messages shown", "Code blocks in chat are drawn without their shared indentation", true),
    Opt::switch("sent", "In messages you send", "And in messages you edit", true),
];

/// `code` without the indentation all its lines share. Tabs count as four
/// spaces: people cannot send tabs, but bots can.
fn unindent(code: &str) -> String {
    let mut normalized = String::with_capacity(code.len());
    for line in code.split_inclusive('\n') {
        let body = line.trim_start_matches([' ', '\t']);
        let leading = &line[..line.len() - body.len()];
        for byte in leading.bytes() {
            normalized.push_str(if byte == b'\t' { "    " } else { " " });
        }
        normalized.push_str(body);
    }
    let code = normalized;
    let indent = code
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| line.len() - line.trim_start_matches(' ').len())
        .min()
        .unwrap_or(0);
    if indent == 0 {
        return code;
    }
    code.split('\n')
        .map(|line| {
            let spaces = line.len() - line.trim_start_matches(' ').len();
            &line[spaces.min(indent)..]
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// `text` with every fenced code block unindented; inline code and blocks
/// on one line are left alone.
fn unindent_blocks(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find("```") {
        let Some(length) = rest[start + 3..].find("```") else { break };
        let end = start + 3 + length + 3;
        let block = &rest[start..end];
        out.push_str(&rest[..start]);
        out.push_str(&unindent_block(block));
        rest = &rest[end..];
    }
    out.push_str(rest);
    out
}

/// One fenced block, its fences included.
fn unindent_block(block: &str) -> String {
    let inner = &block[3..block.len() - 3];
    let Some((first, body)) = inner.split_once('\n') else { return block.to_owned() };
    let (body, closing) = match body.strip_suffix('\n') {
        Some(body) => (body, "\n"),
        None => (body, ""),
    };
    format!("```{first}\n{}{closing}```", unindent(body))
}

struct Unindent {
    host: Host,
    options: Arc<Options>,
}

impl Plugin for Unindent {
    fn new(host: Host) -> Result<Self, Status> {
        Ok(Self { host, options: Arc::new(Options::load(host, OPTIONS)?) })
    }

    fn start(&mut self) -> Result<(), Status> {
        self.options.publish("Unindent", "Trims the indentation code blocks share.")?;
        // SAFETY: the plugin instance outlives the registration; the host
        // drains events before dropping it.
        unsafe { self.options.settings().set_handler(Some(on_event), (self as *mut Self).cast())? };
        let options = Arc::clone(&self.options);
        self.host.render()?.set(move |shown| {
            if !options.on("shown") || !shown.json.contains("```") {
                return None;
            }
            change_content(shown.json, |message| Some(unindent_blocks(&message.content)))
        })?;
        let options = Arc::clone(&self.options);
        self.host.send_hooks()?.set(move |outgoing| {
            if !options.on("sent") {
                return None;
            }
            edit_content(outgoing.body, |content| Some(unindent_blocks(content)))
        })?;
        Ok(())
    }
}

unsafe extern "C" fn on_event(user: *mut c_void, id: PcStr, _channel: u64, value: u8) {
    let _ = std::panic::catch_unwind(|| {
        // SAFETY: the user pointer is the plugin instance.
        let plugin = unsafe { &*user.cast::<Unindent>() };
        if let Ok(id) = unsafe { id.as_str() }
            && plugin.options.handle(id, value) == Ok(true)
            && id == "shown"
            && let Ok(render) = plugin.host.render()
        {
            let _ = render.refresh();
        }
    });
}

export_plugin! {
    type: Unindent,
    id: "protonncord.unindent",
    name: "Unindent",
    version: "0.1.0",
    capabilities: ["render", "send", "settings", "storage"]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_indentation_goes() {
        assert_eq!(unindent("\ta\tb\r\n\t\t\r\n\t  c\r\n"), "a\tb\r\n    \r\n  c\r\n");
        assert_eq!(unindent("    a\n      b\n    c"), "a\n  b\nc");
        assert_eq!(unindent("\ta\n\t\tb"), "a\n    b");
        assert_eq!(unindent("a\n  b"), "a\n  b");
        // Blank lines do not count, and keep what they have.
        assert_eq!(unindent("    a\n\n    b"), "a\n\nb");
    }

    #[test]
    fn only_fenced_blocks_change() {
        let text = "see `  x` and\n```rs\n    fn a() {}\n        b\n```\nend";
        assert_eq!(unindent_blocks(text), "see `  x` and\n```rs\nfn a() {}\n    b\n```\nend");
        assert_eq!(unindent_blocks("```  one line```"), "```  one line```");
        assert_eq!(unindent_blocks("```\n  a\n  b```"), "```\na\nb```");
        assert_eq!(unindent_blocks("``` unclosed\n   a"), "``` unclosed\n   a");
    }
}
