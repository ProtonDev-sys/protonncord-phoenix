//! Reading the message a renderer is given and writing its answer
//! (`protoncord.render`).

use serde_json::{Value, json};

/// The author of a message being drawn.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Author {
    pub id: u64,
    pub username: String,
    pub global_name: Option<String>,
    pub bot: bool,
}

impl Author {
    /// The name Discord shows: the display name, or else the username.
    pub fn shown_name(&self) -> &str {
        self.global_name.as_deref().filter(|name| !name.is_empty()).unwrap_or(&self.username)
    }
}

/// A message about to be drawn.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Message {
    pub id: u64,
    pub channel: u64,
    /// The server, or 0.
    pub guild: u64,
    pub author: Author,
    pub content: String,
    /// Discord's message type: 0 for an ordinary message, 19 for a reply.
    pub kind: u8,
    pub flags: u64,
    /// When it was sent, in milliseconds since 1970.
    pub timestamp: u64,
    pub attachments: usize,
    pub embeds: usize,
    pub stickers: Vec<Sticker>,
}

/// One of a message's stickers.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Sticker {
    pub id: u64,
    pub name: String,
}

fn id(value: &Value) -> u64 {
    value.as_str().and_then(|text| text.parse().ok()).unwrap_or(0)
}

/// The message a renderer was given.
pub fn message(json: &str) -> Option<Message> {
    let value: Value = serde_json::from_str(json).ok()?;
    let author = &value["author"];
    Some(Message {
        id: id(&value["id"]),
        channel: id(&value["channel_id"]),
        guild: id(&value["guild_id"]),
        author: Author {
            id: id(&author["id"]),
            username: author["username"].as_str().unwrap_or_default().to_owned(),
            global_name: author["global_name"].as_str().map(str::to_owned),
            bot: author["bot"].as_bool().unwrap_or(false),
        },
        content: value["content"].as_str()?.to_owned(),
        kind: value["type"].as_u64().unwrap_or(0) as u8,
        flags: value["flags"].as_u64().unwrap_or(0),
        timestamp: value["timestamp"].as_u64().unwrap_or(0),
        attachments: value["attachments"].as_u64().unwrap_or(0) as usize,
        embeds: value["embeds"].as_u64().unwrap_or(0) as usize,
        stickers: value["stickers"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|sticker| Sticker {
                id: id(&sticker["id"]),
                name: sticker["name"].as_str().unwrap_or_default().to_owned(),
            })
            .filter(|sticker| sticker.id != 0)
            .collect(),
    })
}

/// What a renderer wants drawn differently. Empty, it changes nothing.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Change {
    /// Markdown to draw in place of the message's text.
    pub content: Option<String>,
    /// Lines of small text under the message.
    pub accessories: Vec<String>,
    /// Take the message out of chat (needs `messages: hide`).
    pub hide: bool,
    /// Draw the message without its attachments and embeds.
    pub hide_media: bool,
    /// Draw the message without its stickers.
    pub hide_stickers: bool,
    /// Styled stretches of the text: of `content` when it is set, else of
    /// the text the renderer was given.
    pub spans: Vec<Span>,
}

/// A stretch of a message's text drawn in its own style. `start` and `end`
/// are byte offsets; a colour is CSS (`#ff8800`, `rgb(...)`, `hsl(...)`)
/// or a theme token's name such as `text-link`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Span {
    pub start: usize,
    pub end: usize,
    pub color: Option<String>,
    pub background: Option<String>,
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    pub strikethrough: bool,
}

impl Span {
    /// The text at `range` drawn in `color`.
    pub fn colored(range: std::ops::Range<usize>, color: impl Into<String>) -> Self {
        Self { start: range.start, end: range.end, color: Some(color.into()), ..Self::default() }
    }

    fn to_json(&self) -> Value {
        let mut span = json!({ "start": self.start, "end": self.end });
        if let Some(color) = &self.color {
            span["color"] = json!(color);
        }
        if let Some(color) = &self.background {
            span["background"] = json!(color);
        }
        for (set, name) in [
            (self.bold, "bold"),
            (self.italic, "italic"),
            (self.underline, "underline"),
            (self.strikethrough, "strikethrough"),
        ] {
            if set {
                span[name] = json!(true);
            }
        }
        span
    }
}

impl Change {
    pub fn content(text: impl Into<String>) -> Self {
        Self { content: Some(text.into()), ..Self::default() }
    }

    pub fn hide() -> Self {
        Self { hide: true, ..Self::default() }
    }

    pub fn accessory(text: impl Into<String>) -> Self {
        Self { accessories: vec![text.into()], ..Self::default() }
    }

    pub fn hide_media() -> Self {
        Self { hide_media: true, ..Self::default() }
    }

    pub fn is_empty(&self) -> bool {
        self.content.is_none()
            && self.accessories.is_empty()
            && !self.hide
            && !self.hide_media
            && !self.hide_stickers
            && self.spans.is_empty()
    }

    /// The renderer's answer, or `None` when it changes nothing.
    pub fn answer(&self) -> Option<String> {
        if self.is_empty() {
            return None;
        }
        let mut answer = json!({});
        if let Some(content) = &self.content {
            answer["content"] = json!(content);
        }
        if !self.accessories.is_empty() {
            answer["accessories"] = json!(self.accessories);
        }
        if self.hide {
            answer["hide"] = json!(true);
        }
        if self.hide_media {
            answer["hide_media"] = json!(true);
        }
        if self.hide_stickers {
            answer["hide_stickers"] = json!(true);
        }
        if !self.spans.is_empty() {
            answer["spans"] = Value::Array(self.spans.iter().map(Span::to_json).collect());
        }
        Some(answer.to_string())
    }
}

/// A renderer that changes only the text: the answer for `json` when
/// `change` returns different text.
pub fn change_content(json: &str, change: impl FnOnce(&Message) -> Option<String>) -> Option<String> {
    let message = message(json)?;
    let text = change(&message).filter(|text| *text != message.content)?;
    Change::content(text).answer()
}

#[cfg(test)]
mod tests {
    use super::*;

    const SHOWN: &str = r#"{"id":"12","channel_id":"34","guild_id":null,"author":{"id":"56","username":"someone","global_name":null,"bot":false},"content":"hi","type":19,"flags":4,"timestamp":1700000000000,"attachments":1,"embeds":0,"stickers":[{"id":"78","name":"Wave"}]}"#;

    #[test]
    fn the_message_is_read() {
        let message = message(SHOWN).unwrap();
        assert_eq!((message.id, message.channel, message.guild), (12, 34, 0));
        assert_eq!(message.author.shown_name(), "someone");
        assert_eq!((message.kind, message.flags, message.attachments), (19, 4, 1));
        assert_eq!(message.content, "hi");
        assert_eq!(message.stickers, vec![Sticker { id: 78, name: "Wave".into() }]);
    }

    #[test]
    fn an_answer_holds_only_what_changes() {
        assert_eq!(Change::default().answer(), None);
        assert_eq!(Change::hide().answer().as_deref(), Some(r#"{"hide":true}"#));
        assert_eq!(Change::hide_media().answer().as_deref(), Some(r#"{"hide_media":true}"#));
        let stickers = Change { hide_stickers: true, ..Change::default() };
        assert_eq!(stickers.answer().as_deref(), Some(r#"{"hide_stickers":true}"#));
        assert_eq!(change_content(SHOWN, |_| Some("hi".into())), None);
        assert_eq!(change_content(SHOWN, |_| Some("ho".into())).as_deref(), Some(r#"{"content":"ho"}"#));
        let styled = Change {
            spans: vec![Span::colored(0..2, "#ff8800"), Span { start: 0, end: 1, bold: true, ..Span::default() }],
            ..Change::default()
        };
        assert_eq!(
            styled.answer().as_deref(),
            Some(r##"{"spans":[{"color":"#ff8800","end":2,"start":0},{"bold":true,"end":1,"start":0}]}"##)
        );
    }
}
