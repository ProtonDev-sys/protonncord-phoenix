//! AutoCodeblockLanguage: a code block sent without a language is drawn
//! highlighted as the language it looks like. Only how chat shows it
//! changes; the message is left as it was sent.

mod detect;

use protoncord_phoenix_api::{Host, Plugin, SettingsItem, Status, export_plugin};
use protonncord_plugin_kit::render::{Change, message};

const FENCE: &str = "```";

/// `text` with a language added to each fenced code block that has none
/// and looks like one, or `None` when no block changed. A block is
/// untagged when its opening fence ends its line, or when it is all on one
/// line, such as ```` ```let x = 1;``` ````.
fn tag_blocks(text: &str) -> Option<String> {
    let mut out = String::with_capacity(text.len() + 16);
    let mut rest = text;
    let mut changed = false;
    while let Some(open) = rest.find(FENCE) {
        let after = &rest[open + FENCE.len()..];
        let Some(close) = after.find(FENCE) else { break };
        let inner = &after[..close];
        out.push_str(&rest[..open + FENCE.len()]);
        let code = inner.strip_prefix("\r\n").or_else(|| inner.strip_prefix('\n'));
        let one_line = !inner.contains('\n');
        let language = match (code, one_line) {
            (Some(code), _) => detect::language(code),
            (None, true) => detect::language(inner),
            // The first line names its language, or is code itself.
            (None, false) => None,
        };
        if let Some(language) = language {
            out.push_str(language);
            // A block on one line needs its code on a line of its own.
            if code.is_none() {
                out.push('\n');
            }
            changed = true;
        }
        out.push_str(inner);
        out.push_str(FENCE);
        rest = &after[close + FENCE.len()..];
    }
    out.push_str(rest);
    changed.then_some(out)
}

struct AutoCodeblockLanguage {
    host: Host,
}

impl Plugin for AutoCodeblockLanguage {
    fn new(host: Host) -> Result<Self, Status> {
        Ok(Self { host })
    }

    fn start(&mut self) -> Result<(), Status> {
        let settings = self.host.settings()?;
        settings.publish_page("AutoCodeblockLanguage", "Highlights code blocks sent without a language.")?;
        settings.set_items(&[SettingsItem::Text {
            title: "Code blocks",
            subtitle: "Without a language, drawn highlighted as the one they look like",
        }])?;
        self.host.render()?.set(|shown| Change::content(tag_blocks(&message(shown.json)?.content)?).answer())
    }
}

export_plugin! {
    type: AutoCodeblockLanguage,
    id: "protonncord.auto-codeblock-language",
    name: "AutoCodeblockLanguage",
    version: "0.1.0",
    capabilities: ["render", "settings"]
}

#[cfg(test)]
mod tests {
    use super::tag_blocks;

    #[test]
    fn untagged_blocks_get_a_language() {
        assert_eq!(
            tag_blocks("look:\n```\nfn main() {\n    let mut x = 1;\n}\n```").as_deref(),
            Some("look:\n```rust\nfn main() {\n    let mut x = 1;\n}\n```")
        );
        assert_eq!(
            tag_blocks("a ```fn main() { let mut x = 1; }``` b").as_deref(),
            Some("a ```rust\nfn main() { let mut x = 1; }``` b")
        );
    }

    #[test]
    fn tagged_and_unclear_blocks_are_left() {
        assert_eq!(tag_blocks("```py\nprint(1)\n```"), None);
        assert_eq!(tag_blocks("```\nhello there\n```"), None);
        assert_eq!(tag_blocks("no code"), None);
        assert_eq!(tag_blocks("```fn main() {}"), None);
    }

    #[test]
    fn several_blocks_are_each_looked_at() {
        let text = "```\nSELECT a FROM t;\n```\n```\nplain words\n```";
        assert_eq!(tag_blocks(text).as_deref(), Some("```sql\nSELECT a FROM t;\n```\n```\nplain words\n```"));
    }
}
