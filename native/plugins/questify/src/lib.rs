//! Questify: hides the Quest Bar and completes the Discord Quests you pick.
//!
//! Quests are fetched as the signed-in account through the host's quest
//! routes. Each one gets a Complete button where Discord's own tile in
//! Quest Home has its Watch or Play button, and a row on the plugin's page.
//! Nothing is accepted or reported until Complete is pressed, or until
//! "Complete automatically" is switched on.
//!
//! Quests are completed one at a time, like a person would: the first one
//! asked for runs, the others wait their turn, and there is a pause after
//! accepting a quest and between one quest and the next. Video quests
//! report watch progress no faster than the video plays; play, stream and
//! activity quests send a heartbeat every half minute. A failed request is
//! retried later and later, a rate limit is waited out, and after a few
//! failures the quest stops until Retry. Rewards are still claimed in
//! Discord's own Quests page, which may ask for a captcha.

mod quest;

use protoncord_phoenix_api::{
    Host, LogLevel, Plugin, Quests, Settings, SettingsItem, Status, export_plugin,
};
use quest::{Kind, Quest};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    ffi::c_void,
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

const NAMESPACE: &str = "settings";
/// How often the quest that runs is looked at, and how often the account
/// and the time to fetch again are while none does.
const TICK: Duration = Duration::from_secs(2);
const IDLE: Duration = Duration::from_secs(30);
/// How often it is asked who is signed in until someone is.
const SIGN_IN: Duration = Duration::from_secs(5);
const REFETCH: Duration = Duration::from_secs(10 * 60);
const RETRY_FETCH: Duration = Duration::from_secs(2 * 60);
/// Video progress may run at most this far ahead of real time since enrolling.
const VIDEO_LEAD: f64 = 10.0;
/// How often watch progress is reported, as Discord's player does.
const VIDEO_EVERY: (Duration, Duration) = (Duration::from_secs(8), Duration::from_secs(12));
const HEARTBEAT_EVERY: (Duration, Duration) = (Duration::from_secs(30), Duration::from_secs(35));
/// The pause after accepting a quest before reporting on it.
const AFTER_ACCEPTING: (Duration, Duration) = (Duration::from_secs(4), Duration::from_secs(8));
/// The pause after one quest finishes or stops before the next one starts.
const BETWEEN_QUESTS: (Duration, Duration) = (Duration::from_secs(10), Duration::from_secs(20));
/// The pause between the steps of an achievement quest.
const BETWEEN_STEPS: (Duration, Duration) = (Duration::from_millis(1200), Duration::from_millis(2500));
/// The first wait after a failed request; it doubles with each failure.
const BACKOFF: Duration = Duration::from_secs(30);
/// Consecutive failed requests before a quest stops until Retry.
const MAX_FAILURES: u32 = 4;
/// Consecutive heartbeats without progress before a quest is reported stuck.
const MAX_STALLS: u32 = 6;
/// How long a completion seen here outranks a fetch that has not caught up.
const COMPLETION_GRACE: Duration = Duration::from_secs(5 * 60);
/// Quest Home's location for enrollment requests.
const ENROLL_LOCATION: u32 = 11;

/// A switch on the settings page and the stored preference behind it.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Pref {
    HideBar,
    Auto,
    Notify,
}

impl Pref {
    const ALL: [Self; 3] = [Self::HideBar, Self::Auto, Self::Notify];

    fn id(self) -> &'static str {
        match self {
            Self::HideBar => "hide-quest-bar",
            Self::Auto => "auto-complete",
            Self::Notify => "notify",
        }
    }

    fn default(self) -> bool {
        matches!(self, Self::Notify)
    }

    fn title(self) -> &'static str {
        match self {
            Self::HideBar => "Hide the Quest Bar",
            Self::Auto => "Complete automatically",
            Self::Notify => "Notifications",
        }
    }
}

/// A quest's button: `complete:<quest>` asks for it, `stop:<quest>` stops
/// or unqueues it.
const COMPLETE: &str = "complete:";
const STOP: &str = "stop:";

/// A row under Quests on the settings page.
#[derive(PartialEq, Eq)]
enum Row {
    Text { title: String, subtitle: String },
    Button { id: String, title: String, subtitle: String, label: &'static str },
}

/// The rows a page holds at most; see the host's settings item limit.
const MAX_ITEMS: usize = 64;

/// One quest being tracked.
struct Entry {
    quest: Quest,
    /// When the next request for it may be sent.
    next: Instant,
    failures: u32,
    /// Heartbeats in a row that did not move its progress.
    stalls: u32,
    /// Finished this session (or already complete).
    done: bool,
    /// Its place in the queue, from when it was asked for; `None` when it
    /// is not wanted.
    wanted: Option<u64>,
    /// Stopped by hand: "Complete automatically" leaves it alone.
    held: bool,
    /// When this session saw it finish.
    finished: Option<Instant>,
    /// Why it stopped, when it failed.
    error: Option<String>,
}

impl Entry {
    fn new(quest: Quest, now: Instant) -> Self {
        let done = quest.completed;
        Self { quest, next: now, failures: 0, stalls: 0, done, wanted: None, held: false, finished: None, error: None }
    }

    /// Whether it could run: wanted, unfinished and not stopped by an error.
    fn waiting(&self) -> bool {
        self.wanted.is_some() && !self.done && self.error.is_none()
    }
}

#[derive(Default)]
struct Runtime {
    account: Option<u64>,
    fetched: Option<Instant>,
    fetch_now: bool,
    fetch_error: Option<String>,
    entries: BTreeMap<String, Entry>,
    /// The next place in the queue.
    order: u64,
    /// No quest starts or reports before this: the pause between quests.
    resume: Option<Instant>,
    /// A DM channel for stream heartbeats' keys.
    dm: Option<String>,
    /// What the settings page last showed, to skip identical updates.
    shown: Vec<String>,
    /// The tile buttons last published, likewise.
    tiles: Option<String>,
}

impl Runtime {
    /// The quest that runs: the first in the queue that can.
    fn runner(&self) -> Option<&str> {
        self.entries
            .values()
            .filter(|entry| entry.waiting())
            .min_by_key(|entry| entry.wanted)
            .map(|entry| entry.quest.id.as_str())
    }

    /// How long until the next tick has something to do.
    fn wait(&self) -> Duration {
        match (self.account, self.runner()) {
            (None, _) => SIGN_IN,
            (_, Some(_)) => TICK,
            (_, None) => IDLE,
        }
    }

    /// Puts `id` at the end of the queue, unless it is in it.
    fn want(&mut self, id: &str) {
        let order = self.order;
        if let Some(entry) = self.entries.get_mut(id).filter(|entry| !entry.done) {
            if entry.wanted.is_none() {
                entry.wanted = Some(order);
                self.order += 1;
            }
            entry.held = false;
            entry.failures = 0;
            entry.stalls = 0;
            entry.error = None;
        }
    }

    /// Queues every quest not finished, failed or stopped by hand.
    fn want_all(&mut self) {
        let ids: Vec<String> = self
            .entries
            .values()
            .filter(|entry| !entry.done && !entry.held && entry.error.is_none() && entry.wanted.is_none())
            .map(|entry| entry.quest.id.clone())
            .collect();
        for id in ids {
            self.want(&id);
        }
    }
}

/// Why a request failed, and how long Discord asked to wait when it
/// limited it.
struct Failure {
    text: String,
    retry_after: Option<Duration>,
}

impl From<&str> for Failure {
    fn from(text: &str) -> Self {
        Self { text: text.to_owned(), retry_after: None }
    }
}

impl From<String> for Failure {
    fn from(text: String) -> Self {
        Self { text, retry_after: None }
    }
}

struct Shared {
    host: Host,
    settings: Settings,
    quests: Quests,
    prefs: Mutex<BTreeMap<Pref, bool>>,
    runtime: Mutex<Runtime>,
    /// Serializes ticks with settings events that change what a tick does.
    work: Mutex<()>,
    /// Which tick is next: one planned before the last `plan` does nothing.
    planned: AtomicU64,
}

struct Questify {
    shared: Arc<Shared>,
}

impl Shared {
    fn pref(&self, pref: Pref) -> bool {
        self.prefs.lock().unwrap_or_else(PoisonError::into_inner)[&pref]
    }

    fn save(&self, pref: Pref, value: bool) -> Result<(), Status> {
        let mut tx = self.host.storage()?.begin_write(NAMESPACE)?;
        tx.put(pref.id().as_bytes(), [u8::from(value)])?;
        tx.commit()
    }

    fn api(&self, account: u64, method: &str, path: &str, body: Value) -> Result<Value, Failure> {
        let body = if body.is_null() { String::new() } else { body.to_string() };
        let (status, text) = self
            .quests
            .request(account, method, path, &body)
            .map_err(|_| Failure::from("Discord could not be reached as your account"))?;
        let value = serde_json::from_str(&text).unwrap_or(Value::Null);
        if (200..300).contains(&status) {
            return Ok(value);
        }
        if status == 429 {
            let seconds = value["retry_after"].as_f64().filter(|seconds| seconds.is_finite() && *seconds >= 0.0);
            return Err(Failure {
                text: "Discord asked to slow down".into(),
                retry_after: Some(Duration::from_secs_f64(seconds.unwrap_or(60.0).min(3600.0))),
            });
        }
        let message = value["message"].as_str().unwrap_or("request failed");
        Err(format!("HTTP {status}: {message}").into())
    }

    fn rerender(&self) {
        {
            let mut runtime = self.runtime.lock().unwrap_or_else(PoisonError::into_inner);
            runtime.shown.clear();
            runtime.tiles = None;
        }
        self.publish();
    }

    /// The settings page and the buttons on Quest Home's tiles.
    fn publish(&self) {
        let prefs = self.prefs.lock().unwrap_or_else(PoisonError::into_inner).clone();
        let mut runtime = self.runtime.lock().unwrap_or_else(PoisonError::into_inner);
        let tiles = json!({
            "account": runtime.account.unwrap_or(0),
            "tiles": tiles(&runtime)
                .into_iter()
                .map(|(quest, label, action)| json!({ "quest": quest, "label": label, "action": action }))
                .collect::<Vec<_>>(),
        })
        .to_string();
        if runtime.tiles.as_ref() != Some(&tiles) {
            // Buttons the host refuses once it refuses again.
            if let Err(status) = self.quests.publish(&tiles) {
                self.host.log(LogLevel::WARN, &format!("Quest Home did not take the buttons: status {status}"));
            }
            runtime.tiles = Some(tiles);
        }
        let rows = rows(&runtime);
        let key: Vec<String> = Pref::ALL
            .iter()
            .map(|pref| format!("{}={}", pref.id(), prefs[pref]))
            .chain(rows.iter().map(|row| match row {
                Row::Text { title, subtitle } => format!("{title}\n{subtitle}"),
                Row::Button { id, title, subtitle, label } => format!("{id}\n{title}\n{subtitle}\n{label}"),
            }))
            .collect();
        if runtime.shown == key {
            return;
        }
        runtime.shown = key;
        drop(runtime);
        let mut items: Vec<SettingsItem<'_>> = Pref::ALL
            .iter()
            .map(|&pref| SettingsItem::Switch { id: pref.id(), title: pref.title(), subtitle: "", checked: prefs[&pref] })
            .collect();
        items.push(SettingsItem::Section { title: "Quests", subtitle: "" });
        let room = MAX_ITEMS - items.len();
        items.extend(rows.iter().take(room).map(|row| match row {
            Row::Text { title, subtitle } => SettingsItem::Text { title, subtitle },
            Row::Button { id, title, subtitle, label } => SettingsItem::Button { id, title, subtitle, label },
        }));
        let _ = self.settings.set_items(&items);
    }

    /// Has the next tick come after `wait`, in place of the one planned.
    fn plan(self: &Arc<Self>, wait: Duration) -> Result<(), Status> {
        self.tick_after(wait, self.planned.fetch_add(1, Ordering::AcqRel) + 1)
    }

    fn tick_after(self: &Arc<Self>, wait: Duration, turn: u64) -> Result<(), Status> {
        let shared = Arc::clone(self);
        let task = self.host.tasks()?.after(wait, move || {
            if shared.planned.load(Ordering::Acquire) != turn {
                return;
            }
            shared.tick();
            let wait = shared.runtime.lock().unwrap_or_else(PoisonError::into_inner).wait();
            // Unless a press meanwhile has planned one of its own.
            if shared.planned.compare_exchange(turn, turn + 1, Ordering::AcqRel, Ordering::Acquire).is_ok() {
                let _ = shared.tick_after(wait, turn + 1);
            }
        })?;
        task.detach();
        Ok(())
    }

    fn tick(&self) {
        let _work = self.work.lock().unwrap_or_else(PoisonError::into_inner);
        let account = self.quests.account().filter(|&account| account != 0);
        {
            let mut runtime = self.runtime.lock().unwrap_or_else(PoisonError::into_inner);
            if runtime.account != account {
                *runtime = Runtime {
                    account,
                    fetch_now: true,
                    ..Runtime::default()
                };
            }
        }
        let Some(account) = account else {
            self.publish();
            return;
        };
        let due = {
            let runtime = self.runtime.lock().unwrap_or_else(PoisonError::into_inner);
            let wait = if runtime.fetch_error.is_some() { RETRY_FETCH } else { REFETCH };
            runtime.fetch_now || runtime.fetched.is_none_or(|at| at.elapsed() >= wait)
        };
        if due {
            self.fetch(account);
        }
        self.step(account);
        self.publish();
    }

    fn fetch(&self, account: u64) {
        let result = self.api(account, "GET", "/quests/@me", Value::Null);
        let auto = self.pref(Pref::Auto);
        let now = Instant::now();
        let mut runtime = self.runtime.lock().unwrap_or_else(PoisonError::into_inner);
        runtime.fetch_now = false;
        runtime.fetched = Some(now);
        let quests = match result {
            Ok(value) => {
                runtime.fetch_error = None;
                quest::parse_list(&value, quest::now_unix())
            }
            Err(failure) => {
                runtime.fetch_error = Some(failure.text);
                return;
            }
        };
        let mut entries = BTreeMap::new();
        for quest in quests {
            let entry = match runtime.entries.remove(&quest.id) {
                // Keep local progress: the server's value lags behind ours.
                Some(mut entry) => {
                    let done = quest.completed;
                    entry.quest.enrolled_at = quest.enrolled_at.or(entry.quest.enrolled_at);
                    entry.quest.progress = entry.quest.progress.max(quest.progress);
                    // Discord's answer is authoritative, except just after a
                    // completion it has not caught up with yet.
                    let recent = entry.finished.is_some_and(|at| at.elapsed() < COMPLETION_GRACE);
                    entry.done = done || (entry.done && recent);
                    // A quest finished elsewhere needs nothing more.
                    if entry.done {
                        entry.wanted = None;
                    }
                    entry
                }
                None => Entry::new(quest, now),
            };
            entries.insert(entry.quest.id.clone(), entry);
        }
        runtime.entries = entries;
        if auto {
            runtime.want_all();
        }
    }

    /// Sends the next request of the quest whose turn it is, when it is due.
    fn step(&self, account: u64) {
        let quest = {
            let runtime = self.runtime.lock().unwrap_or_else(PoisonError::into_inner);
            let now = Instant::now();
            if runtime.resume.is_some_and(|resume| now < resume) {
                return;
            }
            let Some(entry) = runtime.runner().and_then(|id| runtime.entries.get(id)) else {
                return;
            };
            if entry.next > now {
                return;
            }
            entry.quest.clone()
        };
        let outcome = if quest.enrolled_at.is_none() {
            self.enroll(account, &quest)
        } else {
            match &quest.kind {
                Kind::Video => self.video(account, &quest),
                Kind::Play { .. } | Kind::Stream => self.heartbeat(account, &quest),
                Kind::Achievement { application } => self.achievement(account, &quest, application),
            }
        };
        self.apply(&quest, outcome);
    }

    fn enroll(&self, account: u64, quest: &Quest) -> Result<Step, Failure> {
        let status = self.api(
            account,
            "POST",
            &format!("/quests/{}/enroll", quest.id),
            json!({ "location": ENROLL_LOCATION }),
        )?;
        let enrolled = status["enrolled_at"]
            .as_str()
            .and_then(quest::parse_time)
            .unwrap_or_else(quest::now_unix);
        Ok(Step::Enrolled(enrolled))
    }

    /// Reports how far the video has played: never past real time since
    /// the quest was accepted, and at most one report every few seconds.
    fn video(&self, account: u64, quest: &Quest) -> Result<Step, Failure> {
        let enrolled = quest.enrolled_at.unwrap_or_else(quest::now_unix);
        let played = (quest::now_unix() - enrolled) as f64;
        let allowed = (played + VIDEO_LEAD).min(quest.target);
        // At the end, the last report is sent again: Discord sometimes
        // completes a quest only on the report after it.
        if allowed <= quest.progress && quest.progress < quest.target {
            return Ok(Step::Wait(between(VIDEO_EVERY)));
        }
        let finishing = allowed >= quest.target;
        let reported = if finishing { quest.target } else { allowed - jitter() };
        let status = self.api(
            account,
            "POST",
            &format!("/quests/{}/video-progress", quest.id),
            json!({ "timestamp": reported }),
        )?;
        if status["completed_at"].is_string() {
            return Ok(Step::Done);
        }
        Ok(Step::Progress(reported, between(VIDEO_EVERY)))
    }

    fn heartbeat(&self, account: u64, quest: &Quest) -> Result<Step, Failure> {
        let terminal = quest.progress >= quest.target;
        let by_application = |application: &str| {
            json!({ "application_id": application, "terminal": terminal })
        };
        let by_call = |channel: &str| {
            json!({ "stream_key": format!("call:{channel}:1"), "terminal": terminal })
        };
        // The heartbeat the task expects first, then the other form.
        let mut bodies = Vec::new();
        match &quest.kind {
            Kind::Play { application } => bodies.push(by_application(application)),
            Kind::Stream => {
                bodies.push(by_call(&self.dm_channel(account)?));
                if let Some(application) = &quest.application {
                    bodies.push(by_application(application));
                }
            }
            Kind::Video | Kind::Achievement { .. } => unreachable!("not a heartbeat quest"),
        }
        let path = format!("/quests/{}/heartbeat", quest.id);
        let mut result = Err(Failure::from("no heartbeat was sent"));
        for (index, body) in bodies.into_iter().enumerate() {
            if index > 0 {
                std::thread::sleep(between(BETWEEN_STEPS));
            }
            result = self.api(account, "POST", &path, body);
            // A limit is waited out, not answered with the other form.
            if result.as_ref().is_ok() || result.as_ref().is_err_and(|failure| failure.retry_after.is_some()) {
                break;
            }
        }
        let status = result?;
        let progress = status["progress"][&quest.task]["value"]
            .as_f64()
            .unwrap_or(quest.progress);
        if status["completed_at"].is_string() || (terminal && progress >= quest.target) {
            return Ok(Step::Done);
        }
        Ok(Step::Progress(progress, between(HEARTBEAT_EVERY)))
    }

    /// Authorizes the activity's app, reports the achievement to the
    /// activity's server through Discord's proxy, then removes the app's
    /// authorization again, pausing between the steps.
    fn achievement(&self, account: u64, quest: &Quest, application: &str) -> Result<Step, Failure> {
        let authorized = self.api(
            account,
            "POST",
            &format!(
                "/oauth2/authorize?client_id={application}&response_type=code&scope=identify%20applications.entitlements&state="
            ),
            json!({ "authorize": true }),
        )?;
        let code = authorized["location"]
            .as_str()
            .and_then(|location| location.split_once("code="))
            .map(|(_, rest)| rest.split('&').next().unwrap_or_default().to_owned())
            .filter(|code| !code.is_empty())
            .ok_or("Discord did not authorize the activity")?;
        std::thread::sleep(between(BETWEEN_STEPS));
        // The ticket lets the request through the activity's proxy like the
        // activity itself; some activities work without one.
        let ticket = self
            .api(account, "POST", &format!("/applications/{application}/proxy-ticket"), json!({}))
            .ok()
            .and_then(|value| value["ticket"].as_str().map(str::to_owned));
        let with_ticket = |mut body: Value| {
            if let Some(ticket) = &ticket {
                body["proxyTicket"] = json!(ticket);
            }
            body
        };
        let result = (|| {
            std::thread::sleep(between(BETWEEN_STEPS));
            let session = self.api(
                account,
                "POST",
                &format!("/activity/{application}/authorize"),
                with_ticket(json!({ "questId": quest.id, "payload": { "code": code } })),
            )?;
            let token = session["token"]
                .as_str()
                .ok_or("the activity did not accept the authorization")?;
            std::thread::sleep(between(BETWEEN_STEPS));
            self.api(
                account,
                "POST",
                &format!("/activity/{application}/progress"),
                with_ticket(json!({
                    "questId": quest.id,
                    "token": token,
                    "payload": { "progress": quest.target.ceil() as u64 },
                })),
            )
        })();
        std::thread::sleep(between(BETWEEN_STEPS));
        self.deauthorize(account, application);
        result.map(|_| Step::Done)
    }

    /// Removes the newest authorization of `application`, which the
    /// achievement flow created.
    fn deauthorize(&self, account: u64, application: &str) {
        let Ok(tokens) = self.api(account, "GET", "/oauth2/tokens", Value::Null) else {
            return;
        };
        let newest = tokens.as_array().and_then(|tokens| {
            tokens
                .iter()
                .filter(|token| token["application"]["id"].as_str() == Some(application))
                .filter_map(|token| token["id"].as_str())
                .max_by_key(|id| id.parse::<u64>().unwrap_or(0))
        });
        if let Some(id) = newest {
            std::thread::sleep(between(BETWEEN_STEPS));
            let _ = self.api(account, "DELETE", &format!("/oauth2/tokens/{id}"), Value::Null);
        }
    }

    fn dm_channel(&self, account: u64) -> Result<String, Failure> {
        if let Some(dm) = self.runtime.lock().unwrap_or_else(PoisonError::into_inner).dm.clone() {
            return Ok(dm);
        }
        let channels = self.api(account, "GET", "/users/@me/channels", Value::Null)?;
        let dm = channels
            .as_array()
            .and_then(|list| list.iter().find_map(|channel| channel["id"].as_str()))
            .ok_or("stream quests need at least one DM conversation")?
            .to_owned();
        self.runtime.lock().unwrap_or_else(PoisonError::into_inner).dm = Some(dm.clone());
        Ok(dm)
    }

    fn apply(&self, quest: &Quest, outcome: Result<Step, Failure>) {
        let mut finished = false;
        {
            let mut runtime = self.runtime.lock().unwrap_or_else(PoisonError::into_inner);
            let now = Instant::now();
            let Some(entry) = runtime.entries.get_mut(&quest.id) else {
                return;
            };
            let mut ended = false;
            match outcome {
                Ok(Step::Enrolled(at)) => {
                    entry.quest.enrolled_at = Some(at);
                    entry.next = now + between(AFTER_ACCEPTING);
                    entry.failures = 0;
                }
                Ok(Step::Wait(delay)) => entry.next = now + delay,
                Ok(Step::Progress(progress, delay)) => {
                    // A heartbeat that counts nothing, or a video's last
                    // report sent again, makes no progress.
                    let counted = matches!(entry.quest.kind, Kind::Video) && progress < entry.quest.target;
                    if !counted && progress <= entry.quest.progress {
                        entry.stalls += 1;
                    } else {
                        entry.stalls = 0;
                    }
                    entry.quest.progress = entry.quest.progress.max(progress);
                    entry.next = now + delay;
                    entry.failures = 0;
                    if entry.stalls >= MAX_STALLS {
                        entry.error = Some("Discord is not counting progress for this quest".into());
                        ended = true;
                    }
                }
                Ok(Step::Done) => {
                    entry.quest.progress = entry.quest.target;
                    entry.done = true;
                    entry.wanted = None;
                    entry.finished = Some(now);
                    finished = true;
                    ended = true;
                }
                Err(failure) => {
                    entry.failures += 1;
                    let backoff = BACKOFF * 2u32.pow(entry.failures.saturating_sub(1).min(4));
                    entry.next = now + failure.retry_after.map_or(backoff, |wait| wait.max(BACKOFF));
                    if entry.failures >= MAX_FAILURES {
                        entry.error = Some(failure.text);
                        ended = true;
                    }
                }
            }
            if ended {
                runtime.resume = Some(now + between(BETWEEN_QUESTS));
            }
        }
        if finished {
            self.host.log(LogLevel::INFO, &format!("completed quest {}", quest.name));
            if self.pref(Pref::Notify) {
                let _ = self.quests.notify(
                    "Quest complete",
                    &format!("{} is done. Claim the reward in Discord's Quests page.", quest.name),
                    "",
                    0,
                );
            }
        }
    }

    fn event(&self, id: &str, value: u8) {
        let pressed = id
            .strip_prefix(COMPLETE)
            .map(|quest| (quest, true))
            .or_else(|| id.strip_prefix(STOP).map(|quest| (quest, false)));
        if let Some((quest, start)) = pressed {
            let _work = self.work.lock().unwrap_or_else(PoisonError::into_inner);
            let mut runtime = self.runtime.lock().unwrap_or_else(PoisonError::into_inner);
            let running = runtime.runner() == Some(quest);
            if start {
                runtime.want(quest);
                if let Some(entry) = runtime.entries.get_mut(quest) {
                    entry.next = entry.next.min(Instant::now());
                }
            } else if let Some(entry) = runtime.entries.get_mut(quest) {
                entry.wanted = None;
                entry.held = true;
                if running {
                    runtime.resume = Some(Instant::now() + between(BETWEEN_QUESTS));
                }
            }
            drop(runtime);
            self.rerender();
            return;
        }
        let Some(pref) = Pref::ALL.into_iter().find(|pref| pref.id() == id) else {
            return;
        };
        let value = value != 0;
        let applied = match pref {
            Pref::HideBar => self.quests.hide_bar(value),
            _ => Ok(()),
        };
        if applied.and_then(|()| self.save(pref, value)).is_ok() {
            self.prefs.lock().unwrap_or_else(PoisonError::into_inner).insert(pref, value);
            if pref == Pref::Auto {
                let _work = self.work.lock().unwrap_or_else(PoisonError::into_inner);
                let mut runtime = self.runtime.lock().unwrap_or_else(PoisonError::into_inner);
                if value {
                    runtime.want_all();
                } else {
                    // The quest running now finishes; the rest wait for Complete.
                    let running = runtime.runner().map(str::to_owned);
                    for entry in runtime.entries.values_mut() {
                        if Some(&entry.quest.id) != running.as_ref() {
                            entry.wanted = None;
                        }
                    }
                }
            }
        } else if pref == Pref::HideBar {
            let _ = self.quests.hide_bar(self.pref(pref));
        }
        self.rerender();
    }
}

/// What one request achieved.
enum Step {
    Enrolled(i64),
    Wait(Duration),
    Progress(f64, Duration),
    Done,
}

/// Where a quest stands, for its row and its tile's button.
#[derive(Debug, PartialEq, Eq)]
enum State {
    Done,
    Failed,
    Idle,
    Queued,
    Starting,
    Running,
}

fn state(runtime: &Runtime, entry: &Entry) -> State {
    if entry.done {
        State::Done
    } else if entry.error.is_some() {
        State::Failed
    } else if entry.wanted.is_none() {
        State::Idle
    } else if runtime.runner() != Some(entry.quest.id.as_str()) {
        State::Queued
    } else if entry.quest.enrolled_at.is_none() {
        State::Starting
    } else {
        State::Running
    }
}

fn percent(quest: &Quest) -> u32 {
    (quest.progress / quest.target * 100.0).clamp(0.0, 99.0) as u32
}

/// The buttons on Quest Home's tiles: each unfinished quest's quest ID,
/// label and action. A finished quest keeps Discord's own button, which
/// claims the reward.
fn tiles(runtime: &Runtime) -> Vec<(String, String, String)> {
    runtime
        .entries
        .values()
        .filter_map(|entry| {
            let id = &entry.quest.id;
            let (label, action) = match state(runtime, entry) {
                State::Done => return None,
                State::Failed => ("Retry".to_owned(), COMPLETE),
                State::Idle => ("Complete".to_owned(), COMPLETE),
                State::Queued => ("Queued · Cancel".to_owned(), STOP),
                State::Starting => ("Starting · Stop".to_owned(), STOP),
                State::Running => (format!("{}% · Stop", percent(&entry.quest)), STOP),
            };
            Some((id.clone(), label, format!("{action}{id}")))
        })
        .collect()
}

/// The rows under Quests: where loading stands, then each quest with the
/// button that starts or stops it.
fn rows(runtime: &Runtime) -> Vec<Row> {
    let text = |title: &str, subtitle: &str| Row::Text {
        title: title.to_owned(),
        subtitle: subtitle.to_owned(),
    };
    let mut rows = Vec::new();
    if runtime.account.is_none() {
        rows.push(text("Waiting for Discord to sign in", ""));
    } else if let Some(error) = &runtime.fetch_error {
        rows.push(text("Couldn't load your quests", error));
    } else if runtime.fetched.is_none() {
        rows.push(text("Loading…", ""));
    } else if runtime.entries.is_empty() {
        rows.push(text("No quests right now", ""));
    }
    for entry in runtime.entries.values() {
        let quest = &entry.quest;
        let progress = quest::format_progress(quest);
        let reward = if quest.reward.is_empty() { String::new() } else { format!(" · {}", quest.reward) };
        let subtitle = |state: &str| format!("{} · {state}{reward}", quest.kind.label());
        let button = |prefix: &str, state: &str, label| Row::Button {
            id: format!("{prefix}{}", quest.id),
            title: quest.name.clone(),
            subtitle: subtitle(state),
            label,
        };
        rows.push(match state(runtime, entry) {
            State::Done => text(&quest.name, &subtitle("Done · claim it in Quests")),
            State::Failed => button(COMPLETE, &format!("Stopped · {}", entry.error.as_deref().unwrap_or_default()), "Retry"),
            State::Idle => button(COMPLETE, &progress, "Complete"),
            State::Queued => button(STOP, &format!("{progress} · queued"), "Cancel"),
            State::Starting => button(STOP, "Starting…", "Stop"),
            State::Running => button(STOP, &format!("{progress} · completing"), "Stop"),
        });
    }
    rows
}

/// A few bits of noise from the clock, for pauses and reports that are
/// not exact multiples of each other.
fn noise() -> u64 {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.as_nanos() as u64);
    // splitmix64's finalizer.
    let mut z = nanos.wrapping_add(0x9e37_79b9_7f4a_7c15);
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^ (z >> 31)
}

/// Up to a second.
fn jitter() -> f64 {
    (noise() % 1000) as f64 / 1000.0
}

/// A duration from `low` to `high`.
fn between((low, high): (Duration, Duration)) -> Duration {
    let span = high.saturating_sub(low).as_millis() as u64;
    low + Duration::from_millis(if span == 0 { 0 } else { noise() % (span + 1) })
}

impl Plugin for Questify {
    fn new(host: Host) -> Result<Self, Status> {
        let stored = host.storage()?.begin_read(NAMESPACE)?;
        let mut prefs = BTreeMap::new();
        for pref in Pref::ALL {
            let value = stored
                .get(pref.id().as_bytes())?
                .map_or(pref.default(), |bytes| bytes.as_slice() == [1]);
            prefs.insert(pref, value);
        }
        drop(stored);
        Ok(Self {
            shared: Arc::new(Shared {
                host,
                settings: host.settings()?,
                quests: host.quests()?,
                prefs: Mutex::new(prefs),
                runtime: Mutex::new(Runtime::default()),
                work: Mutex::new(()),
                planned: AtomicU64::new(0),
            }),
        })
    }

    fn start(&mut self) -> Result<(), Status> {
        let shared = &self.shared;
        shared
            .settings
            .publish_page("Questify", "Completes the Quests you pick, one at a time.")?;
        shared.publish();
        // SAFETY: the plugin instance, and the Arc in it, outlive the
        // registration; the host drains events before dropping it.
        unsafe {
            shared
                .settings
                .set_handler(Some(on_action), (&raw const self.shared).cast_mut().cast())?;
        }
        if let Err(status) = shared.quests.hide_bar(shared.pref(Pref::HideBar)) {
            shared.host.log(LogLevel::WARN, &format!("the Quest Bar cannot be hidden: status {status}"));
        }
        shared.plan(Duration::from_millis(500))
    }
}

unsafe extern "C" fn on_action(
    user: *mut c_void,
    id: protoncord_phoenix_api::PcStr,
    _: u64,
    value: u8,
) {
    let _ = std::panic::catch_unwind(|| {
        // SAFETY: the user pointer is the plugin's `Arc<Shared>`.
        let shared = unsafe { &*user.cast::<Arc<Shared>>() };
        if let Ok(id) = unsafe { id.as_str() } {
            shared.event(id, value);
            // A quest asked for begins at once.
            let _ = shared.plan(Duration::ZERO);
        }
    });
}

export_plugin! {
    type: Questify,
    id: "protonncord.questify",
    name: "Questify",
    version: "0.4.10",
    capabilities: ["quests", "settings", "storage", "tasks"]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(id: &str, enrolled: bool) -> Entry {
        let mut entry = Entry::new(
            Quest {
                id: id.to_owned(),
                name: format!("Quest {id}"),
                reward: "700 Orbs".to_owned(),
                kind: Kind::Video,
                task: "WATCH_VIDEO".to_owned(),
                target: 900.0,
                progress: 120.0,
                enrolled_at: enrolled.then_some(1),
                completed: false,
                application: None,
            },
            Instant::now(),
        );
        entry.next = Instant::now();
        entry
    }

    fn signed_in(entries: Vec<Entry>) -> Runtime {
        Runtime {
            account: Some(1),
            fetched: Some(Instant::now()),
            entries: entries.into_iter().map(|entry| (entry.quest.id.clone(), entry)).collect(),
            ..Runtime::default()
        }
    }

    fn button(row: &Row) -> (&str, &str, &str) {
        match row {
            Row::Button { id, subtitle, label, .. } => (id, subtitle, label),
            Row::Text { title, .. } => panic!("{title} has no button"),
        }
    }

    const A: &str = "100000000000000001";
    const B: &str = "100000000000000002";
    const C: &str = "100000000000000003";

    #[test]
    fn a_quest_waits_for_complete() {
        let runtime = signed_in(vec![entry(A, false)]);
        let rows = rows(&runtime);
        assert_eq!(rows.len(), 1);
        assert_eq!(button(&rows[0]), ("complete:100000000000000001", "Video · 2:00 / 15:00 · 700 Orbs", "Complete"));
        assert_eq!(tiles(&runtime), [(A.to_owned(), "Complete".to_owned(), format!("complete:{A}"))]);
        assert_eq!(runtime.runner(), None);
        assert_eq!(runtime.wait(), IDLE);
        assert_eq!(Runtime::default().wait(), SIGN_IN);
    }

    #[test]
    fn quests_run_one_at_a_time_in_the_order_they_were_asked_for() {
        let mut runtime = signed_in(vec![entry(A, false), entry(B, true), entry(C, true)]);
        runtime.want(C);
        runtime.want(A);
        runtime.want(C);
        assert_eq!(runtime.runner(), Some(C));
        assert_eq!(runtime.wait(), TICK);
        let tiles = tiles(&runtime);
        assert_eq!(tiles[0], (A.to_owned(), "Queued · Cancel".to_owned(), format!("stop:{A}")));
        assert_eq!(tiles[1], (B.to_owned(), "Complete".to_owned(), format!("complete:{B}")));
        assert_eq!(tiles[2], (C.to_owned(), "13% · Stop".to_owned(), format!("stop:{C}")));
        // When it finishes, the next one asked for runs.
        runtime.entries.get_mut(C).unwrap().done = true;
        assert_eq!(runtime.runner(), Some(A));
        assert_eq!(state(&runtime, &runtime.entries[A]), State::Starting);
    }

    #[test]
    fn a_failed_quest_lets_the_next_run_and_can_be_retried() {
        let mut runtime = signed_in(vec![entry(A, true), entry(B, true)]);
        runtime.want(A);
        runtime.want(B);
        runtime.entries.get_mut(A).unwrap().error = Some("HTTP 403: nope".into());
        assert_eq!(runtime.runner(), Some(B));
        let rows = rows(&runtime);
        assert_eq!(button(&rows[0]), ("complete:100000000000000001", "Video · Stopped · HTTP 403: nope · 700 Orbs", "Retry"));
        assert_eq!(button(&rows[1]), ("stop:100000000000000002", "Video · 2:00 / 15:00 · completing · 700 Orbs", "Stop"));
        // Retry clears the error and puts it back in the queue, keeping its place.
        runtime.want(A);
        assert_eq!(runtime.runner(), Some(A));
    }

    #[test]
    fn complete_automatically_skips_quests_stopped_by_hand() {
        let mut held = entry(B, false);
        held.held = true;
        let mut done = entry(C, true);
        done.done = true;
        let mut runtime = signed_in(vec![entry(A, false), held, done]);
        runtime.want_all();
        assert!(runtime.entries[A].wanted.is_some());
        assert!(runtime.entries[B].wanted.is_none());
        assert!(runtime.entries[C].wanted.is_none());
    }

    #[test]
    fn a_finished_quest_keeps_discords_button() {
        let mut done = entry(A, true);
        done.done = true;
        let runtime = signed_in(vec![done]);
        assert!(matches!(&rows(&runtime)[0], Row::Text { subtitle, .. } if subtitle == "Video · Done · claim it in Quests · 700 Orbs"));
        assert!(tiles(&runtime).is_empty());
    }

    #[test]
    fn pauses_fall_in_their_range() {
        for _ in 0..100 {
            let pause = between(BETWEEN_QUESTS);
            assert!((BETWEEN_QUESTS.0..=BETWEEN_QUESTS.1).contains(&pause));
        }
        assert_eq!(between((Duration::from_secs(3), Duration::from_secs(3))), Duration::from_secs(3));
    }

    #[test]
    fn button_ids_and_labels_fit_the_host() {
        // The host takes IDs of 1 to 64 printable ASCII bytes, and tile
        // labels of 1 to 32 characters.
        let id = format!("{COMPLETE}{}", u64::MAX);
        assert!(id.len() <= 64 && id.bytes().all(|byte| byte.is_ascii_graphic()));
        for label in ["Queued · Cancel", "Starting · Stop", "99% · Stop", "Complete", "Retry"] {
            assert!(label.chars().count() <= 32);
        }
    }
}
