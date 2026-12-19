//! Which of the page's switches a request to Discord's API falls under.
//!
//! The host decides what no plugin may ask at all (signing in, the
//! account's security, money). Everything else an AI tool asks is sorted
//! here into the kinds of action the user switches on and off.

use serde_json::{Value, json};

/// A kind of action, each a switch on the page.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Need {
    Read,
    Send,
    Own,
    Organise,
    Friends,
    Moderate,
    Servers,
    Other,
}

impl Need {
    pub const ALL: [Self; 8] =
        [Self::Read, Self::Send, Self::Own, Self::Organise, Self::Friends, Self::Moderate, Self::Servers, Self::Other];

    /// The switch's ID on the page.
    pub fn option(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Send => "send",
            Self::Own => "own",
            Self::Organise => "organise",
            Self::Friends => "friends",
            Self::Moderate => "moderate",
            Self::Servers => "servers",
            Self::Other => "other",
        }
    }

    /// The switch's name on the page.
    pub fn title(self) -> &'static str {
        match self {
            Self::Read => "Read",
            Self::Send => "Send messages",
            Self::Own => "Your messages and reactions",
            Self::Organise => "Organise",
            Self::Friends => "Friends and DMs",
            Self::Moderate => "Moderate and manage servers",
            Self::Servers => "Join and leave servers",
            Self::Other => "Anything else",
        }
    }

    /// Its place in a set of kinds, as [`crate::Allowed`] keeps them.
    pub fn bit(self) -> u16 {
        1 << self as u16
    }

    /// What a tool is told when the switch is off; `place` is where the
    /// user switches it on.
    pub fn refusal(self, place: &str) -> String {
        format!("The user has \"{}\" switched off for this ({place}). Do not try another way; tell them it is off.", self.title())
    }
}

/// What a request needs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Rule {
    Need(Need),
    /// Deleting a message: the user's own is theirs to delete, anyone
    /// else's is moderation.
    Message { channel: u64, message: u64 },
    /// Changing or closing a conversation: a DM or group DM is the user's,
    /// a server's channel is the server's.
    Channel(u64),
}

/// The parts of a path as Discord reads them: percent-decoded, in lower
/// case, the query left off. `None` for a path Discord's API has none of.
pub fn parts(path: &str) -> Option<Vec<String>> {
    let route = path.split_once('?').map_or(path, |(route, _)| route).strip_prefix('/')?;
    route
        .split('/')
        .map(|part| {
            let mut bytes = Vec::with_capacity(part.len());
            let mut rest = part.bytes();
            while let Some(byte) = rest.next() {
                if byte == b'%' {
                    let digit = |byte: Option<u8>| byte.and_then(|byte| (byte as char).to_digit(16));
                    bytes.push((digit(rest.next())? * 16 + digit(rest.next())?) as u8);
                } else {
                    bytes.push(byte);
                }
            }
            let text = String::from_utf8(bytes).ok()?.to_lowercase();
            (!text.is_empty() && !text.contains(['/', '\\'])).then_some(text)
        })
        .collect()
}

/// What `method` on the path of `parts` needs.
pub fn classify(method: &str, parts: &[&str]) -> Rule {
    use Need::{Friends, Moderate, Organise, Other, Own, Read, Send, Servers};
    let id = |text: &str| text.parse::<u64>().ok().filter(|&id| id != 0);
    Rule::Need(match (method, parts) {
        ("GET", _) => Read,
        // Searches Discord takes as a POST.
        ("POST", ["guilds", _, "members-search"] | ["attachments", "refresh-urls"]) => Read,

        ("DELETE", ["channels", _, "messages", "ack"]) => Organise,
        ("POST", ["channels", _, "messages", _, "ack"] | ["read-states", "ack-bulk"] | ["guilds", _, "ack"]) => Organise,
        ("POST", ["channels", _, "messages", "bulk-delete"]) => Moderate,
        ("POST", ["channels", _, "messages" | "attachments" | "typing" | "greet" | "threads"]) => Send,
        ("POST", ["channels", _, "messages", _, "threads"] | ["interactions"]) => Send,
        ("PATCH", ["channels", _, "messages", _]) => Own,
        ("DELETE", ["channels", channel, "messages", message]) => match (id(channel), id(message)) {
            (Some(channel), Some(message)) => return Rule::Message { channel, message },
            _ => Other,
        },
        ("PUT" | "DELETE", ["channels", _, "messages", _, "reactions", _, "@me"]) => Own,
        ("PUT" | "DELETE", ["channels", _, "pins", _] | ["channels", _, "messages", "pins", _]) => Own,
        ("PUT", ["channels", _, "polls", _, "answers", "@me"]) => Own,
        ("POST", ["channels", _, "polls", _, "expire"]) => Own,
        (_, ["channels", _, "thread-members", "@me"]) => Organise,
        ("PUT" | "DELETE", ["channels", _, "recipients", _]) => Friends,
        (_, ["channels", _, "call", ..]) => Friends,
        ("PATCH" | "DELETE", ["channels", channel]) => match id(channel) {
            Some(channel) => return Rule::Channel(channel),
            None => Other,
        },
        (_, ["channels", _, ..]) => Moderate,

        ("PATCH", ["users", "@me", "settings-proto", _] | ["users", "@me", "settings"]) => Organise,
        ("PATCH", ["users", "@me", "guilds", "settings"] | ["users", "@me", "guilds", _, "settings"]) => Organise,
        ("PUT", ["users", "@me", "notes", _]) => Organise,
        ("DELETE", ["users", "@me", "mentions", _]) => Organise,
        ("POST", ["users", "@me", "channels"]) => Friends,
        (_, ["users", "@me", "relationships", ..] | ["users", "@me", "invites"]) => Friends,
        ("DELETE", ["users", "@me", "guilds", _]) => Servers,

        ("POST", ["invites", _]) => Servers,
        ("DELETE", ["invites", _]) => Moderate,

        ("PATCH", ["guilds", _, "members", "@me"] | ["guilds", _, "members", "@me", "nick"] | ["guilds", _, "profile", "@me"]) => Organise,
        ("PUT", ["guilds", _, "members", "@me"] | ["guilds", _, "requests", "@me"]) => Servers,
        // Making a server, and deleting a whole one.
        ("POST", ["guilds"]) | ("DELETE", ["guilds", _]) => Other,
        (_, ["guilds", _, ..]) => Moderate,
        (_, ["webhooks", ..] | ["stage-instances", ..]) => Moderate,
        _ => Other,
    })
}

/// Makes a message a request writes mention no one, the author it replies
/// to included.
pub fn no_pings(method: &str, parts: &[&str], body: &mut Option<Value>) {
    let quiet = json!({ "parse": [], "replied_user": false });
    let message = match (method, parts) {
        ("POST", ["channels", _, "messages"]) | ("PATCH", ["channels", _, "messages", _]) => body.as_mut(),
        // A forum post is a thread with its first message.
        ("POST", ["channels", _, "threads"]) => body.as_mut().and_then(|body| body.get_mut("message")),
        _ => None,
    };
    if let Some(Value::Object(message)) = message {
        message.insert("allowed_mentions".into(), quiet);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn need(method: &str, path: &str) -> Rule {
        let parts = parts(path).unwrap();
        classify(method, &parts.iter().map(String::as_str).collect::<Vec<_>>())
    }

    #[test]
    fn a_path_is_read_as_discord_reads_it() {
        assert_eq!(parts("/channels/5/messages?limit=2").unwrap(), ["channels", "5", "messages"]);
        assert_eq!(parts("/Users/%40me").unwrap(), ["users", "@me"]);
        assert_eq!(parts("/channels/5/messages/6/reactions/%F0%9F%91%8D/@me").unwrap().len(), 7);
        for bad in ["users/@me", "/users//x", "/users/%2Fx", "/users/%zz", "/users/x/", ""] {
            assert_eq!(parts(bad), None, "{bad}");
        }
    }

    #[test]
    fn every_read_is_a_read() {
        for path in ["/users/@me", "/guilds/5/audit-logs", "/channels/5/messages/search?content=x", "/anything/new"] {
            assert_eq!(need("GET", path), Rule::Need(Need::Read));
        }
        assert_eq!(need("POST", "/guilds/5/members-search"), Rule::Need(Need::Read));
        assert_eq!(need("POST", "/attachments/refresh-urls"), Rule::Need(Need::Read));
    }

    #[test]
    fn each_action_has_its_switch() {
        use Need::*;
        for (method, path, wanted) in [
            ("POST", "/channels/5/messages", Send),
            ("POST", "/channels/5/attachments", Send),
            ("POST", "/channels/5/typing", Send),
            ("POST", "/channels/5/threads", Send),
            ("POST", "/channels/5/messages/6/threads", Send),
            ("POST", "/interactions", Send),
            ("PATCH", "/channels/5/messages/6", Own),
            ("PUT", "/channels/5/messages/6/reactions/%F0%9F%91%8D/%40me", Own),
            ("DELETE", "/channels/5/messages/6/reactions/party:7/@me", Own),
            ("PUT", "/channels/5/pins/6", Own),
            ("DELETE", "/channels/5/messages/pins/6", Own),
            ("PUT", "/channels/5/polls/6/answers/@me", Own),
            ("POST", "/channels/5/polls/6/expire", Own),
            ("POST", "/channels/5/messages/6/ack", Organise),
            ("DELETE", "/channels/5/messages/ack", Organise),
            ("POST", "/read-states/ack-bulk", Organise),
            ("PUT", "/channels/5/thread-members/@me", Organise),
            ("PATCH", "/users/@me/settings-proto/1", Organise),
            ("PATCH", "/users/@me/guilds/5/settings", Organise),
            ("PUT", "/users/@me/notes/7", Organise),
            ("PATCH", "/guilds/5/members/@me", Organise),
            ("POST", "/users/@me/channels", Friends),
            ("PUT", "/users/@me/relationships/7", Friends),
            ("DELETE", "/users/@me/relationships/7", Friends),
            ("POST", "/users/@me/relationships", Friends),
            ("PUT", "/channels/5/recipients/7", Friends),
            ("POST", "/channels/5/call/ring", Friends),
            ("POST", "/invites/abc", Servers),
            ("DELETE", "/users/@me/guilds/5", Servers),
            ("PUT", "/guilds/5/members/@me", Servers),
            ("DELETE", "/channels/5/messages/6/reactions/%F0%9F%91%8D/7", Moderate),
            ("DELETE", "/channels/5/messages/6/reactions", Moderate),
            ("POST", "/channels/5/messages/bulk-delete", Moderate),
            ("PUT", "/channels/5/permissions/7", Moderate),
            ("POST", "/channels/5/invites", Moderate),
            ("POST", "/channels/5/webhooks", Moderate),
            ("DELETE", "/channels/5/thread-members/7", Moderate),
            ("DELETE", "/invites/abc", Moderate),
            ("DELETE", "/guilds/5/members/7", Moderate),
            ("PUT", "/guilds/5/bans/7", Moderate),
            ("PATCH", "/guilds/5/members/7", Moderate),
            ("POST", "/guilds/5/roles", Moderate),
            ("PATCH", "/guilds/5", Moderate),
            ("POST", "/guilds/5/channels", Moderate),
            ("DELETE", "/webhooks/5", Moderate),
            ("POST", "/guilds", Other),
            ("DELETE", "/guilds/5", Other),
            ("PATCH", "/users/@me", Other),
            ("PATCH", "/users/@me/profile", Other),
            ("POST", "/hypesquad/online", Other),
            ("POST", "/something/new", Other),
            ("DELETE", "/channels/x/messages/6", Other),
        ] {
            assert_eq!(need(method, path), Rule::Need(wanted), "{method} {path}");
        }
        assert_eq!(need("DELETE", "/channels/5/messages/6"), Rule::Message { channel: 5, message: 6 });
        assert_eq!(need("DELETE", "/channels/5"), Rule::Channel(5));
        assert_eq!(need("PATCH", "/channels/5"), Rule::Channel(5));
    }

    #[test]
    fn every_need_is_a_switch_of_its_own() {
        let mut options: Vec<&str> = Need::ALL.iter().map(|need| need.option()).collect();
        options.sort_unstable();
        options.dedup();
        assert_eq!(options.len(), Need::ALL.len());
        assert!(Need::Send.refusal("ProtonnCord > Plugins > DiscordMCP").contains("\"Send messages\" switched off for this (ProtonnCord > Plugins > DiscordMCP)"));
    }

    #[test]
    fn a_message_mentions_no_one_while_pings_are_off() {
        let quiet = json!({"parse": [], "replied_user": false});
        let mut body = Some(json!({"content": "@everyone hi", "allowed_mentions": {"parse": ["everyone"]}}));
        no_pings("POST", &["channels", "5", "messages"], &mut body);
        assert_eq!(body.as_ref().unwrap()["allowed_mentions"], quiet);
        let mut edit = Some(json!({"content": "<@7>"}));
        no_pings("PATCH", &["channels", "5", "messages", "6"], &mut edit);
        assert_eq!(edit.as_ref().unwrap()["allowed_mentions"], quiet);
        let mut post = Some(json!({"name": "A post", "message": {"content": "<@7>"}}));
        no_pings("POST", &["channels", "5", "threads"], &mut post);
        assert_eq!(post.as_ref().unwrap()["message"]["allowed_mentions"], quiet);
        assert!(post.as_ref().unwrap().get("allowed_mentions").is_none());
        // Nothing else is touched.
        let mut other = Some(json!({"name": "general"}));
        no_pings("PATCH", &["channels", "5"], &mut other);
        assert_eq!(other, Some(json!({"name": "general"})));
        let mut none = None;
        no_pings("POST", &["channels", "5", "messages"], &mut none);
        assert_eq!(none, None);
    }
}
