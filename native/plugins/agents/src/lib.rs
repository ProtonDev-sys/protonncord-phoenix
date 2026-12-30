#![cfg(windows)]
//! Agents: start a message with a keyword such as `@grok` and a request,
//! reply to someone's message with `@claude who is this`, and the message
//! goes as typed; then an AI reads the conversation and the people in it,
//! works on the request and answers in your voice as your next message, or
//! wherever the request said. Each keyword is a slash command too, `/claude`,
//! which asks without anything being sent: its answer is for you alone.
//!
//! Each keyword has its own backend and model: Claude Code, Codex, the Grok
//! CLI or Antigravity installed on this PC, signed in with the user's own
//! subscription, or the API of Anthropic, OpenAI, xAI, OpenRouter or Google
//! with their own key. A tool on this PC may be let act, with a shell and
//! the MCP servers the user switches on, for as long as half an hour. Each
//! tool on this PC has Discord tools too, DiscordMCP's, served by this
//! plugin with what its keyword may do in Discord. The page asks a keyword
//! about the open conversation without posting its message, to try it.

mod askers;
mod automations;
mod backends;
mod context;
mod models;
mod progress;
mod servers;

use askers::{Asker, Discord};
use automations::{Action, Automation};
use backends::{Answer, Backend, DiscordTools, Image, Kept, Prompt};
use protonncord_discord_mcp_service::{Allowed, Clients, Service};
use models::Listing;
use servers::Servers;
use context::{Delivery, How};
use protoncord_phoenix_api::{
    CONFLICT, Chat, Command, CommandOption, CommandReply, DENIED, Dialog, EVENT_MESSAGE_CREATE, Event, Host, INVALID_ARGUMENT,
    Invocation, LogLevel, NAMED_CHANNEL, NAMED_USER, NOT_FOUND, PcStr, Plugin, POST_NO_PINGS, Request, Run, Status, TIMEOUT, TaskHandle,
    TimerAction, UNSUPPORTED, event_bit, export_plugin,
    options::{Opt, Options, Row},
};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashMap, HashSet, VecDeque},
    ffi::c_void,
    sync::{
        Arc, Mutex, PoisonError, Weak,
        atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering},
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const TITLE: &str = "Agents";
const DESCRIPTION: &str = "Start a message with a keyword and a request: the answer follows as your next message. With the keyword's slash command, only you see it.";

const OPTIONS: &[Opt] = &[
    Opt::section("Answers", ""),
    Opt::slider("limit", "Longest message (letters)", (50.0, 2000.0, 10.0), "", "280"),
    Opt::slider("history", "Recent messages it reads", (5.0, 50.0, 1.0), "", "30"),
    Opt::switch("web", "Search the web", "", true),
    Opt::switch("ping", "Ping who you reply to", "", false),
    Opt::field("about", "About you", "And how it should answer you", ""),
];

/// This plugin's ID, which names its folders.
const ID: &str = "protonncord.agents";
const VERSION: &str = "0.5.3";
/// Where the page is, for a refusal to name the setting.
const PLACE: &str = "ProtonnCord > Plugins > Agents";
/// The folder in the plugin's own the Discord tools ask through.
const DISCORD_FOLDER: &str = "discord";
/// The one T3 Code switch there was for every keyword, in the options'
/// storage, which a keyword follows until it has its own.
const OLD_T3: &str = "t3";

/// Where the askers are kept, and the models each backend listed.
const ASKERS: &str = "askers";
/// Beside the askers: the newest of the plugin's own keywords they were
/// given, so that one the user removes is not given again.
const SEEN: &str = "seen";
const MODELS: &str = "models";
/// Where each tool's MCP servers are kept, and those switched on.
const SERVERS: &str = "servers";
/// When each backend's models and MCP servers were last listed, in Unix
/// milliseconds.
const LISTED: &str = "listed";
/// How long what was listed is taken as it is when the plugin starts, and
/// when its keyword is picked on the page: listing runs the tool, which
/// takes seconds.
const LISTED_FOR: Duration = Duration::from_secs(24 * 3600);
const LISTED_FOR_PICKED: Duration = Duration::from_secs(3600);
/// Where the automations are kept.
const AUTOMATIONS: &str = "automations";
/// Where the newest messages the plugin posted are kept, so that an agent
/// asked after a restart still reads them as agents' answers.
const ANSWERS: &str = "answers";
/// The most times an automation runs in a while: a reaction or a reply in a
/// minute, and its agent in an hour.
const RUNS_A_MINUTE: usize = 20;
const ASKS_AN_HOUR: usize = 10;
/// How many of the messages it posted the plugin remembers, so that no
/// automation runs for one.
const POSTED: usize = 64;
/// Where the options of before askers were kept.
const OLD_OPTIONS: &str = "options";
/// Where the API keys are kept, sealed for this plugin.
const KEYS: &str = "keys";
const KEY_PURPOSE: &str = "api-key";
/// The most of a picture sent along, and how many.
const MOST_IMAGE: usize = 5 << 20;
const MOST_IMAGES: usize = 3;
/// The most people described.
const MOST_PEOPLE: usize = 4;
/// How long an answer may take, and one that acts: long enough to research
/// something and send what it found.
const API_TIME: Duration = Duration::from_secs(110);
const TOOL_TIME: Duration = Duration::from_secs(180);
const ACT_TIME: Duration = Duration::from_secs(1800);
/// The most an older host lets a program run.
const OLD_HOST_TIME: Duration = Duration::from_secs(300);
/// The most requests worked on at once.
const MOST_RUNS: usize = 4;
/// The folders the Grok CLI is run in to have the Discord tools, one for
/// each request worked on at once and one for the page's own: it starts a
/// folder's own servers only in a folder it is told to trust, and it keeps
/// each folder it trusts in its list, so they are always the same few.
const GROK_FOLDERS: usize = MOST_RUNS + 1;
/// What a slash command's one option is called.
const TASK: &str = "task";
/// How long a private note waits for the one shown before it to be closed.
const NOTE_WAIT: Duration = Duration::from_secs(600);
/// How often a request's message in chat looks for the tool's new steps,
/// and how often at least it shows the time it has taken.
const TICK: Duration = Duration::from_secs(2);
const TIME_SHOWN: Duration = Duration::from_secs(8);

/// A message in chat that only the user sees: a request while it is worked
/// on, then what came of it.
struct Live {
    chat: Chat,
    channel: u64,
    message: u64,
    /// The request, quoted at the top.
    asked: String,
}

impl Live {
    fn set(&self, text: &str) {
        let _ = self.chat.update_local(self.channel, self.message, &format!("{}{text}", self.asked));
    }
}

/// What a request's message says while it is worked on.
fn working(act: bool, took: Duration) -> String {
    let doing = if act { "Working on it" } else { "Thinking" };
    format!("*{doing}… {}*", took_text(took))
}

/// A time taken, as `15 s` or `2 min 5 s`.
fn took_text(took: Duration) -> String {
    let seconds = took.as_secs();
    if seconds < 60 { format!("{seconds} s") } else { format!("{} min {} s", seconds / 60, seconds % 60) }
}

/// The file in the plugin's folder that gets what a private request's tool
/// prints as it prints it, for its message to show the steps: one a
/// conversation and keyword, as only one such request runs at a time.
fn output_file(job: &Job) -> Option<String> {
    use std::hash::{DefaultHasher, Hash, Hasher};
    if !job.private || job.asker.backend.program().is_none() {
        return None;
    }
    let mut keyword = DefaultHasher::new();
    job.asker.keyword.to_lowercase().hash(&mut keyword);
    Some(format!("output-{}-{:016x}.jsonl", job.channel, keyword.finish()))
}
/// How long a tool may take to list its models.
const LIST_TIME: Duration = Duration::from_secs(60);
/// What the question is reacted with while its answer is written.
const EYES: &str = "👀";
/// How often, and how far apart, the question is looked for once sent.
const QUESTION_TRIES: u32 = 12;
const QUESTION_WAIT: Duration = Duration::from_millis(400);
/// How much earlier than the send a question's ID may say it was made,
/// for a clock that is behind Discord's.
const CLOCK_SLACK_MS: u64 = 10_000;
/// When Discord's IDs count from, in Unix milliseconds.
const DISCORD_EPOCH_MS: u64 = 1_420_070_400_000;
/// The number the next question's files carry.
static NEXT_QUESTION: AtomicU32 = AtomicU32::new(1);

/// One request.
struct Job {
    account: u64,
    channel: u64,
    /// The message replied to; 0 for none.
    target: u64,
    /// What was typed, the keyword included.
    typed: String,
    question: String,
    /// Who answers it.
    asker: Asker,
    /// When it was sent, in Unix milliseconds; 0 for one not sent.
    sent_at: u64,
    /// Asked with a slash command: nobody else saw it.
    private: bool,
    /// The automation that asks, by name, for one run by an automation.
    automation: Option<String>,
}

/// What came of a request, once delivered.
struct Done {
    /// The message posted, if one was.
    posted: bool,
    /// What is for the user alone.
    private: Option<String>,
    /// The automations it set up or stopped, a line each.
    changes: Vec<String>,
}

/// What an agent wrote: what it delivers, and the automations it set up or
/// stopped, a line each.
struct Written {
    delivery: Delivery,
    changes: Vec<String>,
}

/// The 👀 on a question: the message it is on, and whether the answer is
/// done, after which it is not put on.
#[derive(Default)]
struct Eyes {
    on: Option<u64>,
    done: bool,
}

/// The page's own question, asked to try a keyword.
#[derive(Default)]
struct Trial {
    typed: String,
    /// What came of it: a heading and the answer, or why there is none.
    title: String,
    answer: String,
    busy: bool,
}

struct State {
    host: Host,
    me: Weak<State>,
    options: Options,
    askers: Mutex<Vec<Asker>>,
    /// The models each backend listed, and why one could not.
    models: Mutex<HashMap<Backend, Vec<String>>>,
    unlisted: Mutex<HashMap<Backend, String>>,
    /// Backends whose models are being found.
    listing: Mutex<HashSet<Backend>>,
    /// The levels of thinking each model of a tool takes, for the tools
    /// that list them.
    levels: Mutex<HashMap<Backend, models::Levels>>,
    /// The keyword whose settings the page shows.
    picked: AtomicUsize,
    /// What each asker's model and thinking dropdowns listed when the page
    /// was shown.
    shown: Mutex<Vec<Vec<String>>>,
    shown_levels: Mutex<Vec<Vec<&'static str>>>,
    /// Each tool's MCP servers, why they could not be listed, the tools
    /// listing them, and the names the page showed.
    servers: Mutex<HashMap<Backend, Servers>>,
    unserved: Mutex<HashMap<Backend, String>>,
    finding: Mutex<HashSet<Backend>>,
    /// The picked keyword's tool's servers as its dropdown listed them, and
    /// the one picked there.
    shown_servers: Mutex<Vec<String>>,
    picked_server: AtomicUsize,
    /// What answers the Discord tools of the runs, and what each run's
    /// secret may do; `None` where its folder could not be made.
    discord: Option<Arc<Service>>,
    discord_runs: Arc<Runs>,
    /// Which of the Grok CLI's folders a run has.
    grok_folders: Arc<Mutex<[bool; GROK_FOLDERS]>>,
    /// The T3 Code switch there was for every keyword.
    old_t3: bool,
    /// What the page says of the last answer.
    status: Mutex<String>,
    trial: Mutex<Trial>,
    /// The conversations and keywords requests are being worked on for.
    busy: Mutex<HashSet<(u64, String)>>,
    automations: Mutex<Vec<Automation>>,
    /// When each automation last ran, for its limit.
    runs: Mutex<HashMap<u32, VecDeque<Instant>>>,
    /// The newest messages the plugin posted, each with the keyword it was
    /// asked with.
    posted: Mutex<VecDeque<(u64, String)>>,
    /// The kinds of event subscribed to: new messages for automations, and
    /// those the runs' Discord tools wait for.
    watching: AtomicU64,
}

/// The runs that have the Discord tools: each one's secret, what it may do,
/// and how often it asked. A secret is made for one run and forgotten when
/// it ends.
#[derive(Default)]
struct Runs(Mutex<HashMap<String, (Allowed, u32)>>);

impl Clients for Runs {
    fn allowed(&self, secret: &str) -> Option<Allowed> {
        let mut runs = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let (allowed, asked) = runs.get_mut(secret)?;
        *asked += 1;
        Some(allowed.clone())
    }
}

/// A run's hold on the Discord tools, given up when it is dropped: its
/// secret is forgotten, and what it subscribed to ended.
struct Granted {
    host: Host,
    service: Arc<Service>,
    runs: Arc<Runs>,
    secret: String,
    keyword: String,
    /// What the run is given: the server, with that secret.
    tools: DiscordTools,
    /// The Grok CLI's folder it runs in, for one of its runs.
    _folder: Option<Taken>,
}

/// One of the Grok CLI's folders, taken for a run and given back when
/// dropped.
struct Taken {
    folders: Arc<Mutex<[bool; GROK_FOLDERS]>>,
    at: usize,
}

impl Drop for Taken {
    fn drop(&mut self) {
        self.folders.lock().unwrap_or_else(PoisonError::into_inner)[self.at] = false;
    }
}

impl Drop for Granted {
    fn drop(&mut self) {
        let asked = self.runs.0.lock().unwrap_or_else(PoisonError::into_inner).remove(&self.secret).map_or(0, |(_, asked)| asked);
        self.service.forget(&self.secret);
        // How much, never what: that is the user's.
        if asked > 0 {
            let times = if asked == 1 { "once".to_owned() } else { format!("{asked} times") };
            self.host.log(LogLevel::INFO, &format!("{}'s run used its Discord tools {times}", self.keyword));
        }
    }
}

/// The message a send replies to, from Phoenix's JSON.
fn replied_to(body: &Value) -> u64 {
    match &body["message_reference"]["message_id"] {
        Value::String(id) => id.parse().unwrap_or(0),
        Value::Number(id) => id.as_u64().unwrap_or(0),
        _ => 0,
    }
}

fn id_of(value: &Value) -> u64 {
    match value {
        Value::String(text) => text.parse().unwrap_or(0),
        Value::Number(number) => number.as_u64().unwrap_or(0),
        _ => 0,
    }
}

/// The newest message of `me`'s in `messages` (Discord's JSON array) that
/// says `typed` and was made no earlier than `since_ms`, give or take the
/// clock's slack.
fn sent_question(messages: &Value, me: u64, typed: &str, since_ms: u64) -> Option<u64> {
    messages
        .as_array()?
        .iter()
        .filter(|message| id_of(&message["author"]["id"]) == me)
        .filter(|message| message["content"].as_str().is_some_and(|text| text.trim() == typed.trim()))
        .map(|message| id_of(&message["id"]))
        .filter(|&id| id != 0 && (id >> 22) + DISCORD_EPOCH_MS + CLOCK_SLACK_MS >= since_ms)
        .max()
}

/// What `LISTED` calls a tool's MCP servers.
fn servers_key(backend: Backend) -> String {
    format!("{} servers", backend.name())
}

/// Whether `at` is less than `within` before `now`. One after it, from a
/// clock put back since, is not.
fn is_recent(at: Option<u64>, now: u64, within: Duration) -> bool {
    at.and_then(|at| now.checked_sub(at)).is_some_and(|ago| u128::from(ago) < within.as_millis())
}

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |since| since.as_millis() as u64)
}

/// `ms` Unix milliseconds as `2026-12-19 04:16 UTC`.
fn utc(ms: u64) -> String {
    let (days, minute) = ((ms / 86_400_000) as i64, (ms / 60_000) % 1440);
    // Days to a date, as in Howard Hinnant's `civil_from_days`.
    let shifted = days + 719_468;
    let era = shifted.div_euclid(146_097);
    let of_era = shifted - era * 146_097;
    let year_of_era = (of_era - of_era / 1460 + of_era / 36_524 - of_era / 146_096) / 365;
    let of_year = of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted_month = (5 * of_year + 2) / 153;
    let day = of_year - (153 * shifted_month + 2) / 5 + 1;
    let month = if shifted_month < 10 { shifted_month + 3 } else { shifted_month - 9 };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    format!("{year}-{month:02}-{day:02} {:02}:{:02} UTC", minute / 60, minute % 60)
}

/// A note for the user, cut at a word to [`context::PRIVATE_CHARS`], its
/// lines kept.
fn short_note(text: &str) -> String {
    let text = text.trim();
    let Some((at, _)) = text.char_indices().nth(context::PRIVATE_CHARS) else { return text.to_owned() };
    let cut = text[..at].rfind(char::is_whitespace).filter(|&space| space > at / 2).unwrap_or(at);
    format!("{}…", text[..cut].trim_end())
}

/// `text` cut to `most` characters, for a line on the page.
fn short(text: &str, most: usize) -> String {
    let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    match line.char_indices().nth(most) {
        Some((at, _)) => format!("{}…", &line[..at]),
        None => line,
    }
}

/// A number option, kept within its bounds.
fn bounded(text: &str, low: usize, high: usize, default: usize) -> usize {
    text.trim().parse().map_or(default, |value: usize| value.clamp(low, high))
}

/// The user IDs `<@id>` mentions in `text`.
fn mentioned(text: &str) -> Vec<u64> {
    text.split("<@")
        .skip(1)
        .filter_map(|rest| rest.trim_start_matches('!').split('>').next()?.parse().ok())
        .collect()
}

/// Where a tool's levels of thinking are kept, beside its models.
fn levels_key(backend: Backend) -> String {
    format!("{} levels", backend.name())
}

/// An asker's row's ID, `a2.model`, as the asker's place and the field.
fn asker_row(id: &str) -> Option<(usize, &str)> {
    let (at, field) = id.strip_prefix('a')?.split_once('.')?;
    Some((at.parse().ok()?, field))
}

/// A backend's place in the dropdown, as a key's row is named.
fn backend_row(id: &str, prefix: &str) -> Option<Backend> {
    let at: usize = id.strip_prefix(prefix)?.parse().ok()?;
    backends::NAMES.get(at).map(|name| Backend::named(name))
}

/// An automation's row, `auto.3` or `auto.3.remove`: its ID, and whether it
/// is its Remove button.
fn automation_row(id: &str) -> Option<(u32, bool)> {
    let rest = id.strip_prefix("auto.")?;
    match rest.strip_suffix(".remove") {
        Some(number) => Some((number.parse().ok()?, true)),
        None => Some((rest.parse().ok()?, false)),
    }
}

/// What a tool's run failing means for the user.
fn run_failed(backend: Backend, program: &str, status: Status) -> String {
    match status {
        DENIED => format!("Allow Programs ({program}) first"),
        NOT_FOUND => format!("{program} is not installed, or not on PATH"),
        TIMEOUT => format!("{} took too long", backend.name()),
        UNSUPPORTED => "This ProtonnCord cannot run programs yet: update it".to_owned(),
        status => format!("{program} could not be run ({status})"),
    }
}

impl State {
    fn askers(&self) -> Vec<Asker> {
        self.askers.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// The askers kept, those made from the options of before, or the
    /// first ones.
    fn load_askers(host: Host) -> Vec<Asker> {
        let Ok(storage) = host.storage() else { return askers::defaults() };
        let read = storage.begin_read(ASKERS).ok();
        let kept = read.as_ref().and_then(|read| read.get("list").ok().flatten());
        // Askers kept before a seen number was are those of the first keywords.
        let seen = read
            .as_ref()
            .and_then(|read| read.get(SEEN).ok().flatten())
            .and_then(|bytes| String::from_utf8(bytes).ok()?.trim().parse().ok())
            .unwrap_or(1);
        drop(read);
        if let Some(mut askers) = kept.as_deref().and_then(askers::read) {
            // The plugin's newer keywords are added once.
            if seen < askers::DEFAULTS_SEEN {
                askers::add_newer(&mut askers, seen);
                askers::think_more(&mut askers, seen);
                let _ = Self::keep_askers(host, &askers);
            }
            return askers;
        }
        let old = storage.begin_read(OLD_OPTIONS).ok();
        let text = |id: &str| {
            old.as_ref()
                .and_then(|read| read.get(id).ok().flatten())
                .and_then(|bytes| String::from_utf8(bytes).ok())
        };
        match (text("keywords"), text("backend")) {
            (None, None) => askers::defaults(),
            (keywords, backend) => {
                let mut askers = askers::from_old(
                    keywords.as_deref().unwrap_or("@grok, @claude"),
                    Backend::named(backend.as_deref().unwrap_or_default()),
                    &text("model").unwrap_or_default(),
                );
                askers::add_newer(&mut askers, 1);
                askers
            }
        }
    }

    /// Keeps the askers, and that they were given the newest keywords.
    fn keep_askers(host: Host, askers: &[Asker]) -> Result<(), Status> {
        let mut write = host.storage()?.begin_write(ASKERS)?;
        write.put("list", askers::write(askers).as_bytes())?;
        write.put(SEEN, askers::DEFAULTS_SEEN.to_string().as_bytes())?;
        write.commit()
    }

    fn load_models(host: Host) -> HashMap<Backend, Vec<String>> {
        let read = host.storage().and_then(|storage| storage.begin_read(MODELS)).ok();
        backends::NAMES
            .iter()
            .map(|name| Backend::named(name))
            .filter_map(|backend| {
                let kept = read.as_ref().and_then(|read| read.get(backend.name()).ok()?);
                let kept = kept.and_then(|kept| serde_json::from_slice::<Vec<String>>(&kept).ok());
                let kept = kept.map(|models| models.into_iter().filter(|model| models::plain(model)).collect());
                // Claude Code's are known before it has listed them.
                let kept = if backend == Backend::ClaudeCode { Some(models::with_newest(kept.unwrap_or_default())) } else { kept };
                Some((backend, kept?))
            })
            .collect()
    }

    fn load_levels(host: Host) -> HashMap<Backend, models::Levels> {
        let read = host.storage().and_then(|storage| storage.begin_read(MODELS)).ok();
        [Backend::ClaudeCode, Backend::Codex, Backend::AntigravityCli, Backend::OpenCode]
            .into_iter()
            .filter_map(|backend| {
                let kept = read.as_ref()?.get(levels_key(backend)).ok()??;
                let kept: BTreeMap<String, Vec<String>> = serde_json::from_slice(&kept).ok()?;
                let levels = kept
                    .into_iter()
                    .filter(|(model, _)| models::plain(model))
                    .map(|(model, taken)| (model, taken.iter().filter_map(|level| backends::level(level)).collect()))
                    .collect();
                Some((backend, levels))
            })
            .collect()
    }

    /// The levels of thinking `model` of `backend` takes, least first.
    fn levels_of(&self, backend: Backend, model: &str) -> Vec<&'static str> {
        let all = self.levels.lock().unwrap_or_else(PoisonError::into_inner);
        let listed = match backend {
            Backend::ClaudeCode | Backend::Codex | Backend::AntigravityCli => all.get(&backend).and_then(|levels| {
                if model.is_empty() { models::usual_levels(levels) } else { levels.get(model).cloned() }
            }),
            // Its usual model is not said by name, and a level only goes
            // with a name.
            Backend::OpenCode => all.get(&backend).and_then(|levels| levels.get(model).cloned()),
            // Codex knows the levels of OpenAI's models it has.
            Backend::OpenAi => {
                let named = if model.is_empty() { backend.default_model() } else { model };
                all.get(&Backend::Codex).and_then(|levels| levels.get(named).cloned())
            }
            _ => None,
        };
        backends::levels(backend, model, listed.as_deref())
    }

    fn load_servers(host: Host) -> HashMap<Backend, Servers> {
        let read = host.storage().and_then(|storage| storage.begin_read(SERVERS)).ok();
        [Backend::ClaudeCode, Backend::Codex, Backend::GrokCli, Backend::AntigravityCli]
            .into_iter()
            .filter_map(|backend| Some((backend, Servers::read(&read.as_ref()?.get(backend.name()).ok()??))))
            .collect()
    }

    fn servers(&self, backend: Backend) -> Servers {
        self.servers.lock().unwrap_or_else(PoisonError::into_inner).get(&backend).cloned().unwrap_or_default()
    }

    /// Changes a tool's servers and keeps them.
    fn change_servers(&self, backend: Backend, change: impl FnOnce(&mut Servers)) -> Result<(), Status> {
        let mut all = self.servers.lock().unwrap_or_else(PoisonError::into_inner);
        let servers = all.entry(backend).or_default();
        change(servers);
        let text = servers.write();
        drop(all);
        let mut write = self.host.storage()?.begin_write(SERVERS)?;
        write.put(backend.name(), text.as_bytes())?;
        write.commit()
    }

    /// The tools with MCP servers that some keyword lets act.
    fn acting_tools(&self) -> Vec<Backend> {
        let mut tools: Vec<Backend> = self
            .askers()
            .iter()
            .filter(|asker| asker.acts() && servers::listing(asker.backend).is_some())
            .map(|asker| asker.backend)
            .collect();
        tools.sort_by_key(|backend| *backend as usize);
        tools.dedup();
        tools
    }

    /// The names of a tool's MCP servers, as it lists them run with
    /// `environment`.
    fn listed(&self, backend: Backend, environment: &[(&str, &str)]) -> Result<Vec<String>, String> {
        let program = backend.program().unwrap_or_default();
        let arguments = servers::listing(backend).ok_or("It has no MCP servers")?;
        let desktop = self.host.desktop().map_err(|_| format!("Allow Programs ({program}) first"))?;
        let ran = desktop
            .run(&Run { timeout: LIST_TIME, max_output: 4 << 20, environment, ..Run::new(program, arguments) })
            .map_err(|status| run_failed(backend, program, status))?;
        if ran.exit_code != 0 {
            return Err(backends::failed(backend, ran.exit_code, &ran.errors));
        }
        Ok(servers::read_listed(backend, &ran.output))
    }

    /// Lists a tool's MCP servers and keeps the names.
    fn list_servers_now(&self, backend: Backend) -> Result<Vec<String>, String> {
        let found = self.listed(backend, &[])?;
        let _ = self.change_servers(backend, |servers| servers.found.clone_from(&found));
        self.unserved.lock().unwrap_or_else(PoisonError::into_inner).remove(&backend);
        Ok(found)
    }

    /// Lists a tool's MCP servers in the background, and shows them.
    fn list_servers(&self, backend: Backend) {
        let Some(state) = self.me.upgrade() else { return };
        if servers::listing(backend).is_none() || !self.finding.lock().unwrap_or_else(PoisonError::into_inner).insert(backend) {
            return;
        }
        let spawned = self.host.tasks().and_then(|tasks| {
            tasks.spawn(move || {
                match state.list_servers_now(backend) {
                    Ok(_) => state.set_listed(&servers_key(backend)),
                    Err(why) => {
                        state.unserved.lock().unwrap_or_else(PoisonError::into_inner).insert(backend, why);
                    }
                }
                state.finding.lock().unwrap_or_else(PoisonError::into_inner).remove(&backend);
                let _ = state.show();
            })
        });
        match spawned {
            Ok(task) => task.detach(),
            Err(_) => {
                self.finding.lock().unwrap_or_else(PoisonError::into_inner).remove(&backend);
            }
        }
    }

    /// The MCP servers `asker` lets its runs use: its own choice, or for
    /// one from before keywords had their own, its tool's.
    fn chosen(&self, asker: &Asker) -> Vec<String> {
        asker.servers.clone().unwrap_or_else(|| self.servers(asker.backend).chosen)
    }

    /// What keeps a run to the MCP servers its keyword chose: none for one
    /// that does not act. The servers are listed again first, so that one
    /// added since is not let in; a tool that is kept from all of them
    /// without their names needs no list. The Grok CLI is kept from all of
    /// them by losing the tools that reach a server, which the Discord
    /// tools need: given those, it is kept from each of the others by name.
    fn servers_kept(&self, asker: &Asker, discord: bool) -> Result<Kept, String> {
        let backend = asker.backend;
        if servers::listing(backend).is_none() {
            return Ok(Kept::default());
        }
        if backend == Backend::OpenCode {
            // None of their tools is allowed whatever is listed: a list that
            // failed only leaves them to start for nothing.
            let off = self.listed(backend, backends::OPENCODE_ALONE).unwrap_or_else(|why| {
                self.host.log(LogLevel::INFO, &format!("OpenCode's MCP servers could not be listed, so they start with it: {why}"));
                Vec::new()
            });
            return Ok(Kept { off, ..Kept::default() });
        }
        let act = asker.acts();
        let chosen = if act { self.chosen(asker) } else { Vec::new() };
        if backend == Backend::GrokCli && discord && chosen.is_empty() {
            // Claude Code's and Cursor's are left out by the variables; its
            // own are left to name.
            let listed = self
                .listed(backend, backends::GROK_NO_SERVERS)
                .map_err(|why| format!("Its MCP servers could not be listed: {why}"))?;
            let mut kept = servers::kept(backend, &listed, &[backends::DISCORD.to_owned()])
                .map_err(|why| format!("{why}, or set its In Discord to Nothing"))?;
            kept.environment = backends::GROK_NO_SERVERS.to_vec();
            return Ok(kept);
        }
        if !act {
            return Ok(Kept::default());
        }
        if chosen.is_empty() && servers::needs_no_list(backend) {
            return servers::kept(backend, &[], &[]);
        }
        let listed = self.list_servers_now(backend).map_err(|why| format!("Its MCP servers could not be listed: {why}"))?;
        servers::kept(backend, &listed, &chosen)
    }

    /// Changes the askers and keeps them, and their slash commands if
    /// their keywords changed.
    fn change(&self, change: impl FnOnce(&mut Vec<Asker>)) -> Result<(), Status> {
        let mut askers = self.askers.lock().unwrap_or_else(PoisonError::into_inner);
        let keywords = |askers: &[Asker]| askers.iter().map(|asker| asker.keyword.clone()).collect::<Vec<_>>();
        let before = keywords(&askers);
        change(&mut askers);
        let kept = askers.clone();
        drop(askers);
        if keywords(&kept) != before {
            self.set_commands();
        }
        Self::keep_askers(self.host, &kept)
    }

    /// Each keyword's slash command, which asks it privately. A name Discord
    /// or another plugin already has is left out, with the rest kept.
    fn set_commands(&self) {
        let Ok(commands) = self.host.commands() else { return };
        let askers = self.askers();
        let mut named: Vec<(String, String)> = Vec::new();
        for asker in &askers {
            let name = askers::command(&asker.keyword);
            if !name.is_empty() && !named.iter().any(|(taken, _)| *taken == name) {
                named.push((name, format!("Ask {} privately, with {}", asker.keyword, asker.backend.name())));
            }
        }
        let options = [CommandOption::text(TASK, "What to ask or have done. Only you see it", true)];
        let me = self.me.clone();
        let set = |named: &[(String, String)]| {
            let list: Vec<Command<'_>> =
                named.iter().map(|(name, description)| Command { name, description, options: &options }).collect();
            let me = me.clone();
            commands.set(&list, move |invocation| me.upgrade().map_or(CommandReply::Nothing, |state| state.command(invocation)))
        };
        if set(&named).is_ok() {
            return;
        }
        // One at a time, to find the names that are taken.
        let mut kept = Vec::new();
        for command in named {
            kept.push(command);
            if set(&kept).is_err() {
                let (name, _) = kept.pop().unwrap_or_default();
                self.host.log(LogLevel::WARN, &format!("/{name} is already a command, so it is left out"));
            }
        }
        if kept.is_empty() {
            let _ = commands.clear();
        }
    }

    /// A keyword's slash command: its request is worked on privately.
    fn command(self: &Arc<Self>, invocation: &Invocation) -> CommandReply {
        let askers = self.askers();
        let Some(asker) = askers.iter().find(|asker| askers::command(&asker.keyword) == invocation.name) else {
            return CommandReply::Nothing;
        };
        let task = invocation.text(TASK).unwrap_or_default().trim();
        if task.is_empty() {
            return CommandReply::Notice(format!("Say what {} should do after /{}.", asker.keyword, invocation.name));
        }
        let Ok(account) = self.host.messaging().and_then(|messaging| messaging.account()) else {
            return CommandReply::Notice("Your account could not be found.".into());
        };
        self.start(Job {
            account,
            channel: invocation.channel,
            target: 0,
            typed: format!("/{} {task}", invocation.name),
            question: task.to_owned(),
            asker: asker.clone(),
            sent_at: 0,
            private: true,
            automation: None,
        });
        CommandReply::Nothing
    }

    fn set_status(&self, status: String) {
        *self.status.lock().unwrap_or_else(PoisonError::into_inner) = status;
        let _ = self.show();
    }

    fn saved_key(&self, backend: Backend) -> Option<String> {
        let sealed = self.host.storage().ok()?.begin_read(KEYS).ok()?.get(backend.name()).ok()??;
        let key = self.host.secrets().ok()?.unprotect(KEY_PURPOSE, &sealed).ok()?;
        String::from_utf8(key.to_vec()).ok().filter(|key| !key.is_empty())
    }

    fn key(&self, backend: Backend) -> Option<String> {
        self.saved_key(backend).or_else(|| {
            std::env::var(backend.key_variable()?).ok().map(|key| key.trim().to_owned()).filter(|key| !key.is_empty())
        })
    }

    fn save_key(&self, backend: Backend, key: &str) -> Result<(), Status> {
        let mut write = self.host.storage()?.begin_write(KEYS)?;
        if key.is_empty() {
            write.delete(backend.name())?;
        } else {
            write.put(backend.name(), self.host.secrets()?.protect(KEY_PURPOSE, key.as_bytes())?)?;
        }
        write.commit()
    }

    /// What the page says under a backend's dropdown.
    fn about(&self, backend: Backend) -> String {
        let unlisted = self.unlisted.lock().unwrap_or_else(PoisonError::into_inner).get(&backend).cloned();
        match (backend.program(), unlisted) {
            (Some(_), Some(why)) => why,
            (Some(program), None) if backend == Backend::OpenCode => format!("Runs {program} on this PC with the providers you set up in it"),
            (Some(program), None) => format!("Runs {program} on this PC with your subscription. Run it once to sign in"),
            (None, Some(why)) => format!("Uses your key, below. {why}"),
            (None, None) => "Uses your key, below".to_owned(),
        }
    }

    /// The key an API backend uses, and a button to forget one saved.
    fn key_rows(&self, backend: Backend, rows: &mut Vec<Row>) {
        let variable = backend.key_variable().unwrap_or_default();
        let saved = self.saved_key(backend).is_some();
        let subtitle = if saved {
            "Sealed on this PC for this plugin. Type another to replace it".to_owned()
        } else if std::env::var(variable).is_ok_and(|key| !key.trim().is_empty()) {
            format!("Using {variable}. Type one to use instead")
        } else {
            format!("Not set: paste yours, or set {variable}")
        };
        rows.push(Row::Input {
            id: format!("key.{}", backend as usize),
            title: format!("{} key", backend.name().trim_end_matches(" API")),
            subtitle,
            value: String::new(),
            secret: true,
        });
        if saved {
            rows.push(Row::Button {
                id: format!("forget.{}", backend as usize),
                title: format!("Forget the {} key", backend.name().trim_end_matches(" API")),
                subtitle: String::new(),
                label: "Forget".into(),
            });
        }
    }

    /// What a keyword's runs may do in Discord with their Discord tools, and
    /// whether what they send may ping.
    fn discord_rows(&self, at: usize, asker: &Asker, rows: &mut Vec<Row>) {
        if self.discord.is_none() {
            rows.push(Row::Text { title: "In Discord".into(), subtitle: "No Discord tools: their folder could not be made".into() });
            return;
        }
        let level = asker.discord();
        rows.push(Row::Choice {
            id: format!("a{at}.discord"),
            title: "In Discord".into(),
            subtitle: level.about().into(),
            options: Discord::ALL.iter().map(|level| level.name().to_owned()).collect(),
            chosen: level as usize,
        });
        if level >= Discord::Write {
            rows.push(Row::Switch {
                id: format!("a{at}.pings"),
                title: "Ping people".into(),
                subtitle: String::new(),
                checked: asker.pings,
            });
        }
    }

    /// The MCP servers a keyword that acts may use: its tool's, picked from
    /// a dropdown, each switched on for it alone.
    fn server_rows(&self, at: usize, asker: &Asker, rows: &mut Vec<Row>) {
        let backend = asker.backend;
        if servers::listing(backend).is_none() {
            return;
        }
        let found: Vec<String> = self.servers(backend).found.into_iter().take(servers::MOST).collect();
        let chosen = self.chosen(asker);
        if found.is_empty() {
            let said = if self.finding.lock().unwrap_or_else(PoisonError::into_inner).contains(&backend) {
                "Finding them…".to_owned()
            } else {
                self.unserved.lock().unwrap_or_else(PoisonError::into_inner).get(&backend).cloned().unwrap_or_else(|| format!("{} lists none", backend.name()))
            };
            rows.push(Row::Text { title: "MCP servers".into(), subtitle: said });
        } else if found.len() == 1 {
            rows.push(Row::Switch {
                id: format!("a{at}.use"),
                title: format!("MCP server: {}", found[0]),
                subtitle: String::new(),
                checked: chosen.contains(&found[0]),
            });
        } else {
            let picked = self.picked_server.load(Ordering::Relaxed).min(found.len() - 1);
            let on: Vec<&str> = found.iter().filter(|name| chosen.contains(name)).map(String::as_str).collect();
            rows.push(Row::Choice {
                id: format!("a{at}.server"),
                title: "MCP server".into(),
                subtitle: if on.is_empty() {
                    format!("None of {} on", found.len())
                } else {
                    format!("{} of {} on: {}", on.len(), found.len(), on.join(", "))
                },
                options: found.iter().map(|name| if chosen.contains(name) { format!("{name} (on)") } else { name.clone() }).collect(),
                chosen: picked,
            });
            rows.push(Row::Switch {
                id: format!("a{at}.use"),
                title: format!("Use {}", found[picked]),
                subtitle: String::new(),
                checked: chosen.contains(&found[picked]),
            });
        }
        *self.shown_servers.lock().unwrap_or_else(PoisonError::into_inner) = found;
    }

    /// The page: the keywords, and each one's model, key, tools and servers
    /// under a dropdown; the options, the automations, then a question to
    /// try and the last answer.
    fn show(&self) -> Result<(), Status> {
        let askers = self.askers();
        let models = self.models.lock().unwrap_or_else(PoisonError::into_inner).clone();
        let mut lead = vec![Row::Section {
            title: "Keywords".into(),
            subtitle: String::new(),
        }];
        let name = |asker: &Asker| if asker.keyword.is_empty() { "New keyword".to_owned() } else { asker.keyword.clone() };
        // One keyword's settings at a time, picked from a dropdown.
        let picked = self.picked.load(Ordering::Relaxed).min(askers.len().saturating_sub(1));
        if askers.len() > 1 {
            lead.push(Row::Choice {
                id: "pick".into(),
                title: "Keyword".into(),
                subtitle: String::new(),
                options: askers.iter().map(name).collect(),
                chosen: picked,
            });
        }
        // Up here, away from the keyword's Remove.
        if askers.len() < askers::MOST {
            lead.push(Row::Button { id: "add".into(), title: "Add a keyword".into(), subtitle: String::new(), label: "Add".into() });
        }
        let mut shown = Vec::with_capacity(askers.len());
        let mut shown_levels = Vec::with_capacity(askers.len());
        for (at, asker) in askers.iter().enumerate() {
            let listed = models.get(&asker.backend).map(Vec::as_slice).unwrap_or_default();
            let choices = models::choices(asker.backend, listed, &asker.model);
            let levels = self.levels_of(asker.backend, &asker.model);
            if at != picked {
                shown.push(choices);
                shown_levels.push(levels);
                continue;
            }
            let name = name(asker);
            let command = askers::command(&asker.keyword);
            lead.push(Row::Input {
                id: format!("a{at}.keyword"),
                title: "Typed as".into(),
                subtitle: if command.is_empty() { "Start a message with it".into() } else { format!("Or /{command}, to ask privately") },
                value: asker.keyword.clone(),
                secret: false,
            });
            lead.push(Row::Choice {
                id: format!("a{at}.backend"),
                title: "Answer with".into(),
                subtitle: self.about(asker.backend),
                options: backends::NAMES.iter().map(|name| (*name).to_owned()).collect(),
                chosen: asker.backend as usize,
            });
            let chosen = choices.iter().skip(1).position(|model| *model == asker.model).map_or(0, |at| at + 1);
            // A dropdown needs two names: until the models are found, the
            // usual one is said, and why there are no others.
            if choices.len() < 2 {
                let why = if self.listing.lock().unwrap_or_else(PoisonError::into_inner).contains(&asker.backend) {
                    "finding its others"
                } else if asker.backend.program().is_none() && self.key(asker.backend).is_none() {
                    "until you add your key"
                } else {
                    "the only one it listed"
                };
                lead.push(Row::Text { title: "Model".into(), subtitle: format!("{}, {why}", choices[0]) });
            } else {
                lead.push(Row::Choice {
                    id: format!("a{at}.model"),
                    title: "Model".into(),
                    subtitle: String::new(),
                    options: choices.clone(),
                    chosen,
                });
            }
            shown.push(choices);
            // The levels this model takes, as its backend names them.
            if levels.len() > 1 {
                let effort = backends::fit(asker.effort, &levels);
                lead.push(Row::Choice {
                    id: format!("a{at}.effort"),
                    title: "Thinking".into(),
                    subtitle: String::new(),
                    options: levels.iter().map(|level| backends::level_name(level).to_owned()).collect(),
                    chosen: levels.iter().position(|level| *level == effort).unwrap_or(0),
                });
            }
            shown_levels.push(levels);
            if asker.backend.key_variable().is_some() {
                self.key_rows(asker.backend, &mut lead);
            }
            if asker.backend.may_act() {
                lead.push(Row::Switch {
                    id: format!("a{at}.act"),
                    title: "Let it act".into(),
                    subtitle: "Runs commands on this PC unattended. People in the chat can try to steer it".into(),
                    checked: asker.act,
                });
            }
            if asker.backend.program().is_some() {
                self.discord_rows(at, asker, &mut lead);
            }
            if asker.acts() {
                self.server_rows(at, asker, &mut lead);
                lead.push(Row::Switch {
                    id: format!("a{at}.t3"),
                    title: "Let it use T3 Code".into(),
                    subtitle: String::new(),
                    checked: asker.t3.unwrap_or(self.old_t3),
                });
            }
            if askers.len() > 1 {
                lead.push(Row::Button {
                    id: format!("a{at}.remove"),
                    title: format!("Remove {name}"),
                    subtitle: String::new(),
                    label: "Remove".into(),
                });
            }
        }
        *self.shown.lock().unwrap_or_else(PoisonError::into_inner) = shown;
        *self.shown_levels.lock().unwrap_or_else(PoisonError::into_inner) = shown_levels;

        let mut extra = Vec::new();
        let automations = self.automations();
        if !automations.is_empty() {
            extra.push(Row::Section {
                title: "Automations".into(),
                subtitle: "Ask an agent to make, change or stop one".into(),
            });
        }
        for automation in &automations {
            extra.push(Row::Switch {
                id: format!("auto.{}", automation.id),
                title: automation.name.clone(),
                subtitle: automations::about(automation, |id| self.name_of(id)),
                checked: automation.on,
            });
            let remove = Row::Button {
                id: format!("auto.{}.remove", automation.id),
                title: format!("Remove {}", automation.name),
                subtitle: String::new(),
                label: "Remove".into(),
            };
            extra.push(remove.under());
        }
        let trial = self.trial.lock().unwrap_or_else(PoisonError::into_inner);
        extra.extend([
            Row::Section {
                title: "Try it".into(),
                subtitle: "About the open conversation; the answer shows here".into(),
            },
            Row::Field {
                id: "try".into(),
                title: "Question".into(),
                subtitle: String::new(),
                value: trial.typed.clone(),
                hint: "@grok is this true".into(),
                search: false,
            },
            Row::Button {
                id: "ask".into(),
                title: if trial.busy { "Asking…".into() } else { "Ask it".into() },
                subtitle: String::new(),
                label: "Ask".into(),
            },
        ]);
        if !trial.title.is_empty() {
            extra.push(Row::Text { title: trial.title.clone(), subtitle: trial.answer.clone() });
        }
        drop(trial);
        let status = self.status.lock().unwrap_or_else(PoisonError::into_inner).clone();
        if !status.is_empty() {
            extra.push(Row::Text { title: "Last request".into(), subtitle: status });
        }
        self.options.set_rows(lead, extra)
    }

    fn event(&self, id: &str, value: u8) {
        let result = if let Some((at, field)) = asker_row(id) {
            self.asker_event(at, field, value)
        } else if let Some(backend) = backend_row(id, "key.") {
            let typed = self.options.settings().input_text(id, 0);
            typed.and_then(|typed| self.save_key(backend, typed.trim())).map(|()| self.list_models(backend))
        } else if let Some(backend) = backend_row(id, "forget.") {
            self.save_key(backend, "")
        } else if let Some((number, remove)) = automation_row(id) {
            self.change_automations(|all| {
                if remove {
                    all.retain(|automation| automation.id != number);
                } else if let Some(automation) = all.iter_mut().find(|automation| automation.id == number) {
                    automation.on = value != 0;
                }
            })
        } else {
            match id {
                "pick" => {
                    self.picked.store(usize::from(value), Ordering::Relaxed);
                    self.picked_server.store(0, Ordering::Relaxed);
                    if let Some(asker) = self.askers().get(usize::from(value)) {
                        self.list_again(&[asker.backend], LISTED_FOR_PICKED);
                    }
                    Ok(())
                }
                // The new keyword's settings show, to name it.
                "add" => self.change(|askers| {
                    if askers.len() < askers::MOST {
                        askers.push(Asker::new("", Backend::ClaudeCode));
                        self.picked.store(askers.len() - 1, Ordering::Relaxed);
                    }
                }),
                "try" => self.options.settings().input_text("try", 0).map(|typed| {
                    self.trial.lock().unwrap_or_else(PoisonError::into_inner).typed = typed;
                }),
                "ask" => {
                    self.try_it();
                    Ok(())
                }
                _ => self.options.handle(id, value).map(|_| ()),
            }
        };
        if result.is_err() {
            self.options.set_notice("That could not be saved.");
        }
        let _ = self.show();
    }

    fn asker_event(&self, at: usize, field: &str, value: u8) -> Result<(), Status> {
        if field == "server" {
            self.picked_server.store(usize::from(value), Ordering::Relaxed);
            return Ok(());
        }
        // The server the dropdown showed, and what the keyword had chosen.
        let server = match field {
            "use" => {
                let found = self.shown_servers.lock().unwrap_or_else(PoisonError::into_inner).clone();
                let picked = self.picked_server.load(Ordering::Relaxed).min(found.len().saturating_sub(1));
                let Some(name) = found.get(picked).cloned() else { return Ok(()) };
                let asker = self.askers().get(at).cloned();
                asker.map(|asker| (name, self.chosen(&asker)))
            }
            _ => None,
        };
        let mut listed = None;
        let picked = match field {
            "model" => self.shown.lock().unwrap_or_else(PoisonError::into_inner).get(at).and_then(|shown| models::picked(shown, value.into())),
            _ => None,
        };
        let level = match field {
            "effort" => self.shown_levels.lock().unwrap_or_else(PoisonError::into_inner).get(at).and_then(|shown| shown.get(usize::from(value)).copied()),
            _ => None,
        };
        let typed = match field {
            "keyword" => Some(self.options.settings().input_text(&format!("a{at}.keyword"), 0)?),
            _ => None,
        };
        self.change(|askers| {
            if at >= askers.len() {
                return;
            }
            match field {
                "keyword" => askers[at].keyword = askers::keyword(typed.as_deref().unwrap_or_default()),
                "backend" => {
                    let backend = backends::NAMES.get(usize::from(value)).map_or(askers[at].backend, |name| Backend::named(name));
                    if backend != askers[at].backend {
                        askers[at].backend = backend;
                        askers[at].model.clear();
                        // Another tool's servers have other names.
                        askers[at].servers = None;
                        listed = Some(backend);
                    }
                }
                "model" => {
                    if let Some(model) = picked {
                        askers[at].model = model;
                    }
                }
                "act" => askers[at].act = value != 0,
                "discord" => {
                    if let Some(level) = Discord::ALL.get(usize::from(value)) {
                        askers[at].discord = Some(*level);
                    }
                }
                "pings" => askers[at].pings = value != 0,
                "t3" => askers[at].t3 = Some(value != 0),
                "use" => {
                    if let Some((name, mut chosen)) = server.clone() {
                        servers::choose(&mut chosen, &name, value != 0);
                        askers[at].servers = Some(chosen);
                    }
                }
                "effort" => {
                    if let Some(level) = level {
                        askers[at].effort = level;
                    }
                }
                "remove" if askers.len() > 1 => {
                    askers.remove(at);
                }
                _ => {}
            }
        })?;
        if let Some(backend) = listed {
            self.list_models(backend);
        }
        // A tool let act lists its servers, for the page to show.
        if matches!(field, "act" | "backend") {
            for backend in self.acting_tools() {
                self.list_servers(backend);
            }
        }
        Ok(())
    }

    /// Whether `what` was listed less than `within` ago.
    fn is_listed(&self, what: &str, within: Duration) -> bool {
        let read = self.host.storage().and_then(|storage| storage.begin_read(LISTED));
        let at = read.and_then(|read| read.get(what)).ok().flatten().and_then(|at| Some(u64::from_le_bytes(at.try_into().ok()?)));
        is_recent(at, now_ms(), within)
    }

    fn set_listed(&self, what: &str) {
        let written = self.host.storage().and_then(|storage| storage.begin_write(LISTED)).and_then(|mut write| {
            write.put(what, now_ms().to_le_bytes())?;
            write.commit()
        });
        if written.is_err() {
            self.host.log(LogLevel::INFO, "when a list was made could not be saved: it is made again next time");
        }
    }

    /// Lists the models of `backends`, and the MCP servers of those that
    /// act, where the last list is older than `within`.
    fn list_again(&self, backends: &[Backend], within: Duration) {
        for &backend in backends {
            if !self.is_listed(backend.name(), within) {
                self.list_models(backend);
            }
        }
        for backend in self.acting_tools().into_iter().filter(|backend| backends.contains(backend)) {
            if !self.is_listed(&servers_key(backend), within) {
                self.list_servers(backend);
            }
        }
    }

    /// Finds a backend's models in the background, and shows them.
    fn list_models(&self, backend: Backend) {
        let Some(state) = self.me.upgrade() else { return };
        if !self.listing.lock().unwrap_or_else(PoisonError::into_inner).insert(backend) {
            return;
        }
        let spawned = self.host.tasks().and_then(|tasks| {
            tasks.spawn(move || {
                match state.find_models(backend) {
                    Ok((models, levels)) => {
                        let kept = state.host.storage().and_then(|storage| storage.begin_write(MODELS)).and_then(|mut write| {
                            write.put(backend.name(), serde_json::to_vec(&models).unwrap_or_default())?;
                            if !levels.is_empty() {
                                write.put(levels_key(backend), serde_json::to_vec(&levels).unwrap_or_default())?;
                            }
                            write.commit()
                        });
                        // One that has no key yet lists them once it has.
                        if kept.is_ok() && (backend.key_variable().is_none() || state.key(backend).is_some()) {
                            state.set_listed(backend.name());
                        }
                        if !levels.is_empty() {
                            state.levels.lock().unwrap_or_else(PoisonError::into_inner).insert(backend, levels);
                        }
                        state.models.lock().unwrap_or_else(PoisonError::into_inner).insert(backend, models);
                        state.unlisted.lock().unwrap_or_else(PoisonError::into_inner).remove(&backend);
                    }
                    Err(why) => {
                        state.unlisted.lock().unwrap_or_else(PoisonError::into_inner).insert(backend, why);
                    }
                }
                state.listing.lock().unwrap_or_else(PoisonError::into_inner).remove(&backend);
                let _ = state.show();
            })
        });
        match spawned {
            Ok(task) => task.detach(),
            Err(_) => {
                self.listing.lock().unwrap_or_else(PoisonError::into_inner).remove(&backend);
            }
        }
    }

    /// A backend's models, and the levels of thinking each takes where its
    /// tool lists them.
    fn find_models(&self, backend: Backend) -> Result<(Vec<String>, models::Levels), String> {
        let mut levels = BTreeMap::new();
        let models = match models::listing(backend, self.key(backend).as_deref()) {
            // Until there is a key, the models found before stay.
            Listing::NeedsKey => {
                let kept = self.models.lock().unwrap_or_else(PoisonError::into_inner).get(&backend).cloned().unwrap_or_default();
                return Ok((kept, levels));
            }
            Listing::Printed { arguments, input } => {
                let program = backend.program().unwrap_or_default();
                let desktop = self.host.desktop().map_err(|_| format!("Allow Programs ({program}) first"))?;
                let ran = desktop
                    .run(&Run { input, timeout: LIST_TIME, max_output: 4 << 20, ..Run::new(program, arguments) })
                    .map_err(|status| run_failed(backend, program, status))?;
                if ran.exit_code != 0 {
                    return Err(backends::failed(backend, ran.exit_code, &ran.errors));
                }
                levels = if backend == Backend::OpenCode {
                    // Without them its models are still listed, and think as
                    // they do.
                    let arguments = models::OPENCODE_SETTINGS;
                    let said = desktop.run(&Run { timeout: LIST_TIME, max_output: 4 << 20, ..Run::new(program, arguments) });
                    said.map(|said| models::read_levels(backend, &said.output)).unwrap_or_default()
                } else {
                    models::read_levels(backend, &ran.output)
                };
                models::read_printed(backend, &ran.output)
            }
            Listing::Asked { url, headers } => {
                let net = self.host.net().map_err(|_| "Allow Internet to list its models".to_owned())?;
                let headers: Vec<(&str, &str)> = headers.iter().map(|(name, value)| (*name, value.as_str())).collect();
                let (status, body) = net
                    .request(&Request { headers: &headers, timeout: Duration::from_secs(30), max_response: 16 << 20, ..Request::get(url) })
                    .map_err(|status| match status {
                        DENIED => "Allow Internet to list its models".to_owned(),
                        status => format!("Its models could not be listed ({status})"),
                    })?;
                if !(200..300).contains(&status) {
                    return Err(format!("Its models could not be listed: it answered {status}"));
                }
                models::read_asked(backend, &body)
            }
        };
        if models.is_empty() { Err(format!("{} listed no models", backend.name())) } else { Ok((models, levels)) }
    }

    /// Asks the page's question about the open conversation and shows the
    /// answer on the page, sending nothing.
    fn try_it(&self) {
        let Some(state) = self.me.upgrade() else { return };
        let typed = self.options.settings().input_text("try", 0).unwrap_or_else(|_| {
            self.trial.lock().unwrap_or_else(PoisonError::into_inner).typed.clone()
        });
        {
            let mut trial = self.trial.lock().unwrap_or_else(PoisonError::into_inner);
            trial.typed = typed.clone();
            if trial.busy {
                return;
            }
            if typed.trim().is_empty() {
                trial.title = "Type a question first".into();
                trial.answer.clear();
                return;
            }
            trial.busy = true;
            trial.title = "Asking…".into();
            trial.answer.clear();
        }
        let spawned = self.host.tasks().and_then(|tasks| {
            tasks.spawn(move || {
                let started = Instant::now();
                let (title, answer) = match state.trial_job(&typed).and_then(|job| Ok((state.write(&job)?, job.asker))) {
                    Ok((Written { delivery: written, changes }, asker)) => {
                        let model = if asker.model.is_empty() { String::new() } else { format!(", {}", asker.model) };
                        let title = format!(
                            "{} answered in {:.1} s ({}{model})",
                            asker.keyword,
                            started.elapsed().as_secs_f32(),
                            asker.backend.name()
                        );
                        let answer = match (written.message, written.private) {
                            (Some(message), Some(private)) => format!("{message}\n\nFor you alone: {private}"),
                            (Some(message), None) => message,
                            (None, Some(private)) => format!("For you alone: {private}"),
                            (None, None) => "It did what it was asked, and had nothing to post".to_owned(),
                        };
                        let answer = changes.iter().fold(answer, |answer, change| format!("{answer}\n\nIt {change}"));
                        (title, answer)
                    }
                    Err(why) => ("No answer".to_owned(), why),
                };
                {
                    let mut trial = state.trial.lock().unwrap_or_else(PoisonError::into_inner);
                    trial.busy = false;
                    trial.title = title;
                    trial.answer = answer;
                }
                let _ = state.show();
            })
        });
        match spawned {
            Ok(task) => task.detach(),
            Err(_) => {
                let mut trial = self.trial.lock().unwrap_or_else(PoisonError::into_inner);
                trial.busy = false;
                trial.title = "No answer".into();
                trial.answer = "It could not be started".into();
            }
        }
    }

    /// The page's question as a job in the open conversation: the asker its
    /// keyword names, or the first.
    fn trial_job(&self, typed: &str) -> Result<Job, String> {
        let askers = self.askers();
        let (asker, question) = match askers::asked(typed, &askers) {
            Some((at, question)) => (askers[at].clone(), question),
            None => (askers.first().cloned().ok_or("Add a keyword first")?, typed.trim().to_owned()),
        };
        let navigation = self.host.navigation().map_err(|_| "Allow Read messages first".to_owned())?;
        let channel = match navigation.current() {
            Ok(Some(channel)) if channel != 0 => channel,
            Ok(_) => return Err("Open a conversation in Discord first".into()),
            Err(DENIED) => return Err("Allow Read messages first".into()),
            Err(status) => return Err(format!("The open conversation could not be found ({status})")),
        };
        let account = self.host.messaging().and_then(|messaging| messaging.account()).map_err(|_| "Your account could not be found".to_owned())?;
        Ok(Job { account, channel, target: 0, typed: typed.to_owned(), question, asker, sent_at: 0, private: false, automation: None })
    }

    /// A message is on its way out: if it asks, an answer is written once
    /// it has left. Never holds the send up.
    fn on_send(self: &Arc<Self>, account: u64, channel: u64, message: u64, body: &str) {
        if message != 0 {
            return;
        }
        let Ok(body) = serde_json::from_str::<Value>(body) else { return };
        let Some(typed) = body["content"].as_str() else { return };
        let askers = self.askers();
        let Some((at, question)) = askers::asked(typed, &askers) else { return };
        self.start(Job {
            account,
            channel,
            target: replied_to(&body),
            typed: typed.to_owned(),
            question,
            asker: askers[at].clone(),
            sent_at: now_ms(),
            private: false,
            automation: None,
        });
    }

    /// Works on a request in the background and delivers what comes of it.
    /// A keyword asked again in the same conversation before it is done is
    /// not asked twice, and only so many are worked on at once.
    fn start(self: &Arc<Self>, job: Job) {
        let key = (job.channel, job.asker.keyword.to_lowercase());
        {
            let mut busy = self.busy.lock().unwrap_or_else(PoisonError::into_inner);
            let refused = if busy.contains(&key) {
                Some(format!("{} is still working on your last request here", job.asker.keyword))
            } else if busy.len() >= MOST_RUNS {
                Some(format!("{MOST_RUNS} requests are being worked on already: try again once one is done"))
            } else {
                None
            };
            if let Some(why) = refused {
                drop(busy);
                if job.automation.is_some() {
                    self.host.log(LogLevel::INFO, &format!("an automation did not run: {why}"));
                } else {
                    self.tell(&why);
                }
                return;
            }
            busy.insert(key.clone());
        }
        let (state, held) = (Arc::clone(self), key.clone());
        let spawned = self.host.tasks().and_then(|tasks| {
            tasks.spawn(move || {
                let started = Instant::now();
                // A request made in the open is marked while it is worked on;
                // a private one shows in chat to the user alone, live.
                let eyes = (!job.private && job.automation.is_none()).then(|| state.put_eyes(&job));
                let live = job.private.then(|| state.show_live(&job, &working(job.asker.acts(), Duration::ZERO))).flatten();
                // The tool's steps show as it takes them, read from what it
                // prints; the time taken shows at least every few seconds.
                let output = output_file(&job).and_then(|name| Some(state.host.data_dir().ok()?.join(name)));
                let ticker = live.as_ref().and_then(|live| {
                    let (chat, channel, message, asked, act) =
                        (live.chat, live.channel, live.message, live.asked.clone(), job.asker.acts());
                    let mut progress = output.clone().map(|path| progress::Progress::new(job.asker.backend, path));
                    let mut shown_at = Instant::now();
                    let tasks = state.host.tasks().ok()?;
                    tasks
                        .every(TICK, TICK, move || {
                            let stepped = progress.as_mut().is_some_and(progress::Progress::read);
                            if !stepped && shown_at.elapsed() < TIME_SHOWN {
                                return TimerAction::Continue;
                            }
                            shown_at = Instant::now();
                            let taken = progress.as_ref().map(|progress| progress.steps()).unwrap_or_default();
                            let text = format!("{asked}{}{}", progress::shown(taken), working(act, started.elapsed()));
                            match chat.update_local(channel, message, &text) {
                                Ok(()) => TimerAction::Continue,
                                Err(_) => TimerAction::Stop,
                            }
                        })
                        .ok()
                });
                let done = state.answer(&job);
                drop(ticker);
                // How many steps it took, all read, said with the answer.
                let steps = output.as_ref().map_or(0, |path| {
                    let mut all = progress::Progress::new(job.asker.backend, path.clone());
                    all.read();
                    let _ = std::fs::remove_file(path);
                    all.steps().iter().filter(|step| !step.starts_with('*')).count()
                });
                if let Some(eyes) = &eyes {
                    state.take_eyes(job.channel, eyes);
                }
                state.busy.lock().unwrap_or_else(PoisonError::into_inner).remove(&held);
                let took = format!("{} in {:.0} s with {}", job.asker.keyword, started.elapsed().as_secs_f32(), job.asker.backend.name());
                let stepped = match steps {
                    0 => String::new(),
                    1 => " · 1 step".to_owned(),
                    steps => format!(" · {steps} steps"),
                };
                let footer = format!("\n-# {} · {}{stepped}", took_text(started.elapsed()), job.asker.backend.name());
                match done {
                    Ok(Done { posted, private, changes }) => {
                        let what = match (posted, &private) {
                            (true, Some(_)) => "posted an answer and wrote you a note",
                            (true, None) => "posted an answer",
                            (false, Some(_)) => "wrote you a note",
                            (false, None) => "did it, with nothing to post",
                        };
                        let note = private.as_deref().map(|note| format!(": {}", short(note, 200))).unwrap_or_default();
                        state.set_status(format!("{took}: {what}{note}"));
                        // What it set up or stopped is said with its note.
                        let mut text = private.clone().unwrap_or_default();
                        for change in &changes {
                            text.push_str(&format!("\n\nIt {change}."));
                        }
                        if posted {
                            text.push_str(if text.is_empty() { "*Posted its answer.*" } else { "\n\n*Posted its answer.*" });
                        }
                        if text.trim().is_empty() {
                            text = "*Done, with nothing to post.*".to_owned();
                        }
                        let text = text.trim_start().to_owned();
                        match &live {
                            Some(live) => live.set(&format!("{text}{footer}")),
                            None if private.is_some() || !changes.is_empty() => state.show_note(&job, &text),
                            None => {}
                        }
                    }
                    Err(why) => {
                        state.set_status(format!("{took}: {why}"));
                        match &live {
                            Some(live) => live.set(&format!("**No answer:** {why}{footer}")),
                            None => state.tell(&format!("No answer: {why}")),
                        }
                    }
                }
            })
        });
        match spawned {
            Ok(task) => task.detach(),
            Err(_) => {
                self.busy.lock().unwrap_or_else(PoisonError::into_inner).remove(&key);
            }
        }
    }

    /// A short word to the user, as a notification.
    fn tell(&self, text: &str) {
        if let Ok(events) = self.host.events() {
            let _ = events.notify(TITLE, text, "", 0);
        }
    }

    /// Shows `text` in the job's conversation to the user alone, under the
    /// request; `None` where Phoenix cannot.
    fn show_live(&self, job: &Job, text: &str) -> Option<Live> {
        let chat = self.host.chat().ok()?;
        let name = job.asker.keyword.trim_start_matches(['@', '/']);
        let how = if job.private { "/" } else { "@" };
        let asked = format!("> {how}{name} {}\n", short(&job.question.replace('\n', " "), 300));
        match chat.show_local(job.channel, name, &format!("{asked}{text}")) {
            Ok(message) => Some(Live { chat, channel: job.channel, message, asked }),
            Err(status) => {
                self.host.log(LogLevel::INFO, &format!("a message in chat could not be shown ({status}); a window shows it"));
                None
            }
        }
    }

    /// Shows the user a note on a request: in chat, to them alone. Where
    /// Phoenix cannot, it is a window of its own (one already open is waited
    /// on), or a notification without windows.
    fn show_note(&self, job: &Job, note: &str) {
        if self.show_live(job, note).is_some() {
            return;
        }
        let title = format!("{}: {}", job.asker.keyword, short(&job.question, 60));
        let waited = Instant::now();
        loop {
            let shown = self.host.desktop().and_then(|desktop| {
                desktop.show(&Dialog { title: &title, body: note, markdown: true, buttons: &[], image: None, active: None })
            });
            match shown {
                Ok(_) => return,
                Err(CONFLICT) if waited.elapsed() < NOTE_WAIT => std::thread::sleep(Duration::from_secs(1)),
                Err(_) => {
                    self.tell(&format!("{}: {}", job.asker.keyword, short(note, 300)));
                    return;
                }
            }
        }
    }

    /// Puts 👀 on the question while its answer is written: in the
    /// background, so the answer is not held up while the question is on
    /// its way to Discord.
    fn put_eyes(&self, job: &Job) -> Arc<Mutex<Eyes>> {
        let eyes = Arc::new(Mutex::new(Eyes::default()));
        let Some(state) = self.me.upgrade() else { return eyes };
        let (watched, channel, account, typed, sent_at) = (Arc::clone(&eyes), job.channel, job.account, job.typed.clone(), job.sent_at);
        let spawned = self.host.tasks().and_then(|tasks| {
            tasks.spawn(move || {
                let done = || watched.lock().unwrap_or_else(PoisonError::into_inner).done;
                let Some(message) = state.find_question(channel, account, &typed, sent_at, done) else { return };
                // Held while it is put on, so the answer's end takes it off.
                let mut eyes = watched.lock().unwrap_or_else(PoisonError::into_inner);
                if !eyes.done && state.react(channel, message, true) {
                    eyes.on = Some(message);
                }
            })
        });
        if let Ok(task) = spawned {
            task.detach();
        }
        eyes
    }

    /// Takes the 👀 off once the answer is done, or keeps it from going on.
    fn take_eyes(&self, channel: u64, eyes: &Mutex<Eyes>) {
        let on = {
            let mut eyes = eyes.lock().unwrap_or_else(PoisonError::into_inner);
            eyes.done = true;
            eyes.on.take()
        };
        if let Some(message) = on {
            self.react(channel, message, false);
        }
    }

    /// The question's own message, once Discord has it: it is looked for a
    /// few times while it is on its way, until `done`.
    fn find_question(&self, channel: u64, account: u64, typed: &str, sent_at: u64, done: impl Fn() -> bool) -> Option<u64> {
        let chat = self.host.chat().ok()?;
        let query = json!({"limit": 10}).to_string();
        for attempt in 0..QUESTION_TRIES {
            if attempt > 0 {
                std::thread::sleep(QUESTION_WAIT);
            }
            if done() {
                return None;
            }
            let Ok(text) = chat.history(channel, &query) else { continue };
            let found = serde_json::from_str::<Value>(&text).ok().and_then(|messages| sent_question(&messages, account, typed, sent_at));
            if found.is_some() {
                return found;
            }
        }
        self.host.log(LogLevel::WARN, "the question was not found, so it was not reacted to");
        None
    }

    /// Adds or takes off the account's 👀 on a message; whether Phoenix took it.
    fn react(&self, channel: u64, message: u64, add: bool) -> bool {
        self.react_with(channel, message, EYES, add)
    }

    fn react_with(&self, channel: u64, message: u64, emoji: &str, add: bool) -> bool {
        let reacted = self.host.expressions().and_then(|expressions| {
            if add { expressions.react(channel, message, emoji) } else { expressions.unreact(channel, message, emoji) }
        });
        if let Err(status) = reacted {
            let what = if add { "added" } else { "taken off" };
            self.host.log(LogLevel::WARN, &format!("the {emoji} could not be {what} ({status})"));
        }
        reacted.is_ok()
    }

    fn load_automations(host: Host) -> Vec<Automation> {
        let read = host.storage().and_then(|storage| storage.begin_read(AUTOMATIONS)).ok();
        read.and_then(|read| read.get("list").ok().flatten()).map_or_else(Vec::new, |kept| automations::read(&kept))
    }

    fn automations(&self) -> Vec<Automation> {
        self.automations.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// Changes the automations, keeps them and watches for the messages
    /// they are for.
    fn change_automations(&self, change: impl FnOnce(&mut Vec<Automation>)) -> Result<(), Status> {
        let mut all = self.automations.lock().unwrap_or_else(PoisonError::into_inner);
        change(&mut all);
        let text = automations::write(&all);
        drop(all);
        // A failure is in the log; the list is kept all the same.
        let _ = self.watch();
        let mut write = self.host.storage()?.begin_write(AUTOMATIONS)?;
        write.put("list", text.as_bytes())?;
        write.commit()
    }

    /// Watches new messages while an automation is on, and the events the
    /// runs' Discord tools wait for while they wait; nothing otherwise.
    fn watch(&self) -> Result<(), String> {
        let automated = self.automations.lock().unwrap_or_else(PoisonError::into_inner).iter().any(|automation| automation.on);
        let wanted =
            if automated { event_bit(EVENT_MESSAGE_CREATE) } else { 0 } | self.discord.as_ref().map_or(0, |service| service.kinds());
        if self.watching.load(Ordering::Acquire) == wanted {
            return Ok(());
        }
        let events = self.host.events().map_err(|status| format!("Events cannot be had ({status})."))?;
        let me = self.me.clone();
        let done = if wanted != 0 {
            events.subscribe(wanted, move |event| {
                if let Some(state) = me.upgrade() {
                    if let Some(service) = &state.discord {
                        service.event(event);
                    }
                    state.on_message(event);
                }
            })
        } else {
            events.unsubscribe()
        };
        match done {
            Ok(()) => {
                self.watching.store(wanted, Ordering::Release);
                Ok(())
            }
            Err(status) => {
                self.host.log(LogLevel::WARN, &format!("new messages and events could not be watched ({status})"));
                Err(format!("Events could not be subscribed to ({status})."))
            }
        }
    }

    /// A person's or a conversation's name, for the page and the agents.
    fn name_of(&self, id: u64) -> String {
        let events = self.host.events().ok();
        [NAMED_USER, NAMED_CHANNEL]
            .into_iter()
            .find_map(|kind| {
                let found = events?.lookup(kind, id).ok()?;
                let name = serde_json::from_str::<Value>(&found).ok()?["name"].as_str()?.to_owned();
                (!name.is_empty()).then_some(name)
            })
            .map_or_else(|| id.to_string(), |name| format!("{name} ({id})"))
    }

    /// A new message: the automations it is for run, each within its limit.
    fn on_message(self: &Arc<Self>, event: &Event<'_>) {
        if event.kind != EVENT_MESSAGE_CREATE || event.message == 0 {
            return;
        }
        if self.posted.lock().unwrap_or_else(PoisonError::into_inner).iter().any(|(id, _)| *id == event.message) {
            return;
        }
        let now = now_ms();
        let message = automations::Message { channel: event.channel, author: event.user, text: event.text };
        let mut due = Vec::new();
        let mut changed = false;
        {
            let mut all = self.automations.lock().unwrap_or_else(PoisonError::into_inner);
            let mut runs = self.runs.lock().unwrap_or_else(PoisonError::into_inner);
            for automation in all.iter_mut().filter(|automation| automation.matches(&message, event.account, now)) {
                let (most, within) = match automation.action {
                    Action::Ask(_) => (ASKS_AN_HOUR, Duration::from_secs(3600)),
                    _ => (RUNS_A_MINUTE, Duration::from_secs(60)),
                };
                let ran = runs.entry(automation.id).or_default();
                while ran.front().is_some_and(|at| at.elapsed() > within) {
                    ran.pop_front();
                }
                if ran.len() >= most {
                    continue;
                }
                ran.push_back(Instant::now());
                if let Some(left) = &mut automation.left {
                    *left = left.saturating_sub(1);
                    changed = true;
                }
                due.push(automation.clone());
            }
            // Those that have ended go.
            let before = all.len();
            all.retain(|automation| automation.left != Some(0) && (automation.until == 0 || now < automation.until));
            changed |= all.len() != before;
        }
        if changed {
            let _ = self.change_automations(|_| {});
            let _ = self.show();
        }
        for automation in due {
            match &automation.action {
                Action::React(emoji) => {
                    self.react_with(event.channel, event.message, emoji, true);
                }
                Action::Reply(text) => {
                    let text = askers::not_asking(&context::fitted(text, "", 2000), &self.askers());
                    if let Ok(actions) = self.host.actions()
                        && let Ok(id) = actions.post(event.channel, &text, event.message, POST_NO_PINGS)
                    {
                        self.remember_posted(id, &automation.keyword);
                    }
                }
                Action::Ask(ask) => {
                    let askers = self.askers();
                    let asker = askers.iter().find(|asker| asker.keyword.eq_ignore_ascii_case(&automation.keyword)).or(askers.first());
                    let Some(asker) = asker else { continue };
                    self.start(Job {
                        account: event.account,
                        channel: event.channel,
                        target: event.message,
                        typed: String::new(),
                        question: ask.clone(),
                        asker: asker.clone(),
                        sent_at: 0,
                        private: false,
                        automation: Some(automation.name.clone()),
                    });
                }
            }
            self.host.log(LogLevel::INFO, &format!("automation {} ran", automation.id));
        }
    }

    fn load_posted(host: Host) -> VecDeque<(u64, String)> {
        let read = host.storage().and_then(|storage| storage.begin_read(ANSWERS)).ok();
        read.and_then(|read| read.get("list").ok().flatten())
            .and_then(|kept| serde_json::from_slice(&kept).ok())
            .unwrap_or_default()
    }

    fn remember_posted(&self, id: u64, keyword: &str) {
        let mut posted = self.posted.lock().unwrap_or_else(PoisonError::into_inner);
        posted.push_back((id, keyword.to_owned()));
        if posted.len() > POSTED {
            posted.pop_front();
        }
        // Written with the list held, so that of two answers at once the
        // later list is the one kept.
        let kept = || -> Result<(), Status> {
            let mut write = self.host.storage()?.begin_write(ANSWERS)?;
            write.put("list", json!(*posted).to_string().as_bytes())?;
            write.commit()
        };
        if let Err(status) = kept() {
            self.host.log(LogLevel::WARN, &format!("the answers posted are not kept ({status})"));
        }
    }

    /// Sets up and stops the automations an agent wrote of; what was done,
    /// a line each.
    fn apply_automations(&self, said: &str, keyword: &str) -> Vec<String> {
        let next = self.automations().iter().map(|automation| automation.id).max().unwrap_or(0) + 1;
        let asked = automations::asked(said, keyword, next, now_ms());
        if asked.made.is_empty() && asked.stopped.is_empty() {
            return Vec::new();
        }
        let mut changes = Vec::new();
        let kept = self.change_automations(|all| {
            for id in &asked.stopped {
                if let Some(at) = all.iter().position(|automation| automation.id == *id) {
                    changes.push(format!("stopped the automation {}", all.remove(at).name));
                }
            }
            for made in asked.made {
                match made {
                    Ok(automation) if all.len() < automations::MOST => {
                        changes.push(format!("set up the automation {}", automation.name));
                        all.push(automation);
                    }
                    Ok(automation) => {
                        changes.push(format!("could not set up {}: there are {} already", automation.name, automations::MOST));
                    }
                    Err(why) => changes.push(format!("could not set up an automation: {why}")),
                }
            }
        });
        if kept.is_err() {
            changes.push("the automations could not be saved".into());
        }
        changes
    }

    /// Works on a job and writes its answer, without delivering it: the
    /// message, made fit to post, and the note for the user alone.
    fn write(&self, job: &Job) -> Result<Written, String> {
        let backend = job.asker.backend;
        // The Discord tools are served to a tool on this PC, which starts
        // their server; an API has no way to.
        let granted = if backend.program().is_some() { self.grant(&job.asker) } else { None };
        let how = How {
            limit: bounded(&self.options.text("limit"), 50, 2000, 280),
            act: job.asker.acts(),
            private: job.private,
            automated: job.automation.is_some(),
            discord: granted.as_ref().map_or(Discord::Nothing, |(_, level)| *level),
        };
        let (mut prompt, my_name) = self.prompt(job, backend, how)?;
        prompt.discord = granted.as_ref().map(|(granted, _)| granted.tools.clone());
        let said = match backend.program() {
            Some(program) => self.run_tool(backend, program, &prompt, output_file(job).as_deref())?,
            None => self.ask_api(backend, &prompt)?,
        };
        let written = context::delivery(&said, how);
        let askers = self.askers();
        let message = written
            .message
            .map(|message| askers::not_asking(&context::fitted(&message, &my_name, how.limit), &askers))
            .filter(|message| !message.is_empty());
        let private = written.private.map(|note| short_note(&note));
        // An automation sets up no others.
        let changes = if how.automated { Vec::new() } else { self.apply_automations(&said, &job.asker.keyword) };
        // One that acted may have done all it was asked with its tools.
        if message.is_none() && private.is_none() && changes.is_empty() && !how.act && !how.automated {
            return Err(format!("{} gave no answer", backend.name()));
        }
        Ok(Written { delivery: Delivery { message, private }, changes })
    }

    /// The Discord tools for one run of `asker`, as its In Discord setting
    /// lets it have them, and that level; none for one let do nothing
    /// there. The run's secret is good until what is returned is dropped.
    fn grant(&self, asker: &Asker) -> Option<(Granted, Discord)> {
        let level = asker.discord();
        let service = self.discord.as_ref()?;
        if level == Discord::Nothing {
            return None;
        }
        let home = self.host.data_dir().ok()?;
        // The Grok CLI reads the server from the folder it runs in.
        let folder = if asker.backend == Backend::GrokCli {
            let mut folders = self.grok_folders.lock().unwrap_or_else(PoisonError::into_inner);
            let Some(at) = folders.iter().position(|taken| !taken) else {
                self.host.log(LogLevel::WARN, "every folder of the Grok CLI's is in use: a run goes without its Discord tools");
                return None;
            };
            folders[at] = true;
            Some(Taken { folders: Arc::clone(&self.grok_folders), at })
        } else {
            None
        };
        let secret = protonncord_discord_mcp_service::secret();
        let place = format!("{}'s In Discord setting, {PLACE}", asker.keyword);
        let allowed = Allowed::new(level.needs(), asker.pings, place);
        self.discord_runs.0.lock().unwrap_or_else(PoisonError::into_inner).insert(secret.clone(), (allowed, 0));
        let tools = DiscordTools {
            program: protonncord_discord_mcp_service::program(&home, ID),
            folder: protonncord_discord_mcp_service::plain(service.folder()),
            secret: secret.clone(),
            files: asker.acts(),
            home: protonncord_discord_mcp_service::plain(&home),
            run_folder: folder.as_ref().map(|taken| format!("grok-{}", taken.at)).unwrap_or_default(),
        };
        let keyword = asker.keyword.clone();
        let granted = Granted {
            host: self.host,
            service: Arc::clone(service),
            runs: Arc::clone(&self.discord_runs),
            secret,
            keyword,
            tools,
            _folder: folder,
        };
        Some((granted, level))
    }

    /// Works on a job and posts its message.
    fn answer(&self, job: &Job) -> Result<Done, String> {
        let Written { delivery: Delivery { message, private }, changes } = self.write(job)?;
        if let Some(text) = &message {
            let flags = if self.options.on("ping") { 0 } else { POST_NO_PINGS };
            let actions = self.host.actions().map_err(|_| "Allow Send messages first".to_owned())?;
            let id = actions.post(job.channel, text, job.target, flags).map_err(|status| match status {
                DENIED => "Allow Send messages first".to_owned(),
                status => format!("Discord did not take the answer ({status})"),
            })?;
            self.remember_posted(id, &job.asker.keyword);
        }
        Ok(Done { posted: message.is_some(), private, changes })
    }

    /// Reads the conversation and the people in it, and writes what the
    /// model is asked.
    fn prompt(&self, job: &Job, backend: Backend, how: How) -> Result<(Prompt, String), String> {
        let chat = self.host.chat().map_err(|_| "Allow Read messages first".to_owned())?;
        let read = |query: String| -> Result<Value, String> {
            let text = chat.history(job.channel, &query).map_err(|status| match status {
                DENIED => "Allow Read messages first".to_owned(),
                status => format!("The conversation could not be read ({status})"),
            })?;
            Ok(serde_json::from_str(&text).unwrap_or(Value::Null))
        };
        let count = bounded(&self.options.text("history"), 5, 50, 30);
        let mut pages = vec![read(json!({"limit": count}).to_string())?];
        let has = |pages: &[Value], id: u64| {
            pages.iter().filter_map(Value::as_array).flatten().any(|message| id_of(&message["id"]) == id)
        };
        if job.target != 0
            && !has(&pages, job.target)
            && let Ok(around) = read(json!({"around": job.target.to_string(), "limit": 9}).to_string())
        {
            pages.push(around);
        }
        let mut messages = context::merge(&pages);
        // The question itself, if it has arrived: it is asked below.
        let mine = |message: &Value| id_of(&message["author"]["id"]) == job.account;
        if !job.typed.is_empty()
            && let Some(at) = messages
            .iter()
            .rposition(|message| mine(message) && message["content"].as_str().is_some_and(|text| text.trim() == job.typed.trim()))
        {
            messages.remove(at);
        }
        let names = context::names(&messages);
        let events = self.host.events().ok();
        let my_name = names
            .get(&job.account)
            .cloned()
            .or_else(|| {
                let found = events?.lookup(NAMED_USER, job.account).ok()?;
                serde_json::from_str::<Value>(&found).ok()?["name"].as_str().map(str::to_owned)
            })
            .unwrap_or_else(|| "the user".to_owned());

        let channels = self.host.channels().ok();
        let channel: Value = channels
            .and_then(|channels| channels.channel(job.channel).ok())
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or(Value::Null);
        let guild_id = id_of(&channel["guild_id"]);
        let guild = if guild_id == 0 { String::new() } else { channels.and_then(|channels| channels.guild(guild_id).ok()).unwrap_or_default() };
        let place = if guild_id != 0 {
            let server = serde_json::from_str::<Value>(&guild).ok().and_then(|guild| guild["name"].as_str().map(str::to_owned));
            format!(
                "the channel #{} in the server {}",
                channel["name"].as_str().unwrap_or("?"),
                server.as_deref().unwrap_or("?")
            )
        } else {
            let named = events
                .and_then(|events| events.lookup(NAMED_CHANNEL, job.channel).ok())
                .and_then(|text| serde_json::from_str::<Value>(&text).ok());
            match named.as_ref().and_then(|named| named["name"].as_str()).filter(|name| !name.is_empty()) {
                Some(name) if channel["type"] == 3 => format!("the group DM {name}"),
                _ if channel["type"] == 3 => "a group DM".to_owned(),
                _ => "a direct message".to_owned(),
            }
        };

        let target = messages.iter().find(|message| id_of(&message["id"]) == job.target).cloned();
        let answers: context::Answers = self.posted.lock().unwrap_or_else(PoisonError::into_inner).iter().cloned().collect();
        let answered = messages.iter().any(|message| answers.contains_key(&id_of(&message["id"])));
        let target_line = target.as_ref().map(|target| context::target_line(target, job.account, &names, &answers));

        let mut wanted: Vec<u64> = Vec::new();
        if let Some(target) = &target {
            wanted.push(id_of(&target["author"]["id"]));
            wanted.extend(target["mentions"].as_array().into_iter().flatten().map(|user| id_of(&user["id"])));
        }
        wanted.extend(mentioned(&job.question));
        let mut seen = HashSet::new();
        wanted.retain(|&id| id != 0 && id != job.account && seen.insert(id));
        wanted.truncate(MOST_PEOPLE);
        let profiles = self.host.profiles().ok();
        let people: Vec<context::Person> = wanted
            .iter()
            .map(|&id| {
                let user = events.and_then(|events| events.lookup(NAMED_USER, id).ok()).unwrap_or_default();
                let member = if guild_id == 0 {
                    String::new()
                } else {
                    channels.and_then(|channels| channels.member(guild_id, id).ok()).unwrap_or_default()
                };
                let profile = profiles.and_then(|profiles| profiles.get(id).ok()).unwrap_or_default();
                let written = messages.iter().filter(|message| id_of(&message["author"]["id"]) == id).count();
                context::person(id, &user, &member, &guild, &profile, written)
            })
            .collect();

        let pictures: Vec<&Value> = target
            .as_ref()
            .and_then(|target| target["attachments"].as_array())
            .into_iter()
            .flatten()
            .filter(|attachment| {
                attachment["content_type"]
                    .as_str()
                    .is_some_and(|kind| matches!(kind, "image/png" | "image/jpeg" | "image/gif" | "image/webp"))
                    && attachment["size"].as_u64().is_none_or(|size| size as usize <= MOST_IMAGE)
            })
            .take(MOST_IMAGES)
            .collect();
        let mut images = Vec::new();
        if !pictures.is_empty()
            && backend.sees_images()
            && let Ok(messaging) = self.host.messaging()
        {
            for picture in &pictures {
                let (Some(url), id) = (picture["url"].as_str(), id_of(&picture["id"])) else { continue };
                if let Ok(bytes) = messaging.download_attachment(job.channel, id, url, MOST_IMAGE) {
                    let media_type = picture["content_type"].as_str().unwrap_or("image/png").to_owned();
                    images.push(Image { media_type, bytes });
                }
            }
        }

        let transcript = context::transcript(&messages, job.account, job.target, &names, &answers);
        let question = context::readable(&job.question, &names);
        let now = utc(now_ms());
        // The automations there are, for an agent that may change them.
        let automations = if how.automated {
            String::new()
        } else {
            automations::listed(&self.automations(), |id| self.name_of(id))
        };
        let text = context::question(&context::Asked {
            me: job.account,
            my_name: &my_name,
            place: &place,
            channel: job.channel,
            now: &now,
            transcript: &transcript,
            target: target_line.as_deref().map(|line| (job.target, line)),
            people: &people,
            answered,
            question: &question,
            images: pictures.len(),
            sees_images: !images.is_empty(),
            private: job.private,
            automation: job.automation.as_deref(),
            automations: &automations,
        });
        let act = how.act;
        let levels = self.levels_of(backend, &job.asker.model);
        let number = NEXT_QUESTION.fetch_add(1, Ordering::Relaxed);
        let mut system = context::instructions(how, &self.options.text("about"));
        if act && job.asker.t3.unwrap_or(self.old_t3) {
            system.push_str(context::T3_CODE);
        }
        let prompt = Prompt {
            system,
            text,
            images,
            web: self.options.on("web"),
            model: job.asker.model.clone(),
            act,
            // OpenCode refuses a level its model does not have.
            effort: if backend == Backend::OpenCode && levels.is_empty() { "" } else { backends::fit(job.asker.effort, &levels) },
            servers: self.servers_kept(&job.asker, how.discord != Discord::Nothing)?,
            number,
            session: format!("ses_protonncord{}x{number}", now_ms()),
            discord: None,
        };
        Ok((prompt, my_name))
    }

    fn ask_api(&self, backend: Backend, prompt: &Prompt) -> Result<String, String> {
        let key = self.key(backend).ok_or_else(|| format!("Add your {} key on {TITLE}'s page", backend.name()))?;
        let mut request = backends::http_request(backend, prompt, &key).ok_or("The model's name is not one a request can carry")?;
        let net = self.host.net().map_err(|_| "Allow Internet first".to_owned())?;
        // A long search can pause a turn; it is carried on a few times.
        for _ in 0..4 {
            let headers: Vec<(&str, &str)> = request.headers.iter().map(|(name, value)| (*name, value.as_str())).collect();
            let sent = net.request(&Request {
                headers: &headers,
                timeout: API_TIME,
                max_response: 8 << 20,
                ..Request::post(&request.url, request.body.as_bytes())
            });
            let (status, body) = sent.map_err(|status| match status {
                DENIED => "Allow Internet first".to_owned(),
                TIMEOUT => format!("{} took too long", backend.name()),
                status => format!("{} could not be reached ({status})", backend.name()),
            })?;
            match backends::read_answer(backend, status, &body) {
                Answer::Text(text) => return Ok(text),
                Answer::Failed(why) => return Err(why),
                Answer::Paused(content) => {
                    let sent: Value = serde_json::from_str(&request.body).map_err(|_| "a request could not be read back")?;
                    let mut messages = sent["messages"].as_array().cloned().unwrap_or_default();
                    messages.push(json!({"role": "assistant", "content": content}));
                    let model = sent["model"].as_str().unwrap_or_default();
                    request.body = backends::anthropic_body(model, &prompt.system, &messages, prompt.web, prompt.effort).to_string();
                }
            }
        }
        Err(format!("{} kept searching without answering", backend.name()))
    }

    fn run_tool(&self, backend: Backend, program: &str, prompt: &Prompt, output_file: Option<&str>) -> Result<String, String> {
        let run = backends::tool_run(backend, prompt).ok_or("The model's name is not one plain word")?;
        let folder = self.host.data_dir().map_err(|_| "The plugin's folder could not be found".to_owned())?;
        for (name, bytes) in &run.files {
            let path = folder.join(name);
            if name.ends_with('/') {
                std::fs::create_dir_all(&path).map_err(|error| format!("{name} could not be made: {error}"))?;
                continue;
            }
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent).map_err(|error| format!("{name}'s folder could not be made: {error}"))?;
            }
            std::fs::write(&path, bytes).map_err(|error| format!("{name} could not be written: {error}"))?;
        }
        let desktop = self.host.desktop().map_err(|_| "Allow Programs first".to_owned())?;
        let arguments: Vec<&str> = run.arguments.iter().map(String::as_str).collect();
        let mut environment = run.environment.clone();
        environment.extend(run.settings.as_ref().map(|(name, file)| (*name, file.as_str())));
        let run_for = |timeout| {
            desktop.run(&Run {
                input: &run.input,
                timeout,
                max_output: 8 << 20,
                environment: &environment,
                output_file: output_file.unwrap_or_default(),
                ..Run::new(program, &arguments)
            })
        };
        let timeout = if prompt.act { ACT_TIME } else { TOOL_TIME };
        let ran = match run_for(timeout) {
            // An older host allows five minutes at most.
            Err(INVALID_ARGUMENT) if timeout > OLD_HOST_TIME => run_for(OLD_HOST_TIME),
            ran => ran,
        };
        // The question and its pictures do not stay on the disk, nor the
        // folders made for them.
        for (name, _) in run.files.iter().filter(|(name, _)| !backends::stays(name)) {
            let path = folder.join(name);
            let _ = if name.ends_with('/') { std::fs::remove_dir(&path) } else { std::fs::remove_file(&path) };
            for parent in path.ancestors().skip(1).take_while(|parent| *parent != folder) {
                if std::fs::remove_dir(parent).is_err() {
                    break;
                }
            }
        }
        // Nor in the tool's own history, for one that keeps each, also when
        // it ran out of time.
        let printed = ran.as_ref().map(|ran| ran.output.as_slice()).unwrap_or_default();
        let forgetting = if matches!(ran, Err(NOT_FOUND | DENIED)) { None } else { backends::forgetting(backend, &prompt.session, printed) };
        if let Some(arguments) = forgetting {
            let arguments: Vec<&str> = arguments.iter().map(String::as_str).collect();
            let forgot = desktop.run(&Run { timeout: LIST_TIME, ..Run::new(program, &arguments) });
            if !forgot.is_ok_and(|forgot| forgot.exit_code == 0) {
                self.host.log(LogLevel::WARN, &format!("{} kept the question, and it could not be deleted", backend.name()));
            }
        }
        let ran = ran.map_err(|status| run_failed(backend, program, status))?;
        backends::read_tool(backend, ran.exit_code, &ran.output, &ran.errors)
    }
}

struct Agents(Arc<State>, Option<TaskHandle>);

impl Plugin for Agents {
    fn new(host: Host) -> Result<Self, Status> {
        let options = Options::load(host, OPTIONS)?;
        let discord_runs = Arc::new(Runs::default());
        let discord = host.data_dir().ok().and_then(|folder| {
            let served = Service::new(host, folder.join(DISCORD_FOLDER), Box::new(Arc::clone(&discord_runs)), VERSION);
            served.inspect_err(|error| host.log(LogLevel::WARN, &format!("the Discord tools' folder could not be made: {error}"))).ok()
        });
        // The switch there was for every keyword, which each follows until
        // it has its own.
        let old_t3 = host
            .storage()
            .and_then(|storage| storage.begin_read("options"))
            .and_then(|read| read.get(OLD_T3.as_bytes()))
            .map_or(true, |saved| saved.is_none_or(|bytes| bytes.first() == Some(&1)));
        Ok(Self(
            Arc::new_cyclic(|me| State {
                host,
                me: me.clone(),
                options,
                askers: Mutex::new(State::load_askers(host)),
                models: Mutex::new(State::load_models(host)),
                unlisted: Mutex::new(HashMap::new()),
                listing: Mutex::new(HashSet::new()),
                levels: Mutex::new(State::load_levels(host)),
                picked: AtomicUsize::new(0),
                shown: Mutex::new(Vec::new()),
                shown_levels: Mutex::new(Vec::new()),
                servers: Mutex::new(State::load_servers(host)),
                unserved: Mutex::new(HashMap::new()),
                finding: Mutex::new(HashSet::new()),
                shown_servers: Mutex::new(Vec::new()),
                picked_server: AtomicUsize::new(0),
                discord,
                discord_runs,
                grok_folders: Arc::new(Mutex::new([false; GROK_FOLDERS])),
                old_t3,
                status: Mutex::new(String::new()),
                trial: Mutex::new(Trial::default()),
                busy: Mutex::new(HashSet::new()),
                automations: Mutex::new(State::load_automations(host)),
                runs: Mutex::new(HashMap::new()),
                posted: Mutex::new(State::load_posted(host)),
                watching: AtomicU64::new(0),
            }),
            None,
        ))
    }

    fn start(&mut self) -> Result<(), Status> {
        if let Some(service) = &self.0.discord {
            // The events the runs' Discord tools wait for come with the
            // plugin's own.
            let me = Arc::downgrade(&self.0);
            service.set_listener(move |_| {
                me.upgrade().map_or(Ok(()), |state| state.watch())
            });
            self.1 = service.start()?;
        }
        self.0.options.publish(TITLE, DESCRIPTION)?;
        self.0.show()?;
        // SAFETY: the state outlives the registration; the host drains
        // events before the plugin is dropped.
        unsafe { self.0.options.settings().set_handler(Some(on_event), Arc::as_ptr(&self.0).cast_mut().cast())? };
        // The models of the backends in use, found again once a day: a tool
        // or an API may have new ones.
        let mut used: Vec<Backend> = self.0.askers().iter().map(|asker| asker.backend).collect();
        used.sort_by_key(|backend| *backend as usize);
        used.dedup();
        self.0.list_again(&used, LISTED_FOR);
        self.0.set_commands();
        let _ = self.0.watch();
        let state = Arc::clone(&self.0);
        self.0.host.send_hooks()?.set(move |outgoing| {
            state.on_send(outgoing.account, outgoing.channel, outgoing.message, outgoing.body);
            None
        })
    }

    fn stop(&mut self) -> Result<(), Status> {
        self.1 = None;
        if let Some(service) = &self.0.discord {
            service.stop("Agents was switched off.");
        }
        Ok(())
    }
}

unsafe extern "C" fn on_event(user: *mut c_void, id: PcStr, _channel: u64, value: u8) {
    let _ = std::panic::catch_unwind(|| {
        // SAFETY: the user pointer is the plugin's state, alive while events
        // are delivered.
        let state = unsafe { &*user.cast::<State>() };
        if let Ok(id) = unsafe { id.as_str() } {
            state.event(id, value);
        }
    });
}

export_plugin! {
    type: Agents,
    id: "protonncord.agents",
    name: "Agents",
    version: "0.5.3",
    capabilities: ["send", "settings", "storage", "secrets", "tasks", "net", "desktop", "chat", "actions", "events", "features", "channels", "profiles", "messaging", "navigation", "expressions", "commands"]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_message_replied_to_and_the_people_mentioned_are_read() {
        assert_eq!(replied_to(&json!({"message_reference": {"message_id": "123"}})), 123);
        assert_eq!(replied_to(&json!({"content": "x"})), 0);
        assert_eq!(mentioned("who is <@12> and <@!34>? <@x>"), [12, 34]);
        assert_eq!(bounded("9999", 50, 2000, 280), 2000);
        assert_eq!(bounded("abc", 50, 2000, 280), 280);
    }

    #[test]
    fn the_time_is_said_in_utc() {
        assert_eq!(utc(0), "1970-01-01 00:00 UTC");
        assert_eq!(utc(1_797_654_960_000), "2026-12-19 04:36 UTC");
        assert_eq!(utc(951_782_400_000), "2000-02-29 00:00 UTC");
        assert_eq!(short("one\n two  three", 7), "one two…");
        assert_eq!(short("one", 7), "one");
        assert_eq!(short_note(" two\nlines "), "two\nlines");
        let long = short_note(&"word ".repeat(1000));
        assert!(long.ends_with("word…") && long.chars().count() <= context::PRIVATE_CHARS + 1);
    }

    #[test]
    fn the_question_sent_is_found_by_its_author_text_and_time() {
        // An ID made at `ms` Unix milliseconds.
        let id = |ms: u64| (ms - DISCORD_EPOCH_MS) << 22;
        let sent = 1_800_000_000_000;
        let messages = json!([
            {"id": id(sent + 900).to_string(), "author": {"id": "7"}, "content": "@grok is this true "},
            {"id": id(sent + 500).to_string(), "author": {"id": "8"}, "content": "@grok is this true"},
            {"id": id(sent - 60_000).to_string(), "author": {"id": "7"}, "content": "@grok is this true"},
        ]);
        assert_eq!(sent_question(&messages, 7, "@grok is this true", sent), Some(id(sent + 900)));
        // The same question asked a minute before is not this one.
        let older = json!([messages[2].clone()]);
        assert_eq!(sent_question(&older, 7, "@grok is this true", sent), None);
        // A clock a few seconds ahead of Discord's still finds it.
        assert_eq!(sent_question(&messages, 7, "@grok is this true", sent + 5_000), Some(id(sent + 900)));
        assert_eq!(sent_question(&messages, 7, "@grok who is this", sent), None);
        assert_eq!(sent_question(&json!(null), 7, "@grok is this true", sent), None);
    }

    #[test]
    fn the_pages_rows_are_named_for_what_they_change() {
        assert_eq!(asker_row("a2.model"), Some((2, "model")));
        assert_eq!(asker_row("add"), None);
        assert!(is_recent(Some(5), 10, Duration::from_millis(6)));
        assert!(!is_recent(Some(4), 10, Duration::from_millis(6)));
        assert!(!is_recent(Some(11), 10, LISTED_FOR), "the clock was put back");
        assert!(!is_recent(None, 10, LISTED_FOR), "never");
        assert_eq!(asker_row("about"), None);
        assert_eq!(backend_row("key.5", "key."), Some(Backend::Anthropic));
        assert_eq!(backend_row("forget.9", "forget."), Some(Backend::Gemini));
        assert_eq!(backend_row("key.99", "key."), None);
        assert_eq!(backend_row("keywords", "key."), None);
        assert_eq!(asker_row("a0.discord"), Some((0, "discord")));
        assert_eq!(automation_row("auto.3"), Some((3, false)));
        assert_eq!(automation_row("auto.12.remove"), Some((12, true)));
        assert_eq!(automation_row("auto.x"), None);
    }
}
