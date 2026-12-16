//! FindReply: Vencord's plugin of the same name for Phoenix. A message's
//! menu gets Jump to Reply, which reads the messages after it and moves the
//! chat to the first reply to it. Settings add messages that mention its
//! author, and replies to the author's other messages.

use protoncord_phoenix_api::{
    Dialog, Host, LogLevel, MENU_ICON_NONE, MENU_MESSAGE, MenuClick, MenuItem, PcStr, Plugin, Status, export_plugin,
    options::{Opt, Options},
};
use protonncord_plugin_kit::{clicked_message, id_field, serde_json::Value};
use std::{ffi::c_void, sync::Arc};

const ITEM: &str = "jump-to-reply";
/// How many pages of 50 messages after the message are read.
const PAGES: usize = 4;

const OPTIONS: &[Opt] = &[
    Opt::section("What counts as a reply", "Besides replies to the message itself"),
    Opt::switch("pings", "Mentions of the author", "Messages that @ the message's author", false),
    Opt::switch("author", "Replies to the author", "Replies to any of the author's messages", false),
];

/// What a reply is looked for with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Wanted {
    message: u64,
    author: Option<u64>,
    pings: bool,
    to_author: bool,
}

fn id_of(value: &Value) -> Option<u64> {
    value.as_str()?.parse().ok()
}

/// Whether `other` answers the message.
fn answers(other: &Value, wanted: &Wanted) -> bool {
    if id_of(&other["message_reference"]["message_id"]) == Some(wanted.message) {
        return true;
    }
    let Some(author) = wanted.author else { return false };
    let pinged = || {
        let text = other["content"].as_str().unwrap_or_default();
        text.contains(&format!("<@{author}>"))
            || text.contains(&format!("<@!{author}>"))
            || other["mentions"].as_array().is_some_and(|mentions| mentions.iter().any(|user| id_of(&user["id"]) == Some(author)))
    };
    let replied_to_author = || {
        other["message_reference"].is_object() && id_of(&other["referenced_message"]["author"]["id"]) == Some(author)
    };
    (wanted.pings && pinged()) || (wanted.to_author && replied_to_author())
}

/// The first reply in `messages`, oldest first, after the message.
fn first_reply(messages: &[Value], wanted: &Wanted) -> Option<u64> {
    messages
        .iter()
        .filter_map(|other| Some((id_of(&other["id"])?, other)))
        .filter(|&(id, other)| id > wanted.message && answers(other, wanted))
        .map(|(id, _)| id)
        .min()
}

/// Reads up to [`PAGES`] pages after the message, oldest page first, and
/// returns the first reply and how many messages were read.
fn find(wanted: &Wanted, mut page: impl FnMut(u64) -> Result<Vec<Value>, Status>) -> Result<(Option<u64>, usize), Status> {
    let (mut after, mut read) = (wanted.message, 0);
    for _ in 0..PAGES {
        let messages = page(after)?;
        read += messages.len();
        if let Some(reply) = first_reply(&messages, wanted) {
            return Ok((Some(reply), read));
        }
        match messages.iter().filter_map(|message| id_of(&message["id"])).max() {
            Some(newest) if messages.len() == 50 && newest > after => after = newest,
            _ => break,
        }
    }
    Ok((None, read))
}

fn jump(host: Host, options: &Options, click: &MenuClick<'_>) -> Result<(), Status> {
    if click.item != ITEM {
        return Ok(());
    }
    let Some(message) = clicked_message(click.target) else { return Ok(()) };
    let (Some(id), Some(channel)) = (id_field(&message, "id"), id_field(&message, "channel_id")) else { return Ok(()) };
    let author = match message.get("author") {
        Some(Value::Object(author)) => id_field(author, "id"),
        _ => None,
    };
    let wanted = Wanted { message: id, author, pings: options.on("pings"), to_author: options.on("author") };
    let chat = host.chat()?;
    let page = |after: u64| -> Result<Vec<Value>, Status> {
        let page = chat.history(channel, &format!(r#"{{"after":"{after}","limit":50}}"#))?;
        Ok(protonncord_plugin_kit::serde_json::from_str::<Vec<Value>>(&page).unwrap_or_default())
    };
    match find(&wanted, page)? {
        (Some(reply), _) => {
            chat.jump(channel, reply)?;
            host.log(LogLevel::INFO, "jumped to a reply");
        }
        (None, read) => {
            host.log(LogLevel::INFO, "found no reply");
            let body = format!("None of the {read} messages after this one replies to it.");
            host.desktop()?.show(&Dialog {
                title: "No reply",
                body: &body,
                markdown: false,
                buttons: &[],
                image: None,
                active: None,
            })?;
        }
    }
    Ok(())
}

struct FindReply {
    host: Host,
    options: Arc<Options>,
}

impl Plugin for FindReply {
    fn new(host: Host) -> Result<Self, Status> {
        Ok(Self { host, options: Arc::new(Options::load(host, OPTIONS)?) })
    }

    fn start(&mut self) -> Result<(), Status> {
        self.options.publish("FindReply", "Jump to the first reply to a message from its menu.")?;
        // SAFETY: the plugin instance outlives the registration; the host
        // drains events before dropping it.
        unsafe { self.options.settings().set_handler(Some(on_event), (self as *mut Self).cast())? };
        let (host, options, menus) = (self.host, Arc::clone(&self.options), self.host.menus()?);
        menus.set_handler(move |click| {
            if let Err(status) = jump(host, &options, click) {
                host.log(LogLevel::WARN, &format!("could not look for a reply: {status}"));
            }
        })?;
        menus.set_items(&[MenuItem { menu: MENU_MESSAGE, id: ITEM, label: "Jump to Reply", flags: 0, icon: MENU_ICON_NONE }])
    }
}

unsafe extern "C" fn on_event(user: *mut c_void, id: PcStr, _channel: u64, value: u8) {
    let _ = std::panic::catch_unwind(|| {
        // SAFETY: the user pointer is the plugin instance.
        let plugin = unsafe { &*user.cast::<FindReply>() };
        if let Ok(id) = unsafe { id.as_str() } {
            let _ = plugin.options.handle(id, value);
        }
    });
}

export_plugin! {
    type: FindReply,
    id: "protonncord.find-reply",
    name: "FindReply",
    version: "0.1.0",
    capabilities: ["menus", "chat", "desktop", "settings", "storage"]
}

#[cfg(test)]
mod tests {
    use super::*;
    use protonncord_plugin_kit::serde_json::json;

    fn wanted(pings: bool, to_author: bool) -> Wanted {
        Wanted { message: 100, author: Some(7), pings, to_author }
    }

    #[test]
    fn replies_to_the_message_are_found_first_in_time() {
        let messages = vec![
            json!({"id": "300", "message_reference": {"message_id": "100"}}),
            json!({"id": "200", "message_reference": {"message_id": "100"}}),
            json!({"id": "150", "content": "unrelated"}),
            json!({"id": "90", "message_reference": {"message_id": "100"}}),
        ];
        assert_eq!(first_reply(&messages, &wanted(false, false)), Some(200));
    }

    #[test]
    fn mentions_and_replies_to_the_author_count_only_when_asked() {
        let ping = vec![json!({"id": "150", "content": "hey <@7>"})];
        assert_eq!(first_reply(&ping, &wanted(false, false)), None);
        assert_eq!(first_reply(&ping, &wanted(true, false)), Some(150));
        let other = vec![json!({"id": "160", "message_reference": {"message_id": "50"}, "referenced_message": {"author": {"id": "7"}}})];
        assert_eq!(first_reply(&other, &wanted(false, false)), None);
        assert_eq!(first_reply(&other, &wanted(false, true)), Some(160));
    }

    #[test]
    fn pages_are_read_until_a_reply_or_the_end() {
        let full: Vec<Value> = (101..151).map(|id| json!({"id": id.to_string()})).collect();
        let mut asked = Vec::new();
        let found = find(&wanted(false, false), |after| {
            asked.push(after);
            Ok(if after == 100 { full.clone() } else { vec![json!({"id": "151", "message_reference": {"message_id": "100"}})] })
        });
        assert_eq!(found, Ok((Some(151), 51)));
        assert_eq!(asked, [100, 150]);
        let stale: Vec<Value> = (51..101).map(|id| json!({"id": id.to_string()})).collect();
        let mut asked = Vec::new();
        assert_eq!(find(&wanted(false, false), |after| {
            asked.push(after);
            Ok(stale.clone())
        }), Ok((None, 50)));
        assert_eq!(asked, [100]);
        // A short page is the end.
        assert_eq!(find(&wanted(false, false), |_| Ok(vec![json!({"id": "101"})])), Ok((None, 1)));
    }
}
