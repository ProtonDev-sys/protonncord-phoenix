//! What plugins do, or look up, as the signed-in account
//! (`protoncord.actions`): post and pin messages, the members of a
//! conversation, friend invites, what Spotify is playing, and requests of
//! their own to Discord's API.
//!
//! Every request goes through the session `session.rs` borrows from
//! Phoenix, as Secure Messaging's do. A plugin never sees the account's
//! token, nor the Spotify token Discord hands out for `now_playing`.

use crate::{member_lists as members, net, policy, session};
use protoncord_phoenix_api::{
    FRIEND_INVITES_CREATE, FRIEND_INVITES_LIST, FRIEND_INVITES_REVOKE, MAX_API_BODY, MAX_API_PATH, MAX_POST_TEXT,
    PIN_ADD, PIN_REMOVE, PIN_TOGGLE, POST_NO_PINGS,
};
use serde_json::{Value, json};
use zeroize::Zeroizing;

/// Why an action was not done.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Error {
    /// Phoenix has not signed in yet.
    Session,
    /// The action is not the plugin's to take there.
    Denied,
    /// The arguments are not ones the action takes.
    Invalid,
    /// There is nothing of the kind: no such message, nothing playing.
    NotFound,
    /// No Spotify account is linked.
    Unlinked,
    /// Discord, or Spotify, refused or could not be reached.
    Failed(String),
}

impl From<String> for Error {
    fn from(error: String) -> Self {
        if error == crate::send::SESSION_UNAVAILABLE { Self::Session } else { Self::Failed(error) }
    }
}

fn parse(body: &[u8]) -> Result<Value, Error> {
    serde_json::from_slice(body).map_err(|_| Error::Failed("Discord's answer is not JSON".into()))
}

fn snowflake(value: &Value) -> u64 {
    value.as_str().and_then(|text| text.parse().ok()).unwrap_or(0)
}

/// The body of a message `post` sends.
fn post_body(channel: u64, text: &str, reply_to: u64, flags: u32, nonce: u64) -> Result<String, Error> {
    if text.trim().is_empty() || text.len() > MAX_POST_TEXT || flags & !POST_NO_PINGS != 0 {
        return Err(Error::Invalid);
    }
    let mut body = json!({ "content": text, "nonce": nonce.to_string(), "tts": false, "flags": 0 });
    if reply_to != 0 {
        body["message_reference"] =
            json!({ "message_id": reply_to.to_string(), "channel_id": channel.to_string(), "fail_if_not_exists": false });
    }
    if flags & POST_NO_PINGS != 0 {
        body["allowed_mentions"] = json!({ "parse": [], "replied_user": false });
    }
    Ok(body.to_string())
}

/// Posts a message as the user; returns its ID.
pub(crate) fn post(channel: u64, text: &str, reply_to: u64, flags: u32) -> Result<u64, Error> {
    let body = post_body(channel, text, reply_to, flags, session::nonce())?;
    let account = session::account().ok_or(Error::Session)?;
    // Plaintext never goes where Secure Messaging protects the conversation.
    if channel == 0 || policy::is_protected(account, channel) || policy::channel_protected(channel) {
        return Err(Error::Denied);
    }
    let answer = parse(&session::json("POST", &format!("/channels/{channel}/messages"), Some(&body))?)?;
    Ok(snowflake(&answer["id"]))
}

/// Whether a message is pinned, read from the message itself.
fn is_pinned(channel: u64, message: u64) -> Result<bool, Error> {
    let page = parse(&session::json("GET", &format!("/channels/{channel}/messages?around={message}&limit=1"), None)?)?;
    page.as_array()
        .into_iter()
        .flatten()
        .find(|found| snowflake(&found["id"]) == message)
        .map(|found| found["pinned"] == Value::Bool(true))
        .ok_or(Error::NotFound)
}

/// Pins, unpins or toggles a message; returns whether it is pinned now.
pub(crate) fn pin(channel: u64, message: u64, action: u32) -> Result<bool, Error> {
    if channel == 0 || message == 0 {
        return Err(Error::Invalid);
    }
    session::account().ok_or(Error::Session)?;
    let pinned = match action {
        PIN_REMOVE => false,
        PIN_ADD => true,
        PIN_TOGGLE => !is_pinned(channel, message)?,
        _ => return Err(Error::Invalid),
    };
    let method = if pinned { "PUT" } else { "DELETE" };
    session::json(method, &format!("/channels/{channel}/messages/pins/{message}"), None)?;
    Ok(pinned)
}

/// A DM's or group DM's recipients, from its channel object.
fn recipients(channel: &Value) -> Vec<members::Member> {
    channel["recipients"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|user| {
            let id = snowflake(&user["id"]);
            let name = [&user["global_name"], &user["username"]]
                .into_iter()
                .find_map(|name| name.as_str().filter(|name| !name.is_empty()))
                .unwrap_or_default();
            (id != 0).then(|| members::Member { id, name: name.to_owned(), bot: user["bot"] == Value::Bool(true), roles: Vec::new() })
        })
        .collect()
}

/// The people in a conversation other than the account, as JSON. A
/// server's ID gives the server's members.
pub(crate) fn members(channel: u64) -> Result<String, Error> {
    if channel == 0 {
        return Err(Error::Invalid);
    }
    let account = session::account().ok_or(Error::Session)?;
    let server = members::knows_guild(channel)
        || crate::events::store().is_some_and(|store| crate::members::is_server(store, channel));
    let guild = match members::guild_of(channel) {
        _ if server => channel,
        Some(guild) => guild,
        None => {
            let found = parse(&session::json("GET", &format!("/channels/{channel}"), None)?)?;
            let guild = snowflake(&found["guild_id"]);
            if guild == 0 {
                return Ok(members::to_json(&recipients(&found)));
            }
            members::note_channel(channel, guild);
            guild
        }
    };
    let mut found = members::of(guild);
    // Phoenix's own member store has members no dispatch the host read
    // named, such as the authors of messages it loaded, and their roles as
    // they are now.
    let loaded = crate::events::store().and_then(|store| crate::members::loaded_members(store, guild));
    merge_loaded(&mut found, loaded.unwrap_or_default(), crate::events::user);
    found.retain(|member| member.id != account);
    Ok(members::to_json(&found))
}

/// Adds the members Phoenix has loaded to those dispatches named, with
/// the roles Phoenix has for them; `user` names those no dispatch did.
fn merge_loaded(found: &mut Vec<members::Member>, loaded: Vec<(u64, Vec<u64>)>, user: impl Fn(u64) -> Option<(String, bool)>) {
    let mut at: std::collections::HashMap<u64, usize> = found.iter().enumerate().map(|(index, member)| (member.id, index)).collect();
    for (id, roles) in loaded {
        if id == 0 {
            continue;
        }
        match at.get(&id) {
            Some(&index) => found[index].roles = roles,
            None => {
                let (name, bot) = user(id).unwrap_or_default();
                at.insert(id, found.len());
                found.push(members::Member { id, name, bot, roles });
            }
        }
    }
}

/// Whether `code` can be a Discord invite code.
fn invite_code(code: &str) -> bool {
    (1..=32).contains(&code.len()) && code.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
}

/// Whether `code` is one of the friend invites in Discord's list of them.
fn is_friend_invite(listed: &Value, code: &str) -> bool {
    listed.as_array().into_iter().flatten().any(|invite| invite["code"] == code)
}

/// Lists, creates or revokes friend invites; returns Discord's answer.
pub(crate) fn friend_invites(action: u32, code: &str) -> Result<String, Error> {
    let (method, path, body) = match action {
        FRIEND_INVITES_LIST if code.is_empty() => ("GET", "/users/@me/invites".to_owned(), None),
        FRIEND_INVITES_CREATE if code.is_empty() => ("POST", "/users/@me/invites".to_owned(), Some("{}")),
        FRIEND_INVITES_REVOKE if code.is_empty() => ("DELETE", "/users/@me/invites".to_owned(), None),
        FRIEND_INVITES_REVOKE if invite_code(code) => ("DELETE", format!("/invites/{code}"), None),
        _ => return Err(Error::Invalid),
    };
    session::account().ok_or(Error::Session)?;
    // `DELETE /invites/{code}` revokes any invite the account may manage,
    // a server's too; only the account's own friend invites are revoked.
    if !code.is_empty() {
        let listed = parse(&session::json("GET", "/users/@me/invites", None)?)?;
        if !is_friend_invite(&listed, code) {
            return Err(Error::NotFound);
        }
    }
    let answer = session::json(method, &path, body)?;
    let text = String::from_utf8(answer).map_err(|_| Error::Failed("Discord's answer is not UTF-8".into()))?;
    Ok(if text.trim().is_empty() { "null".into() } else { text })
}

/// The parts of Spotify's currently-playing answer a plugin is given.
fn track(answer: &Value) -> Option<Value> {
    let item = answer.get("item").filter(|item| item.is_object())?;
    let link = |value: &Value| value["external_urls"]["spotify"].as_str().unwrap_or_default().to_owned();
    let artists: Vec<Value> = item["artists"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|artist| json!({ "name": artist["name"], "url": link(artist) }))
        .collect();
    Some(json!({
        "name": item["name"],
        "url": link(item),
        "album": { "name": item["album"]["name"], "url": link(&item["album"]) },
        "artists": artists,
        "playing": answer["is_playing"] == Value::Bool(true),
    }))
}

/// What Spotify is playing for the account, as JSON.
pub(crate) fn now_playing() -> Result<String, Error> {
    session::account().ok_or(Error::Session)?;
    let connections = parse(&session::json("GET", "/users/@me/connections", None)?)?;
    let spotify = connections
        .as_array()
        .into_iter()
        .flatten()
        .find(|connection| connection["type"] == "spotify" && connection["revoked"] != Value::Bool(true))
        .and_then(|connection| connection["id"].as_str())
        .filter(|id| !id.is_empty() && id.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-'))
        .ok_or(Error::Unlinked)?
        .to_owned();
    let answer = Zeroizing::new(session::json("GET", &format!("/users/@me/connections/spotify/{spotify}/access-token"), None)?);
    let token = parse(&answer)?["access_token"]
        .as_str()
        .map(|token| Zeroizing::new(token.to_owned()))
        .ok_or_else(|| Error::Failed("Discord gave no Spotify token".into()))?;
    let (status, body) = net::spotify_get("/v1/me/player/currently-playing", &token)?;
    match status {
        204 => Err(Error::NotFound),
        200 => track(&parse(&body)?).map(|track| track.to_string()).ok_or(Error::NotFound),
        status => Err(Error::Failed(format!("Spotify answered with HTTP {status}"))),
    }
}

/// The methods a plugin's request may have.
const METHODS: [&str; 5] = ["GET", "POST", "PUT", "PATCH", "DELETE"];

/// What no plugin's request may name anywhere in its path. A plugin with
/// `api: any` acts as the user wherever Discord lets the user act, but
/// never here.
const NEVER: [&str; 33] = [
    // Signing in, and what keeps the account the user's.
    "auth",
    "mfa",
    "remote-auth",
    "sso",
    "handoff",
    "tokens",
    "devices",
    "phone",
    "email",
    "disable",
    "delete",
    "harvest",
    "reset",
    // What other programs may do with the account.
    "oauth2",
    "connections",
    "authorize",
    // Money.
    "billing",
    "payments",
    "payment-sources",
    "purchase",
    "checkout",
    "store",
    "gifts",
    "gift-codes",
    "entitlements",
    "promotions",
    "outbound-promotions",
    "virtual-currency",
    "premium",
    "orbs",
    // Reports of what the user does.
    "science",
    "track",
    "metrics",
];

/// What no body of a plugin's request may set: the words that prove who
/// the user is, and where Discord writes to them.
const NEVER_SET: [&str; 3] = ["password", "new_password", "email"];

/// One part of a path as Discord will read it: percent-decoded, in lower
/// case. `None` for one that is not a single plain part.
fn segment(part: &str) -> Option<String> {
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
    let plain = !text.is_empty()
        && text != "."
        && text != ".."
        && !text.chars().any(|char| char.is_control() || matches!(char, '/' | '\\' | '%' | '?' | '#'));
    plain.then_some(text)
}

/// The parts of the path a plugin's request names, if the request is one
/// a plugin may make.
fn checked(method: &str, path: &str, body: Option<&str>) -> Result<Vec<String>, Error> {
    if !METHODS.contains(&method) || (method == "GET" && body.is_some()) {
        return Err(Error::Invalid);
    }
    let printable = path.bytes().all(|byte| byte.is_ascii_graphic() && !matches!(byte, b'#' | b'\\' | b'"' | b'<' | b'>'));
    if !path.starts_with('/') || path.len() > MAX_API_PATH || !printable {
        return Err(Error::Invalid);
    }
    let route = path.split_once('?').map_or(path, |(route, _)| route);
    let parts = route[1..].split('/').map(segment).collect::<Option<Vec<String>>>().ok_or(Error::Invalid)?;
    if parts.iter().any(|part| NEVER.contains(&part.as_str())) {
        return Err(Error::Denied);
    }
    if let Some(body) = body {
        if body.len() > MAX_API_BODY {
            return Err(Error::Invalid);
        }
        match serde_json::from_str::<Value>(body).map_err(|_| Error::Invalid)? {
            Value::Object(set) if set.keys().any(|key| NEVER_SET.contains(&key.to_lowercase().as_str())) => {
                return Err(Error::Denied);
            }
            Value::Object(_) | Value::Array(_) => {}
            _ => return Err(Error::Invalid),
        }
    }
    Ok(parts)
}

/// The conversation a request's path is about.
fn conversation(parts: &[String]) -> Option<u64> {
    match parts {
        [channels, id, ..] if channels == "channels" => id.parse().ok(),
        _ => None,
    }
}

/// A request of a plugin's own to Discord's API as the user: Discord's
/// HTTP status and its answer. Never one of [`NEVER`], and nothing is
/// written to a conversation Secure Messaging protects: it would leave
/// unencrypted.
pub(crate) fn request(method: &str, path: &str, body: Option<&str>) -> Result<(u32, String), Error> {
    let parts = checked(method, path, body)?;
    let account = session::account().ok_or(Error::Session)?;
    if body.is_some()
        && let Some(channel) = conversation(&parts)
        && (policy::is_protected(account, channel) || policy::channel_protected(channel))
    {
        return Err(Error::Denied);
    }
    let (status, answer) = session::api(method, path, body)?;
    Ok((status, String::from_utf8_lossy(&session::without_token(answer)).into_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_request_is_checked_before_it_is_made() {
        assert_eq!(checked("GET", "/channels/5/messages?limit=50&around=7", None).unwrap(), ["channels", "5", "messages"]);
        assert_eq!(conversation(&checked("POST", "/channels/5/messages", Some(r#"{"content":"hi"}"#)).unwrap()), Some(5));
        assert_eq!(conversation(&checked("GET", "/guilds/5/channels", None).unwrap()), None);
        // A reaction's emoji is percent-encoded.
        assert!(checked("PUT", "/channels/5/messages/6/reactions/%F0%9F%91%8D/@me", None).is_ok());
        assert!(checked("PUT", "/channels/5/messages/6/reactions/party:123/%40me", None).is_ok());
        for (method, path, body) in [
            ("HEAD", "/users/@me", None),
            ("get", "/users/@me", None),
            ("GET", "/users/@me", Some("{}")),
            ("GET", "users/@me", None),
            ("GET", "", None),
            ("GET", "/users//@me", None),
            ("GET", "/users/@me/", None),
            ("GET", "/users/../auth/sessions", None),
            ("GET", "/users/%2e%2e/auth", None),
            ("GET", "/users/@me%2Fmfa", None),
            ("GET", "/users/@me%", None),
            ("GET", "/users/@me%zz", None),
            ("GET", "/users/@me#x", None),
            ("GET", "/users/@me?q=a b", None),
            ("GET", "/users/\u{e9}", None),
            ("POST", "/channels/5/messages", Some("\"text\"")),
            ("POST", "/channels/5/messages", Some("{not json")),
        ] {
            assert_eq!(checked(method, path, body), Err(Error::Invalid), "{method} {path}");
        }
        assert_eq!(checked("GET", &format!("/{}", "a".repeat(MAX_API_PATH)), None), Err(Error::Invalid));
        assert_eq!(checked("POST", "/channels/5/messages", Some(&format!("[\"{}\"]", "a".repeat(MAX_API_BODY)))), Err(Error::Invalid));
    }

    #[test]
    fn no_request_signs_in_secures_or_spends() {
        for path in [
            "/auth/login",
            "/auth/sessions",
            "/AUTH/logout",
            "/%61uth/login",
            "/users/@me/mfa/totp/enable",
            "/mfa/finish",
            "/users/@me/remote-auth",
            "/users/@me/delete",
            "/users/@me/disable",
            "/users/@me/harvest",
            "/users/@me/phone",
            "/users/@me/email",
            "/users/@me/devices",
            "/guilds/5/delete",
            "/applications/5/bot/reset",
            "/oauth2/authorize?client_id=5",
            "/users/@me/connections",
            "/connections/spotify/authorize",
            "/users/@me/billing/payment-sources",
            "/users/@me/billing/subscriptions",
            "/store/skus/5/purchase",
            "/users/@me/entitlements/gift-codes",
            "/guilds/5/premium/subscriptions",
            "/science",
        ] {
            assert_eq!(checked("POST", path, None), Err(Error::Denied), "{path}");
        }
        for body in [r#"{"password":"x"}"#, r#"{"new_password":"x","avatar":null}"#, r#"{"Email":"a@b.c"}"#] {
            assert_eq!(checked("PATCH", "/users/@me", Some(body)), Err(Error::Denied), "{body}");
        }
        // What an assistant is for stays allowed.
        for (method, path) in [
            ("GET", "/users/@me/guilds"),
            ("GET", "/users/@me/channels"),
            ("GET", "/users/@me/relationships"),
            ("GET", "/users/@me/settings-proto/1"),
            ("GET", "/guilds/5/messages/search?content=reset%20the%20store"),
            ("POST", "/channels/5/messages/bulk-delete"),
            ("DELETE", "/channels/5/messages/6"),
            ("DELETE", "/guilds/5/members/6"),
            ("GET", "/invites/abc"),
        ] {
            assert!(checked(method, path, None).is_ok(), "{method} {path}");
        }
        assert!(checked("PATCH", "/users/@me", Some(r#"{"bio":"my email is public"}"#)).is_ok());
    }

    #[test]
    fn a_post_is_a_message_body() {
        let plain: Value = serde_json::from_str(&post_body(5, "hi", 0, 0, 9).unwrap()).unwrap();
        assert_eq!(plain, json!({"content": "hi", "nonce": "9", "tts": false, "flags": 0}));
        let reply: Value = serde_json::from_str(&post_body(5, "hi", 7, POST_NO_PINGS, 9).unwrap()).unwrap();
        assert_eq!(reply["message_reference"], json!({"message_id": "7", "channel_id": "5", "fail_if_not_exists": false}));
        assert_eq!(reply["allowed_mentions"], json!({"parse": [], "replied_user": false}));
        assert_eq!(post_body(5, " ", 0, 0, 9), Err(Error::Invalid));
        assert_eq!(post_body(5, &"x".repeat(MAX_POST_TEXT + 1), 0, 0, 9), Err(Error::Invalid));
        assert_eq!(post_body(5, "hi", 0, 2, 9), Err(Error::Invalid));
    }

    #[test]
    fn recipients_are_read_from_a_dm() {
        let dm = json!({"type": 3, "recipients": [{"id": "1", "username": "ann", "global_name": "Ann"}, {"id": "2", "username": "bo", "bot": true}]});
        assert_eq!(
            recipients(&dm),
            [
                members::Member { id: 1, name: "Ann".into(), ..members::Member::default() },
                members::Member { id: 2, name: "bo".into(), bot: true, ..members::Member::default() }
            ]
        );
    }

    #[test]
    fn members_phoenix_loaded_join_those_dispatches_named() {
        let named = |id: u64, name: &str, roles: Vec<u64>| members::Member { id, name: name.into(), roles, ..members::Member::default() };
        let mut found = vec![named(1, "Ann", vec![5])];
        let loaded = vec![(1, vec![5, 6]), (2, vec![6]), (3, Vec::new()), (0, vec![6])];
        merge_loaded(&mut found, loaded, |id| (id == 2).then(|| ("Bot".to_owned(), true)));
        assert_eq!(
            found,
            [
                named(1, "Ann", vec![5, 6]),
                members::Member { id: 2, name: "Bot".into(), bot: true, roles: vec![6] },
                named(3, "", Vec::new()),
            ]
        );
    }

    #[test]
    fn only_invite_codes_are_revoked_one_by_one() {
        assert!(invite_code("AbC-12") && !invite_code("") && !invite_code("a/b") && !invite_code(&"a".repeat(33)));
        assert_eq!(friend_invites(FRIEND_INVITES_REVOKE, "../users"), Err(Error::Invalid));
        assert_eq!(friend_invites(FRIEND_INVITES_LIST, "x"), Err(Error::Invalid));
        assert_eq!(friend_invites(9, ""), Err(Error::Invalid));
        let listed = json!([{"code": "AbC-12", "type": 2}]);
        assert!(is_friend_invite(&listed, "AbC-12") && !is_friend_invite(&listed, "other") && !is_friend_invite(&json!({}), "AbC-12"));
    }

    #[test]
    fn a_track_keeps_its_names_and_links() {
        let answer = json!({"is_playing": true, "item": {
            "name": "Song", "external_urls": {"spotify": "https://open.spotify.com/track/1"},
            "album": {"name": "Album", "external_urls": {"spotify": "https://open.spotify.com/album/2"}},
            "artists": [{"name": "Band", "external_urls": {"spotify": "https://open.spotify.com/artist/3"}}],
            "duration_ms": 1000
        }});
        assert_eq!(
            track(&answer),
            Some(json!({
                "name": "Song", "url": "https://open.spotify.com/track/1",
                "album": {"name": "Album", "url": "https://open.spotify.com/album/2"},
                "artists": [{"name": "Band", "url": "https://open.spotify.com/artist/3"}],
                "playing": true
            }))
        );
        assert_eq!(track(&json!({"is_playing": true, "item": null})), None);
    }
}
