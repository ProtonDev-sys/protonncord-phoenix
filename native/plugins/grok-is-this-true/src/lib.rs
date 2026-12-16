#![cfg(windows)]
//! GrokIsThisTrue: start a message with a keyword such as `@grok` and a
//! question, reply to someone's message with `@claude who is this`, and the
//! message goes as typed; then an AI reads the conversation and the people
//! in it and answers, short, in your voice, as your next message.
//!
//! What answers is the user's choice: Claude Code, Codex or the Grok CLI
//! installed on this PC, signed in with their own subscription, or the API
//! of Anthropic, OpenAI, xAI, OpenRouter or Google with their own key.

mod backends;
mod context;

use backends::{Answer, Backend, Image, Prompt};
use protoncord_phoenix_api::{
    DENIED, Host, NAMED_CHANNEL, NAMED_USER, NOT_FOUND, PcStr, Plugin, POST_NO_PINGS, Request, Run, Status, TIMEOUT,
    UNSUPPORTED, export_plugin,
    options::{Opt, Options, Row},
};
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    ffi::c_void,
    sync::{Arc, Mutex, PoisonError},
    time::{Duration, Instant},
};

const TITLE: &str = "GrokIsThisTrue";
const DESCRIPTION: &str = "Start a message with a keyword and a question, as a reply or not. It is sent as you typed it, then the answer follows as your next message, written as you.";

const OPTIONS: &[Opt] = &[
    Opt::section("Asking", ""),
    Opt::text("keywords", "Keywords", "Start a message with one, then your question. Comma separated", "@grok, @claude"),
    Opt::choice(
        "backend",
        "Answer with",
        "Tools on this PC use your own subscription; APIs use your key",
        backends::NAMES,
        "Claude Code",
    ),
    Opt::text("model", "Model", "Empty for the usual one", ""),
    Opt::section("Answers", ""),
    Opt::text("limit", "Longest answer", "Characters, 50 to 2000", "280"),
    Opt::text("history", "Messages read", "Recent messages it reads first, 5 to 50", "30"),
    Opt::switch("web", "Search the web", "To look up people and claims it does not know", true),
    Opt::switch("ping", "Ping who you reply to", "Off: the answer replies without a ping", false),
    Opt::text("about", "About you", "Anything it should know when it writes as you", ""),
];

/// Where the API keys are kept, sealed for this plugin.
const KEYS: &str = "keys";
const KEY_PURPOSE: &str = "api-key";
/// The most of a picture sent along, and how many.
const MOST_IMAGE: usize = 5 << 20;
const MOST_IMAGES: usize = 3;
/// The most people described.
const MOST_PEOPLE: usize = 4;
/// How long an answer may take.
const API_TIME: Duration = Duration::from_secs(110);
const TOOL_TIME: Duration = Duration::from_secs(180);

/// One question asked.
struct Job {
    account: u64,
    channel: u64,
    /// The message replied to; 0 for none.
    target: u64,
    /// What was typed, the keyword included.
    typed: String,
    question: String,
}

struct State {
    host: Host,
    options: Options,
    /// What the page says of the last answer.
    status: Mutex<String>,
    /// Conversations an answer is being written for.
    busy: Mutex<HashSet<u64>>,
}

/// The question after a keyword `text` starts with, if it starts with one.
/// The keyword must stand alone: `@grokking` is not `@grok`. A keyword
/// alone asks the meme's question.
fn asked(text: &str, keywords: &str) -> Option<String> {
    let text = text.trim_start();
    keywords.split(',').map(str::trim).filter(|keyword| !keyword.is_empty()).find_map(|keyword| {
        let head = text.get(..keyword.len())?;
        if !head.eq_ignore_ascii_case(keyword) {
            return None;
        }
        let rest = &text[keyword.len()..];
        if rest.chars().next().is_some_and(|next| next.is_alphanumeric() || next == '_') {
            return None;
        }
        let question = rest.trim_start_matches(|character: char| character.is_whitespace() || matches!(character, ',' | ':')).trim();
        Some(if question.is_empty() { "is this true?".to_owned() } else { question.to_owned() })
    })
}

/// `answer` without the keywords it may start with, so that sending it does
/// not ask again.
fn not_asking(answer: &str, keywords: &str) -> String {
    let mut answer = answer.trim();
    while asked(answer, keywords).is_some() {
        answer = answer.split_once(char::is_whitespace).map_or("", |(_, rest)| rest.trim_start());
    }
    answer.to_owned()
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

impl State {
    fn backend(&self) -> Backend {
        Backend::named(&self.options.text("backend"))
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

    /// The rows after the options: the key or the tool, and the last answer.
    fn show(&self) -> Result<(), Status> {
        let backend = self.backend();
        let mut rows = vec![Row::Section { title: backend.name().to_owned(), subtitle: String::new() }];
        if let Some(program) = backend.program() {
            let sign_in = match backend {
                Backend::ClaudeCode => "Install Claude Code and run claude once to sign in",
                Backend::Codex => "Install Codex and run codex once to sign in",
                _ => "Install the Grok CLI and run grok once to sign in",
            };
            rows.push(Row::Text {
                title: format!("Runs {program} on this PC"),
                subtitle: format!("{sign_in}. It gets no tools but a web search, and none of your files"),
            });
        } else {
            let variable = backend.key_variable().unwrap_or_default();
            let saved = self.saved_key(backend).is_some();
            let subtitle = if saved {
                "Saved. Type another to replace it".to_owned()
            } else if std::env::var(variable).is_ok_and(|key| !key.trim().is_empty()) {
                format!("Using {variable}. Type one to use instead")
            } else {
                format!("Not set: paste yours, or set {variable}")
            };
            rows.push(Row::Input {
                id: "key".into(),
                title: format!("{} key", backend.name().trim_end_matches(" API")),
                subtitle,
                value: String::new(),
                secret: true,
            });
            if saved {
                rows.push(Row::Button {
                    id: "forget".into(),
                    title: "Forget the key".into(),
                    subtitle: String::new(),
                    label: "Forget".into(),
                });
            }
        }
        let status = self.status.lock().unwrap_or_else(PoisonError::into_inner).clone();
        if !status.is_empty() {
            rows.push(Row::Text { title: "Last answer".into(), subtitle: status });
        }
        self.options.set_extra(rows)
    }

    fn event(&self, id: &str, value: u8) {
        let backend = self.backend();
        let result = match id {
            "key" => match self.options.settings().input_text("key", 0) {
                Ok(typed) => self.save_key(backend, typed.trim()),
                Err(status) => Err(status),
            },
            "forget" => self.save_key(backend, ""),
            _ => self.options.handle(id, value).map(|_| ()),
        };
        if result.is_err() {
            self.options.set_notice("That could not be saved.");
        }
        let _ = self.show();
    }

    /// A message is on its way out: if it asks, an answer is written once
    /// it has left. Never holds the send up.
    fn on_send(self: &Arc<Self>, account: u64, channel: u64, message: u64, body: &str) {
        if message != 0 {
            return;
        }
        let Ok(body) = serde_json::from_str::<Value>(body) else { return };
        let Some(typed) = body["content"].as_str() else { return };
        let Some(question) = asked(typed, &self.options.text("keywords")) else { return };
        if !self.busy.lock().unwrap_or_else(PoisonError::into_inner).insert(channel) {
            return;
        }
        let job = Job { account, channel, target: replied_to(&body), typed: typed.to_owned(), question };
        let state = Arc::clone(self);
        let spawned = self.host.tasks().and_then(|tasks| {
            tasks.spawn(move || {
                let started = Instant::now();
                let backend = state.backend();
                match state.answer(&job, backend) {
                    Ok(()) => state.set_status(format!(
                        "Answered in {:.1} s with {}",
                        started.elapsed().as_secs_f32(),
                        backend.name()
                    )),
                    Err(why) => {
                        state.set_status(why.clone());
                        if let Ok(events) = state.host.events() {
                            let _ = events.notify(TITLE, &format!("No answer: {why}"), "", 0);
                        }
                    }
                }
                state.busy.lock().unwrap_or_else(PoisonError::into_inner).remove(&job.channel);
            })
        });
        match spawned {
            Ok(task) => task.detach(),
            Err(_) => {
                self.busy.lock().unwrap_or_else(PoisonError::into_inner).remove(&channel);
            }
        }
    }

    fn answer(&self, job: &Job, backend: Backend) -> Result<(), String> {
        let limit = bounded(&self.options.text("limit"), 50, 2000, 280);
        let (prompt, my_name) = self.prompt(job, backend, limit)?;
        let answer = match backend.program() {
            Some(program) => self.run_tool(backend, program, &prompt)?,
            None => self.ask_api(backend, &prompt)?,
        };
        let text = not_asking(&context::fitted(&answer, &my_name, limit), &self.options.text("keywords"));
        if text.is_empty() {
            return Err(format!("{} gave no answer", backend.name()));
        }
        let flags = if self.options.on("ping") { 0 } else { POST_NO_PINGS };
        let actions = self.host.actions().map_err(|_| "Allow Send messages first".to_owned())?;
        actions.post(job.channel, &text, job.target, flags).map_err(|status| match status {
            DENIED => "Allow Send messages first".to_owned(),
            status => format!("Discord did not take the answer ({status})"),
        })?;
        Ok(())
    }

    /// Reads the conversation and the people in it, and writes what the
    /// model is asked.
    fn prompt(&self, job: &Job, backend: Backend, limit: usize) -> Result<(Prompt, String), String> {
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
        if let Some(at) = messages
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
        let target_line = target.as_ref().map(|target| context::transcript(std::slice::from_ref(target), job.account, 0, &names));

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
        if backend.sees_images()
            && !pictures.is_empty()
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

        let transcript = context::transcript(&messages, job.account, job.target, &names);
        let about = self.options.text("about");
        let question = context::readable(&job.question, &names);
        let text = context::question(&context::Asked {
            me: job.account,
            my_name: &my_name,
            place: &place,
            transcript: &transcript,
            target: target_line.as_deref(),
            people: &people,
            about_me: &about,
            question: &question,
            images: pictures.len(),
            sees_images: !images.is_empty(),
            limit,
        });
        let prompt = Prompt {
            system: context::instructions(limit),
            text,
            images,
            web: self.options.on("web"),
            model: self.options.text("model"),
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
                    request.body = backends::anthropic_body(model, &prompt.system, &messages, prompt.web).to_string();
                }
            }
        }
        Err(format!("{} kept searching without answering", backend.name()))
    }

    fn run_tool(&self, backend: Backend, program: &str, prompt: &Prompt) -> Result<String, String> {
        let run = backends::tool_run(backend, prompt).ok_or("The model's name is not one plain word")?;
        let folder = self.host.data_dir().map_err(|_| "The plugin's folder could not be found".to_owned())?;
        for (name, bytes) in &run.files {
            std::fs::write(folder.join(name), bytes).map_err(|error| format!("{name} could not be written: {error}"))?;
        }
        let desktop = self.host.desktop().map_err(|_| "Allow Programs first".to_owned())?;
        let arguments: Vec<&str> = run.arguments.iter().map(String::as_str).collect();
        let ran = desktop.run(&Run {
            input: &run.input,
            timeout: TOOL_TIME,
            max_output: 8 << 20,
            ..Run::new(program, &arguments)
        });
        for (name, _) in run.files.iter().filter(|(name, _)| name.starts_with("image-")) {
            let _ = std::fs::remove_file(folder.join(name));
        }
        let ran = ran.map_err(|status| match status {
            DENIED => format!("Allow Programs ({program}) first"),
            NOT_FOUND => format!("{program} is not installed, or not on PATH"),
            TIMEOUT => format!("{} took too long", backend.name()),
            UNSUPPORTED => "This ProtonnCord cannot run programs yet: update it".to_owned(),
            status => format!("{program} could not be run ({status})"),
        })?;
        backends::read_tool(backend, ran.exit_code, &ran.output, &ran.errors)
    }
}

struct GrokIsThisTrue(Arc<State>);

impl Plugin for GrokIsThisTrue {
    fn new(host: Host) -> Result<Self, Status> {
        Ok(Self(Arc::new(State {
            host,
            options: Options::load(host, OPTIONS)?,
            status: Mutex::new(String::new()),
            busy: Mutex::new(HashSet::new()),
        })))
    }

    fn start(&mut self) -> Result<(), Status> {
        self.0.options.publish(TITLE, DESCRIPTION)?;
        self.0.show()?;
        // SAFETY: the state outlives the registration; the host drains
        // events before the plugin is dropped.
        unsafe { self.0.options.settings().set_handler(Some(on_event), Arc::as_ptr(&self.0).cast_mut().cast())? };
        let state = Arc::clone(&self.0);
        self.0.host.send_hooks()?.set(move |outgoing| {
            state.on_send(outgoing.account, outgoing.channel, outgoing.message, outgoing.body);
            None
        })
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
    type: GrokIsThisTrue,
    id: "protonncord.grok-is-this-true",
    name: "GrokIsThisTrue",
    version: "0.1.0",
    capabilities: ["send", "settings", "storage", "secrets", "tasks", "net", "desktop", "chat", "actions", "events", "channels", "profiles", "messaging"]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_keyword_starts_a_question() {
        let keywords = "@grok, @claude";
        assert_eq!(asked("@claude who is this", keywords), Some("who is this".into()));
        assert_eq!(asked("  @Grok, is this true?", keywords), Some("is this true?".into()));
        assert_eq!(asked("@grok", keywords), Some("is this true?".into()));
        assert_eq!(asked("@grok: explain", keywords), Some("explain".into()));
        assert_eq!(asked("@grokking it", keywords), None);
        assert_eq!(asked("hey @grok", keywords), None);
        assert_eq!(asked("@grok who", ""), None);
        assert_eq!(asked("é", "@grok"), None, "a keyword longer than the text, or cut inside a letter");
    }

    #[test]
    fn the_message_replied_to_and_the_people_mentioned_are_read() {
        assert_eq!(replied_to(&json!({"message_reference": {"message_id": "123"}})), 123);
        assert_eq!(not_asking("@claude @grok it is", "@grok, @claude"), "it is");
        assert_eq!(not_asking("@grok", "@grok"), "");
        assert_eq!(not_asking("ask @grok", "@grok"), "ask @grok");
        assert_eq!(replied_to(&json!({"content": "x"})), 0);
        assert_eq!(mentioned("who is <@12> and <@!34>? <@x>"), [12, 34]);
        assert_eq!(bounded("9999", 50, 2000, 280), 2000);
        assert_eq!(bounded("abc", 50, 2000, 280), 280);
    }
}
