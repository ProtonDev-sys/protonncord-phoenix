//! Pacing for the requests ProtonnCord itself makes to Discord, the ones
//! that do not go through Phoenix's own REST client and so not through its
//! rate limits either: plugins' `actions.request` and quest routes, chat
//! reads and edits, Secure Messaging's uploads.
//!
//! They go one at a time, every account's together, with a pause between
//! one and the next, the way a person clicking about would send them. When
//! Discord answers 429, the account's route (or, for a global limit, all of
//! the account's requests) waits out the `retry_after` it gave: a request in
//! that time gets a 429 of the host's own without being sent, unless the
//! wait is short enough to sit through.

use serde_json::Value;
use std::{
    collections::HashMap,
    sync::{LazyLock, Mutex, PoisonError},
    time::{Duration, Instant},
};

/// The least time between the start of one request and the next.
const GAP: Duration = Duration::from_millis(250);
/// A wait for a rate limit this long or shorter is sat through; a longer
/// one is answered at once with a 429.
const SIT_THROUGH: Duration = Duration::from_secs(5);
/// The longest a rate limit is believed for, whatever Discord said.
const LONGEST_LIMIT: Duration = Duration::from_secs(15 * 60);
/// Most routes remembered as limited.
const MOST_ROUTES: usize = 256;

#[derive(Default)]
struct Limits {
    /// When the last request started.
    last: Option<Instant>,
    /// Until when each account waits, after a global 429.
    global: HashMap<u64, Instant>,
    /// Until when each account's route waits, after its 429.
    routes: HashMap<(u64, String), Instant>,
}

/// Held while a request is sent: one at a time.
static TURN: Mutex<()> = Mutex::new(());
static LIMITS: LazyLock<Mutex<Limits>> = LazyLock::new(|| Mutex::new(Limits::default()));

/// The rate limit bucket a request is in, as far as it can be told from
/// outside: the method and the path with every ID but the first (the
/// channel, server or webhook Discord keys its limits by) blanked, and no
/// query. Two quests or two messages share a bucket here even where Discord
/// gives them one each; that only makes the wait wider than it needs.
pub(crate) fn route(method: &str, path: &str) -> String {
    let path = path.split(['?', '#']).next().unwrap_or_default();
    let mut major = true;
    let parts: Vec<&str> = path
        .split('/')
        .map(|part| {
            let id = !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit());
            if id && !std::mem::take(&mut major) { ":id" } else { part }
        })
        .collect();
    format!("{method} {}", parts.join("/"))
}

/// The wait Discord asked for in a 429's body, and whether it was global.
fn retry_after(body: &[u8]) -> (Duration, bool) {
    let value: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
    let seconds = value["retry_after"].as_f64().filter(|seconds| seconds.is_finite() && *seconds >= 0.0).unwrap_or(1.0);
    let wait = Duration::from_secs_f64(seconds.max(0.1)).min(LONGEST_LIMIT);
    (wait, value["global"].as_bool() == Some(true))
}

/// The 429 a request gets without being sent.
fn limited(wait: Duration) -> (u32, Vec<u8>) {
    let body = serde_json::json!({
        "message": "You are being rate limited.",
        "retry_after": (wait.as_secs_f64() * 1000.0).ceil() / 1000.0,
        "global": false,
    });
    (429, body.to_string().into_bytes())
}

/// How long `account`'s `route` must still wait before it may be sent, at
/// `now`.
fn wait_for(limits: &mut Limits, account: u64, route: &str, now: Instant) -> Duration {
    limits.routes.retain(|_, until| *until > now);
    limits.global.retain(|_, until| *until > now);
    let gap = limits.last.map_or(Duration::ZERO, |last| (last + GAP).saturating_duration_since(now));
    let global = limits.global.get(&account).map_or(Duration::ZERO, |until| until.saturating_duration_since(now));
    let own = limits
        .routes
        .get(&(account, route.to_owned()))
        .map_or(Duration::ZERO, |until| until.saturating_duration_since(now));
    gap.max(global).max(own)
}

/// Notes what Discord answered `account`'s `route` at `now`.
fn answered(limits: &mut Limits, account: u64, route: &str, status: u32, body: &[u8], now: Instant) -> Option<Duration> {
    if status != 429 {
        return None;
    }
    let (wait, global) = retry_after(body);
    let until = now + wait;
    let key = (account, route.to_owned());
    if global {
        let was = limits.global.entry(account).or_insert(until);
        *was = (*was).max(until);
    } else if limits.routes.len() < MOST_ROUTES || limits.routes.contains_key(&key) {
        let was = limits.routes.entry(key).or_insert(until);
        *was = (*was).max(until);
    }
    Some(wait)
}

/// Sends a request through `send` in its turn: after the others, a pause
/// after the last, and once any limit on its route is over. A 429 with a
/// short wait is sat through and the request sent once more.
pub(crate) fn send(
    account: u64,
    method: &str,
    path: &str,
    mut send: impl FnMut() -> Result<(u32, Vec<u8>), String>,
) -> Result<(u32, Vec<u8>), String> {
    let route = route(method, path);
    let _turn = TURN.lock().unwrap_or_else(PoisonError::into_inner);
    for attempt in 0..2 {
        let wait = wait_for(&mut LIMITS.lock().unwrap_or_else(PoisonError::into_inner), account, &route, Instant::now());
        if wait > SIT_THROUGH {
            crate::log("pace", "INFO", &format!("held {route}: rate limited for {}s more", wait.as_secs()));
            return Ok(limited(wait));
        }
        if !wait.is_zero() {
            std::thread::sleep(wait);
        }
        LIMITS.lock().unwrap_or_else(PoisonError::into_inner).last = Some(Instant::now());
        let (status, body) = send()?;
        let limit = answered(&mut LIMITS.lock().unwrap_or_else(PoisonError::into_inner), account, &route, status, &body, Instant::now());
        match limit {
            Some(wait) if attempt == 0 && wait <= SIT_THROUGH => {
                crate::log("pace", "WARN", &format!("Discord limited {route} for {:.1}s; waiting", wait.as_secs_f64()));
            }
            Some(wait) => {
                crate::log("pace", "WARN", &format!("Discord limited {route} for {:.1}s", wait.as_secs_f64()));
                return Ok((status, body));
            }
            None => return Ok((status, body)),
        }
    }
    unreachable!("the second attempt returns")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_route_keeps_its_major_id_and_blanks_the_rest() {
        assert_eq!(route("POST", "/channels/123456789012345678/messages"), "POST /channels/123456789012345678/messages");
        assert_eq!(
            route("DELETE", "/channels/123456789012345678/messages/223456789012345678?x=1"),
            "DELETE /channels/123456789012345678/messages/:id"
        );
        assert_eq!(route("POST", "/quests/1/heartbeat"), route("POST", "/quests/1/heartbeat"));
        assert_eq!(route("GET", "/quests/@me"), "GET /quests/@me");
    }

    #[test]
    fn requests_are_spaced_and_limits_are_waited_out() {
        let mut limits = Limits::default();
        let now = Instant::now();
        let route = route("POST", "/quests/123456789012345678/heartbeat");
        assert_eq!(wait_for(&mut limits, 1, &route, now), Duration::ZERO);
        limits.last = Some(now);
        assert_eq!(wait_for(&mut limits, 1, &route, now), GAP);
        assert_eq!(wait_for(&mut limits, 1, &route, now + GAP), Duration::ZERO);

        // A route's limit holds that account's route only.
        let body = br#"{"message":"You are being rate limited.","retry_after":30.5,"global":false}"#;
        assert_eq!(answered(&mut limits, 1, &route, 429, body, now), Some(Duration::from_secs_f64(30.5)));
        assert_eq!(wait_for(&mut limits, 1, &route, now + GAP), Duration::from_secs_f64(30.5) - GAP);
        assert_eq!(wait_for(&mut limits, 2, &route, now + GAP), Duration::ZERO);
        assert_eq!(wait_for(&mut limits, 1, "GET /quests/@me", now + GAP), Duration::ZERO);
        assert_eq!(wait_for(&mut limits, 1, &route, now + Duration::from_secs(31)), Duration::ZERO);

        // A global limit holds all of the account's requests.
        let body = br#"{"retry_after":2,"global":true}"#;
        answered(&mut limits, 1, &route, 429, body, now);
        assert_eq!(wait_for(&mut limits, 1, "GET /quests/@me", now + GAP), Duration::from_secs(2) - GAP);
        assert_eq!(wait_for(&mut limits, 2, "GET /quests/@me", now + GAP), Duration::ZERO);

        // Other answers change nothing; an absurd wait is capped.
        assert_eq!(answered(&mut limits, 1, &route, 200, b"{}", now), None);
        assert_eq!(answered(&mut limits, 1, &route, 429, br#"{"retry_after":1e12}"#, now), Some(LONGEST_LIMIT));
    }

    #[test]
    fn a_held_request_gets_a_429_discord_could_have_sent() {
        let (status, body) = limited(Duration::from_millis(12_345));
        assert_eq!(status, 429);
        assert_eq!(retry_after(&body), (Duration::from_secs_f64(12.345), false));
    }
}
