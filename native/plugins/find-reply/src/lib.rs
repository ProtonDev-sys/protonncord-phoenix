//! FindReply: Vencord's plugin of the same name for Phoenix. A message's
//! menu gets Jump to Reply, which reads the messages after it and moves the
//! chat to the first reply to it. Where nobody replied to it, a window says
//! so, and offers the first later message that mentions its author or
//! replies to another of theirs: an answer sent without a reply.

use protoncord_phoenix_api::{
    Chat, Dialog, DialogOutcome, Host, LogLevel, MENU_ICON_NONE, MENU_MESSAGE, MenuClick, MenuItem, Plugin, Status, export_plugin,
};
use protonncord_plugin_kit::{clicked_message, id_field, serde_json::Value};

const ITEM: &str = "jump-to-reply";
/// How many pages of [`PAGE`] messages after the message are read.
const PAGES: usize = 4;
const PAGE: usize = 50;

fn id_of(value: &Value) -> Option<u64> {
    value.as_u64().or_else(|| value.as_str()?.parse().ok())
}

/// The message that is asked about.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Asked {
    message: u64,
    author: Option<u64>,
}

impl Asked {
    /// Whether `other` replies to the message.
    fn replied_by(&self, other: &Value) -> bool {
        id_of(&other["message_reference"]["message_id"]) == Some(self.message)
    }

    /// Whether `other` mentions the message's author, or replies to another
    /// message of theirs.
    fn author_answered_by(&self, other: &Value) -> bool {
        let Some(author) = self.author else { return false };
        if id_of(&other["author"]["id"]) == Some(author) {
            return false;
        }
        let text = other["content"].as_str().unwrap_or_default();
        text.contains(&format!("<@{author}>"))
            || text.contains(&format!("<@!{author}>"))
            || other["mentions"].as_array().is_some_and(|mentions| mentions.iter().any(|user| id_of(&user["id"]) == Some(author)))
            || id_of(&other["referenced_message"]["author"]["id"]) == Some(author)
    }

    /// The first of `messages` in time that is after the message and `is`.
    fn first(&self, messages: &[Value], is: impl Fn(&Self, &Value) -> bool) -> Option<u64> {
        let later = messages.iter().filter_map(|other| Some((id_of(&other["id"])?, other)));
        later.filter(|&(id, other)| id > self.message && is(self, other)).map(|(id, _)| id).min()
    }
}

/// What the messages after one hold.
#[derive(Debug, Default, PartialEq, Eq)]
struct Found {
    reply: Option<u64>,
    /// The first message that answers its author some other way.
    answer: Option<u64>,
    /// How many messages were read.
    read: usize,
}

/// Reads up to [`PAGES`] pages after the message, oldest page first, until
/// one has a reply.
fn find(asked: &Asked, mut page: impl FnMut(u64) -> Result<Vec<Value>, Status>) -> Result<Found, Status> {
    let (mut after, mut found) = (asked.message, Found::default());
    for _ in 0..PAGES {
        let messages = page(after)?;
        found.read += messages.len();
        found.reply = asked.first(&messages, Asked::replied_by);
        if found.reply.is_some() {
            break;
        }
        found.answer = found.answer.or_else(|| asked.first(&messages, Asked::author_answered_by));
        match messages.iter().filter_map(|message| id_of(&message["id"])).max() {
            Some(newest) if messages.len() == PAGE && newest > after => after = newest,
            _ => break,
        }
    }
    Ok(found)
}

/// What the window says where there is no reply.
fn no_reply(read: usize) -> String {
    match read {
        0 => "There are no messages after this one.".to_owned(),
        1 => "The one message after this one does not reply to it.".to_owned(),
        _ => format!("None of the {read} messages after this one replies to it."),
    }
}

fn jump(host: Host, chat: Chat, click: &MenuClick<'_>) -> Result<(), Status> {
    if click.item != ITEM {
        return Ok(());
    }
    let Some(message) = clicked_message(click.target) else { return Ok(()) };
    let (Some(id), Some(channel)) = (id_field(&message, "id"), id_field(&message, "channel_id")) else { return Ok(()) };
    let author = match message.get("author") {
        Some(Value::Object(author)) => id_field(author, "id"),
        _ => None,
    };
    let page = |after: u64| -> Result<Vec<Value>, Status> {
        let page = chat.history(channel, &format!(r#"{{"after":"{after}","limit":{PAGE}}}"#))?;
        protonncord_plugin_kit::serde_json::from_str(&page).map_err(|_| protoncord_phoenix_api::ERROR)
    };
    let window = |body: &str, buttons: &[&str]| {
        host.desktop()?.show(&Dialog { title: "No reply", body, markdown: false, buttons, image: None, active: None })
    };
    let found = match find(&Asked { message: id, author }, page) {
        Ok(found) => found,
        Err(status) => {
            host.log(LogLevel::WARN, &format!("could not read the messages after this one: {status}"));
            window("The messages after this one could not be read.", &[])?;
            return Ok(());
        }
    };
    if let Some(reply) = found.reply {
        chat.jump(channel, reply)?;
        host.log(LogLevel::INFO, "jumped to a reply");
        return Ok(());
    }
    host.log(LogLevel::INFO, "found no reply");
    let buttons: &[&str] = if found.answer.is_some() { &["Jump to Next Mention"] } else { &[] };
    if let (DialogOutcome::Button(_), Some(answer)) = (window(&no_reply(found.read), buttons)?, found.answer) {
        chat.jump(channel, answer)?;
        host.log(LogLevel::INFO, "jumped to a mention of the author");
    }
    Ok(())
}

struct FindReply {
    host: Host,
}

impl Plugin for FindReply {
    fn new(host: Host) -> Result<Self, Status> {
        Ok(Self { host })
    }

    fn start(&mut self) -> Result<(), Status> {
        let (host, chat) = (self.host, self.host.chat()?);
        host.settings()?.publish_page("FindReply", "Jump to the first reply to a message from its menu.")?;
        let menus = host.menus()?;
        menus.set_handler(move |click| {
            if let Err(status) = jump(host, chat, click) {
                host.log(LogLevel::WARN, &format!("could not look for a reply: {status}"));
            }
        })?;
        menus.set_items(&[MenuItem { menu: MENU_MESSAGE, id: ITEM, label: "Jump to Reply", flags: 0, icon: MENU_ICON_NONE }])
    }
}

export_plugin! {
    type: FindReply,
    id: "protonncord.find-reply",
    name: "FindReply",
    version: "0.1.0",
    capabilities: ["menus", "chat", "desktop", "settings"]
}

#[cfg(test)]
mod tests {
    use super::*;
    use protonncord_plugin_kit::serde_json::json;

    const ASKED: Asked = Asked { message: 100, author: Some(7) };

    #[test]
    fn replies_to_the_message_are_found_first_in_time() {
        let messages = vec![
            json!({"id": "300", "message_reference": {"message_id": "100"}}),
            json!({"id": "200", "message_reference": {"message_id": 100}}),
            json!({"id": "150", "content": "unrelated"}),
            json!({"id": "90", "message_reference": {"message_id": "100"}}),
            json!({"content": null}),
        ];
        assert_eq!(ASKED.first(&messages, Asked::replied_by), Some(200));
        assert_eq!(find(&ASKED, |_| Ok(messages.clone())), Ok(Found { reply: Some(200), answer: None, read: 5 }));
    }

    #[test]
    fn an_answer_to_the_author_is_offered_but_not_taken_for_a_reply() {
        let answered = |message: Value| find(&ASKED, |_| Ok(vec![message.clone()])).unwrap();
        let ping = answered(json!({"id": "150", "content": "hey <@7>", "author": {"id": "8"}}));
        assert_eq!(ping, Found { reply: None, answer: Some(150), read: 1 });
        let other = json!({"id": "160", "message_reference": {"message_id": "50"}, "referenced_message": {"author": {"id": "7"}}});
        assert_eq!(answered(other).answer, Some(160));
        // Not what the author wrote next, nor a reply to a deleted message.
        assert_eq!(answered(json!({"id": "170", "content": "<@7>", "author": {"id": "7"}})).answer, None);
        assert_eq!(answered(json!({"id": "180", "message_reference": {"message_id": "50"}, "referenced_message": null})).answer, None);
        let unknown = Asked { author: None, ..ASKED };
        assert_eq!(unknown.first(&[json!({"id": "150", "content": "hey <@7>"})], Asked::author_answered_by), None);
    }

    #[test]
    fn pages_are_read_until_a_reply_or_the_end() {
        let mut full: Vec<Value> = (101..151).map(|id| json!({"id": id.to_string()})).collect();
        full[3]["content"] = json!("<@!7>");
        let mut asked = Vec::new();
        let found = find(&ASKED, |after| {
            asked.push(after);
            Ok(if after == 100 { full.clone() } else { vec![json!({"id": "151", "message_reference": {"message_id": "100"}})] })
        });
        assert_eq!(found, Ok(Found { reply: Some(151), answer: Some(104), read: 51 }));
        assert_eq!(asked, [100, 150]);
        let stale: Vec<Value> = (51..101).map(|id| json!({"id": id.to_string()})).collect();
        let mut asked = Vec::new();
        let found = find(&ASKED, |after| {
            asked.push(after);
            Ok(stale.clone())
        });
        assert_eq!(found, Ok(Found { read: 50, ..Found::default() }));
        assert_eq!(asked, [100]);
        // A short page is the end.
        assert_eq!(find(&ASKED, |_| Ok(vec![json!({"id": "101"})])), Ok(Found { read: 1, ..Found::default() }));
        assert_eq!(find(&ASKED, |_| Err(protoncord_phoenix_api::ERROR)), Err(protoncord_phoenix_api::ERROR));
    }

    #[test]
    fn the_window_counts_what_was_read() {
        assert_eq!(no_reply(0), "There are no messages after this one.");
        assert_eq!(no_reply(1), "The one message after this one does not reply to it.");
        assert_eq!(no_reply(200), "None of the 200 messages after this one replies to it.");
    }
}
