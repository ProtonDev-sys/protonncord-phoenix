//! Questify: hides the Quest Bar and completes the Discord Quests you pick.
//!
//! Quests are fetched as the signed-in account through the host's quest
//! routes and listed on the plugin's page, each with a Complete button.
//! Nothing is accepted or reported until that button is pressed. Video
//! quests then report watch progress; play, stream and activity quests send
//! heartbeats. Rewards are still claimed in Discord's own Quests page, which
//! may ask for a captcha.

mod quest;

use protoncord_phoenix_api::{
    Host, LogLevel, Plugin, Quests, Settings, SettingsItem, Status, TaskHandle, TimerAction,
    export_plugin,
};
use quest::{Kind, Quest};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    ffi::c_void,
    sync::{Arc, Mutex, PoisonError},
    time::{Duration, Instant},
};

const NAMESPACE: &str = "settings";
const TICK: Duration = Duration::from_secs(2);
const REFETCH: Duration = Duration::from_secs(10 * 60);
const RETRY_FETCH: Duration = Duration::from_secs(60);
/// Video progress may run at most this far ahead of real time since enrolling.
const VIDEO_LEAD: f64 = 10.0;
const VIDEO_STEP: f64 = 7.0;
const HEARTBEAT_EVERY: Duration = Duration::from_secs(30);
/// Consecutive failed requests before a quest is given up until the next fetch.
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
    Notify,
}

impl Pref {
    const ALL: [Self; 2] = [Self::HideBar, Self::Notify];

    fn id(self) -> &'static str {
        match self {
            Self::HideBar => "hide-quest-bar",
            Self::Notify => "notify",
        }
    }

    fn default(self) -> bool {
        !matches!(self, Self::HideBar)
    }

    fn title(self) -> &'static str {
        match self {
            Self::HideBar => "Hide the Quest Bar",
            Self::Notify => "Notifications",
        }
    }

    fn subtitle(self) -> &'static str {
        match self {
            Self::HideBar => "Above your account panel",
            Self::Notify => "When a quest is ready to claim",
        }
    }
}

/// A quest row's button: `complete:<quest>` starts it, `stop:<quest>` stops it.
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
    /// Complete was pressed for it, and Stop has not been since.
    active: bool,
    /// When this session saw it finish.
    finished: Option<Instant>,
    /// Why it stopped, when it failed.
    error: Option<String>,
}

#[derive(Default)]
struct Runtime {
    account: Option<u64>,
    fetched: Option<Instant>,
    fetch_now: bool,
    fetch_error: Option<String>,
    entries: BTreeMap<String, Entry>,
    /// A DM channel for stream heartbeats' keys.
    dm: Option<String>,
    /// What the settings page last showed, to skip identical updates.
    shown: Vec<String>,
}

struct Shared {
    host: Host,
    settings: Settings,
    quests: Quests,
    prefs: Mutex<BTreeMap<Pref, bool>>,
    runtime: Mutex<Runtime>,
    /// Serializes ticks with settings events that change what a tick does.
    work: Mutex<()>,
}

struct Questify {
    shared: Arc<Shared>,
    timer: Option<TaskHandle>,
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

    fn api(&self, account: u64, method: &str, path: &str, body: Value) -> Result<Value, String> {
        let body = if body.is_null() { String::new() } else { body.to_string() };
        let (status, text) = self
            .quests
            .request(account, method, path, &body)
            .map_err(|_| "Discord could not be reached as your account".to_owned())?;
        let value = serde_json::from_str(&text).unwrap_or(Value::Null);
        if (200..300).contains(&status) {
            return Ok(value);
        }
        let message = value["message"].as_str().unwrap_or("request failed");
        Err(format!("HTTP {status}: {message}"))
    }

    fn rerender(&self) {
        self.runtime.lock().unwrap_or_else(PoisonError::into_inner).shown.clear();
        self.publish();
    }

    /// The settings page: the switches, then each quest with its button.
    fn publish(&self) {
        let prefs = self.prefs.lock().unwrap_or_else(PoisonError::into_inner).clone();
        let mut runtime = self.runtime.lock().unwrap_or_else(PoisonError::into_inner);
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
        let mut items = vec![SettingsItem::Section {
            title: "Options",
            subtitle: "",
        }];
        items.extend(Pref::ALL.iter().map(|&pref| SettingsItem::Switch {
            id: pref.id(),
            title: pref.title(),
            subtitle: pref.subtitle(),
            checked: prefs[&pref],
        }));
        items.push(SettingsItem::Section {
            title: "Quests",
            subtitle: "",
        });
        items.push(SettingsItem::Button {
            id: "check",
            title: "Check for quests",
            subtitle: "Every 10 minutes",
            label: "Check now",
        });
        let room = MAX_ITEMS - items.len();
        items.extend(rows.iter().take(room).map(|row| match row {
            Row::Text { title, subtitle } => SettingsItem::Text { title, subtitle },
            Row::Button { id, title, subtitle, label } => SettingsItem::Button { id, title, subtitle, label },
        }));
        let _ = self.settings.set_items(&items);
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
        let now = Instant::now();
        let mut runtime = self.runtime.lock().unwrap_or_else(PoisonError::into_inner);
        runtime.fetch_now = false;
        runtime.fetched = Some(now);
        let quests = match result {
            Ok(value) => {
                runtime.fetch_error = None;
                quest::parse_list(&value, quest::now_unix())
            }
            Err(error) => {
                runtime.fetch_error = Some(error);
                return;
            }
        };
        let mut entries = BTreeMap::new();
        for quest in quests {
            let previous = runtime.entries.remove(&quest.id);
            let done = quest.completed;
            let entry = match previous {
                // Keep local progress: the server's value lags behind ours.
                Some(mut entry) => {
                    entry.quest.enrolled_at = quest.enrolled_at.or(entry.quest.enrolled_at);
                    entry.quest.progress = entry.quest.progress.max(quest.progress);
                    // Discord's answer is authoritative, except just after a
                    // completion it has not caught up with yet.
                    let recent = entry.finished.is_some_and(|at| at.elapsed() < COMPLETION_GRACE);
                    entry.done = done || (entry.done && recent);
                    // A quest finished elsewhere needs nothing more.
                    entry.active &= !entry.done;
                    entry.failures = 0;
                    entry.stalls = 0;
                    entry.error = None;
                    entry
                }
                None => Entry {
                    quest,
                    next: now,
                    failures: 0,
                    stalls: 0,
                    done,
                    active: false,
                    finished: None,
                    error: None,
                },
            };
            entries.insert(entry.quest.id.clone(), entry);
        }
        runtime.entries = entries;
    }

    /// Sends at most one request per started quest that is due.
    fn step(&self, account: u64) {
        let due: Vec<Quest> = {
            let runtime = self.runtime.lock().unwrap_or_else(PoisonError::into_inner);
            let now = Instant::now();
            runtime
                .entries
                .values()
                .filter(|entry| entry.active && !entry.done && entry.error.is_none() && entry.next <= now)
                .map(|entry| entry.quest.clone())
                .collect()
        };
        // Accept one quest per tick: enrollment is rate limited.
        let mut enrolled_one = false;
        for quest in due {
            let outcome = if quest.enrolled_at.is_none() {
                if enrolled_one {
                    continue;
                }
                enrolled_one = true;
                self.enroll(account, &quest)
            } else {
                match &quest.kind {
                    Kind::Video => self.video(account, &quest),
                    Kind::Play { .. } | Kind::Stream => self.heartbeat(account, &quest),
                    Kind::Achievement { application } => {
                        self.achievement(account, &quest, application)
                    }
                }
            };
            self.apply(&quest, outcome);
        }
    }

    fn enroll(&self, account: u64, quest: &Quest) -> Result<Step, String> {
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

    fn video(&self, account: u64, quest: &Quest) -> Result<Step, String> {
        let enrolled = quest.enrolled_at.unwrap_or_else(quest::now_unix);
        let allowed = (quest::now_unix() - enrolled) as f64 + VIDEO_LEAD;
        let next = (quest.progress + VIDEO_STEP).min(quest.target);
        let finishing = next >= quest.target;
        if allowed - quest.progress < VIDEO_STEP && !finishing {
            return Ok(Step::Wait(TICK));
        }
        if finishing && allowed < quest.target {
            return Ok(Step::Wait(TICK));
        }
        let reported = if finishing { quest.target } else { next + jitter() };
        let status = self.api(
            account,
            "POST",
            &format!("/quests/{}/video-progress", quest.id),
            json!({ "timestamp": reported }),
        )?;
        if status["completed_at"].is_string() {
            return Ok(Step::Done);
        }
        if finishing {
            // Discord sometimes completes on the following report.
            return Ok(Step::Progress(quest.target, TICK));
        }
        Ok(Step::Progress(next, TICK))
    }

    fn heartbeat(&self, account: u64, quest: &Quest) -> Result<Step, String> {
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
        let mut result = Err("no heartbeat was sent".to_owned());
        for body in bodies {
            result = self.api(account, "POST", &path, body);
            if result.is_ok() {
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
        Ok(Step::Progress(progress, HEARTBEAT_EVERY))
    }

    /// Authorizes the activity's app, reports the achievement to the
    /// activity's server through Discord's proxy, then removes the app's
    /// authorization again.
    fn achievement(&self, account: u64, quest: &Quest, application: &str) -> Result<Step, String> {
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
            let session = self.api(
                account,
                "POST",
                &format!("/activity/{application}/authorize"),
                with_ticket(json!({ "questId": quest.id, "payload": { "code": code } })),
            )?;
            let token = session["token"]
                .as_str()
                .ok_or("the activity did not accept the authorization")?;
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
            let _ = self.api(account, "DELETE", &format!("/oauth2/tokens/{id}"), Value::Null);
        }
    }

    fn dm_channel(&self, account: u64) -> Result<String, String> {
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

    fn apply(&self, quest: &Quest, outcome: Result<Step, String>) {
        let mut finished = false;
        {
            let mut runtime = self.runtime.lock().unwrap_or_else(PoisonError::into_inner);
            let Some(entry) = runtime.entries.get_mut(&quest.id) else {
                return;
            };
            let now = Instant::now();
            match outcome {
                Ok(Step::Enrolled(at)) => {
                    entry.quest.enrolled_at = Some(at);
                    entry.next = now + TICK;
                    entry.failures = 0;
                }
                Ok(Step::Wait(delay)) => entry.next = now + delay,
                Ok(Step::Progress(progress, delay)) => {
                    let heartbeat = !matches!(entry.quest.kind, Kind::Video);
                    if heartbeat && progress <= entry.quest.progress {
                        entry.stalls += 1;
                    } else {
                        entry.stalls = 0;
                    }
                    entry.quest.progress = entry.quest.progress.max(progress);
                    entry.next = now + delay;
                    entry.failures = 0;
                    if entry.stalls >= MAX_STALLS {
                        entry.error = Some("Discord is not counting progress for this quest".into());
                    }
                }
                Ok(Step::Done) => {
                    entry.quest.progress = entry.quest.target;
                    entry.done = true;
                    entry.active = false;
                    entry.finished = Some(now);
                    finished = true;
                }
                Err(error) => {
                    entry.failures += 1;
                    entry.next = now + HEARTBEAT_EVERY;
                    if entry.failures >= MAX_FAILURES {
                        entry.error = Some(error);
                    }
                }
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
        if id == "check" {
            let _work = self.work.lock().unwrap_or_else(PoisonError::into_inner);
            let mut runtime = self.runtime.lock().unwrap_or_else(PoisonError::into_inner);
            runtime.fetch_now = true;
            for entry in runtime.entries.values_mut() {
                entry.failures = 0;
                entry.error = None;
            }
            drop(runtime);
            self.rerender();
            return;
        }
        let pressed = id
            .strip_prefix(COMPLETE)
            .map(|quest| (quest, true))
            .or_else(|| id.strip_prefix(STOP).map(|quest| (quest, false)));
        if let Some((quest, start)) = pressed {
            let _work = self.work.lock().unwrap_or_else(PoisonError::into_inner);
            let mut runtime = self.runtime.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some(entry) = runtime.entries.get_mut(quest).filter(|entry| !entry.done) {
                entry.active = start;
                if start {
                    entry.next = Instant::now();
                    entry.failures = 0;
                    entry.stalls = 0;
                    entry.error = None;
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

/// The rows under Quests: where loading stands, then each quest with the
/// button that starts or stops it.
fn rows(runtime: &Runtime) -> Vec<Row> {
    let text = |title: &str, subtitle: &str| Row::Text {
        title: title.to_owned(),
        subtitle: subtitle.to_owned(),
    };
    let mut rows = Vec::new();
    if runtime.account.is_none() {
        rows.push(text("Quests", "Waiting for sign-in."));
    } else if let Some(error) = &runtime.fetch_error {
        rows.push(text("Couldn't load your quests", error));
    } else if runtime.fetched.is_none() {
        rows.push(text("Quests", "Loading…"));
    } else if runtime.entries.is_empty() {
        rows.push(text("No quests right now", "Checked every 10 minutes."));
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
        rows.push(if entry.done {
            text(&quest.name, &subtitle("Done · claim it in Quests"))
        } else if let Some(error) = &entry.error {
            button(COMPLETE, &format!("Stopped · {error}"), "Retry")
        } else if !entry.active {
            button(COMPLETE, &progress, "Complete")
        } else if quest.enrolled_at.is_none() {
            button(STOP, "Starting…", "Stop")
        } else {
            button(STOP, &format!("{progress} · completing"), "Stop")
        });
    }
    rows
}

/// Up to a second of noise, so reports are not exact multiples.
fn jitter() -> f64 {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.subsec_nanos());
    f64::from(nanos % 1000) / 1000.0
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
            }),
            timer: None,
        })
    }

    fn start(&mut self) -> Result<(), Status> {
        let shared = &self.shared;
        shared
            .settings
            .publish_page("Questify", "Completes the Quests you pick.")?;
        shared.publish();
        // SAFETY: `shared` outlives the registration; the host drains events
        // before the plugin is dropped.
        unsafe {
            shared
                .settings
                .set_handler(Some(on_action), Arc::as_ptr(shared).cast_mut().cast())?;
        }
        shared.quests.hide_bar(shared.pref(Pref::HideBar))?;
        let ticking = Arc::clone(shared);
        self.timer = Some(shared.host.tasks()?.every(Duration::from_millis(500), TICK, move || {
            ticking.tick();
            TimerAction::Continue
        })?);
        Ok(())
    }

    fn stop(&mut self) -> Result<(), Status> {
        self.timer = None;
        Ok(())
    }
}

unsafe extern "C" fn on_action(
    user: *mut c_void,
    id: protoncord_phoenix_api::PcStr,
    _: u64,
    value: u8,
) {
    let _ = std::panic::catch_unwind(|| {
        // SAFETY: the user pointer is the plugin's shared state.
        let shared = unsafe { &*user.cast::<Shared>() };
        if let Ok(id) = unsafe { id.as_str() } {
            shared.event(id, value);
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
        Entry {
            quest: Quest {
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
            next: Instant::now(),
            failures: 0,
            stalls: 0,
            done: false,
            active: false,
            finished: None,
            error: None,
        }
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

    #[test]
    fn a_quest_waits_for_complete() {
        let runtime = signed_in(vec![entry("100000000000000001", false)]);
        let rows = rows(&runtime);
        assert_eq!(rows.len(), 1);
        assert_eq!(
            button(&rows[0]),
            ("complete:100000000000000001", "Video · 2:00 / 15:00 · 700 Orbs", "Complete")
        );
    }

    #[test]
    fn a_started_quest_can_be_stopped_and_a_failed_one_retried() {
        let mut starting = entry("100000000000000001", false);
        starting.active = true;
        let mut running = entry("100000000000000002", true);
        running.active = true;
        let mut failed = entry("100000000000000003", true);
        failed.active = true;
        failed.error = Some("HTTP 429: slow down".into());
        let rows = rows(&signed_in(vec![starting, running, failed]));
        assert_eq!(button(&rows[0]), ("stop:100000000000000001", "Video · Starting… · 700 Orbs", "Stop"));
        assert_eq!(
            button(&rows[1]),
            ("stop:100000000000000002", "Video · 2:00 / 15:00 · completing · 700 Orbs", "Stop")
        );
        assert_eq!(
            button(&rows[2]),
            ("complete:100000000000000003", "Video · Stopped · HTTP 429: slow down · 700 Orbs", "Retry")
        );
    }

    #[test]
    fn a_finished_quest_has_no_button() {
        let mut done = entry("100000000000000001", true);
        done.done = true;
        let rows = rows(&signed_in(vec![done]));
        assert!(matches!(&rows[0], Row::Text { subtitle, .. } if subtitle == "Video · Done · claim it in Quests · 700 Orbs"));
    }

    #[test]
    fn button_ids_fit_the_host() {
        // The host takes IDs of 1 to 64 printable ASCII bytes.
        let id = format!("{COMPLETE}{}", u64::MAX);
        assert!(id.len() <= 64 && id.bytes().all(|byte| byte.is_ascii_graphic()));
    }
}
