//! PinIcon: Vencord's plugin of the same name for Phoenix. A pin goes on
//! the author line of pinned messages.

use protoncord_phoenix_api::{Host, Plugin, Status, export_plugin};
use protonncord_plugin_kit::header::{Decoration, Headed, headed};

/// What a pinned message's author line shows.
const PIN: &str = "📌";

/// The answer for an author line as the host describes it. Few messages are
/// pinned, and the others are not read further.
fn answer(json: &str) -> Option<String> {
    let says_pinned = [r#""pinned":true"#, r#""pinned": true"#].iter().any(|pinned| json.contains(pinned));
    if says_pinned { decorate(&headed(json)?) } else { None }
}

fn decorate(line: &Headed) -> Option<String> {
    line.pinned.then(|| Decoration::tag(PIN)).and_then(|decoration| decoration.answer())
}

struct PinIcon {
    host: Host,
}

impl Plugin for PinIcon {
    fn new(host: Host) -> Result<Self, Status> {
        Ok(Self { host })
    }

    fn start(&mut self) -> Result<(), Status> {
        let settings = self.host.settings()?;
        settings.publish_page("PinIcon", "Puts a pin on the author line of pinned messages.")?;
        self.host.header()?.set(|line| answer(line.json))
    }
}

export_plugin! {
    type: PinIcon,
    id: "protonncord.pin-icon",
    name: "PinIcon",
    version: "0.1.0",
    capabilities: ["header", "settings"]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_pinned_messages_get_a_pin() {
        let mut line = Headed::default();
        assert_eq!(decorate(&line), None);
        line.pinned = true;
        assert_eq!(decorate(&line).as_deref(), Some(r#"{"tags":["📌"]}"#));
        assert_eq!(answer(r#"{"id":"1","content":"","pinned":true}"#).as_deref(), Some(r#"{"tags":["📌"]}"#));
        assert_eq!(answer(r#"{"id":"1","content":"\"pinned\":true","pinned":false}"#), None);
    }
}
