//! ClearURLs: Vencord's plugin of the same name for Phoenix. Links in the
//! messages you send and edit lose their tracking, by the ClearURLs
//! project's rules, fetched once a day.

mod rules;

use protoncord_phoenix_api::{Host, LogLevel, Plugin, Request, Status, TaskHandle, TimerAction, export_plugin};
use protonncord_plugin_kit::edit_content;
use rules::Rules;
use std::{
    sync::{Arc, PoisonError, RwLock},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

const CATALOGUE_URL: &str = "https://raw.githubusercontent.com/ClearURLs/Rules/master/data.min.json";
/// The largest catalogue accepted; it is about 100 KiB.
const MAX_CATALOGUE: usize = 8 << 20;
/// How often the timer looks: a failed fetch is tried again this soon.
const TICK: Duration = Duration::from_secs(60 * 60);
/// How old a catalogue gets before it is fetched again.
const REFRESH_AFTER: u64 = 24 * 60 * 60 - 5 * 60;
/// Where the last good catalogue is kept.
const NAMESPACE: &str = "catalogue";
const KEY_JSON: &str = "json";
const KEY_FETCHED: &str = "fetched";

struct Shared {
    host: Host,
    rules: RwLock<Arc<Rules>>,
}

struct ClearUrls {
    shared: Arc<Shared>,
    timer: Option<TaskHandle>,
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |since| since.as_secs())
}

impl Shared {
    fn log(&self, level: LogLevel, message: &str) {
        self.host.log(level, &format!("ClearURLs: {message}"));
    }

    fn rules(&self) -> Arc<Rules> {
        Arc::clone(&self.rules.read().unwrap_or_else(PoisonError::into_inner))
    }

    /// Uses the catalogue `json`, or says why not.
    fn install(&self, json: &[u8]) -> Result<(), String> {
        let rules = Arc::new(Rules::parse(json)?);
        *self.rules.write().unwrap_or_else(PoisonError::into_inner) = rules;
        Ok(())
    }

    /// The catalogue kept from last time, and when it was fetched.
    fn cached(&self) -> Result<Option<(Vec<u8>, u64)>, Status> {
        let read = self.host.storage()?.begin_read(NAMESPACE)?;
        let (Some(json), Some(fetched)) = (read.get(KEY_JSON)?, read.get(KEY_FETCHED)?) else { return Ok(None) };
        let fetched = fetched.try_into().map_or(0, u64::from_le_bytes);
        Ok(Some((json, fetched)))
    }

    fn save(&self, json: &[u8], fetched: u64) -> Result<(), Status> {
        let mut write = self.host.storage()?.begin_write(NAMESPACE)?;
        write.put(KEY_JSON, json)?;
        write.put(KEY_FETCHED, fetched.to_le_bytes())?;
        write.commit()
    }

    fn fetch(&self) -> Result<Vec<u8>, String> {
        let request = Request { max_response: MAX_CATALOGUE, ..Request::get(CATALOGUE_URL) };
        let net = self.host.net().map_err(|status| format!("no network access ({status:?})"))?;
        match net.request(&request) {
            Ok((200, body)) => Ok(body),
            Ok((status, _)) => Err(format!("the server answered {status}")),
            Err(status) => Err(format!("the request failed ({status:?})")),
        }
    }
}

/// What the timer remembers between ticks.
#[derive(Default)]
struct Refresh {
    started: bool,
    fetched: u64,
    failing: bool,
}

/// Whether a catalogue of `fetched` is to be fetched again at `now`. One
/// from later than now was fetched with the clock set wrong.
fn is_old(fetched: u64, now: u64) -> bool {
    now.checked_sub(fetched).is_none_or(|age| age >= REFRESH_AFTER)
}

impl Refresh {
    fn tick(&mut self, shared: &Shared) {
        if !std::mem::replace(&mut self.started, true) {
            match shared.cached() {
                Ok(Some((json, fetched))) => match shared.install(&json) {
                    Ok(()) => self.fetched = fetched,
                    Err(error) => shared.log(LogLevel::WARN, &format!("the saved rules are unusable: {error}")),
                },
                Ok(None) => {}
                Err(status) => shared.log(LogLevel::WARN, &format!("could not read the saved rules ({status:?})")),
            }
        }
        let now = now();
        if !is_old(self.fetched, now) {
            return;
        }
        let outcome = shared.fetch().and_then(|json| {
            shared.install(&json)?;
            if let Err(status) = shared.save(&json, now) {
                shared.log(LogLevel::WARN, &format!("could not save the rules ({status:?})"));
            }
            self.fetched = now;
            Ok(())
        });
        match outcome {
            Ok(()) => self.failing = false,
            Err(error) => {
                if !self.failing {
                    shared.log(LogLevel::WARN, &format!("could not load the rules: {error}"));
                }
                self.failing = true;
            }
        }
    }
}

impl Plugin for ClearUrls {
    fn new(host: Host) -> Result<Self, Status> {
        Ok(Self { shared: Arc::new(Shared { host, rules: RwLock::new(Arc::new(Rules::built_in())) }), timer: None })
    }

    fn start(&mut self) -> Result<(), Status> {
        let shared = &self.shared;
        shared.host.settings()?.publish_page("ClearURLs", "Removes tracking from links in the messages you send.")?;
        let hooked = Arc::clone(shared);
        shared.host.send_hooks()?.set(move |outgoing| {
            if !outgoing.body.contains("://") {
                return None;
            }
            let rules = hooked.rules();
            edit_content(outgoing.body, |content| Some(rules.clean_text(content)))
        })?;
        let ticked = Arc::clone(shared);
        let mut refresh = Refresh::default();
        self.timer = Some(shared.host.tasks()?.every(Duration::ZERO, TICK, move || {
            refresh.tick(&ticked);
            TimerAction::Continue
        })?);
        Ok(())
    }

    fn stop(&mut self) -> Result<(), Status> {
        self.timer = None;
        Ok(())
    }
}

export_plugin! {
    type: ClearUrls,
    id: "protonncord.clear-urls",
    name: "ClearURLs",
    version: "0.1.0",
    capabilities: ["send", "net", "tasks", "storage", "settings"]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rules_are_fetched_once_a_day() {
        assert!(is_old(0, 1_796_342_400));
        assert!(!is_old(1_796_342_400, 1_796_342_400 + 3600));
        assert!(is_old(1_796_342_400, 1_796_342_400 + 24 * 60 * 60));
        assert!(is_old(1_796_342_400, 1_796_000_000));
    }
}
