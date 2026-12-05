//! The members of servers that Discord has sent Phoenix, for
//! `protoncord.actions`' `members`.
//!
//! Phoenix keeps its own member lists; `members.rs` reads one member at a
//! time from them, for an author's roles. Listing a server's members from
//! there is not done yet.
//! The same gateway dispatches that fill them pass the events hook
//! (`events.rs`) first: a server's member list (`GUILD_MEMBER_LIST_UPDATE`,
//! sent for the channel that is open), requested members
//! (`GUILD_MEMBERS_CHUNK`), and the authors of messages and people typing.
//! This keeps who they name, per server, as Discord's own client does in
//! its member store. Nothing is kept until a plugin asks for the actions
//! interface, and a server keeps at most `MOST_MEMBERS` people.
//!
//! While a plugin decorates the member list (`member_rows.rs`), the same
//! dispatches and `PRESENCE_UPDATE` also give each person's presence (their
//! status on each kind of device and their activities) and when a timeout
//! ends, which Phoenix shows in its own way or not at all.

use protoncord_phoenix_api::{EVENT_MESSAGE_CREATE, EVENT_PRESENCE_UPDATE, EVENT_TYPING_START};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, VecDeque},
    sync::{
        Mutex, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
};

/// The events hook's kinds for the two member dispatches; they are past
/// every plugin event kind.
pub(crate) const MEMBER_LIST: u32 = crate::events::LEARN_MEMBER_LIST;
pub(crate) const MEMBERS_CHUNK: u32 = crate::events::LEARN_MEMBERS;

const MOST_GUILDS: usize = 200;
const MOST_MEMBERS: usize = 5000;
const MOST_CHANNELS: usize = 20_000;

const MOST_PRESENCES: usize = 20_000;
const MOST_TIMEOUTS: usize = 5000;

static WATCHING: AtomicBool = AtomicBool::new(false);
/// Presences and timeouts are kept too.
static PRESENCES: AtomicBool = AtomicBool::new(false);
static STATE: Mutex<State> = Mutex::new(State { guilds: None, channels: None, counts: None });
static SEEN: Mutex<Seen> = Mutex::new(Seen { presences: None, timeouts: None });

/// Starts keeping members; called when a plugin is given the actions
/// interface.
pub(crate) fn watch() {
    if !WATCHING.swap(true, Ordering::AcqRel) {
        // The thread that reads what the hook copies.
        crate::events::start_dispatcher();
    }
}

pub(crate) fn watching() -> bool {
    WATCHING.load(Ordering::Acquire)
}

/// Starts keeping presences and timeouts as well; called when a plugin
/// decorates the member list.
pub(crate) fn watch_presences() {
    PRESENCES.store(true, Ordering::Release);
    watch();
}

/// Whether the events hook should copy a dispatch of `kind` for this
/// module.
pub(crate) fn wants(kind: u32) -> bool {
    watching()
        && (matches!(kind, MEMBER_LIST | MEMBERS_CHUNK | EVENT_MESSAGE_CREATE | EVENT_TYPING_START)
            || (kind == EVENT_PRESENCE_UPDATE && PRESENCES.load(Ordering::Acquire)))
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Member {
    pub(crate) id: u64,
    pub(crate) name: String,
    pub(crate) bot: bool,
    /// Their roles in the server, as the dispatch that named them last
    /// gave them; empty in a DM.
    pub(crate) roles: Vec<u64>,
}

struct State {
    guilds: Option<Bounded<u64, Bounded<u64, Member>>>,
    /// Each channel's server, as dispatches name them.
    channels: Option<Bounded<u64, u64>>,
    /// Each server's member and online counts, from its member list.
    counts: Option<Bounded<u64, (u64, u64)>>,
}

/// A map that forgets what was added first once it holds `most`.
struct Bounded<K, V> {
    values: HashMap<K, V>,
    order: VecDeque<K>,
    most: usize,
}

impl<K: std::hash::Hash + Eq + Copy, V> Bounded<K, V> {
    fn new(most: usize) -> Self {
        Self { values: HashMap::new(), order: VecDeque::new(), most }
    }

    fn insert(&mut self, key: K, value: V) {
        if self.values.insert(key, value).is_none() {
            self.order.push_back(key);
            while self.order.len() > self.most {
                if let Some(oldest) = self.order.pop_front() {
                    self.values.remove(&oldest);
                }
            }
        }
    }

    fn entry(&mut self, key: K, make: impl FnOnce() -> V) -> &mut V {
        if !self.values.contains_key(&key) {
            self.insert(key, make());
        }
        self.values.get_mut(&key).expect("just inserted")
    }
}

fn id(value: &Value) -> u64 {
    value.as_str().and_then(|text| text.parse().ok()).unwrap_or(0)
}

/// A member object's user, with the name shown for them in the server.
fn member(member: &Value, user: &Value) -> Option<Member> {
    let id = id(&user["id"]);
    if id == 0 {
        return None;
    }
    let name = [&member["nick"], &user["global_name"], &user["username"]]
        .into_iter()
        .find_map(|name| name.as_str().filter(|name| !name.is_empty()))
        .unwrap_or_default()
        .to_owned();
    let roles = member["roles"].as_array().into_iter().flatten().map(self::id).filter(|&role| role != 0).collect();
    Some(Member { id, name, bot: user["bot"] == Value::Bool(true), roles })
}

/// The server a dispatch is about and the members it names.
fn named(kind: u32, value: &Value) -> (u64, u64, Vec<Member>) {
    let guild = id(&value["guild_id"]);
    let channel = id(&value["channel_id"]);
    let mut found = Vec::new();
    match kind {
        MEMBER_LIST => {
            for op in value["ops"].as_array().into_iter().flatten() {
                let items = op["items"].as_array().map_or_else(|| vec![&op["item"]], |items| items.iter().collect());
                for item in items {
                    let entry = &item["member"];
                    found.extend(member(entry, &entry["user"]));
                }
            }
        }
        MEMBERS_CHUNK => {
            for entry in value["members"].as_array().into_iter().flatten() {
                found.extend(member(entry, &entry["user"]));
            }
        }
        // A webhook's messages have an author who is not a member.
        EVENT_MESSAGE_CREATE if value.get("webhook_id").is_none() => {
            found.extend(member(&value["member"], &value["author"]));
        }
        EVENT_TYPING_START => found.extend(member(&value["member"], &value["member"]["user"])),
        _ => {}
    }
    (guild, channel, found)
}

/// A member list's member and online counts.
fn counts(kind: u32, value: &Value) -> Option<(u64, u64)> {
    (kind == MEMBER_LIST).then_some(())?;
    Some((value["member_count"].as_u64()?, value["online_count"].as_u64()?))
}

/// The member and online counts of a server's member list, as Discord last
/// sent them.
pub(crate) fn counts_of(guild: u64) -> Option<(u64, u64)> {
    STATE.lock().unwrap_or_else(PoisonError::into_inner).counts.as_ref()?.values.get(&guild).copied()
}

/// The name a server's member list or chat last showed for a member.
pub(crate) fn name_of(guild: u64, user: u64) -> Option<String> {
    let state = STATE.lock().unwrap_or_else(PoisonError::into_inner);
    let member = state.guilds.as_ref()?.values.get(&guild)?.values.get(&user)?;
    (!member.name.is_empty()).then(|| member.name.clone())
}

/// Reads one dispatch the events hook copied.
pub(crate) fn learn(kind: u32, data: &[u8]) {
    let Ok(value) = serde_json::from_slice::<Value>(data) else { return };
    if PRESENCES.load(Ordering::Acquire) {
        let seen = seen(kind, &value);
        if !seen.is_empty() {
            let changed = remember(seen);
            crate::member_rows::changed(&changed);
        }
    }
    let (guild, channel, found) = named(kind, &value);
    if guild == 0 {
        return;
    }
    let mut state = STATE.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(counts) = counts(kind, &value) {
        let known = state.counts.get_or_insert_with(|| Bounded::new(MOST_GUILDS));
        match known.values.get_mut(&guild) {
            Some(known) => *known = counts,
            None => known.insert(guild, counts),
        }
    }
    if channel != 0 {
        state.channels.get_or_insert_with(|| Bounded::new(MOST_CHANNELS)).insert(channel, guild);
    }
    if found.is_empty() {
        return;
    }
    let members = state.guilds.get_or_insert_with(|| Bounded::new(MOST_GUILDS)).entry(guild, || Bounded::new(MOST_MEMBERS));
    for member in found {
        match members.values.get_mut(&member.id) {
            Some(known) => *known = member,
            None => members.insert(member.id, member),
        }
    }
}

/// Records which server a channel is in.
pub(crate) fn note_channel(channel: u64, guild: u64) {
    if channel != 0 && guild != 0 {
        STATE.lock().unwrap_or_else(PoisonError::into_inner).channels.get_or_insert_with(|| Bounded::new(MOST_CHANNELS)).insert(channel, guild);
    }
}

/// The server a channel is in, if a dispatch has said.
pub(crate) fn guild_of(channel: u64) -> Option<u64> {
    STATE.lock().unwrap_or_else(PoisonError::into_inner).channels.as_ref()?.values.get(&channel).copied()
}

/// The members kept of a server, in the order they were first seen.
pub(crate) fn of(guild: u64) -> Vec<Member> {
    let state = STATE.lock().unwrap_or_else(PoisonError::into_inner);
    let Some(members) = state.guilds.as_ref().and_then(|guilds| guilds.values.get(&guild)) else { return Vec::new() };
    members.order.iter().filter_map(|id| members.values.get(id)).cloned().collect()
}

/// Whether a dispatch has named members of `guild`.
pub(crate) fn knows_guild(guild: u64) -> bool {
    STATE.lock().unwrap_or_else(PoisonError::into_inner).guilds.as_ref().is_some_and(|guilds| guilds.values.contains_key(&guild))
}

/// Members as the JSON array the interface answers with.
pub(crate) fn to_json(members: &[Member]) -> String {
    Value::Array(
        members
            .iter()
            .map(|member| {
                let roles: Vec<String> = member.roles.iter().map(u64::to_string).collect();
                json!({"id": member.id.to_string(), "name": member.name, "bot": member.bot, "roles": roles})
            })
            .collect(),
    )
    .to_string()
}

// ---------------------------------------------------------------------------
// Presences and timeouts

/// What a dispatch says of one person.
#[derive(Clone, Debug, PartialEq)]
enum Fact {
    /// `{status, client_status, activities}`.
    Presence(u64, Value),
    /// When the person's timeout in a server ends, or `None` for none.
    Timeout(u64, u64, Option<String>),
}

struct Seen {
    presences: Option<Bounded<u64, Value>>,
    timeouts: Option<Bounded<(u64, u64), String>>,
}

/// A presence object as kept: only what the member list needs.
fn presence_of(presence: &Value) -> Value {
    let activities: Vec<Value> = presence["activities"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|activity| {
            let mut kept = serde_json::Map::new();
            for key in ["type", "name", "details", "state", "application_id", "sync_id", "party", "timestamps", "assets"] {
                if let Some(value) = activity.get(key).filter(|value| !value.is_null()) {
                    kept.insert(key.into(), value.clone());
                }
            }
            Value::Object(kept)
        })
        .collect();
    json!({
        "status": presence["status"].as_str().unwrap_or("offline"),
        "client_status": presence["client_status"].as_object().cloned().unwrap_or_default(),
        "activities": activities,
    })
}

/// A member object's timeout, if it says.
fn timeout_of(guild: u64, member: &Value, user: u64) -> Option<Fact> {
    if guild == 0 || user == 0 || !member.is_object() {
        return None;
    }
    let until = member.get("communication_disabled_until")?;
    Some(Fact::Timeout(guild, user, until.as_str().map(str::to_owned)))
}

/// The presences and timeouts a dispatch tells of.
fn seen(kind: u32, value: &Value) -> Vec<Fact> {
    let guild = id(&value["guild_id"]);
    let mut facts = Vec::new();
    match kind {
        MEMBER_LIST => {
            for op in value["ops"].as_array().into_iter().flatten() {
                let items = op["items"].as_array().map_or_else(|| vec![&op["item"]], |items| items.iter().collect());
                for item in items {
                    let member = &item["member"];
                    let user = id(&member["user"]["id"]);
                    if user == 0 {
                        continue;
                    }
                    if member["presence"].is_object() {
                        facts.push(Fact::Presence(user, presence_of(&member["presence"])));
                    }
                    facts.extend(timeout_of(guild, member, user));
                }
            }
        }
        MEMBERS_CHUNK => {
            for member in value["members"].as_array().into_iter().flatten() {
                facts.extend(timeout_of(guild, member, id(&member["user"]["id"])));
            }
            for presence in value["presences"].as_array().into_iter().flatten() {
                let user = id(&presence["user"]["id"]);
                if user != 0 {
                    facts.push(Fact::Presence(user, presence_of(presence)));
                }
            }
        }
        EVENT_PRESENCE_UPDATE => {
            let user = id(&value["user"]["id"]);
            if user != 0 {
                facts.push(Fact::Presence(user, presence_of(value)));
            }
        }
        EVENT_MESSAGE_CREATE => facts.extend(timeout_of(guild, &value["member"], id(&value["author"]["id"]))),
        _ => {}
    }
    facts
}

/// Keeps `facts`; returns the people whose presence or timeout changed.
fn remember(facts: Vec<Fact>) -> Vec<u64> {
    let mut seen = SEEN.lock().unwrap_or_else(PoisonError::into_inner);
    let mut changed = Vec::new();
    for fact in facts {
        match fact {
            Fact::Presence(user, presence) => {
                let presences = seen.presences.get_or_insert_with(|| Bounded::new(MOST_PRESENCES));
                if presences.values.get(&user) != Some(&presence) {
                    match presences.values.get_mut(&user) {
                        Some(known) => *known = presence,
                        None => presences.insert(user, presence),
                    }
                    changed.push(user);
                }
            }
            Fact::Timeout(guild, user, until) => {
                let timeouts = seen.timeouts.get_or_insert_with(|| Bounded::new(MOST_TIMEOUTS));
                if timeouts.values.get(&(guild, user)) != until.as_ref() {
                    match until {
                        Some(until) => match timeouts.values.get_mut(&(guild, user)) {
                            Some(known) => *known = until,
                            None => timeouts.insert((guild, user), until),
                        },
                        None => {
                            timeouts.values.remove(&(guild, user));
                        }
                    }
                    changed.push(user);
                }
            }
        }
    }
    changed.sort_unstable();
    changed.dedup();
    changed
}

/// The last presence a dispatch gave for `user`.
pub(crate) fn presence(user: u64) -> Option<Value> {
    SEEN.lock().unwrap_or_else(PoisonError::into_inner).presences.as_ref()?.values.get(&user).cloned()
}

/// When `user`'s timeout in `guild` ends, as Discord wrote it, if a
/// dispatch said they have one.
pub(crate) fn timeout(guild: u64, user: u64) -> Option<String> {
    SEEN.lock().unwrap_or_else(PoisonError::into_inner).timeouts.as_ref()?.values.get(&(guild, user)).cloned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn presences_and_timeouts_are_read_from_the_member_list() {
        let list = json!({"guild_id": "9", "ops": [{"op": "SYNC", "range": [0, 99], "items": [
            {"group": {"id": "online", "count": 1}},
            {"member": {"user": {"id": "1"}, "communication_disabled_until": "2030-01-01T00:00:00+00:00",
                "presence": {"user": {"id": "1"}, "status": "idle", "client_status": {"mobile": "idle"},
                    "activities": [{"type": 2, "name": "Spotify", "details": "Song", "state": "Artist", "created_at": 5}]}}}
        ]}]});
        let facts = seen(MEMBER_LIST, &list);
        assert_eq!(
            facts,
            [
                Fact::Presence(1, json!({"status": "idle", "client_status": {"mobile": "idle"},
                    "activities": [{"type": 2, "name": "Spotify", "details": "Song", "state": "Artist"}]})),
                Fact::Timeout(9, 1, Some("2030-01-01T00:00:00+00:00".into())),
            ]
        );
        let update = json!({"guild_id": "9", "user": {"id": "2"}, "status": "online", "client_status": {"desktop": "online"}, "activities": []});
        assert_eq!(seen(EVENT_PRESENCE_UPDATE, &update), [Fact::Presence(2, json!({"status": "online", "client_status": {"desktop": "online"}, "activities": []}))]);
        let message = json!({"guild_id": "9", "author": {"id": "3"}, "member": {"communication_disabled_until": null}});
        assert_eq!(seen(EVENT_MESSAGE_CREATE, &message), [Fact::Timeout(9, 3, None)]);
    }

    #[test]
    fn only_changes_are_reported() {
        let first = remember(vec![Fact::Presence(77, json!({"status": "online"}))]);
        assert_eq!(first, [77]);
        assert!(remember(vec![Fact::Presence(77, json!({"status": "online"}))]).is_empty());
        assert_eq!(remember(vec![Fact::Timeout(5, 77, Some("x".into()))]), [77]);
        assert_eq!(timeout(5, 77).as_deref(), Some("x"));
        assert_eq!(remember(vec![Fact::Timeout(5, 77, None)]), [77]);
        assert_eq!(timeout(5, 77), None);
        assert_eq!(presence(77), Some(json!({"status": "online"})));
    }

    #[test]
    fn a_member_list_names_its_members() {
        let list = json!({"guild_id": "9", "id": "everyone", "ops": [
            {"op": "SYNC", "range": [0, 99], "items": [
                {"group": {"id": "online", "count": 2}},
                {"member": {"nick": "Annie", "roles": ["11", "12"], "user": {"id": "1", "username": "ann", "global_name": "Ann"}}},
                {"member": {"user": {"id": "2", "username": "bob", "bot": true}}}
            ]},
            {"op": "INSERT", "index": 3, "item": {"member": {"user": {"id": "3", "username": "cy", "global_name": ""}}}},
            {"op": "DELETE", "index": 4}
        ]});
        let (guild, _, found) = named(MEMBER_LIST, &list);
        assert_eq!(guild, 9);
        assert_eq!(
            found,
            [
                Member { id: 1, name: "Annie".into(), bot: false, roles: vec![11, 12] },
                Member { id: 2, name: "bob".into(), bot: true, roles: Vec::new() },
                Member { id: 3, name: "cy".into(), bot: false, roles: Vec::new() }
            ]
        );
    }

    #[test]
    fn messages_typing_and_chunks_name_people_too() {
        let message = json!({"guild_id": "9", "channel_id": "5", "author": {"id": "4", "username": "dee"}, "member": {"nick": null}});
        assert_eq!(named(EVENT_MESSAGE_CREATE, &message), (9, 5, vec![Member { id: 4, name: "dee".into(), ..Member::default() }]));
        let webhook = json!({"guild_id": "9", "webhook_id": "7", "author": {"id": "7", "username": "hook"}});
        assert!(named(EVENT_MESSAGE_CREATE, &webhook).2.is_empty());
        let typing = json!({"guild_id": "9", "channel_id": "5", "user_id": "6", "member": {"user": {"id": "6", "username": "eve"}}});
        assert_eq!(named(EVENT_TYPING_START, &typing).2, [Member { id: 6, name: "eve".into(), ..Member::default() }]);
        let chunk = json!({"guild_id": "9", "members": [{"user": {"id": "8", "username": "fay"}}]});
        assert_eq!(named(MEMBERS_CHUNK, &chunk).2, [Member { id: 8, name: "fay".into(), ..Member::default() }]);
        let dm = json!({"channel_id": "5", "author": {"id": "4"}});
        assert_eq!(named(EVENT_MESSAGE_CREATE, &dm).0, 0);
    }

    #[test]
    fn a_member_list_counts_its_members() {
        let list = json!({"guild_id": "9", "member_count": 12, "online_count": 5, "ops": []});
        assert_eq!(counts(MEMBER_LIST, &list), Some((12, 5)));
        assert_eq!(counts(MEMBERS_CHUNK, &list), None);
        assert_eq!(counts(MEMBER_LIST, &json!({"guild_id": "9", "ops": []})), None);
    }

    #[test]
    fn a_bounded_map_forgets_the_oldest() {
        let mut map = Bounded::new(2);
        map.insert(1, "a");
        map.insert(2, "b");
        map.insert(1, "c");
        map.insert(3, "d");
        assert_eq!(map.values.get(&1), None);
        assert_eq!(map.order, [2, 3]);
    }

    #[test]
    fn members_become_the_interfaces_json() {
        let json = to_json(&[Member { id: 1, name: "A \"b\"".into(), bot: true, roles: vec![5] }]);
        assert_eq!(json, r#"[{"bot":true,"id":"1","name":"A \"b\"","roles":["5"]}]"#);
    }
}
