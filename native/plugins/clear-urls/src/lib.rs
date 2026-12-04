//! ClearURLs: Vencord's plugin of the same name for Phoenix. Links in the
//! messages you send and edit lose their tracking, by the ClearURLs
//! project's rules, fetched at start and once a day after.

mod rules;

use protoncord_phoenix_api::{
    Host, LogLevel, PcStr, Plugin, Status, TaskHandle, TimerAction, export_plugin,
    Request,
    options::{Opt, Options, Row},
};
use protonncord_plugin_kit::edit_content;
use rules::Rules;
use std::{
    ffi::c_void,
    sync::{Arc, PoisonError, RwLock},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

const CATALOGUE_URL: &str = "https://raw.githubusercontent.com/ClearURLs/Rules/master/data.min.json";
/// The largest catalogue accepted; it is about 200 KiB.
const MAX_CATALOGUE: usize = 8 << 20;
/// How often the timer looks: a failed fetch is tried again this soon.
const TICK: Duration = Duration::from_secs(60 * 60);
/// How old a catalogue gets before it is fetched again.
const REFRESH_AFTER: u64 = 24 * 60 * 60 - 5 * 60;
/// Where the last good catalogue is kept.
const NAMESPACE: &str = "catalogue";
const KEY_JSON: &str = "json";
const KEY_FETCHED: &str = "fetched";

const OPTIONS: &[Opt] = &[
    Opt::section("Cleaning", ""),
    Opt::switch("edits", "Clean edits", "As well as new messages", true),
];

/// The rules in use and where they came from.
struct Loaded {
    rules: Arc<Rules>,
    /// When the catalogue was fetched, in seconds since 1970; `None` for
    /// the built-in rules.
    fetched: Option<u64>,
}

struct Shared {
    host: Host,
    options: Arc<Options>,
    loaded: RwLock<Loaded>,
}

struct ClearUrls {
    shared: Arc<Shared>,
    timer: Option<TaskHandle>,
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |since| since.as_secs())
}

/// A day as `4 Dec 2026`, in UTC.
fn day(seconds: u64) -> String {
    const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    // Howard Hinnant's days-to-civil.
    let days = (seconds / 86_400) as i64 + 719_468;
    let era = days.div_euclid(146_097);
    let of_era = days.rem_euclid(146_097);
    let year_of_era = (of_era - of_era / 1460 + of_era / 36_524 - of_era / 146_096) / 365;
    let of_year = of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted = (5 * of_year + 2) / 153;
    let day = of_year - (153 * shifted + 2) / 5 + 1;
    let month = if shifted < 10 { shifted + 3 } else { shifted - 9 };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    format!("{day} {} {year}", MONTHS[(month - 1) as usize])
}

/// The "Rules" row's subtitle.
fn rules_shown(count: usize, fetched: Option<u64>) -> String {
    match fetched {
        Some(at) => format!("{count} from ClearURLs, {}", day(at)),
        None => format!("{count} built in, until the ClearURLs list loads"),
    }
}

impl Shared {
    fn log(&self, level: LogLevel, message: &str) {
        self.host.log(level, &format!("ClearURLs: {message}"));
    }

    fn rules(&self) -> Arc<Rules> {
        Arc::clone(&self.loaded.read().unwrap_or_else(PoisonError::into_inner).rules)
    }

    fn show(&self) {
        let shown = {
            let loaded = self.loaded.read().unwrap_or_else(PoisonError::into_inner);
            rules_shown(loaded.rules.count, loaded.fetched)
        };
        let _ = self.options.set_extra(vec![Row::Text { title: "Rules".to_owned(), subtitle: shown }]);
    }

    /// Compiles `json` and uses it, or says why not.
    fn install(&self, json: &[u8], fetched: u64) -> Result<(), String> {
        let rules = Rules::parse(json)?;
        if rules.skipped > 0 {
            self.log(LogLevel::INFO, &format!("{} patterns are not supported and were skipped", rules.skipped));
        }
        *self.loaded.write().unwrap_or_else(PoisonError::into_inner) =
            Loaded { rules: Arc::new(rules), fetched: Some(fetched) };
        self.show();
        Ok(())
    }

    /// The catalogue kept from last time, and when it was fetched.
    fn cached(&self) -> Result<Option<(Vec<u8>, u64)>, Status> {
        let read = self.host.storage()?.begin_read(NAMESPACE)?;
        let (Some(json), Some(fetched)) = (read.get(KEY_JSON)?, read.get(KEY_FETCHED)?) else { return Ok(None) };
        let fetched = fetched.try_into().map_or(0, u64::from_le_bytes);
        Ok(Some((json, fetched)))
    }

    fn save(&self, json: Option<&[u8]>, fetched: u64) -> Result<(), Status> {
        let mut write = self.host.storage()?.begin_write(NAMESPACE)?;
        if let Some(json) = json {
            write.put(KEY_JSON, json)?;
        }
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
    /// The catalogue in use, as fetched, to skip compiling it again.
    json: Vec<u8>,
    fetched: u64,
    failing: bool,
}

impl Refresh {
    fn tick(&mut self, shared: &Shared) {
        let first = !self.started;
        self.started = true;
        if first {
            match shared.cached() {
                Ok(Some((json, fetched))) => match shared.install(&json, fetched) {
                    Ok(()) => (self.json, self.fetched) = (json, fetched),
                    Err(error) => shared.log(LogLevel::WARN, &format!("the saved rules are unusable: {error}")),
                },
                Ok(None) => {}
                Err(status) => shared.log(LogLevel::WARN, &format!("could not read the saved rules ({status:?})")),
            }
        }
        if !first && now().saturating_sub(self.fetched) < REFRESH_AFTER {
            return;
        }
        let fetched = now();
        let outcome = shared.fetch().and_then(|json| {
            if json == self.json {
                // The same rules: only when they were last fetched changes.
                self.fetched = fetched;
                let _ = shared.save(None, fetched);
                shared.loaded.write().unwrap_or_else(PoisonError::into_inner).fetched = Some(fetched);
                shared.show();
                return Ok(());
            }
            shared.install(&json, fetched)?;
            if let Err(status) = shared.save(Some(&json), fetched) {
                shared.log(LogLevel::WARN, &format!("could not save the rules ({status:?})"));
            }
            (self.json, self.fetched) = (json, fetched);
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
        let options = Arc::new(Options::load(host, OPTIONS)?);
        let loaded = RwLock::new(Loaded { rules: Arc::new(Rules::built_in()), fetched: None });
        Ok(Self { shared: Arc::new(Shared { host, options, loaded }), timer: None })
    }

    fn start(&mut self) -> Result<(), Status> {
        let user = (self as *mut Self).cast();
        let shared = &self.shared;
        shared.options.publish("ClearURLs", "Removes tracking from links in the messages you send.")?;
        shared.show();
        // SAFETY: the plugin instance outlives the registration; the host
        // drains events before dropping it.
        unsafe { shared.options.settings().set_handler(Some(on_event), user)? };
        let hooked = Arc::clone(shared);
        shared.host.send_hooks()?.set(move |outgoing| {
            if outgoing.message != 0 && !hooked.options.on("edits") {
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

unsafe extern "C" fn on_event(user: *mut c_void, id: PcStr, _channel: u64, value: u8) {
    let _ = std::panic::catch_unwind(|| {
        // SAFETY: the user pointer is the plugin instance.
        let plugin = unsafe { &*user.cast::<ClearUrls>() };
        if let Ok(id) = unsafe { id.as_str() } {
            let _ = plugin.shared.options.handle(id, value);
        }
    });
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
    fn days_are_written_in_full() {
        assert_eq!(day(0), "1 Jan 1970");
        assert_eq!(day(1_796_342_400), "4 Dec 2026");
        assert_eq!(day(951_782_400), "29 Feb 2000");
    }

    #[test]
    fn the_rules_row_says_where_they_came_from() {
        assert_eq!(rules_shown(1234, Some(1_796_342_400)), "1234 from ClearURLs, 4 Dec 2026");
        assert_eq!(rules_shown(80, None), "80 built in, until the ClearURLs list loads");
    }
}
