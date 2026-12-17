//! Link previews for decrypted messages, for an account that turned them
//! on: the links are found in the text as Electron ProtonnCord's
//! `embedUrls.ts` finds them, and Discord's `/unfurler/embed-urls` makes
//! their embeds, as it does for the old client's "Link and GIF previews".
//! Discord learns each link. Nothing here runs unless a projection asks.

use crate::session;
use serde_json::Value;
use std::{
    collections::HashMap,
    sync::{
        Arc, Condvar, LazyLock, Mutex, PoisonError,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

const MAX_EMBED_URLS: usize = 10;
const MAX_URL_LENGTH: usize = 2048;
const MAX_CACHE_ENTRIES: usize = 128;
const HIT_TTL: Duration = Duration::from_secs(30 * 60);
const EMPTY_TTL: Duration = Duration::from_secs(30);
/// Tells Phoenix's explicit-media scanner (`Option<i32>` check `== -1`) that
/// this locally decrypted embed cannot receive a server scan update, matching
/// Electron ProtonnCord's `LOCAL_CONTENT_SCAN_VERSION = -1`. Without it,
/// Phoenix traps embeds in a permanent grey `embed-placeholder-media` box.
const LOCAL_CONTENT_SCAN_VERSION: i32 = -1;

struct CacheEntry {
    embeds: Vec<Value>,
    expires: Instant,
    last_access: Instant,
}

static CACHE: LazyLock<Mutex<HashMap<String, CacheEntry>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
static IN_FLIGHT: LazyLock<Mutex<HashMap<String, Arc<(Mutex<bool>, Condvar)>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// Extracts up to 10 embeddable `http://` or `https://` URLs from decrypted
/// message text, skipping code spans, `<url>` suppression, and URLs carrying
/// embedded credentials.
pub(crate) fn extract_urls(text: &str) -> Vec<String> {
    let mut urls = Vec::new();
    let mut rest = text;
    let mut code = 0usize;
    let mut previous = ' ';
    let mut backslashes = 0usize;

    while !rest.is_empty() && urls.len() < MAX_EMBED_URLS {
        if rest.starts_with('`') {
            let n = rest.bytes().take_while(|&b| b == b'`').count();
            if code == 0 {
                let effective = n.saturating_sub(backslashes % 2);
                if effective > 0 {
                    code = effective;
                }
            } else if n == code {
                code = 0;
            }
            rest = &rest[n..];
            previous = '`';
            backslashes = 0;
            continue;
        }
        if matches!(rest.as_bytes()[0], b'h' | b'H')
            && code == 0
            && previous != '<'
            && (starts_with_ignore_ascii_case(rest, "https://")
                || starts_with_ignore_ascii_case(rest, "http://"))
        {
            let token = rest
                .split(|c: char| c.is_whitespace() || "<>\"'`".contains(c))
                .next()
                .unwrap_or("");
            let trimmed = trim_url(token);
            if let Some(normalized) = normalize_url(trimmed)
                && !urls.contains(&normalized)
            {
                urls.push(normalized);
            }
            rest = &rest[token.len()..];
            previous = ' ';
            backslashes = 0;
            continue;
        }
        let ch = rest.chars().next().unwrap();
        if ch == '\\' {
            backslashes += 1;
        } else {
            backslashes = 0;
        }
        previous = ch;
        rest = &rest[ch.len_utf8()..];
    }
    urls
}

fn starts_with_ignore_ascii_case(s: &str, prefix: &str) -> bool {
    s.len() >= prefix.len()
        && s.is_char_boundary(prefix.len())
        && s[..prefix.len()].eq_ignore_ascii_case(prefix)
}

fn trim_url(candidate: &str) -> &str {
    let mut balances = [0i32; 3]; // (), [], {}
    for ch in candidate.chars() {
        match ch {
            '(' => balances[0] += 1,
            ')' => balances[0] -= 1,
            '[' => balances[1] += 1,
            ']' => balances[1] -= 1,
            '{' => balances[2] += 1,
            '}' => balances[2] -= 1,
            _ => {}
        }
    }
    let mut end = candidate.len();
    while end > 0 {
        let ch = candidate[..end].chars().next_back().unwrap();
        let idx = match ch {
            ')' => Some(0),
            ']' => Some(1),
            '}' => Some(2),
            _ => None,
        };
        if let Some(i) = idx {
            if balances[i] < 0 {
                balances[i] += 1;
                end -= ch.len_utf8();
                continue;
            }
            break;
        }
        if matches!(ch, ',' | '.' | '!' | '?' | ';' | ':' | '\\' | '*' | '~') {
            end -= ch.len_utf8();
        } else {
            break;
        }
    }
    &candidate[..end]
}

fn normalize_url(candidate: &str) -> Option<String> {
    if candidate.is_empty() || candidate.len() > MAX_URL_LENGTH || candidate.contains('\\') {
        return None;
    }
    let (scheme, rest) = candidate.split_once("://")?;
    let scheme_lower = scheme.to_ascii_lowercase();
    if scheme_lower != "https" && scheme_lower != "http" {
        return None;
    }
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() || authority.contains('@') {
        return None;
    }
    let host = authority.split(':').next().unwrap_or("");
    if host.is_empty() || !host.contains('.') {
        return None;
    }
    if !candidate.bytes().all(|b| (0x21..0x7f).contains(&b)) {
        return None;
    }
    Some(format!("{scheme_lower}://{rest}"))
}

/// Returns cached embeds immediately if every URL in `urls` has a fresh cache
/// entry (or `urls` is empty). Returns `None` if any URL requires a network
/// `/unfurler/embed-urls` call.
pub(crate) fn cached_embeds(urls: &[String]) -> Option<Vec<Value>> {
    if urls.is_empty() {
        return Some(Vec::new());
    }
    let now = Instant::now();
    let mut cache = CACHE.lock().unwrap_or_else(PoisonError::into_inner);
    let mut results = Vec::new();
    for url in urls.iter().take(MAX_EMBED_URLS) {
        let entry = cache.get_mut(url).filter(|e| e.expires > now)?;
        entry.last_access = now;
        results.extend(entry.embeds.iter().cloned());
    }
    Some(results)
}

/// Normalizes a raw Discord `/unfurler/embed-urls` object so Phoenix renders
/// its media instead of trapping it behind a pending explicit-scan grey box.
fn normalize_embed(mut embed: Value) -> Value {
    let Some(obj) = embed.as_object_mut() else {
        return embed;
    };
    obj.insert(
        "content_scan_version".into(),
        Value::from(LOCAL_CONTENT_SCAN_VERSION),
    );
    for field in ["image", "thumbnail", "video"] {
        if let Some(media) = obj.get_mut(field).and_then(Value::as_object_mut) {
            let missing_proxy = media
                .get("proxy_url")
                .and_then(Value::as_str)
                .is_none_or(str::is_empty);
            if missing_proxy
                && let Some(url) = media
                    .get("url")
                    .and_then(Value::as_str)
                    .filter(|u| u.starts_with("https://"))
                    .map(str::to_owned)
            {
                media.insert("proxy_url".into(), Value::String(url));
            }
            if media.get("width").and_then(Value::as_u64) == Some(0)
                || media.get("height").and_then(Value::as_u64) == Some(0)
            {
                media.remove("width");
                media.remove("height");
            }
        }
    }
    embed
}

/// Fetches `url`'s embeds into the cache unless they are there, or previews
/// were turned off (`epoch` passed) meanwhile.
fn unfurl_single(url: &str, epoch: u64) {
    let now = Instant::now();
    {
        let mut cache = CACHE.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(entry) = cache.get_mut(url)
            && entry.expires > now
        {
            entry.last_access = now;
            return;
        }
    }
    // Coalesce concurrent requests for the exact same URL.
    let waiter = {
        let mut in_flight = IN_FLIGHT.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(signal) = in_flight.get(url) {
            Some(signal.clone())
        } else {
            in_flight.insert(url.to_owned(), Arc::new((Mutex::new(false), Condvar::new())));
            None
        }
    };
    if let Some(signal) = waiter {
        let (lock, cvar) = &*signal;
        let mut done = lock.lock().unwrap_or_else(PoisonError::into_inner);
        while !*done {
            done = cvar.wait(done).unwrap_or_else(PoisonError::into_inner);
        }
        return;
    }

    struct FinishFlight<'a>(&'a str);
    impl Drop for FinishFlight<'_> {
        fn drop(&mut self) {
            let signal = IN_FLIGHT
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .remove(self.0);
            if let Some(signal) = signal {
                let (lock, cvar) = &*signal;
                *lock.lock().unwrap_or_else(PoisonError::into_inner) = true;
                cvar.notify_all();
            }
        }
    }
    let _finish = FinishFlight(url);

    let Some(fetched) = request_unfurl(url, epoch) else {
        return;
    };
    let fetched: Vec<Value> = fetched.into_iter().map(normalize_embed).collect();
    let now = Instant::now();
    let ttl = if fetched.is_empty() {
        EMPTY_TTL
    } else {
        HIT_TTL
    };
    let mut cache = CACHE.lock().unwrap_or_else(PoisonError::into_inner);
    // Turned off while Discord answered: the cleared cache stays clear.
    if self::epoch() != epoch {
        return;
    }
    if cache.len() >= MAX_CACHE_ENTRIES
        && let Some(oldest) = cache
            .iter()
            .min_by_key(|(_, e)| e.last_access)
            .map(|(k, _)| k.clone())
    {
        cache.remove(&oldest);
    }
    cache.insert(
        url.to_owned(),
        CacheEntry {
            embeds: fetched,
            expires: now + ttl,
            last_access: now,
        },
    );
}

/// Fetches the embeds of `urls` the cache lacks through Discord's
/// `/unfurler/embed-urls` endpoint (coalescing requests for one URL), as
/// long as previews were not turned off since `epoch`. True if afterwards
/// every URL is cached and there is an embed to show, so the row is worth
/// projecting again.
pub(crate) fn fetch(urls: &[String], epoch: u64) -> bool {
    for url in urls.iter().take(MAX_EMBED_URLS) {
        if self::epoch() != epoch {
            return false;
        }
        unfurl_single(url, epoch);
    }
    self::epoch() == epoch && cached_embeds(urls).is_some_and(|embeds| !embeds.is_empty())
}

const UNFURL_RETRY_DELAYS_MS: [u64; 4] = [0, 300, 1000, 2500];

/// Discord's embeds for `url`, empty if it made none. None if previews were
/// turned off before a request went.
fn request_unfurl(url: &str, epoch: u64) -> Option<Vec<Value>> {
    let body = serde_json::json!({ "urls": [url] }).to_string();
    for delay_ms in UNFURL_RETRY_DELAYS_MS {
        if delay_ms > 0 {
            std::thread::sleep(Duration::from_millis(delay_ms));
        }
        if self::epoch() != epoch {
            return None;
        }
        let bytes = match session::json("POST", "/unfurler/embed-urls", Some(&body)) {
            Ok(bytes) => bytes,
            Err(err) => {
                crate::log("unfurl", "WARN", &format!("embed-urls request failed: {err}"));
                return Some(Vec::new());
            }
        };
        let Ok(val) = serde_json::from_slice::<Value>(&bytes) else {
            return Some(Vec::new());
        };
        let embeds = val
            .get("embeds")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        if !embeds.is_empty() {
            return Some(embeds);
        }
    }
    Some(Vec::new())
}

/// Counts the times previews were cleared: a fetch started before the last
/// one sends nothing more and caches nothing.
static EPOCH: AtomicU64 = AtomicU64::new(0);

pub(crate) fn epoch() -> u64 {
    EPOCH.load(Ordering::Acquire)
}

/// Forgets every preview and stops fetches already queued, as when an
/// account turns previews off or the plugin stops.
pub(crate) fn clear_cache() {
    let mut cache = CACHE.lock().unwrap_or_else(PoisonError::into_inner);
    EPOCH.fetch_add(1, Ordering::AcqRel);
    cache.clear();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_valid_urls_and_skips_code_and_suppressed() {
        let text = "check https://example.com/a(b). and `https://skip.example/code` and <https://suppressed.example/x> plus https://user:pass@secret.example/y and (https://ok.example/z)!";
        assert_eq!(
            extract_urls(text),
            vec![
                "https://example.com/a(b)".to_owned(),
                "https://ok.example/z".to_owned(),
            ]
        );
    }

    #[test]
    fn normalizes_embeds_with_local_scan_version_and_proxy_url_fallback() {
        let raw = serde_json::json!({
            "type": "image",
            "url": "https://example.com/pic.png",
            "thumbnail": {
                "url": "https://example.com/pic.png",
                "width": 0,
                "height": 0
            },
            "image": {
                "url": "https://example.com/pic.png",
                "proxy_url": "https://images-ext-1.discordapp.net/external/abc/pic.png",
                "width": 640,
                "height": 480
            }
        });
        let norm = normalize_embed(raw);
        assert_eq!(norm["content_scan_version"], -1);
        assert_eq!(norm["thumbnail"]["proxy_url"], "https://example.com/pic.png");
        assert!(norm["thumbnail"].get("width").is_none());
        assert_eq!(
            norm["image"]["proxy_url"],
            "https://images-ext-1.discordapp.net/external/abc/pic.png"
        );
        assert_eq!(norm["image"]["width"], 640);
    }
}
