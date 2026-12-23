//! BetterSessions: Vencord's plugin of the same name for Phoenix, its
//! alerts part. Every ten minutes it reads the devices signed in to the
//! account (`protoncord.account`'s `sessions`), and a device it has not
//! seen before gets a notification. The first check of an account only
//! learns them.
//!
//! It only reads: no device is ever signed out, and nothing is renamed.
//! Which devices it has seen is kept in its storage, by Discord's hash of
//! each session; their places are never logged.

use protoncord_phoenix_api::{Host, LogLevel, Plugin, Status, export_plugin};
use protonncord_plugin_kit::serde_json::{self, Value};
use std::{collections::BTreeSet, time::Duration};

const NAME: &str = "BetterSessions";
const DESCRIPTION: &str = "Notifies you when a new device signs in to your account.";
/// Where the hashes of the sessions seen are kept.
const NAMESPACE: &str = "sessions";
/// How often the devices are read once a read worked.
const EVERY: Duration = Duration::from_secs(10 * 60);
/// How soon to try again when Phoenix has not signed in yet, or Discord
/// did not answer.
const RETRY: Duration = Duration::from_secs(30);
/// At most this many notifications at once; the last says how many more.
const SHOWN: usize = 3;

/// A device signed in to the account.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Session {
    hash: String,
    /// `Windows · Discord Client · Place`, from what Discord gives.
    about: String,
}

/// The sessions in Discord's answer to `GET /auth/sessions`.
fn sessions(answer: &Value) -> Vec<Session> {
    answer["user_sessions"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|session| {
            let hash = session["id_hash"].as_str().filter(|hash| !hash.is_empty() && hash.len() <= 128)?;
            let info = &session["client_info"];
            let about: Vec<&str> = ["os", "platform", "location"]
                .iter()
                .filter_map(|key| info[*key].as_str().map(str::trim).filter(|text| !text.is_empty()))
                .collect();
            let about = if about.is_empty() { "A device Discord does not name".to_owned() } else { about.join(" · ") };
            Some(Session { hash: hash.to_owned(), about })
        })
        .collect()
}

/// The notifications for `new` sessions: one each, up to `SHOWN`, the last
/// counting the rest.
fn notifications(new: &[&Session]) -> Vec<(String, String)> {
    let mut shown: Vec<(String, String)> =
        new.iter().take(SHOWN).map(|session| ("New sign-in to your account".to_owned(), session.about.clone())).collect();
    if new.len() > SHOWN
        && let Some(last) = shown.last_mut()
    {
        last.1 = format!("{} and {} more", last.1, new.len() - SHOWN);
    }
    shown
}

struct BetterSessions {
    host: Host,
}

/// The sessions of `now` that are new, or `None` when none of them was seen
/// before. Phoenix's own is always among an account's, so that is an account
/// not checked before, the first or another signed in to: its devices are
/// only learned.
fn new<'a>(now: &'a [Session], seen: &BTreeSet<String>) -> Option<Vec<&'a Session>> {
    let new: Vec<&Session> = now.iter().filter(|session| !seen.contains(&session.hash)).collect();
    (new.len() < now.len()).then_some(new)
}

/// The hashes of the sessions seen before.
fn seen(host: Host) -> Result<BTreeSet<String>, Status> {
    let keys = host.storage()?.begin_read(NAMESPACE)?.list_prefix("")?;
    Ok(keys.into_iter().filter_map(|key| String::from_utf8(key).ok()).collect())
}

fn remember(host: Host, sessions: &[&Session]) -> Result<(), Status> {
    let mut write = host.storage()?.begin_write(NAMESPACE)?;
    for session in sessions {
        write.put(&session.hash, [1])?;
    }
    write.commit()
}

/// Reads the devices and notifies of new ones; `Err` when they could not
/// be read.
fn check(host: Host, first: &mut bool) -> Result<(), Status> {
    let answer: Value = serde_json::from_str(&host.account()?.sessions()?).map_err(|_| protoncord_phoenix_api::ERROR)?;
    let now = sessions(&answer);
    if now.is_empty() {
        return Ok(());
    }
    let seen = seen(host)?;
    let Some(new) = new(&now, &seen) else {
        remember(host, &now.iter().collect::<Vec<_>>())?;
        host.log(LogLevel::INFO, &format!("learned the {} signed in now", devices(now.len())));
        *first = false;
        return Ok(());
    };
    if *first {
        host.log(LogLevel::INFO, &format!("knows {}; {} signed in now", devices(seen.len()), now.len()));
        *first = false;
    }
    if new.is_empty() {
        return Ok(());
    }
    let events = host.events()?;
    for (title, body) in notifications(&new) {
        if let Err(status) = events.notify(&title, &body, "", 0) {
            host.log(LogLevel::WARN, &format!("could not show a notification: status {status}"));
        }
    }
    host.log(LogLevel::INFO, &format!("notified of {} signed in since the last check", devices(new.len())));
    remember(host, &new)
}

fn devices(count: usize) -> String {
    if count == 1 { "1 device".to_owned() } else { format!("{count} devices") }
}

/// Checks after `wait`, and then again and again. `first` and `failed` say
/// how the checks before it went, so the log says each thing once.
fn check_after(host: Host, wait: Duration, mut first: bool, failed: bool) -> Result<(), Status> {
    let task = host.tasks()?.after(wait, move || {
        let result = check(host, &mut first);
        if let Err(status) = result
            && !failed
        {
            host.log(LogLevel::INFO, &format!("cannot read the devices yet: status {status}"));
        }
        let wait = if result.is_ok() { EVERY } else { RETRY };
        let _ = check_after(host, wait, first, result.is_err());
    })?;
    task.detach();
    Ok(())
}

impl Plugin for BetterSessions {
    fn new(host: Host) -> Result<Self, Status> {
        Ok(Self { host })
    }

    fn start(&mut self) -> Result<(), Status> {
        self.host.settings()?.publish_page(NAME, DESCRIPTION)?;
        check_after(self.host, Duration::from_secs(5), true, false)
    }
}

export_plugin! {
    type: BetterSessions,
    id: "protonncord.better-sessions",
    name: "BetterSessions",
    version: "0.1.0",
    capabilities: ["account", "events", "settings", "storage", "tasks"]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_discords_sessions() {
        let answer: Value = serde_json::from_str(
            r#"{"user_sessions":[
                {"id_hash":"a","approx_last_used_time":"2026-12-05T10:00:00+00:00","client_info":{"os":"Windows","platform":"Discord Client","location":"Somewhere"}},
                {"id_hash":"b","client_info":{"os":"Android","platform":" ","location":null}},
                {"id_hash":"","client_info":{}},
                {"client_info":{"os":"iOS"}},
                {"id_hash":"c"}
            ]}"#,
        )
        .unwrap();
        let read = sessions(&answer);
        assert_eq!(read.iter().map(|session| session.hash.as_str()).collect::<Vec<_>>(), ["a", "b", "c"]);
        assert_eq!(read[0].about, "Windows · Discord Client · Somewhere");
        assert_eq!(read[1].about, "Android");
        assert_eq!(read[2].about, "A device Discord does not name");
        assert!(sessions(&Value::Null).is_empty());
    }

    #[test]
    fn another_accounts_devices_are_only_learned() {
        let now: Vec<Session> = ["a", "b"].iter().map(|hash| Session { hash: (*hash).into(), about: String::new() }).collect();
        let seen = |hashes: &[&str]| hashes.iter().map(|hash| (*hash).to_owned()).collect::<BTreeSet<_>>();
        assert_eq!(new(&now, &seen(&[])), None, "the first check");
        assert_eq!(new(&now, &seen(&["x", "y"])), None, "another account");
        assert_eq!(new(&now, &seen(&["a", "x"])), Some(vec![&now[1]]));
        assert_eq!(new(&now, &seen(&["a", "b"])), Some(vec![]));
    }

    #[test]
    fn many_new_sessions_are_counted_in_the_last_notification() {
        let all: Vec<Session> =
            (0..5).map(|at| Session { hash: at.to_string(), about: format!("Device {at}") }).collect();
        let new: Vec<&Session> = all.iter().collect();
        let shown = notifications(&new);
        assert_eq!(shown.len(), 3);
        assert_eq!(shown[2].1, "Device 2 and 2 more");
        assert_eq!(notifications(&new[..1]), [("New sign-in to your account".to_owned(), "Device 0".to_owned())]);
    }
}
