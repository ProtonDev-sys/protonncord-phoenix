//! What answers DiscordMCP's tool server: the requests it puts in a folder
//! (see [`queue`]), each made of Discord as the signed-in user if the kinds
//! of action its client is allowed take it in (see [`rules`]).
//!
//! The DiscordMCP plugin serves the tools the user connects to it, with the
//! switches on its page; the Agents plugin serves the agents it runs, each
//! with its keyword's own. Which is which is told by the secret a request
//! carries: the plugin that serves says what each secret it knows may do.

pub mod queue;
pub mod rules;
mod wake;

use protoncord_phoenix_api::{
    DENIED, EVENT_CALL_CREATE, EVENT_CHANNEL_DELETE, EVENT_CHANNEL_RECIPIENT_ADD, EVENT_CHANNEL_RECIPIENT_REMOVE,
    EVENT_GUILD_REMOVE, EVENT_MESSAGE_CREATE, EVENT_MESSAGE_DELETE, EVENT_MESSAGE_UPDATE, EVENT_PRESENCE_UPDATE,
    EVENT_READ_STATE, EVENT_RELATIONSHIP_ADD, EVENT_RELATIONSHIP_REMOVE, EVENT_TYPING_START, EVENT_VOICE_STATE,
    EVENTS_INTERFACE_NAME, Event, FeatureState, Host, INVALID_ARGUMENT, INVALID_STATE, LogLevel, NAMED_CHANNEL,
    NAMED_GUILD, NAMED_USER, NOT_FOUND, Status, TaskHandle, TimerAction, UNSUPPORTED, event_bit,
};
pub use rules::Need;
use rules::Rule;
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    hash::{BuildHasher, Hasher},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, MutexGuard, OnceLock, PoisonError,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

/// The tool server's program, as it is installed beside a plugin that
/// serves it.
pub const PROGRAM: &str = "protonncord-discord-mcp.exe";
/// The variables the tool server reads: the folder it asks through, the
/// secret to ask with in place of the folder's own, and, set to
/// [`DOWNLOADS`], that it sends no file of this PC but those it downloaded.
pub const FOLDER_VARIABLE: &str = "PROTONNCORD_DISCORD_MCP_DIR";
pub const SECRET_VARIABLE: &str = "PROTONNCORD_DISCORD_MCP_SECRET";
pub const FILES_VARIABLE: &str = "PROTONNCORD_DISCORD_MCP_FILES";
pub const DOWNLOADS: &str = "downloads";

/// What of the account itself no tool is told.
const PRIVATE: [&str; 3] = ["email", "phone", "token"];
/// How often the folder is looked at for requests where Windows cannot
/// say when a file is put in it (see [`wake`]).
const TICK: Duration = Duration::from_millis(60);
/// How often the folder is swept and forgotten subscriptions ended.
const SWEEP: Duration = Duration::from_secs(60);
/// How many subscriptions tools may hold, and events each keeps for them.
const MAX_SUBSCRIPTIONS: usize = 32;
const MAX_KEPT: usize = 500;
/// A subscription nobody waited on for this long is ended.
const FORGOTTEN: Duration = Duration::from_secs(900);
/// The longest one wait is held, in milliseconds.
const MAX_WAIT: u64 = 300_000;

/// The kinds of event a tool can subscribe to, by the name it uses.
const KINDS: [(&str, u32); 14] = [
    ("message_create", EVENT_MESSAGE_CREATE),
    ("message_update", EVENT_MESSAGE_UPDATE),
    ("message_delete", EVENT_MESSAGE_DELETE),
    ("typing_start", EVENT_TYPING_START),
    ("presence_update", EVENT_PRESENCE_UPDATE),
    ("relationship_add", EVENT_RELATIONSHIP_ADD),
    ("relationship_remove", EVENT_RELATIONSHIP_REMOVE),
    ("guild_remove", EVENT_GUILD_REMOVE),
    ("channel_recipient_add", EVENT_CHANNEL_RECIPIENT_ADD),
    ("channel_recipient_remove", EVENT_CHANNEL_RECIPIENT_REMOVE),
    ("channel_delete", EVENT_CHANNEL_DELETE),
    ("voice_state", EVENT_VOICE_STATE),
    ("call_create", EVENT_CALL_CREATE),
    ("read_state", EVENT_READ_STATE),
];

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// An ID a tool gave: a string of digits, as Discord writes them, or a
/// number small enough to be exact.
fn id(value: &Value) -> Option<u64> {
    match value {
        Value::String(text) => text.trim().parse().ok(),
        Value::Number(number) => number.as_u64().filter(|&id| id < 1 << 53),
        _ => None,
    }
    .filter(|&id| id != 0)
}

fn ids(value: &Value) -> Result<Vec<u64>, String> {
    match value {
        Value::Null => Ok(Vec::new()),
        Value::Array(all) => all.iter().map(|one| id(one).ok_or_else(|| "an ID is a string of digits".to_owned())).collect(),
        _ => Err("a list of IDs is expected".into()),
    }
}

/// Why the host did not make a call, in words for a tool to pass on.
fn refused(status: Status) -> String {
    match status {
        DENIED => "ProtonnCord does not make this request for any plugin: it signs in, changes what secures the account, spends money, or writes to a conversation Secure Messaging protects. Or the plugin serving these tools was not allowed its permissions on its page.".into(),
        INVALID_STATE => "Discord has not signed in yet.".into(),
        INVALID_ARGUMENT => "The request is not one Discord's API takes: check the method, the path and the body.".into(),
        UNSUPPORTED => "This ProtonnCord is older than these tools need, or this Discord build has no place for it.".into(),
        NOT_FOUND => "Nothing of the kind was found.".into(),
        status => format!("ProtonnCord could not do it (status {status}); its log says why."),
    }
}

/// 32 bytes Windows made up, as hex: a secret a tool asks with.
pub fn secret() -> String {
    (0..4)
        .map(|round| {
            // Each `RandomState` is keyed from the system's random source.
            let mut hasher = std::collections::hash_map::RandomState::new().build_hasher();
            hasher.write_u64(round);
            format!("{:016x}", hasher.finish())
        })
        .collect()
}

/// A path as a person writes one: without the prefix Windows gives a
/// path it will not shorten, which a tool's config file need not carry.
pub fn plain(path: &Path) -> String {
    let path = path.display().to_string();
    match path.strip_prefix(r"\\?\UNC\") {
        Some(share) => format!(r"\\{share}"),
        None => path.strip_prefix(r"\\?\").unwrap_or(&path).to_owned(),
    }
}

/// Where the tool server is installed beside plugin `id`, from that
/// plugin's data `folder`: that is `data\<id>` in ProtonnCord's folder, and
/// the plugin with what comes with it is `plugins\<id>` there.
pub fn program(folder: &Path, id: &str) -> String {
    let home = folder.parent().and_then(Path::parent).unwrap_or(folder);
    plain(&home.join("plugins").join(id).join(PROGRAM))
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |since| since.as_millis() as u64)
}

/// The kinds of action a client may take, and where the user changes that.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Allowed {
    kinds: u16,
    /// Whether what it sends may mention people.
    pub pings: bool,
    /// Where the user switches a kind on, as a tool is told when it is off.
    pub place: String,
}

impl Allowed {
    pub fn new(needs: impl IntoIterator<Item = Need>, pings: bool, place: impl Into<String>) -> Self {
        Self { kinds: needs.into_iter().fold(0, |kinds, need| kinds | need.bit()), pings, place: place.into() }
    }

    pub fn allows(&self, need: Need) -> bool {
        self.kinds & need.bit() != 0
    }

    fn need(&self, need: Need) -> Result<(), String> {
        if self.allows(need) { Ok(()) } else { Err(need.refusal(&self.place)) }
    }
}

/// The plugin that serves: who may ask, and what it keeps up to date.
pub trait Clients: Send + Sync {
    /// What a request carrying `secret` may do; `None` for a secret the
    /// plugin did not give, whose requests are dropped.
    fn allowed(&self, secret: &str) -> Option<Allowed>;

    /// Called on each look the service takes, after the requests waiting
    /// are answered, with when a tool last asked and whether one is waiting
    /// for an event: for what the plugin shows of that. Returns when it next
    /// wants a look, if it does.
    fn look(&self, _asked: Option<Instant>, _waiting: bool) -> Option<Instant> {
        None
    }
}

impl<T: Clients + ?Sized> Clients for Arc<T> {
    fn allowed(&self, secret: &str) -> Option<Allowed> {
        (**self).allowed(secret)
    }

    fn look(&self, asked: Option<Instant>, waiting: bool) -> Option<Instant> {
        (**self).look(asked, waiting)
    }
}

/// Lets `burst` calls through at once and `rate` a second after.
struct Bucket {
    tokens: f64,
    filled: Instant,
    rate: f64,
    burst: f64,
}

impl Bucket {
    fn new(rate: f64, burst: f64) -> Self {
        Self { tokens: burst, filled: Instant::now(), rate, burst }
    }

    /// Takes one call's worth; returns how long the call must wait first.
    fn take(&mut self, at: Instant) -> Duration {
        let passed = at.saturating_duration_since(self.filled).as_secs_f64();
        self.tokens = (self.tokens + passed * self.rate).min(self.burst);
        self.filled = at;
        self.tokens -= 1.0;
        if self.tokens >= 0.0 { Duration::ZERO } else { Duration::from_secs_f64(-self.tokens / self.rate) }
    }
}

/// What a tool waits for: events of some kinds, in some places.
struct Subscription {
    id: u64,
    /// The secret of the client that made it: only it sees it.
    client: String,
    kinds: u64,
    channels: Vec<u64>,
    guilds: Vec<u64>,
    users: Vec<u64>,
    /// Whether what the account itself does counts.
    own: bool,
    kept: VecDeque<Value>,
    /// How many events were dropped because nobody collected them.
    dropped: u64,
    asked: Instant,
}

impl Subscription {
    fn wants(&self, kind: u32, channel: u64, guild: u64, user: u64, account: u64) -> bool {
        let here = (self.channels.is_empty() && self.guilds.is_empty())
            || self.channels.contains(&channel)
            || (guild != 0 && self.guilds.contains(&guild));
        self.kinds & event_bit(kind) != 0
            && here
            && (self.users.is_empty() || self.users.contains(&user))
            && (self.own || user == 0 || user != account)
    }

    fn describe(&self) -> Value {
        let names: Vec<&str> = KINDS.iter().filter(|(_, kind)| self.kinds & event_bit(*kind) != 0).map(|(name, _)| *name).collect();
        let text = |ids: &[u64]| ids.iter().map(u64::to_string).collect::<Vec<_>>();
        json!({
            "subscription": self.id.to_string(),
            "events": names,
            "channels": text(&self.channels),
            "servers": text(&self.guilds),
            "users": text(&self.users),
            "include_own": self.own,
            "waiting": self.kept.len(),
            "dropped": self.dropped,
        })
    }
}

/// A tool's request held until its subscription has something.
struct Wait {
    request: String,
    client: String,
    subscription: u64,
    most: usize,
    until: Instant,
}

/// What subscribes to the host's events for the service: the plugin's, as
/// a plugin has one subscription and may want events of its own too.
type Listener = Box<dyn Fn(u64) -> Result<(), String> + Send + Sync>;

/// Answers the requests in one folder.
pub struct Service {
    host: Host,
    folder: PathBuf,
    clients: Box<dyn Clients>,
    /// The serving plugin's version, as the `status` tool says it.
    version: &'static str,
    /// The account's ID, once Discord has said.
    account: AtomicU64,
    subscriptions: Mutex<Vec<Subscription>>,
    waits: Mutex<Vec<Wait>>,
    next: AtomicU64,
    reads: Mutex<Bucket>,
    writes: Mutex<Bucket>,
    asked: Mutex<Option<Instant>>,
    /// When the folder was last swept.
    swept: Mutex<Instant>,
    /// What wakes the thread answering tools; `None` where Windows gave no
    /// event, and a timer of the host's looks instead.
    bell: Option<wake::Bell>,
    /// Which start the thread answering tools belongs to: a thread of an
    /// earlier one stops.
    generation: AtomicU64,
    listener: OnceLock<Listener>,
}

impl Service {
    /// A service for the requests in `folder`, which it makes ready.
    pub fn new(host: Host, folder: PathBuf, clients: Box<dyn Clients>, version: &'static str) -> std::io::Result<Arc<Self>> {
        queue::make(&folder)?;
        Ok(Arc::new(Self {
            host,
            folder,
            clients,
            version,
            account: AtomicU64::new(0),
            subscriptions: Mutex::new(Vec::new()),
            waits: Mutex::new(Vec::new()),
            next: AtomicU64::new(1),
            reads: Mutex::new(Bucket::new(5.0, 30.0)),
            writes: Mutex::new(Bucket::new(1.0, 5.0)),
            asked: Mutex::new(None),
            swept: Mutex::new(Instant::now()),
            bell: wake::Bell::new(),
            generation: AtomicU64::new(0),
            listener: OnceLock::new(),
        }))
    }

    pub fn folder(&self) -> &Path {
        &self.folder
    }

    /// What subscribes to the events the subscriptions want, given every
    /// kind of them (none: unsubscribe). Without one, a tool is told that
    /// events cannot be had.
    pub fn set_listener(&self, listener: impl Fn(u64) -> Result<(), String> + Send + Sync + 'static) {
        let _ = self.listener.set(Box::new(listener));
    }

    /// Every kind of event some subscription wants.
    pub fn kinds(&self) -> u64 {
        lock(&self.subscriptions).iter().fold(0, |kinds, subscription| kinds | subscription.kinds)
    }

    /// One request to Discord, without the switches: Discord's status and
    /// its answer.
    fn discord(&self, method: &str, path: &str, body: Option<&Value>) -> Result<(u32, Value), String> {
        let wait = lock(if method == "GET" { &self.reads } else { &self.writes }).take(Instant::now());
        if !wait.is_zero() {
            std::thread::sleep(wait.min(Duration::from_secs(10)));
        }
        let body = body.map(Value::to_string);
        let (status, answer) =
            self.host.actions().and_then(|actions| actions.request(method, path, body.as_deref())).map_err(refused)?;
        let answer = if answer.trim().is_empty() {
            Value::Null
        } else {
            serde_json::from_str(&answer).unwrap_or(Value::String(answer))
        };
        Ok((status, answer))
    }

    /// The account's ID.
    fn account(&self) -> Result<u64, String> {
        let known = self.account.load(Ordering::Acquire);
        if known != 0 {
            return Ok(known);
        }
        let (status, me) = self.discord("GET", "/users/@me", None)?;
        let found = id(&me["id"]).ok_or_else(|| format!("Discord would not say who is signed in (HTTP {status})"))?;
        self.account.store(found, Ordering::Release);
        Ok(found)
    }

    /// Whether `message` is the account's own.
    fn wrote(&self, channel: u64, message: u64) -> Result<bool, String> {
        let account = self.account()?;
        let (status, page) = self.discord("GET", &format!("/channels/{channel}/messages?around={message}&limit=1"), None)?;
        let found = page.as_array().into_iter().flatten().find(|found| id(&found["id"]) == Some(message));
        match found {
            Some(found) => Ok(id(&found["author"]["id"]) == Some(account)),
            None => Err(format!("The message could not be read to see whose it is (HTTP {status}).")),
        }
    }

    /// Whether `channel` is a DM or a group DM.
    fn private(&self, channel: u64) -> Result<bool, String> {
        let (status, found) = self.discord("GET", &format!("/channels/{channel}"), None)?;
        match found["type"].as_u64() {
            Some(kind) => Ok(kind == 1 || kind == 3),
            None => Err(format!("The conversation could not be read to see what it is (HTTP {status}).")),
        }
    }

    /// A tool's request to Discord's API, if its client may make it.
    fn api(&self, allowed: &Allowed, arguments: &Value) -> Result<Value, String> {
        let method = arguments["method"].as_str().unwrap_or("GET").to_ascii_uppercase();
        let path = arguments["path"].as_str().ok_or("path is missing")?;
        let mut body = arguments.get("body").filter(|body| !body.is_null()).cloned();
        let parts = rules::parts(path).ok_or("the path is not one Discord's API has")?;
        let parts: Vec<&str> = parts.iter().map(String::as_str).collect();
        match rules::classify(&method, &parts) {
            Rule::Need(need) => allowed.need(need)?,
            Rule::Message { channel, message } => match (allowed.allows(Need::Own), allowed.allows(Need::Moderate)) {
                (true, true) => {}
                (false, false) => allowed.need(Need::Own)?,
                (own, _) => {
                    if self.wrote(channel, message)? != own {
                        allowed.need(if own { Need::Moderate } else { Need::Own })?;
                    }
                }
            },
            Rule::Channel(channel) => match (allowed.allows(Need::Friends), allowed.allows(Need::Moderate)) {
                (true, true) => {}
                (false, false) => allowed.need(Need::Moderate)?,
                (friends, _) => {
                    if self.private(channel)? != friends {
                        allowed.need(if friends { Need::Moderate } else { Need::Friends })?;
                    }
                }
            },
        }
        if !allowed.pings {
            rules::no_pings(&method, &parts, &mut body);
        }
        let (status, mut answer) = self.discord(&method, path, body.as_ref())?;
        // How Discord reaches the user is not a tool's to know.
        if parts == ["users", "@me"]
            && let Some(account) = answer.as_object_mut()
        {
            for private in PRIVATE {
                account.remove(private);
            }
        }
        Ok(json!({ "status": status, "body": answer }))
    }

    fn status(&self, allowed: &Allowed) -> Value {
        let switches: serde_json::Map<String, Value> = Need::ALL
            .iter()
            .map(|need| (need.option().to_owned(), Value::Bool(allowed.allows(*need))))
            .chain([("pings".to_owned(), Value::Bool(allowed.pings))])
            .collect();
        let account = self.account().ok();
        json!({
            "plugin": self.version,
            "client": "Discord Phoenix with ProtonnCord",
            "signed_in": account.is_some(),
            "account": account.map(|account| account.to_string()),
            "allowed": switches,
        })
    }

    /// What the host has heard of the account's friends, DMs or servers.
    fn known(&self, allowed: &Allowed, arguments: &Value) -> Result<Value, String> {
        allowed.need(Need::Read)?;
        let kind = match arguments["what"].as_str() {
            Some("users") => NAMED_USER,
            Some("channels") => NAMED_CHANNEL,
            Some("servers") => NAMED_GUILD,
            _ => return Err("what is users, channels or servers".into()),
        };
        let events = self.host.events().map_err(refused)?;
        let text = match id(&arguments["id"]) {
            Some(one) => events.lookup(kind, one),
            None => events.list(kind),
        }
        .map_err(refused)?;
        serde_json::from_str(&text).map_err(|_| "ProtonnCord's answer was not JSON".into())
    }

    fn members(&self, allowed: &Allowed, arguments: &Value) -> Result<Value, String> {
        allowed.need(Need::Read)?;
        let channel = id(&arguments["channel"]).ok_or("channel is a channel's or a server's ID")?;
        let text = self.host.actions().and_then(|actions| actions.members(channel)).map_err(refused)?;
        serde_json::from_str(&text).map_err(|_| "ProtonnCord's answer was not JSON".into())
    }

    fn open(&self, allowed: &Allowed) -> Result<Value, String> {
        allowed.need(Need::Read)?;
        let open = self.host.navigation().and_then(|navigation| navigation.current()).map_err(refused)?;
        Ok(json!({ "channel": open.map(|channel| channel.to_string()) }))
    }

    fn show(&self, allowed: &Allowed, arguments: &Value) -> Result<Value, String> {
        allowed.need(Need::Read)?;
        let channel = id(&arguments["channel"]).ok_or("channel is a channel's ID")?;
        let message = id(&arguments["message"]).unwrap_or(0);
        self.host.chat().and_then(|chat| chat.jump(channel, message)).map_err(refused)?;
        Ok(json!({ "asked": true }))
    }

    fn notify(&self, arguments: &Value) -> Result<Value, String> {
        let title: String = arguments["title"].as_str().unwrap_or_default().chars().take(120).collect();
        let body: String = arguments["body"].as_str().unwrap_or_default().chars().take(400).collect();
        if title.trim().is_empty() {
            return Err("title is missing".into());
        }
        self.host.events().and_then(|events| events.notify(&title, &body, "", 0)).map_err(refused)?;
        Ok(json!({ "shown": true }))
    }

    /// Why this Discord build tells no events, when it does not.
    fn events_missing(&self) -> Option<String> {
        let info = self.host.features().ok()?.get(EVENTS_INTERFACE_NAME).ok()??;
        (info.state != FeatureState::Available).then_some(info.reason)
    }

    /// Has the plugin subscribe to every kind some subscription wants.
    fn listen(&self) -> Result<(), String> {
        let listener = self.listener.get().ok_or("Events are not passed on here.")?;
        listener(self.kinds())
    }

    fn subscribe(&self, client: &str, allowed: &Allowed, arguments: &Value) -> Result<Value, String> {
        allowed.need(Need::Read)?;
        let mut kinds = 0;
        for name in arguments["events"].as_array().ok_or("events is a list of event names")? {
            let kind = KINDS.iter().find(|(known, _)| Some(*known) == name.as_str());
            kinds |= event_bit(kind.ok_or_else(|| format!("{name} is not an event; the events are {}", KINDS.map(|(name, _)| name).join(", ")))?.1);
        }
        if kinds == 0 {
            return Err("events names no event".into());
        }
        // The host keeps a subscription on a Discord build without the
        // places events come from, where none would ever come: the tool is
        // told instead.
        if let Some(why) = self.events_missing() {
            return Err(format!("This Discord build has no place for events, so none would come: {why}"));
        }
        // Whose events are whose own is told by the account.
        let _ = self.account();
        let subscription = Subscription {
            id: self.next.fetch_add(1, Ordering::AcqRel),
            client: client.to_owned(),
            kinds,
            channels: ids(&arguments["channels"])?,
            guilds: ids(&arguments["servers"])?,
            users: ids(&arguments["users"])?,
            own: arguments["include_own"] == Value::Bool(true),
            kept: VecDeque::new(),
            dropped: 0,
            asked: Instant::now(),
        };
        let described = subscription.describe();
        {
            let mut subscriptions = lock(&self.subscriptions);
            if subscriptions.len() >= MAX_SUBSCRIPTIONS {
                return Err(format!("{MAX_SUBSCRIPTIONS} subscriptions are open already; end one first"));
            }
            subscriptions.push(subscription);
        }
        if let Err(error) = self.listen() {
            lock(&self.subscriptions).pop();
            return Err(error);
        }
        Ok(described)
    }

    fn unsubscribe(&self, client: &str, arguments: &Value) -> Result<Value, String> {
        let wanted = id(&arguments["subscription"]).ok_or("subscription is missing")?;
        let removed = {
            let mut subscriptions = lock(&self.subscriptions);
            let before = subscriptions.len();
            subscriptions.retain(|subscription| subscription.id != wanted || subscription.client != client);
            before - subscriptions.len()
        };
        let _ = self.listen();
        Ok(json!({ "removed": removed }))
    }

    /// Ends what the client with `secret` subscribed to and waits for: it
    /// is gone, as an agent's run that ended.
    pub fn forget(&self, secret: &str) {
        let had = {
            let mut subscriptions = lock(&self.subscriptions);
            let before = subscriptions.len();
            subscriptions.retain(|subscription| subscription.client != secret);
            before != subscriptions.len()
        };
        let ended: Vec<Wait> = {
            let mut waits = lock(&self.waits);
            let (ended, kept) = std::mem::take(&mut *waits).into_iter().partition(|wait| wait.client == secret);
            *waits = kept;
            ended
        };
        for wait in ended {
            self.answer(&wait.request, &Err("The run that asked has ended.".into()));
        }
        if had {
            let _ = self.listen();
        }
    }

    /// Keeps an event for each subscription that wants it.
    pub fn event(&self, event: &Event<'_>) {
        let account = self.account.load(Ordering::Acquire);
        let mut subscriptions = lock(&self.subscriptions);
        let mut made: Option<Value> = None;
        for subscription in subscriptions.iter_mut() {
            if !subscription.wants(event.kind, event.channel, event.guild, event.user, account) {
                continue;
            }
            let value = made.get_or_insert_with(|| {
                let name = KINDS.iter().find(|(_, kind)| *kind == event.kind).map_or("", |(name, _)| *name);
                let text = |id: u64| (id != 0).then(|| id.to_string());
                json!({
                    "event": name,
                    "channel": text(event.channel),
                    "server": text(event.guild),
                    "user": text(event.user),
                    "message": text(event.message),
                    "text": event.text,
                    "previous": event.previous,
                    "data": serde_json::from_str::<Value>(event.json).unwrap_or(Value::Null),
                })
            });
            if subscription.kept.len() == MAX_KEPT {
                subscription.kept.pop_front();
                subscription.dropped += 1;
            }
            subscription.kept.push_back(value.clone());
        }
        drop(subscriptions);
        // A tool waiting for it is answered now, not at the next look.
        if made.is_some() && !lock(&self.waits).is_empty() {
            self.ring();
        }
    }

    /// Wakes the thread answering tools, as for something the plugin wants
    /// shown sooner than its next look.
    pub fn ring(&self) {
        if let Some(bell) = &self.bell {
            bell.ring();
        }
    }

    /// Holds a tool's wait until its subscription has an event.
    fn wait(&self, client: &str, allowed: &Allowed, request: &str, arguments: &Value) -> Result<(), String> {
        allowed.need(Need::Read)?;
        let subscription = id(&arguments["subscription"]).ok_or("subscription is missing")?;
        if !lock(&self.subscriptions).iter().any(|known| known.id == subscription && known.client == client) {
            return Err("There is no such subscription: it was ended, or forgotten after 15 minutes without a wait. Subscribe again.".into());
        }
        let held = arguments["timeout_ms"].as_u64().unwrap_or(30_000).min(MAX_WAIT);
        let most = arguments["limit"].as_u64().map_or(50, |most| most.clamp(1, MAX_KEPT as u64)) as usize;
        lock(&self.waits).push(Wait {
            request: request.to_owned(),
            client: client.to_owned(),
            subscription,
            most,
            until: Instant::now() + Duration::from_millis(held),
        });
        Ok(())
    }

    /// Answers the waits that have events or have waited long enough.
    fn answer_waits(&self) {
        let mut waits = lock(&self.waits);
        if waits.is_empty() {
            return;
        }
        let mut subscriptions = lock(&self.subscriptions);
        let now = Instant::now();
        waits.retain(|wait| {
            let Some(subscription) = subscriptions.iter_mut().find(|known| known.id == wait.subscription) else {
                self.answer(&wait.request, &Err("The subscription was ended.".into()));
                return false;
            };
            subscription.asked = now;
            if subscription.kept.is_empty() && now < wait.until {
                return true;
            }
            let events: Vec<Value> = subscription.kept.drain(..subscription.kept.len().min(wait.most)).collect();
            let dropped = std::mem::take(&mut subscription.dropped);
            self.answer(
                &wait.request,
                &Ok(json!({ "timed_out": events.is_empty(), "events": events, "dropped": dropped, "more": subscription.kept.len() })),
            );
            false
        });
    }

    fn answer(&self, request: &str, result: &Result<Value, String>) {
        if let Err(error) = queue::answer(&self.folder, request, result) {
            self.host.log(LogLevel::WARN, &format!("could not answer a tool: {error}"));
        }
    }

    /// What a tool asked for; `None` for a wait, which is answered later.
    fn handle(&self, request: &queue::Request, allowed: &Allowed) -> Option<Result<Value, String>> {
        let (arguments, client) = (&request.arguments, request.secret.as_str());
        Some(match request.tool.as_str() {
            "status" => Ok(self.status(allowed)),
            "api" => self.api(allowed, arguments),
            "known" => self.known(allowed, arguments),
            "members" => self.members(allowed, arguments),
            "open_channel" => self.open(allowed),
            "show_message" => self.show(allowed, arguments),
            "notify" => self.notify(arguments),
            "subscribe" => self.subscribe(client, allowed, arguments),
            "unsubscribe" => self.unsubscribe(client, arguments),
            "subscriptions" => Ok(Value::Array(
                lock(&self.subscriptions).iter().filter(|known| known.client == client).map(Subscription::describe).collect(),
            )),
            "wait" => match self.wait(client, allowed, &request.id, arguments) {
                Ok(()) => return None,
                Err(error) => Err(error),
            },
            other => Err(format!("There is no \"{other}\" here: the tool server is newer than the plugin. Update ProtonnCord.")),
        })
    }

    /// Answers what tools asked and what waits have, and keeps the folder
    /// up to date. `generation` is the start it is for: requests are left
    /// to the next start once this one has stopped.
    fn tick(&self, generation: u64) {
        for path in queue::waiting(&self.folder) {
            if self.generation.load(Ordering::Acquire) != generation {
                return;
            }
            let Some(request) = queue::take(&path, now()) else { continue };
            let Some(allowed) = self.clients.allowed(&request.secret) else { continue };
            *lock(&self.asked) = Some(Instant::now());
            if let Some(result) = self.handle(&request, &allowed) {
                self.answer(&request.id, &result);
            }
        }
        self.answer_waits();
        let due = {
            let mut swept = lock(&self.swept);
            let due = swept.elapsed() >= SWEEP;
            if due {
                *swept = Instant::now();
            }
            due
        };
        if due {
            queue::sweep(&self.folder);
            let forgotten = {
                let mut subscriptions = lock(&self.subscriptions);
                let before = subscriptions.len();
                subscriptions.retain(|subscription| subscription.asked.elapsed() < FORGOTTEN);
                before != subscriptions.len()
            };
            if forgotten {
                let _ = self.listen();
            }
        }
    }

    /// Takes a look, and says how long the thread may sleep before
    /// something is due without anything waking it: a wait's time is up,
    /// the plugin wants a look, or the next sweep.
    fn look(&self, generation: u64) -> Duration {
        self.tick(generation);
        let asked = *lock(&self.asked);
        let waiting = !lock(&self.waits).is_empty();
        let wanted = self.clients.look(asked, waiting);
        let now = Instant::now();
        let mut due = *lock(&self.swept) + SWEEP;
        due = lock(&self.waits).iter().map(|wait| wait.until).fold(due, Instant::min);
        if let Some(wanted) = wanted {
            due = due.min(wanted);
        }
        // A moment past it, so that what is due is due when it wakes.
        due.saturating_duration_since(now) + Duration::from_millis(5)
    }

    /// The thread answering tools for start `generation`: it looks when a
    /// tool puts a request in the folder, when an event comes for a tool
    /// waiting on one, and when something is due, and sleeps otherwise.
    fn run(self: Arc<Self>, generation: u64) {
        let Some(bell) = &self.bell else { return };
        let requests = self.folder.join("requests");
        let mut watch = None;
        let mut warned = false;
        while self.generation.load(Ordering::Acquire) == generation {
            // Watched again where the watch was lost, as when the folder
            // was removed and made again; looked at every 60 ms meanwhile.
            if watch.is_none() {
                watch = wake::Watch::new(&requests);
                if watch.is_none() && !std::mem::replace(&mut warned, true) {
                    self.host.log(LogLevel::WARN, "Windows does not say when a tool asks something: the folder is looked at every 60 ms");
                }
            }
            let sleep = self.look(generation);
            let sleep = if watch.is_some() { sleep } else { sleep.min(TICK) };
            wake::sleep(bell, &mut watch, Some(sleep));
        }
        // A wait the last request held after `stop` answered the waits
        // there were is answered too: its subscription is gone by now, or
        // `stop` has yet to answer it.
        self.answer_waits();
    }

    /// Starts answering: on a thread of its own, or where there can be
    /// none, on a timer of the host's, which the plugin keeps while it runs.
    pub fn start(self: &Arc<Self>) -> Result<Option<TaskHandle>, Status> {
        let generation = self.generation.fetch_add(1, Ordering::AcqRel) + 1;
        let running = Arc::clone(self);
        let started = self.bell.is_some()
            && std::thread::Builder::new()
                .name("discord-mcp-requests".into())
                .spawn(move || running.run(generation))
                .is_ok();
        if started {
            return Ok(None);
        }
        // No thread to sleep on the folder: a timer looks instead.
        let ticking = Arc::clone(self);
        let timer = self.host.tasks()?.every(TICK, TICK, move || {
            ticking.look(generation);
            TimerAction::Continue
        })?;
        Ok(Some(timer))
    }

    /// Stops answering: the thread finishes what it is doing and ends, the
    /// subscriptions end, and a tool still waiting is told why.
    pub fn stop(&self, why: &str) {
        self.generation.fetch_add(1, Ordering::AcqRel);
        self.ring();
        // Only a plugin that subscribed has events to stop. Asking for the
        // interface otherwise would have the host start reading every
        // dispatch for names, for nothing.
        let subscribed = !std::mem::take(&mut *lock(&self.subscriptions)).is_empty();
        if subscribed && let Some(listener) = self.listener.get() {
            let _ = listener(0);
        }
        for wait in lock(&self.waits).drain(..) {
            self.answer(&wait.request, &Err(why.to_owned()));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_path_is_shown_without_the_long_path_prefix() {
        assert_eq!(plain(Path::new(r"\\?\C:\Users\a b\server.exe")), r"C:\Users\a b\server.exe");
        assert_eq!(plain(Path::new(r"\\?\UNC\pc\share\server.exe")), r"\\pc\share\server.exe");
        assert_eq!(plain(Path::new(r"C:\data\server.exe")), r"C:\data\server.exe");
    }

    #[test]
    fn the_tool_server_is_beside_the_plugin() {
        assert_eq!(
            program(Path::new(r"\\?\C:\Users\a b\AppData\Roaming\ProtonnCord\data\protonncord.discord-mcp"), "protonncord.discord-mcp"),
            r"C:\Users\a b\AppData\Roaming\ProtonnCord\plugins\protonncord.discord-mcp\protonncord-discord-mcp.exe"
        );
        assert_eq!(
            program(Path::new(r"C:\Users\a b\AppData\Roaming\ProtonnCord\data\protonncord.agents\discord").parent().unwrap(), "protonncord.agents"),
            r"C:\Users\a b\AppData\Roaming\ProtonnCord\plugins\protonncord.agents\protonncord-discord-mcp.exe"
        );
    }

    #[test]
    fn an_id_is_digits_as_discord_writes_them() {
        assert_eq!(id(&json!("1234567890123456789")), Some(1_234_567_890_123_456_789));
        assert_eq!(id(&json!(42)), Some(42));
        // A number that large has lost its last digits on the way.
        assert_eq!(id(&json!(1_234_567_890_123_456_789u64)), None);
        for bad in [json!("0"), json!(0), json!("12a"), json!(null), json!(-4), json!([1])] {
            assert_eq!(id(&bad), None, "{bad}");
        }
        assert_eq!(ids(&json!(["5", 6])).unwrap(), [5, 6]);
        assert_eq!(ids(&Value::Null).unwrap(), [0u64; 0]);
        assert!(ids(&json!(["x"])).is_err() && ids(&json!("5")).is_err());
    }

    #[test]
    fn a_secret_is_long_and_new_each_time() {
        let (one, two) = (secret(), secret());
        assert_eq!(one.len(), 64);
        assert!(one.bytes().all(|byte| byte.is_ascii_hexdigit()));
        assert_ne!(one, two);
    }

    #[test]
    fn a_client_may_do_the_kinds_it_was_allowed_and_is_told_where_the_rest_are() {
        let allowed = Allowed::new([Need::Read, Need::Send], false, "@claude on the Agents page");
        assert!(allowed.allows(Need::Read) && allowed.allows(Need::Send));
        assert!(!allowed.allows(Need::Own) && !allowed.allows(Need::Other));
        assert_eq!(allowed.need(Need::Read), Ok(()));
        let refused = allowed.need(Need::Moderate).unwrap_err();
        assert!(refused.contains("Moderate and manage servers") && refused.contains("@claude on the Agents page"), "{refused}");
        assert!(Need::ALL.iter().all(|need| Allowed::new(Need::ALL, true, "").allows(*need)));
        assert!(Need::ALL.iter().all(|need| !Allowed::new([], true, "").allows(*need)));
    }

    #[test]
    fn calls_past_the_burst_wait_their_turn() {
        let start = Instant::now();
        let mut bucket = Bucket::new(2.0, 3.0);
        for _ in 0..3 {
            assert_eq!(bucket.take(start), Duration::ZERO);
        }
        assert_eq!(bucket.take(start), Duration::from_millis(500));
        assert_eq!(bucket.take(start), Duration::from_millis(1000));
        // Time fills it again, never past the burst.
        let later = start + Duration::from_secs(60);
        for _ in 0..3 {
            assert_eq!(bucket.take(later), Duration::ZERO);
        }
        assert_eq!(bucket.take(later), Duration::from_millis(500));
    }

    fn subscription(kinds: &[u32]) -> Subscription {
        Subscription {
            id: 1,
            client: String::new(),
            kinds: kinds.iter().fold(0, |all, kind| all | event_bit(*kind)),
            channels: Vec::new(),
            guilds: Vec::new(),
            users: Vec::new(),
            own: false,
            kept: VecDeque::new(),
            dropped: 0,
            asked: Instant::now(),
        }
    }

    #[test]
    fn a_subscription_takes_the_events_it_names() {
        let account = 9;
        let mut all = subscription(&[EVENT_MESSAGE_CREATE, EVENT_MESSAGE_DELETE]);
        assert!(all.wants(EVENT_MESSAGE_CREATE, 5, 0, 7, account));
        assert!(all.wants(EVENT_MESSAGE_DELETE, 5, 3, 0, account));
        assert!(!all.wants(EVENT_TYPING_START, 5, 0, 7, account));
        // What the account does itself is left out unless asked for.
        assert!(!all.wants(EVENT_MESSAGE_CREATE, 5, 0, account, account));
        all.own = true;
        assert!(all.wants(EVENT_MESSAGE_CREATE, 5, 0, account, account));

        let mut placed = subscription(&[EVENT_MESSAGE_CREATE]);
        placed.channels = vec![5];
        placed.guilds = vec![3];
        assert!(placed.wants(EVENT_MESSAGE_CREATE, 5, 0, 7, account));
        assert!(placed.wants(EVENT_MESSAGE_CREATE, 6, 3, 7, account));
        assert!(!placed.wants(EVENT_MESSAGE_CREATE, 6, 4, 7, account));
        assert!(!placed.wants(EVENT_MESSAGE_CREATE, 6, 0, 7, account));
        placed.users = vec![8];
        assert!(!placed.wants(EVENT_MESSAGE_CREATE, 5, 0, 7, account));
        assert!(placed.wants(EVENT_MESSAGE_CREATE, 5, 0, 8, account));
        assert_eq!(placed.describe()["events"], json!(["message_create"]));
        assert_eq!(placed.describe()["channels"], json!(["5"]));
    }

    #[test]
    fn every_event_has_one_name() {
        let mut names: Vec<&str> = KINDS.iter().map(|(name, _)| *name).collect();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), KINDS.len());
        let mut kinds: Vec<u32> = KINDS.iter().map(|(_, kind)| *kind).collect();
        kinds.sort_unstable();
        kinds.dedup();
        assert_eq!(kinds.len(), KINDS.len());
    }
}
