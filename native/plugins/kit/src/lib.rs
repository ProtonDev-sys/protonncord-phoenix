//! What the bundled plugins share: changing the JSON body of a message on
//! its way out, a plugin's composer button, and commands made at run time.

pub use serde_json;
pub mod cdn;
pub mod clock;
pub mod authors;
pub mod commands;
pub mod fetch;
pub mod render;
pub mod header;
pub mod invites;
pub mod known;
pub mod member_list;
pub mod people;
pub mod lzutf8;
pub mod presence;
pub mod sounds;
pub mod soon;
pub mod pings;
pub mod voice;
pub mod servers;
pub mod zip;
pub mod palette;
pub mod gif;
pub mod saved;
pub mod text;
use serde_json::{Map, Value};

/// The `content` of a message body, if it has text.
pub fn content(body: &str) -> Option<String> {
    let value: Value = serde_json::from_str(body).ok()?;
    value.get("content")?.as_str().map(str::to_owned)
}

/// A message body with its `content` replaced by what `change` makes of it,
/// or `None` when `change` leaves it or the body has no text.
pub fn edit_content(body: &str, change: impl FnOnce(&str) -> Option<String>) -> Option<String> {
    edit_body(body, |fields| {
        let Some(Value::String(content)) = fields.get("content") else { return false };
        if content.is_empty() {
            return false;
        }
        match change(content) {
            Some(new) if new != *content => {
                fields.insert("content".to_owned(), Value::String(new));
                true
            }
            _ => false,
        }
    })
}

/// A message body as `change` leaves its fields, or `None` when `change`
/// says it changed nothing.
pub fn edit_body(body: &str, change: impl FnOnce(&mut Map<String, Value>) -> bool) -> Option<String> {
    let Value::Object(mut fields) = serde_json::from_str(body).ok()? else { return None };
    change(&mut fields).then(|| Value::Object(fields).to_string())
}

/// When a Discord ID (a snowflake) was made, in milliseconds since 1970.
pub fn snowflake_millis(id: u64) -> u64 {
    (id >> 22) + 1_420_070_400_000
}

/// The message a menu item was clicked on, from the click's target.
pub fn clicked_message(target: &str) -> Option<Map<String, Value>> {
    let Value::Object(mut target) = serde_json::from_str(target).ok()? else { return None };
    match target.remove("message")? {
        Value::Object(message) => Some(message),
        _ => None,
    }
}

/// The ID of what a user, channel or server menu was opened on, from the
/// click's target: `kind` is `"user"`, `"channel"` or `"guild"`.
pub fn clicked_id(target: &str, kind: &str) -> Option<u64> {
    let Value::Object(target) = serde_json::from_str(target).ok()? else { return None };
    match target.get(kind)? {
        Value::Object(object) => id_field(object, "id"),
        _ => None,
    }
}

/// The image or attachment a message's menu was opened on, from the click's
/// target. Given only to a plugin with `messages: read_selected`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClickedMedia {
    pub url: String,
    pub content_type: Option<String>,
    /// The attachment's ID, if it is one rather than an embed's image.
    pub attachment_id: Option<u64>,
}

pub fn clicked_media(target: &str) -> Option<ClickedMedia> {
    let target: Value = serde_json::from_str(target).ok()?;
    let media = target.get("media")?;
    Some(ClickedMedia {
        url: media.get("url")?.as_str()?.to_owned(),
        content_type: media.get("content_type").and_then(Value::as_str).map(str::to_owned),
        attachment_id: media.get("attachment_id").and_then(Value::as_str).and_then(|id| id.parse().ok()),
    })
}

/// One of the attachments of the message a menu was opened on.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Attachment {
    pub id: u64,
    pub filename: String,
    pub url: String,
    pub content_type: Option<String>,
    pub size: u64,
}

impl Attachment {
    /// Whether it is text to read: a `text/` type, one Discord read a
    /// character set for, or a name with a source or text file's extension,
    /// whose type may be a guess (`.ts` is `video/mp2t`).
    pub fn is_text(&self) -> bool {
        const EXTENSIONS: &[&str] = &[
            "txt", "md", "log", "json", "csv", "xml", "yml", "yaml", "toml", "ini", "cfg", "conf", "rs", "py", "js", "ts",
            "tsx", "jsx", "c", "h", "cpp", "hpp", "cs", "java", "kt", "go", "lua", "sh", "ps1", "bat", "html", "css", "sql",
        ];
        let kind = self.content_type.as_deref().unwrap_or_default();
        let (kind, charset) = kind.split_once(';').map_or((kind, false), |(kind, rest)| (kind, rest.contains("charset=")));
        if charset || kind.starts_with("text/") || matches!(kind.trim(), "application/json" | "application/xml" | "application/x-sh") {
            return true;
        }
        let extension = self.filename.rsplit_once('.').map(|(_, extension)| extension.to_ascii_lowercase());
        extension.is_some_and(|extension| EXTENSIONS.contains(&extension.as_str()))
    }
}

/// The attachments of the message a menu was opened on, from the click's
/// target. Given only to a plugin with `messages: read_selected`, and never
/// in a conversation Secure Messaging protects.
pub fn clicked_attachments(target: &str) -> Vec<Attachment> {
    let Some(message) = clicked_message(target) else { return Vec::new() };
    let Some(Value::Array(list)) = message.get("attachments") else { return Vec::new() };
    list.iter()
        .filter_map(|item| {
            Some(Attachment {
                id: snowflake(item.get("id")?),
                filename: item.get("filename")?.as_str()?.to_owned(),
                url: item.get("url")?.as_str()?.to_owned(),
                content_type: item.get("content_type").and_then(Value::as_str).map(str::to_owned),
                size: item.get("size").and_then(Value::as_u64).unwrap_or(0),
            })
        })
        .filter(|attachment| attachment.id != 0)
        .collect()
}

/// The link a message's menu was opened on, from the click's target. Given
/// only to a plugin with `messages: read_selected`.
pub fn clicked_link(target: &str) -> Option<String> {
    let target: Value = serde_json::from_str(target).ok()?;
    target.get("link")?.get("url")?.as_str().map(str::to_owned)
}

/// A server emoji a message's menu was opened on.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ClickedEmoji {
    pub id: u64,
    /// From the message's text; `None` when the text does not write it.
    pub name: Option<String>,
    pub animated: bool,
}

impl ClickedEmoji {
    /// Its markdown, `<:name:id>` or `<a:name:id>`, when its name is known.
    pub fn markdown(&self) -> Option<String> {
        let name = self.name.as_deref()?;
        Some(format!("<{}:{name}:{}>", if self.animated { "a" } else { "" }, self.id))
    }

    /// Its image on Discord's CDN, a GIF when it is animated.
    pub fn image_url(&self) -> String {
        let extension = if self.animated { "gif" } else { "png" };
        format!("https://cdn.discordapp.com/emojis/{}.{extension}", self.id)
    }
}

/// The server emoji a message's menu was opened on, from the click's
/// target. Given only to a plugin with `messages: read_selected`.
pub fn clicked_emoji(target: &str) -> Option<ClickedEmoji> {
    let target: Value = serde_json::from_str(target).ok()?;
    let emoji = target.get("emoji")?.as_object()?;
    Some(ClickedEmoji {
        id: id_field(emoji, "id")?,
        name: emoji.get("name").and_then(Value::as_str).map(str::to_owned),
        animated: emoji.get("animated").and_then(Value::as_bool).unwrap_or(false),
    })
}

/// The server role a role menu was opened on, from the click's target.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClickedRole {
    pub id: u64,
    /// Its server, `None` where Phoenix has not loaded the role (a role in a
    /// profile is clicked without its server).
    pub guild_id: Option<u64>,
    /// Its name, given only to a plugin with `messages: read_selected`, and
    /// only where Phoenix has the role.
    pub name: Option<String>,
    /// Its colour as `#rrggbb`, `None` for none (or not given, as `name`).
    pub color: Option<String>,
}

impl ClickedRole {
    /// The text that mentions the role in a message: `<@&id>`.
    pub fn mention(&self) -> String {
        format!("<@&{}>", self.id)
    }
}

/// The role a role menu was opened on, from the click's target.
pub fn clicked_role(target: &str) -> Option<ClickedRole> {
    let target: Value = serde_json::from_str(target).ok()?;
    let Value::Object(role) = target.get("role")? else { return None };
    let text = |key: &str| role.get(key).and_then(Value::as_str).map(str::to_owned);
    Some(ClickedRole {
        id: id_field(role, "id").filter(|&id| id != 0)?,
        guild_id: id_field(role, "guild_id").filter(|&id| id != 0),
        name: text("name"),
        color: text("color"),
    })
}

/// A snowflake given as a string in a JSON object, such as a message's `id`.
pub fn id_field(object: &Map<String, Value>, key: &str) -> Option<u64> {
    object.get(key)?.as_str()?.parse().ok()
}

/// Discord's message flag that sends without notifying anyone.
pub const SUPPRESS_NOTIFICATIONS: u64 = 1 << 12;

/// Splits text into what is code (inline or fenced) and what is not, in
/// order: `(is_code, part)`. Plugins that change wording leave code alone.
pub fn code_spans(text: &str) -> Vec<(bool, &str)> {
    let mut parts = Vec::new();
    let mut rest = text;
    while let Some(start) = rest.find('`') {
        let fence = if rest[start..].starts_with("```") { "```" } else { "`" };
        let Some(end) = rest[start + fence.len()..].find(fence) else { break };
        let end = start + fence.len() + end + fence.len();
        if start > 0 {
            parts.push((false, &rest[..start]));
        }
        parts.push((true, &rest[start..end]));
        rest = &rest[end..];
    }
    if !rest.is_empty() {
        parts.push((false, rest));
    }
    parts
}

/// `text` with `change` applied to everything outside code.
pub fn outside_code(text: &str, mut change: impl FnMut(&str) -> String) -> String {
    code_spans(text).into_iter().map(|(code, part)| if code { part.to_owned() } else { change(part) }).collect()
}

/// The local time of day: hours, minutes and seconds.
pub fn local_clock() -> (u32, u32, u32) {
    // SAFETY: GetLocalTime fills the structure it is given.
    let time = unsafe {
        let mut time = std::mem::zeroed();
        windows_sys::Win32::System::SystemInformation::GetLocalTime(&mut time);
        time
    };
    (u32::from(time.wHour), u32::from(time.wMinute), u32::from(time.wSecond))
}

/// The local time, as `14:02, 4 Dec`.
pub fn local_time() -> String {
    const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    // SAFETY: GetLocalTime fills the structure it is given.
    let time = unsafe {
        let mut time = std::mem::zeroed();
        windows_sys::Win32::System::SystemInformation::GetLocalTime(&mut time);
        time
    };
    let month = MONTHS.get(usize::from(time.wMonth).wrapping_sub(1)).copied().unwrap_or("");
    format!("{:02}:{:02}, {} {month}", time.wHour, time.wMinute, time.wDay)
}

/// Today's local date, as `2026-12-05`.
pub fn local_date() -> String {
    // SAFETY: GetLocalTime fills the structure it is given.
    let time = unsafe {
        let mut time = std::mem::zeroed();
        windows_sys::Win32::System::SystemInformation::GetLocalTime(&mut time);
        time
    };
    format!("{:04}-{:02}-{:02}", time.wYear, time.wMonth, time.wDay)
}

/// `text` on one line and at most `most` characters, for a settings row.
pub fn one_line(text: &str, most: usize) -> String {
    let mut words = text.split(|letter: char| letter.is_whitespace() || letter.is_control()).filter(|word| !word.is_empty());
    let Some(first) = words.next() else { return "(no text)".to_owned() };
    let mut line = first.chars().chain(words.flat_map(|word| std::iter::once(' ').chain(word.chars())));
    let mut cut: String = line.by_ref().take(most).collect();
    if line.next().is_some() {
        cut.push('\u{2026}');
    }
    cut
}

/// `text` as Discord's markdown draws it as it is written: its markup
/// escaped, its control characters gone, and cut after `most` characters.
pub fn plain(text: &str, most: usize) -> String {
    let mut out = String::with_capacity(text.len());
    for (count, letter) in text.chars().filter(|letter| !letter.is_control()).enumerate() {
        if count == most {
            out.push('\u{2026}');
            break;
        }
        if "\\*_~`|[]()<>#-:".contains(letter) {
            out.push('\\');
        }
        out.push(letter);
    }
    out
}

/// IDs written in a line of text, separated by commas or spaces.
pub fn ids(text: &str) -> std::collections::HashSet<u64> {
    text.split([',', ' ', '\n']).filter_map(|id| id.trim().parse().ok()).collect()
}

/// The name Discord shows for a user object: their display name, or else
/// their username.
pub fn user_name(user: &Value) -> Option<&str> {
    user["global_name"].as_str().or(user["username"].as_str()).filter(|name| !name.is_empty())
}

/// A snowflake written as a string in Discord's JSON.
pub fn snowflake(value: &Value) -> u64 {
    value.as_str().and_then(|id| id.parse().ok()).unwrap_or(0)
}

/// One user, conversation or server as the events interface's `lookup`
/// and `list` describe it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Named {
    pub id: u64,
    pub name: String,
    /// A user's username, or empty.
    pub username: String,
    /// A user's relationship type (1 friend, 2 blocked, 3 incoming request,
    /// 4 outgoing), or a conversation's channel type (1 DM, 3 group DM).
    pub kind: i64,
    pub bot: bool,
    /// A conversation's server, or 0.
    pub guild: u64,
    /// A conversation's members.
    pub recipients: Vec<u64>,
    /// Who is in a voice channel.
    pub voice: Vec<u64>,
}

impl Named {
    pub fn from_value(value: &Value) -> Option<Self> {
        let id = snowflake(&value["id"]);
        let ids = |field: &str| value[field].as_array().map_or_else(Vec::new, |ids| ids.iter().map(snowflake).collect());
        (id != 0).then(|| Self {
            id,
            name: value["name"].as_str().unwrap_or_default().to_owned(),
            username: value["username"].as_str().unwrap_or_default().to_owned(),
            kind: value["relationship"].as_i64().or_else(|| value["type"].as_i64()).unwrap_or(0),
            bot: value["bot"].as_bool() == Some(true),
            guild: snowflake(&value["guild"]),
            recipients: ids("recipients"),
            voice: ids("voice"),
        })
    }

    /// What `lookup` wrote.
    pub fn parse(json: &str) -> Option<Self> {
        Self::from_value(&serde_json::from_str(json).ok()?)
    }

    /// What `list` wrote.
    pub fn parse_list(json: &str) -> Vec<Self> {
        serde_json::from_str::<Value>(json)
            .ok()
            .and_then(|value| value.as_array().map(|items| items.iter().filter_map(Self::from_value).collect()))
            .unwrap_or_default()
    }

    /// Its name, or else its ID as a placeholder.
    pub fn shown(&self, what: &str) -> String {
        if self.name.is_empty() { format!("{what} {}", self.id) } else { self.name.clone() }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rows_are_one_short_line() {
        assert_eq!(one_line("", 10), "(no text)");
        assert_eq!(one_line("a  b\nc", 10), "a b c");
        assert_eq!(one_line(&"a".repeat(20), 10).chars().count(), 11);
        assert_eq!(ids("1, 2,x\n3"), std::collections::HashSet::from([1, 2, 3]));
        assert_eq!(user_name(&serde_json::json!({"username": "ann", "global_name": null})), Some("ann"));
    }

    #[test]
    fn markup_is_written_out() {
        assert_eq!(plain("a *b*\n[c](d)", 20), "a \\*b\\*\\[c\\]\\(d\\)");
        assert_eq!(plain("abcdef", 3), "abc\u{2026}");
        assert_eq!(plain("abc", 3), "abc");
    }

    #[test]
    fn content_is_changed_and_other_fields_kept() {
        let body = r#"{"content":"hi","nonce":"1","flags":0}"#;
        let changed = edit_content(body, |text| Some(format!("{text}!"))).unwrap();
        let value: Value = serde_json::from_str(&changed).unwrap();
        assert_eq!(value["content"], "hi!");
        assert_eq!(value["nonce"], "1");
        assert_eq!(edit_content(body, |text| Some(text.to_owned())), None);
        assert_eq!(edit_content(r#"{"content":""}"#, |_| Some("x".into())), None);
    }

    #[test]
    fn clicked_messages_and_their_ids_are_read() {
        let message = clicked_message(r#"{"message":{"id":"175928847299117063","channel_id":"2"}}"#).unwrap();
        assert_eq!(id_field(&message, "id"), Some(175_928_847_299_117_063));
        assert_eq!(snowflake_millis(175_928_847_299_117_063), 1_462_015_105_796);
        assert!(clicked_message("{}").is_none());
        assert!(clicked_message("not json").is_none());
    }

    #[test]
    fn what_the_events_interface_names_is_read() {
        let friend = Named::parse(r#"{"id":"40","name":"Bob","username":"bob1","relationship":1,"bot":false}"#).unwrap();
        assert_eq!((friend.id, friend.name.as_str(), friend.kind), (40, "Bob", 1));
        assert_eq!(friend.username, "bob1");
        let list = Named::parse_list(r#"[{"id":"20","name":"","type":3,"recipients":["40","41"],"voice":[]},{"id":"0"}]"#);
        assert_eq!(list.len(), 1);
        assert_eq!((list[0].kind, list[0].recipients.as_slice(), list[0].shown("Group").as_str()), (3, &[40, 41][..], "Group 20"));
        assert!(Named::parse("not json").is_none());
    }

    #[test]
    fn clicked_users_channels_and_servers_give_their_id() {
        assert_eq!(clicked_id(r#"{"user":{"id":"42"}}"#, "user"), Some(42));
        assert_eq!(clicked_id(r#"{"guild":{"id":"7"}}"#, "guild"), Some(7));
        assert_eq!(clicked_id(r#"{"user":{"id":"42"}}"#, "channel"), None);
        assert_eq!(clicked_id(r#"{"channel":{"id":42}}"#, "channel"), None);
        assert_eq!(clicked_id("not json", "user"), None);
    }

    #[test]
    fn a_clicked_role_gives_its_mention() {
        let full = clicked_role(r##"{"role":{"id":"2","guild_id":"1","name":"Mods","color":"#e91e63"}}"##).unwrap();
        assert_eq!(full, ClickedRole { id: 2, guild_id: Some(1), name: Some("Mods".into()), color: Some("#e91e63".into()) });
        assert_eq!(full.mention(), "<@&2>");
        let bare = clicked_role(r#"{"role":{"id":"2","guild_id":"1"}}"#).unwrap();
        assert_eq!((bare.name, bare.color), (None, None));
        let profile = clicked_role(r#"{"role":{"id":"2","guild_id":null}}"#).unwrap();
        assert_eq!((profile.id, profile.guild_id), (2, None));
        assert_eq!(clicked_role(r#"{"role":{"guild_id":"1"}}"#), None);
        assert_eq!(clicked_role(r#"{"user":{"id":"2"}}"#), None);
    }

    #[test]
    fn clicked_images_and_links_are_read() {
        let media = clicked_media(r#"{"message":{"id":"1"},"media":{"url":"https://a.b/c.png","content_type":"image/png","attachment_id":"9"}}"#)
            .unwrap();
        assert_eq!(media.url, "https://a.b/c.png");
        assert_eq!(media.content_type.as_deref(), Some("image/png"));
        assert_eq!(media.attachment_id, Some(9));
        let embed = clicked_media(r#"{"media":{"url":"https://a.b/d.png","content_type":null,"attachment_id":null}}"#).unwrap();
        assert_eq!((embed.content_type, embed.attachment_id), (None, None));
        assert!(clicked_media(r#"{"message":{"id":"1"}}"#).is_none());
        assert_eq!(clicked_link(r#"{"link":{"url":"https://example.com/"}}"#).as_deref(), Some("https://example.com/"));
        assert!(clicked_link("not json").is_none());
    }

    #[test]
    fn a_clicked_emoji_gives_its_markdown_and_image() {
        let emoji = clicked_emoji(r#"{"message":{"id":"1"},"emoji":{"id":"42","name":"wave","animated":false}}"#).unwrap();
        assert_eq!(emoji.markdown().as_deref(), Some("<:wave:42>"));
        assert_eq!(emoji.image_url(), "https://cdn.discordapp.com/emojis/42.png");
        let spin = ClickedEmoji { id: 7, name: Some("spin".into()), animated: true };
        assert_eq!(spin.markdown().as_deref(), Some("<a:spin:7>"));
        assert_eq!(spin.image_url(), "https://cdn.discordapp.com/emojis/7.gif");
        let unnamed = clicked_emoji(r#"{"emoji":{"id":"42","name":null,"animated":false}}"#).unwrap();
        assert_eq!(unnamed.markdown(), None);
        assert_eq!(clicked_emoji(r#"{"message":{"id":"1"}}"#), None);
    }

    #[test]
    fn clicked_attachments_are_read_and_text_is_told_apart() {
        let target = r#"{"message":{"id":"1","channel_id":"2","attachments":[
            {"id":"5","filename":"notes.txt","url":"https://cdn.discordapp.com/a/notes.txt","content_type":"text/plain; charset=utf-8","size":12},
            {"id":"6","filename":"main.rs","url":"https://cdn.discordapp.com/a/main.rs","content_type":null,"size":3},
            {"id":"7","filename":"cat.png","url":"https://cdn.discordapp.com/a/cat.png","content_type":"image/png","size":9},
            {"id":"0","filename":"x","url":"https://x"}]}}"#;
        let attachments = clicked_attachments(target);
        assert_eq!(attachments.len(), 3);
        assert_eq!((attachments[0].id, attachments[0].size), (5, 12));
        let text: Vec<bool> = attachments.iter().map(Attachment::is_text).collect();
        assert_eq!(text, [true, true, false]);
        let typed = |filename: &str, kind: &str| Attachment {
            filename: filename.into(),
            content_type: Some(kind.into()),
            ..Attachment::default()
        };
        assert!(typed("index.ts", "video/mp2t").is_text());
        assert!(typed("site.webmanifest", "application/manifest+json; charset=utf-8").is_text());
        assert!(!typed("clip.mp4", "video/mp4").is_text());
        assert!(clicked_attachments(r#"{"message":{"id":"1"}}"#).is_empty());
    }

    #[test]
    fn code_is_kept_apart() {
        assert_eq!(code_spans("a `b` c ```d``` e"), vec![(false, "a "), (true, "`b`"), (false, " c "), (true, "```d```"), (false, " e")]);
        assert_eq!(code_spans("a `b"), vec![(false, "a `b")]);
        assert_eq!(outside_code("x `x` x", |part| part.to_uppercase()), "X `x` X");
    }
}
