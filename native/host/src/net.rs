//! Bounded HTTPS for attachment downloads, the signed-in session's Discord
//! API calls, encrypted upload slots, quest endpoints, and the requests
//! plugins ask the host to make for them.

use std::{
    collections::HashMap,
    ptr::null,
    sync::{
        LazyLock, Mutex, PoisonError,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};
use zeroize::Zeroizing;
use windows_sys::Win32::Networking::WinHttp::{
    WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_DECOMPRESSION_FLAG_GZIP, WINHTTP_DISABLE_AUTHENTICATION,
    WINHTTP_DISABLE_COOKIES, WINHTTP_FLAG_SECURE, WINHTTP_OPTION_DECOMPRESSION, WINHTTP_OPTION_DISABLE_FEATURE,
    WINHTTP_OPTION_ENABLE_HTTP_PROTOCOL, WINHTTP_OPTION_REDIRECT_POLICY, WINHTTP_OPTION_REDIRECT_POLICY_NEVER,
    WINHTTP_PROTOCOL_FLAG_HTTP2, WINHTTP_QUERY_CONTENT_LENGTH, WINHTTP_QUERY_FLAG_NUMBER,
    WINHTTP_QUERY_FLAG_NUMBER64, WINHTTP_QUERY_LOCATION, WINHTTP_QUERY_STATUS_CODE, WinHttpCloseHandle, WinHttpConnect, WinHttpOpen,
    WinHttpOpenRequest, WinHttpQueryDataAvailable, WinHttpQueryHeaders, WinHttpReadData, WinHttpReceiveResponse,
    WinHttpSendRequest, WinHttpSetOption, WinHttpSetTimeouts, WinHttpWriteData,
};

/// Allowed Discord CDN hosts for encrypted attachment downloads.
const CDN_HOSTS: &[&str] = &["cdn.discordapp.com", "media.discordapp.net"];
/// The largest JSON API response kept.
const MAX_RESPONSE: usize = 1 << 20;
/// History pages with embeds are larger than other API responses.
const MAX_API_RESPONSE: usize = 8 << 20;
const API_HOST: &str = "discord.com";
/// Where Discord's attachment reservations point uploads.
const UPLOAD_HOSTS: &[&str] = &["discord-attachments-uploads-prd.storage.googleapis.com"];
const AGENT: &str = "ProtonnCord";

pub(crate) fn quest_request(
    host: &str,
    method: &str,
    path: &str,
    body: Option<&str>,
    headers: &[(String, String)],
) -> Result<(u32, String), String> {
    let header_text: String = headers
        .iter()
        .map(|(name, value)| format!("{name}: {value}\r\n"))
        .collect();
    let (status, bytes) = request_host(
        host,
        method,
        path,
        body.map(str::as_bytes),
        &header_text,
        AGENT,
        MAX_RESPONSE,
        8_000,
    )?;
    Ok((
        status,
        String::from_utf8(bytes).map_err(|_| "quest response is not UTF-8")?,
    ))
}
/// The largest encrypted attachment download kept (500 MiB, matching Electron PCEM).
pub(crate) const MAX_DOWNLOAD: usize = 500 * 1024 * 1024;

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

/// Closes a WinHTTP handle when dropped.
struct Handle(*mut core::ffi::c_void);

impl Drop for Handle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: the handle came from WinHTTP and is closed once.
            unsafe { WinHttpCloseHandle(self.0) };
        }
    }
}

/// Why a request failed: what was being done, and Windows' error if it had
/// one.
struct Failed {
    code: u32,
    text: String,
}

/// Not a Windows error: the answer was larger than allowed.
const TOO_LARGE: u32 = u32::MAX;
/// Nor this: the plugin the request was for was unloaded.
const REVOKED: u32 = u32::MAX - 1;
const ERROR_WINHTTP_TIMEOUT: u32 = 12002;

impl From<&str> for Failed {
    fn from(text: &str) -> Self {
        Self { code: 0, text: text.to_owned() }
    }
}

fn last_error(what: &str) -> Failed {
    let error = std::io::Error::last_os_error();
    Failed { code: error.raw_os_error().unwrap_or(0) as u32, text: format!("{what}: {error}") }
}

/// The requests under way for plugins, by a number of their own: who asked,
/// and the WinHTTP handle. Whoever takes a request out of here closes its
/// handle, which ends the request wherever it has got to.
static FOR_PLUGINS: LazyLock<Mutex<HashMap<u64, (u64, usize)>>> = LazyLock::new(Mutex::default);
static NEXT_REQUEST: AtomicU64 = AtomicU64::new(1);

/// Ends every request under way for a plugin generation.
pub(crate) fn revoke(owner: u64) {
    let mut requests = FOR_PLUGINS.lock().unwrap_or_else(PoisonError::into_inner);
    let ended: Vec<u64> = requests.iter().filter(|(_, held)| held.0 == owner).map(|(id, _)| *id).collect();
    for id in ended {
        if let Some((_, handle)) = requests.remove(&id) {
            // SAFETY: the handle was open while it was listed, and is now
            // closed once, here.
            unsafe { WinHttpCloseHandle(handle as *mut core::ffi::c_void) };
        }
    }
}

/// A request handle that a plugin's unloading may close early.
struct Revocable(u64);

impl Drop for Revocable {
    fn drop(&mut self) {
        let held = FOR_PLUGINS.lock().unwrap_or_else(PoisonError::into_inner).remove(&self.0);
        if let Some((_, handle)) = held {
            // SAFETY: still listed, so not yet closed by `revoke`.
            unsafe { WinHttpCloseHandle(handle as *mut core::ffi::c_void) };
        }
    }
}

/// Why a plugin's request got no answer.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Refused {
    /// Not a request the host makes: the reason is for the log.
    Invalid(&'static str),
    /// The host is not one the plugin was approved for.
    Host,
    Timeout,
    TooLarge,
    /// The plugin was unloaded meanwhile.
    Revoked,
    Failed(String),
}

/// The user agent of plugins' requests, and so a session of their own:
/// nothing the host's own requests keep is shared with them.
const PLUGIN_AGENT: &str = "ProtonnCord-Plugin";
pub(crate) const PLUGIN_TIMEOUT_MS: u32 = 30_000;
pub(crate) const PLUGIN_MAX_TIMEOUT_MS: u32 = 120_000;
pub(crate) const PLUGIN_RESPONSE: u64 = 1 << 20;
pub(crate) const PLUGIN_MAX_RESPONSE: u64 = 64 << 20;

/// The host and the path with its query of `https://host/path?query`. No
/// port, no user, nothing that is not printable ASCII.
pub(crate) fn plugin_target(url: &str) -> Result<(&str, &str), &'static str> {
    if url.len() > 8192 || url.bytes().any(|b| !(0x21..0x7f).contains(&b)) || url.contains(['#', '\\']) {
        return Err("the URL has characters a URL may not");
    }
    let rest = url.strip_prefix("https://").ok_or("the URL is not https://")?;
    let (host, path) = match rest.find(['/', '?']) {
        Some(end) => rest.split_at(end),
        None => (rest, "/"),
    };
    if host.is_empty() || !host.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'.' || b == b'-') {
        return Err("the URL's host is not a plain lowercase name");
    }
    if !path.starts_with('/') {
        return Err("the URL has no path before its query");
    }
    Ok((host, path))
}

/// Whether `headers` is `Name: value` lines, each ended by CR LF, none of
/// which says where the request goes or how it is framed.
pub(crate) fn plugin_headers(headers: &str) -> Result<(), &'static str> {
    const HOSTS: [&str; 10] = [
        "host", "content-length", "transfer-encoding", "connection", "upgrade", "proxy-authorization",
        "proxy-connection", "te", "trailer", "expect",
    ];
    if headers.len() > 16 * 1024 {
        return Err("the headers are too long");
    }
    let mut rest = headers;
    while !rest.is_empty() {
        let (line, after) = rest.split_once("\r\n").ok_or("a header line does not end in CR LF")?;
        rest = after;
        let (name, value) = line.split_once(':').ok_or("a header has no name")?;
        if name.is_empty() || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b)) {
            return Err("a header's name is not a token");
        }
        if value.bytes().any(|b| b < 0x20 && b != b'\t' || b == 0x7f) {
            return Err("a header's value has control characters");
        }
        if HOSTS.iter().any(|reserved| name.eq_ignore_ascii_case(reserved)) {
            return Err("a header is one the host sets itself");
        }
    }
    Ok(())
}

thread_local! {
    /// Where the last plugin request answered with a redirect points.
    static LOCATION: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
}

/// The most redirects a plugin's GET follows.
const PLUGIN_REDIRECTS: usize = 5;

/// Where a redirect from `url` to `location` goes: an `https://` URL, or a
/// path on the same host.
fn redirected(url: &str, location: &str) -> Option<String> {
    if location.starts_with("https://") {
        return Some(location.to_owned());
    }
    let (host, _) = plugin_target(url).ok()?;
    location.starts_with('/').then(|| format!("https://{host}{location}"))
}

/// Of a plugin's `headers`, those a redirect carries to another host: which
/// part of the file is asked for, and nothing that may say who asks.
fn carried(headers: &str) -> String {
    headers
        .split_inclusive("\r\n")
        .filter(|line| line.split_once(':').is_some_and(|(name, _)| name.eq_ignore_ascii_case("range")))
        .collect()
}

/// One HTTPS request for a plugin, to a host `allowed` says it may reach.
/// A GET or HEAD follows redirects to hosts `allowed` says it may reach
/// too, with the plugin's headers only while it stays on the first host,
/// but for its `Range`; a redirect anywhere else is the answer. Ended
/// early by [`revoke`] for `owner`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn plugin_request(
    owner: u64,
    allowed: &dyn Fn(&str) -> bool,
    method: &str,
    url: &str,
    headers: &str,
    body: &[u8],
    timeout_ms: u32,
    max_response: u64,
) -> Result<(u32, Vec<u8>), Refused> {
    let mut url = url.to_owned();
    let first = plugin_target(&url).map_err(Refused::Invalid)?.0.to_owned();
    let elsewhere = carried(headers);
    for _ in 0..=PLUGIN_REDIRECTS {
        let same = plugin_target(&url).is_ok_and(|(host, _)| host == first);
        LOCATION.with(|location| location.borrow_mut().take());
        let answer =
            plugin_request_once(owner, allowed, method, &url, if same { headers } else { &elsewhere }, body, timeout_ms, max_response)?;
        let location = LOCATION.with(|location| location.borrow_mut().take());
        match (answer.0, location) {
            (301 | 302 | 303 | 307 | 308, Some(location)) if matches!(method, "GET" | "HEAD") => {
                // Only to a host the plugin may reach: elsewhere, the
                // redirect itself is the answer, as before redirects were
                // followed.
                match redirected(&url, &location) {
                    Some(next) if plugin_target(&next).is_ok_and(|(host, _)| allowed(host)) => url = next,
                    _ => return Ok(answer),
                }
            }
            _ => return Ok(answer),
        }
    }
    Err(Refused::Failed("too many redirects".to_owned()))
}

#[allow(clippy::too_many_arguments)]
fn plugin_request_once(
    owner: u64,
    allowed: &dyn Fn(&str) -> bool,
    method: &str,
    url: &str,
    headers: &str,
    body: &[u8],
    timeout_ms: u32,
    max_response: u64,
) -> Result<(u32, Vec<u8>), Refused> {
    if !(1..=16).contains(&method.len())
        || !method.bytes().all(|b| b.is_ascii_uppercase())
        || matches!(method, "CONNECT" | "TRACE")
    {
        return Err(Refused::Invalid("the method is not one a request may use"));
    }
    let (host, path) = plugin_target(url).map_err(Refused::Invalid)?;
    plugin_headers(headers).map_err(Refused::Invalid)?;
    if !allowed(host) {
        return Err(Refused::Host);
    }
    let timeout = match timeout_ms {
        0 => PLUGIN_TIMEOUT_MS,
        asked => asked.min(PLUGIN_MAX_TIMEOUT_MS),
    };
    let limit = match max_response {
        0 => PLUGIN_RESPONSE,
        asked => asked.min(PLUGIN_MAX_RESPONSE),
    } as usize;
    let id = NEXT_REQUEST.fetch_add(1, Ordering::Relaxed);
    let sent = send(host, method, path, Some(body), headers, PLUGIN_AGENT, limit, timeout as i32, Some((owner, id)));
    sent.map_err(|failed| match failed.code {
        REVOKED => Refused::Revoked,
        ERROR_WINHTTP_TIMEOUT => Refused::Timeout,
        TOO_LARGE => Refused::TooLarge,
        _ => Refused::Failed(failed.text),
    })
}


/// Downloads an attachment from Discord's CDN for `(channel, attachment_id)`.
/// Rejects any URL outside Discord's attachment CDN or not matching the
/// expected channel and attachment ID, and never sends account credentials.
pub(crate) fn download_cdn(
    url: &str,
    channel: u64,
    attachment_id: u64,
    max_bytes: usize,
) -> Result<Vec<u8>, String> {
    let (host, path_and_query) = parse_cdn_url(url, channel, attachment_id)?;
    let limit = max_bytes.min(MAX_DOWNLOAD);
    let (status, body) = request_host(host, "GET", path_and_query, None, "", AGENT, limit, 30_000)?;
    if status != 200 {
        return Err(format!(
            "Discord CDN refused the attachment download (HTTP {status})"
        ));
    }
    Ok(body)
}

/// A download this large or larger is fetched in parts at once, each over
/// a connection of its own: one connection to Discord's CDN is often slower
/// than the line.
const PART: usize = 4 << 20;
/// The most parts one download is split into.
const MOST_PARTS: usize = 8;
/// The User-Agent of part requests, which names their WinHTTP session
/// apart from the others: it speaks HTTP/1.1, so each part has a
/// connection of its own instead of one HTTP/2 connection for all.
const PARTS_AGENT: &str = "ProtonnCord (parts)";

/// How long each part of a download of `size` bytes is, if it is fetched in
/// parts: at least [`PART`], and at most [`MOST_PARTS`] of them. The last
/// part may be shorter.
fn part_length(size: usize) -> Option<usize> {
    let parts = (size / PART).clamp(1, MOST_PARTS);
    (parts > 1).then(|| size.div_ceil(parts))
}

/// Downloads attachment `attachment_id` of `channel` from Discord's CDN,
/// which must be exactly `size` bytes. A large one is fetched in parts at
/// once. Ends soon after `going` says that nobody waits for it. Never sends
/// account credentials.
pub(crate) fn download_cdn_exact(
    url: &str,
    channel: u64,
    attachment_id: u64,
    size: usize,
    going: &(dyn Fn() -> bool + Sync),
) -> Result<Vec<u8>, String> {
    let (host, path_and_query) = parse_cdn_url(url, channel, attachment_id)?;
    if size == 0 || size > MAX_DOWNLOAD {
        return Err("attachment download limit is out of bounds".into());
    }
    if let Some(each) = part_length(size) {
        match download_parts(host, path_and_query, size, each, going) {
            Ok(bytes) => return Ok(bytes),
            // A CDN that answers a part with the whole file does not do
            // parts: fetch it whole.
            Err(PartError::Whole) => {}
            Err(PartError::Failed(error)) => return Err(error),
        }
    }
    let (status, body) = exchange(
        host, "GET", path_and_query, &[], 0, "", AGENT, size, 30_000, None, Instant::now(), &mut None, false, None,
        going,
    )
    .map_err(|failed| failed.text)?;
    if status != 200 {
        return Err(format!("Discord CDN refused the attachment download (HTTP {status})"));
    }
    if body.len() != size {
        return Err("the attachment is not the size Discord gave".into());
    }
    Ok(body)
}

/// Why a download ended whose `going` said that nobody waits for it.
const UNWANTED: &str = "nobody waits for it any more";
/// The most of a request's body given to WinHTTP at once.
const BODY_PART: usize = 1 << 20;

enum PartError {
    /// The server sent the whole file for a part.
    Whole,
    Failed(String),
}

/// Fills `part` with what `read` gives, which must be exactly that long.
fn fill_part(mut part: &mut [u8], mut read: impl FnMut(&mut [u8]) -> Result<usize, Failed>) -> Result<(), Failed> {
    const WRONG: &str = "a part of the attachment is not the size asked for";
    while !part.is_empty() {
        let most = part.len().min(64 << 10);
        let got = read(&mut part[..most])?;
        if got == 0 || got > most {
            return Err(WRONG.into());
        }
        part = &mut part[got..];
    }
    if read(&mut [0])? != 0 {
        return Err(WRONG.into());
    }
    Ok(())
}

/// Fetches `size` bytes in parts of `each` bytes at once.
fn download_parts(
    host: &str,
    path: &str,
    size: usize,
    each: usize,
    going: &(dyn Fn() -> bool + Sync),
) -> Result<Vec<u8>, PartError> {
    let mut buffer = vec![0u8; size];
    let results: Vec<Result<(), PartError>> = std::thread::scope(|scope| {
        let workers: Vec<_> = buffer
            .chunks_mut(each)
            .enumerate()
            .map(|(index, slice)| {
                let start = index * each;
                scope.spawn(move || {
                    let end = start + slice.len() - 1;
                    let range = format!("Range: bytes={start}-{end}\r\n");
                    // Read into its place in the file, so a file of
                    // hundreds of megabytes is not held twice.
                    let (length, started) = (slice.len(), Instant::now());
                    let (status, _) = exchange(
                        host, "GET", path, &[], 0, &range, PARTS_AGENT, length, 30_000, None, started, &mut None,
                        false, Some(slice), going,
                    )
                    .map_err(|failed| PartError::Failed(failed.text))?;
                    match status {
                        206 => Ok(()),
                        200 => Err(PartError::Whole),
                        status => Err(PartError::Failed(format!(
                            "Discord CDN refused the attachment download (HTTP {status})"
                        ))),
                    }
                })
            })
            .collect();
        workers
            .into_iter()
            .map(|worker| worker.join().unwrap_or_else(|_| Err(PartError::Failed("a download thread failed".into()))))
            .collect()
    });
    let mut whole = false;
    for result in results {
        match result {
            Ok(()) => {}
            Err(PartError::Whole) => whole = true,
            Err(failed @ PartError::Failed(_)) => return Err(failed),
        }
    }
    if whole { Err(PartError::Whole) } else { Ok(buffer) }
}

/// A Discord API request as the signed-in account. `headers` carries the
/// credentials, so every copy of them is erased after the call.
pub(crate) fn discord_api(
    method: &str,
    path: &str,
    body: Option<&[u8]>,
    headers: &[(String, Zeroizing<String>)],
) -> Result<(u32, Vec<u8>), String> {
    let mut agent = AGENT;
    let mut header_text = Zeroizing::new(String::new());
    for (name, value) in headers {
        if name == "User-Agent" {
            agent = value;
        } else {
            header_text.push_str(name);
            header_text.push_str(": ");
            header_text.push_str(value);
            header_text.push_str("\r\n");
        }
    }
    request_host(API_HOST, method, path, body, &header_text, agent, MAX_API_RESPONSE, 20_000)
}

/// A GET of Spotify's Web API with a token Discord gave for the linked
/// account; every copy of the header holding it is erased after the call.
pub(crate) fn spotify_get(path: &str, token: &str) -> Result<(u32, Vec<u8>), String> {
    let header_text = Zeroizing::new(format!("Authorization: Bearer {token}\r\n"));
    request_host("api.spotify.com", "GET", path, None, &header_text, AGENT, MAX_RESPONSE, 10_000)
}

/// One credential-free PUT of an encrypted upload to the slot Discord
/// reserved. Only Discord's upload bucket is reachable; redirects fail. It
/// ends soon after `going` says that nobody waits for it.
pub(crate) fn upload_put(url: &str, bytes: &[u8], going: &(dyn Fn() -> bool + Sync)) -> Result<u32, String> {
    let (host, path) = upload_target(url)?;
    let length = u32::try_from(bytes.len()).map_err(|_| "request body is too large")?;
    let (status, _) = exchange(
        host,
        "PUT",
        path,
        bytes,
        length,
        "Content-Type: application/octet-stream\r\n",
        AGENT,
        64 * 1024,
        120_000,
        None,
        Instant::now(),
        &mut None,
        false,
        None,
        going,
    )
    .map_err(|failed| failed.text)?;
    Ok(status)
}

/// The host and path of an upload slot URL, if it is in Discord's bucket.
pub(crate) fn upload_target(url: &str) -> Result<(&str, &str), String> {
    if url.bytes().any(|b| b < 0x21 || b == 0x7f) || url.contains(['#', '\\']) {
        return Err("invalid upload URL".into());
    }
    let rest = url.strip_prefix("https://").ok_or("upload URL must use HTTPS")?;
    let slash = rest.find('/').ok_or("upload URL has no path")?;
    let (host, path) = rest.split_at(slash);
    if !UPLOAD_HOSTS.contains(&host) {
        return Err("upload URL host is not Discord's upload bucket".into());
    }
    Ok((host, path))
}

/// Validates that `url` points strictly to Discord's attachment CDN for
/// `(channel, attachment_id)` and returns `(host, path_and_query)`.
fn parse_cdn_url(url: &str, channel: u64, attachment_id: u64) -> Result<(&str, &str), String> {
    if url.bytes().any(|b| b < 0x21 || b == 0x7f) || url.contains('#') {
        return Err("invalid attachment URL".into());
    }
    let rest = url
        .strip_prefix("https://")
        .ok_or_else(|| "attachment URL must use HTTPS".to_owned())?;
    let slash = rest
        .find('/')
        .ok_or_else(|| "attachment URL has no path".to_owned())?;
    let (host, path_and_query) = rest.split_at(slash);
    if !CDN_HOSTS.contains(&host) {
        return Err("attachment URL host is not an allowed Discord CDN".into());
    }
    let path = path_and_query.split('?').next().unwrap_or("");
    let prefix = format!("/attachments/{channel}/{attachment_id}/");
    let filename = path
        .strip_prefix(&prefix)
        .ok_or_else(|| "attachment URL does not match channel and attachment ID".to_owned())?;
    if filename.is_empty()
        || filename.contains("..")
        || !filename
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
    {
        return Err("attachment URL filename is invalid".into());
    }
    Ok((host, path_and_query))
}

/// Whether a request asks for its answer gzipped, which WinHTTP then
/// unpacks as it is read: JSON from Discord's API, Spotify's and quests',
/// and plugins' requests, unless a plugin asked for an encoding itself.
/// Phoenix's own REST client asks for gzip too (it carries
/// `async-compression`'s gzip decoder), so the host's requests look like
/// its own. Files are left alone: attachments and parts of them are
/// already compressed or encrypted, a `Range` must count the file's own
/// bytes, and an upload's answer is empty.
fn asks_for_gzip(host: &str, agent: &str, header_text: &str, public: bool) -> bool {
    !public
        && agent != PARTS_AGENT
        && !CDN_HOSTS.contains(&host)
        && !UPLOAD_HOSTS.contains(&host)
        && !header_text.lines().any(|line| {
            line.split_once(':').is_some_and(|(name, _)| name.trim().eq_ignore_ascii_case("accept-encoding"))
        })
}

/// The answer's `Content-Length`, if it gave one.
///
/// # Safety
/// `request` must be an open WinHTTP request whose response was received.
unsafe fn content_length(request: *mut core::ffi::c_void) -> Option<u64> {
    let mut length = 0u64;
    let mut size = size_of::<u64>() as u32;
    // SAFETY: the caller's open request; the buffer is a u64 of `size` bytes.
    let found = unsafe {
        WinHttpQueryHeaders(
            request,
            WINHTTP_QUERY_CONTENT_LENGTH | WINHTTP_QUERY_FLAG_NUMBER64,
            null(),
            (&raw mut length).cast(),
            &mut size,
            std::ptr::null_mut(),
        )
    };
    (found != 0).then_some(length)
}

/// Pooled WinHTTP session handles keyed by User-Agent so repeated Discord API
/// and CDN calls reuse keep-alive TLS/HTTP2 connections instead of paying a
/// cold handshake on every attachment or history page.
static WINHTTP_SESSIONS: LazyLock<Mutex<HashMap<String, usize>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
const MAX_CACHED_SESSIONS: usize = 8;

unsafe fn open_session(agent: &str) -> Result<*mut core::ffi::c_void, Failed> {
    let agent_wide = wide(agent);
    let raw = unsafe {
        WinHttpOpen(
            agent_wide.as_ptr(),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            null(),
            null(),
            0,
        )
    };
    if raw.is_null() {
        return Err(last_error("cannot start WinHTTP"));
    }
    // Parts each want a connection of their own: no HTTP/2 for them.
    if agent != PARTS_AGENT {
        let mut http2 = WINHTTP_PROTOCOL_FLAG_HTTP2;
        let _ = unsafe {
            WinHttpSetOption(
                raw,
                WINHTTP_OPTION_ENABLE_HTTP_PROTOCOL,
                (&raw mut http2).cast(),
                size_of::<u32>() as u32,
            )
        };
    }
    Ok(raw)
}

/// Returns `(session_handle, owned_temporary_guard)`. Cached sessions live for
/// the process lifetime so WinHTTP keeps its TLS/HTTP2 connection pool warm.
unsafe fn get_or_open_session(agent: &str) -> Result<(*mut core::ffi::c_void, Option<Handle>), Failed> {
    {
        let map = WINHTTP_SESSIONS.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(&handle) = map.get(agent) {
            return Ok((handle as *mut core::ffi::c_void, None));
        }
    }
    let raw = unsafe { open_session(agent)? };
    let mut map = WINHTTP_SESSIONS.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(&existing) = map.get(agent) {
        // Another thread raced and created one first; close our duplicate.
        let _drop = Handle(raw);
        return Ok((existing as *mut core::ffi::c_void, None));
    }
    if map.len() < MAX_CACHED_SESSIONS {
        map.insert(agent.to_owned(), raw as usize);
        Ok((raw, None))
    } else {
        Ok((raw, Some(Handle(raw))))
    }
}

#[allow(clippy::too_many_arguments)]
fn request_host(
    host_name: &str,
    method: &str,
    path: &str,
    body: Option<&[u8]>,
    header_text: &str,
    agent: &str,
    max_response: usize,
    receive_timeout_ms: i32,
) -> Result<(u32, Vec<u8>), String> {
    send(host_name, method, path, body, header_text, agent, max_response, receive_timeout_ms, None)
        .map_err(|failed| failed.text)
}

/// Sends one request and reads its whole answer. `plugin` is the plugin
/// generation it is for and the request's number in [`FOR_PLUGINS`]: such a
/// request carries no cookies or Windows credentials, has the timeout as a
/// limit on the whole exchange, and can be ended by [`revoke`].
#[allow(clippy::too_many_arguments)]
fn send(
    host_name: &str,
    method: &str,
    path: &str,
    body: Option<&[u8]>,
    header_text: &str,
    agent: &str,
    max_response: usize,
    receive_timeout_ms: i32,
    plugin: Option<(u64, u64)>,
) -> Result<(u32, Vec<u8>), Failed> {
    send_as(host_name, method, path, body, header_text, agent, max_response, receive_timeout_ms, plugin, false)
}

/// One credential-free GET of a file anyone may fetch, wherever the
/// server sends the request on to. Whoever asks checks what comes back:
/// nothing here says it is what was asked for.
pub(crate) fn public_get(host: &str, path: &str, max_response: usize) -> Result<(u32, Vec<u8>), String> {
    send_as(host, "GET", path, None, "", AGENT, max_response, 60_000, None, true).map_err(|failed| failed.text)
}

/// [`send`], following redirects and without cookies or Windows
/// credentials if `public`.
#[allow(clippy::too_many_arguments)]
fn send_as(
    host_name: &str,
    method: &str,
    path: &str,
    body: Option<&[u8]>,
    header_text: &str,
    agent: &str,
    max_response: usize,
    receive_timeout_ms: i32,
    plugin: Option<(u64, u64)>,
    public: bool,
) -> Result<(u32, Vec<u8>), Failed> {
    let body = body.unwrap_or(&[]);
    let body_len = u32::try_from(body.len()).map_err(|_| Failed::from("request body is too large"))?;
    let started = Instant::now();
    let mut revocable = None;
    let result = exchange(
        host_name, method, path, body, body_len, header_text, agent, max_response, receive_timeout_ms, plugin,
        started, &mut revocable, public, None, &|| true,
    );
    // Whatever a closed handle made WinHTTP say, this is why.
    if result.is_err()
        && let Some(Revocable(id)) = revocable
        && !FOR_PLUGINS.lock().unwrap_or_else(PoisonError::into_inner).contains_key(&id)
    {
        return Err(Failed { code: REVOKED, text: "the plugin was unloaded".to_owned() });
    }
    result
}

#[allow(clippy::too_many_arguments)]
fn exchange(
    host_name: &str,
    method: &str,
    path: &str,
    body: &[u8],
    body_len: u32,
    header_text: &str,
    agent: &str,
    max_response: usize,
    receive_timeout_ms: i32,
    plugin: Option<(u64, u64)>,
    started: Instant,
    revocable: &mut Option<Revocable>,
    public: bool,
    part: Option<&mut [u8]>,
    going: &(dyn Fn() -> bool + Sync),
) -> Result<(u32, Vec<u8>), Failed> {
    // SAFETY: every pointer passed is a live, NUL-terminated wide string or
    // null where WinHTTP allows it; temporary handles are closed by `Handle`.
    unsafe {
        let (session_ptr, _temp_session) = get_or_open_session(agent)?;
        let host = wide(host_name);
        let connection = Handle(WinHttpConnect(session_ptr, host.as_ptr(), 443, 0));
        if connection.0.is_null() {
            return Err(last_error("cannot connect"));
        }
        let (verb, object) = (wide(method), wide(path));
        let mut owned = Handle(WinHttpOpenRequest(
            connection.0,
            verb.as_ptr(),
            object.as_ptr(),
            null(),
            null(),
            null(),
            WINHTTP_FLAG_SECURE,
        ));
        if owned.0.is_null() {
            return Err(last_error("cannot open the request"));
        }
        // What is used from here on; `owned` closes it unless it is a
        // plugin's, which whoever takes it off the list closes: this
        // function's caller when it is done, or `revoke` before then.
        let request = owned.0;
        if let Some((owner, id)) = plugin {
            owned.0 = std::ptr::null_mut();
            FOR_PLUGINS.lock().unwrap_or_else(PoisonError::into_inner).insert(id, (owner, request as usize));
            *revocable = Some(Revocable(id));
            let mut off = WINHTTP_DISABLE_COOKIES | WINHTTP_DISABLE_AUTHENTICATION;
            if WinHttpSetOption(request, WINHTTP_OPTION_DISABLE_FEATURE, (&raw mut off).cast(), size_of::<u32>() as u32)
                == 0
            {
                return Err(last_error("cannot keep cookies and credentials out of the request"));
            }
        }
        if WinHttpSetTimeouts(
            request,
            10_000,
            10_000,
            receive_timeout_ms.max(15_000),
            receive_timeout_ms,
        ) == 0
        {
            return Err(last_error("cannot bound the HTTP request time"));
        }
        if public {
            // WinHTTP follows a redirect unless told not to, and never
            // from HTTPS to HTTP.
            let mut off = WINHTTP_DISABLE_COOKIES | WINHTTP_DISABLE_AUTHENTICATION;
            if WinHttpSetOption(request, WINHTTP_OPTION_DISABLE_FEATURE, (&raw mut off).cast(), size_of::<u32>() as u32)
                == 0
            {
                return Err(last_error("cannot keep cookies and credentials out of the request"));
            }
        } else {
            let mut redirect_policy = WINHTTP_OPTION_REDIRECT_POLICY_NEVER;
            if WinHttpSetOption(
                request,
                WINHTTP_OPTION_REDIRECT_POLICY,
                (&raw mut redirect_policy).cast(),
                size_of::<u32>() as u32,
            ) == 0
            {
                return Err(last_error("cannot set the HTTP redirect policy"));
            }
        }
        let gzip = asks_for_gzip(host_name, agent, header_text, public) && {
            // WinHTTP adds `Accept-Encoding: gzip` and unpacks the answer.
            // Where it cannot, nothing is asked for and the answer comes
            // as before.
            let mut flags = WINHTTP_DECOMPRESSION_FLAG_GZIP;
            WinHttpSetOption(request, WINHTTP_OPTION_DECOMPRESSION, (&raw mut flags).cast(), size_of::<u32>() as u32) != 0
        };
        let header_wide = Zeroizing::new(wide(header_text));
        let (headers_ptr, headers_len) = if header_text.is_empty() {
            (null(), 0u32)
        } else {
            (header_wide.as_ptr(), u32::MAX)
        };
        // A large body goes in parts: each has the send timeout to itself,
        // and whether anyone still waits is asked between them.
        let whole = body.len() <= BODY_PART;
        let (body_ptr, first) = if body.is_empty() || !whole {
            (std::ptr::null_mut(), 0)
        } else {
            (body.as_ptr().cast_mut().cast(), body_len)
        };
        if WinHttpSendRequest(
            request,
            headers_ptr,
            headers_len,
            body_ptr,
            first,
            body_len,
            0,
        ) == 0
        {
            return Err(last_error("cannot send the request"));
        }
        for part in body.chunks(BODY_PART).filter(|_| !whole) {
            let mut left = part;
            while !left.is_empty() {
                if !going() {
                    return Err(UNWANTED.into());
                }
                let mut written = 0u32;
                if WinHttpWriteData(request, left.as_ptr().cast(), left.len() as u32, &mut written) == 0 {
                    return Err(last_error("cannot send the request's body"));
                }
                if written == 0 {
                    return Err("the connection takes no more of the request's body".into());
                }
                left = &left[(written as usize).min(left.len())..];
            }
        }
        if WinHttpReceiveResponse(request, std::ptr::null_mut()) == 0 {
            return Err(last_error("no response"));
        }
        let mut status = 0u32;
        let mut size = 4u32;
        if WinHttpQueryHeaders(
            request,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            null(),
            (&raw mut status).cast(),
            &mut size,
            std::ptr::null_mut(),
        ) == 0
        {
            return Err(last_error("no status"));
        }
        if let Some(part) = part {
            // Any other answer than the part asked for, such as the whole
            // file, is not read.
            if status == 206 {
                let allowed = Duration::from_secs(180 + (max_response / (128 << 10)) as u64);
                fill_part(part, |into| {
                    if started.elapsed() >= allowed {
                        return Err("attachment transfer took too long".into());
                    }
                    if !going() {
                        return Err(UNWANTED.into());
                    }
                    let mut read = 0u32;
                    if WinHttpReadData(request, into.as_mut_ptr().cast(), into.len() as u32, &mut read) == 0 {
                        return Err(last_error("cannot read the response"));
                    }
                    Ok(read as usize)
                })?;
            }
            return Ok((status, Vec::new()));
        }
        if plugin.is_some() && (300..400).contains(&status) {
            // Where it points, for `plugin_request` to follow.
            let mut wide_location = vec![0u16; 4096];
            let mut bytes = (wide_location.len() * 2) as u32;
            if WinHttpQueryHeaders(
                request,
                WINHTTP_QUERY_LOCATION,
                null(),
                wide_location.as_mut_ptr().cast(),
                &mut bytes,
                std::ptr::null_mut(),
            ) != 0
            {
                wide_location.truncate(bytes as usize / 2);
                LOCATION.with(|location| *location.borrow_mut() = Some(String::from_utf16_lossy(&wide_location)));
            }
        }
        let mut response = Vec::new();
        // An answer read as it was sent says how long it is: one longer
        // than allowed is refused before any of it is read, and the
        // buffer is made its size at once rather than grown by doubling,
        // which would copy a large file many times over. Its length, not
        // the most the caller would take: a small attachment read with a
        // limit of hundreds of megabytes takes only what it needs.
        if !gzip && let Some(length) = content_length(request) {
            if length > max_response as u64 {
                return Err(Failed { code: TOO_LARGE, text: "the response is too large".to_owned() });
            }
            response.reserve_exact(length as usize);
        }
        loop {
            // A large file may take long on a slow line; a stalled one still
            // fails on WinHTTP's receive timeout.
            let allowed = Duration::from_secs(180 + (max_response / (128 << 10)) as u64);
            if CDN_HOSTS.contains(&host_name) && started.elapsed() >= allowed {
                return Err("attachment transfer took too long".into());
            }
            if plugin.is_some() && started.elapsed() >= Duration::from_millis(receive_timeout_ms as u64) {
                return Err(Failed { code: ERROR_WINHTTP_TIMEOUT, text: "the answer took too long".to_owned() });
            }
            if !going() {
                return Err(UNWANTED.into());
            }
            let mut available = 0u32;
            if WinHttpQueryDataAvailable(request, &mut available) == 0 {
                return Err(last_error("cannot query the response length"));
            }
            if available == 0 {
                break;
            }
            let start = response.len();
            if start
                .checked_add(available as usize)
                .is_none_or(|total| total > max_response)
            {
                return Err(Failed { code: TOO_LARGE, text: "the response is too large".to_owned() });
            }
            response.resize(start + available as usize, 0);
            let mut read = 0u32;
            if WinHttpReadData(
                request,
                response[start..].as_mut_ptr().cast(),
                available,
                &mut read,
            ) == 0
            {
                return Err(last_error("cannot read the response"));
            }
            if read == 0 {
                return Err("the response ended during a read".into());
            }
            response.truncate(start + read as usize);
        }
        Ok((status, response))
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_part_is_read_into_its_place_and_must_be_exactly_as_long() {
        let mut file = vec![0xcc; 131_077];
        let sent = vec![42; file.len() - 2];
        let mut left = sent.as_slice();
        // Short reads are normal; the bytes around the part stay.
        let filled = fill_part(&mut file[1..131_076], |into| {
            let most = into.len().min(1537);
            Ok(std::io::Read::read(&mut left, &mut into[..most]).unwrap())
        });
        assert!(filled.is_ok());
        assert_eq!((file[0], file[131_076]), (0xcc, 0xcc));
        assert_eq!(&file[1..131_076], sent.as_slice());
        for mut wrong in [b"abc".as_slice(), b"abcde".as_slice()] {
            assert!(fill_part(&mut [0; 4], |into| Ok(std::io::Read::read(&mut wrong, into).unwrap())).is_err());
        }
        assert!(fill_part(&mut [0; 4], |_| Err("connection lost".into())).is_err());
    }

    #[test]
    fn a_large_download_is_split_into_at_most_eight_parts_of_at_least_four_mib() {
        use super::{MAX_DOWNLOAD, MOST_PARTS, PART, part_length};
        assert_eq!(part_length(1), None);
        assert_eq!(part_length(2 * PART - 1), None, "one part would be shorter than 4 MiB");
        assert_eq!(part_length(2 * PART), Some(PART));
        assert_eq!(part_length(100 << 20), Some(13_107_200), "a 100 MiB video");
        for size in [2 * PART, 2 * PART + 1, 3 * PART + 7, 8 * PART, 8 * PART + 1, 100_000_007, MAX_DOWNLOAD] {
            let each = part_length(size).unwrap();
            let parts = size.div_ceil(each);
            assert!((2..=MOST_PARTS).contains(&parts), "{size} in {parts} parts");
            assert!(each >= PART, "{size} in parts of {each}");
            // The parts cover the file exactly: every one but the last is
            // whole, and the last is not empty.
            assert!(size - (parts - 1) * each > 0 && size - (parts - 1) * each <= each);
        }
    }

    use super::*;

    #[test]
    fn a_redirect_elsewhere_carries_only_the_part_asked_for() {
        assert_eq!(carried("Authorization: secret\r\nrange: bytes=0-9\r\nAccept: */*\r\n"), "range: bytes=0-9\r\n");
        assert_eq!(carried("X-Range: 1\r\n"), "");
        assert_eq!(carried(""), "");
    }

    #[test]
    fn redirects_stay_on_https() {
        assert_eq!(redirected("https://github.com/a", "https://objects.example.com/b?c").as_deref(), Some("https://objects.example.com/b?c"));
        assert_eq!(redirected("https://github.com/a", "/b").as_deref(), Some("https://github.com/b"));
        assert_eq!(redirected("https://github.com/a", "http://github.com/b"), None);
        assert_eq!(redirected("https://github.com/a", "b"), None);
    }

    #[test]
    fn json_answers_come_gzipped_and_files_as_they_are() {
        let session = "Authorization: x\r\nContent-Type: application/json\r\n";
        assert!(asks_for_gzip(API_HOST, "Mozilla/5.0 Discord", session, false));
        assert!(asks_for_gzip("api.spotify.com", AGENT, "Authorization: Bearer x\r\n", false));
        assert!(asks_for_gzip("api.example.com", PLUGIN_AGENT, "", false));
        // A plugin that asks for an encoding of its own gets what it asked for.
        assert!(!asks_for_gzip("api.example.com", PLUGIN_AGENT, "Accept-Encoding: br\r\n", false));
        assert!(!asks_for_gzip("api.example.com", PLUGIN_AGENT, "x: 1\r\naccept-ENCODING : identity\r\n", false));
        // Attachments, their parts, uploads and public files are not.
        assert!(!asks_for_gzip("cdn.discordapp.com", AGENT, "", false));
        assert!(!asks_for_gzip("media.discordapp.net", AGENT, "", false));
        assert!(!asks_for_gzip("cdn.discordapp.com", PARTS_AGENT, "Range: bytes=0-9\r\n", false));
        assert!(!asks_for_gzip(UPLOAD_HOSTS[0], AGENT, "Content-Type: application/octet-stream\r\n", false));
        assert!(!asks_for_gzip("github.com", AGENT, "", true));
    }

    /// The host's JSON requests ask for gzip on the wire, and Discord's
    /// gzipped answer is read unpacked. Reaches httpbin.org (which echoes
    /// the headers it was sent) and discord.com, so it runs only when
    /// asked: `cargo test -p protoncord-phoenix-host --lib gzip -- --ignored`.
    #[test]
    #[ignore = "reaches httpbin.org and discord.com"]
    fn json_is_asked_for_gzipped_and_read_unpacked() {
        // WinHTTP adds the header when it sends, where a query of the
        // request's headers does not show it: the echo does.
        let (status, body) = request_host("httpbin.org", "GET", "/headers", None, "", AGENT, MAX_RESPONSE, 20_000).unwrap();
        assert_eq!(status, 200);
        let echoed: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(echoed["headers"]["Accept-Encoding"], "gzip", "{echoed}");
        // Discord answers that gzipped; what is read is its JSON.
        let (status, body) = request_host(API_HOST, "GET", "/api/v9/experiments", None, "", AGENT, MAX_RESPONSE, 20_000).unwrap();
        assert_eq!(status, 200);
        let json: serde_json::Value =
            serde_json::from_slice(&body).unwrap_or_else(|_| panic!("not JSON: {:02x?}", &body[..body.len().min(8)]));
        assert!(json.is_object(), "{json}");
        // An answer longer than the caller takes is refused.
        assert!(request_host(API_HOST, "GET", "/api/v9/experiments", None, "", AGENT, 8, 20_000).is_err());
    }

    #[test]
    fn a_plugins_request_goes_only_where_its_url_says_in_plain_sight() {
        assert_eq!(plugin_target("https://api.example.com/v1/x?y=1"), Ok(("api.example.com", "/v1/x?y=1")));
        assert_eq!(plugin_target("https://api.example.com"), Ok(("api.example.com", "/")));
        for url in [
            "http://api.example.com/",
            "https://api.example.com:444/",
            "https://user:pass@api.example.com/",
            "https://api.example.com@evil.example/",
            "https://API.example.com/",
            "https://api.example.com?x",
            "https://api.example.com/\\evil.example",
            "https://api.example.com/#x",
            "https://api.example.com/ x",
            "https://api.example.com/\u{e9}",
            "https:///x",
            "",
        ] {
            assert!(plugin_target(url).is_err(), "{url}");
        }
        assert_eq!(plugin_headers(""), Ok(()));
        assert_eq!(plugin_headers("Authorization: Bearer x\r\nContent-Type: application/json\r\n"), Ok(()));
        for headers in [
            "Authorization: Bearer x",
            "Host: evil.example\r\n",
            "hOsT: evil.example\r\n",
            "Content-Length: 0\r\n",
            "Transfer-Encoding: chunked\r\n",
            "X-A: b\nHost: evil.example\r\n",
            "X-A: b\rHost: evil.example\r\n",
            "X A: b\r\n",
            ": b\r\n",
            "no colon\r\n",
        ] {
            assert!(plugin_headers(headers).is_err(), "{headers:?}");
        }
        let never = |_: &str| -> bool { panic!("refused before anyone is asked") };
        let refused = plugin_request(1, &never, "GET", "ftp://api.example.com/", "", &[], 0, 0);
        assert!(matches!(refused, Err(Refused::Invalid(_))));
        assert_eq!(plugin_request(1, &|_| false, "GET", "https://api.example.com/", "", &[], 0, 0), Err(Refused::Host));
    }

    #[test]
    fn a_request_under_way_ends_when_its_plugin_is_unloaded() {
        // A server that accepts and never answers: the request waits on it.
        // WinHTTP only speaks HTTPS here, so the wait is in the handshake.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let held = std::thread::spawn(move || listener.accept().map(|(stream, _)| stream));
        let owner = 0xfeed_0001;
        let started = Instant::now();
        let waiting = std::thread::spawn(move || {
            // SAFETY: as in `exchange`: live NUL-terminated strings, and a
            // request handle that `Revocable` or `revoke` closes.
            unsafe {
                let (session, _temporary) = get_or_open_session(PLUGIN_AGENT).map_err(|failed| failed.text)?;
                let host = wide("127.0.0.1");
                let connection = Handle(WinHttpConnect(session, host.as_ptr(), port, 0));
                let (verb, object) = (wide("GET"), wide("/"));
                let request =
                    WinHttpOpenRequest(connection.0, verb.as_ptr(), object.as_ptr(), null(), null(), null(), WINHTTP_FLAG_SECURE);
                let id = NEXT_REQUEST.fetch_add(1, Ordering::Relaxed);
                FOR_PLUGINS.lock().unwrap().insert(id, (owner, request as usize));
                let revocable = Revocable(id);
                let sent = WinHttpSendRequest(request, null(), 0, std::ptr::null_mut(), 0, 0, 0) != 0
                    && WinHttpReceiveResponse(request, std::ptr::null_mut()) != 0;
                let revoked = !FOR_PLUGINS.lock().unwrap().contains_key(&revocable.0);
                Ok::<_, String>((sent, revoked))
            }
        });
        while !FOR_PLUGINS.lock().unwrap().values().any(|held| held.0 == owner) {
            assert!(started.elapsed() < Duration::from_secs(10));
            std::thread::sleep(Duration::from_millis(10));
        }
        std::thread::sleep(Duration::from_millis(200));
        revoke(owner);
        let (sent, revoked) = waiting.join().unwrap().unwrap();
        assert!(!sent && revoked);
        assert!(started.elapsed() < Duration::from_secs(8), "ended by the unload, not by a timeout");
        assert!(!FOR_PLUGINS.lock().unwrap().values().any(|held| held.0 == owner));
        // Under load the unload can come before WinHTTP connects, and then
        // nothing ever reaches the server: connect once so its accept ends.
        let _ = std::net::TcpStream::connect(("127.0.0.1", port));
        drop(held.join());
    }

    #[test]
    fn cdn_url_validation_accepts_discord_attachment_urls() {
        let (host, path) = parse_cdn_url(
            "https://cdn.discordapp.com/attachments/111/222/pc-abcd.pcaf?ex=1&is=2&hm=3",
            111,
            222,
        )
        .unwrap();
        assert_eq!(host, "cdn.discordapp.com");
        assert_eq!(path, "/attachments/111/222/pc-abcd.pcaf?ex=1&is=2&hm=3");

        let (host, _) = parse_cdn_url(
            "https://media.discordapp.net/attachments/111/222/pc-abcd.pcaf",
            111,
            222,
        )
        .unwrap();
        assert_eq!(host, "media.discordapp.net");
    }

    #[test]
    fn cdn_url_validation_rejects_untrusted_or_mismatched_urls() {
        assert!(
            parse_cdn_url(
                "http://cdn.discordapp.com/attachments/111/222/a.pcaf",
                111,
                222
            )
            .is_err()
        );
        assert!(
            parse_cdn_url("https://evil.example/attachments/111/222/a.pcaf", 111, 222).is_err()
        );
        assert!(
            parse_cdn_url(
                "https://cdn.discordapp.com:443/attachments/111/222/a.pcaf",
                111,
                222
            )
            .is_err()
        );
        assert!(
            parse_cdn_url(
                "https://user@cdn.discordapp.com/attachments/111/222/a.pcaf",
                111,
                222
            )
            .is_err()
        );
        assert!(
            parse_cdn_url(
                "https://cdn.discordapp.com/attachments/999/222/a.pcaf",
                111,
                222
            )
            .is_err()
        );
        assert!(
            parse_cdn_url(
                "https://cdn.discordapp.com/attachments/111/999/a.pcaf",
                111,
                222
            )
            .is_err()
        );
        assert!(
            parse_cdn_url(
                "https://cdn.discordapp.com/attachments/111/222/../secret",
                111,
                222
            )
            .is_err()
        );
        assert!(
            parse_cdn_url(
                "https://cdn.discordapp.com/attachments/111/222/sub/a.pcaf",
                111,
                222
            )
            .is_err()
        );
        assert!(
            parse_cdn_url(
                "https://cdn.discordapp.com/attachments/111/222/a.pcaf#frag",
                111,
                222
            )
            .is_err()
        );
    }

    /// A body larger than one part arrives whole, and one nobody waits for
    /// any more stops: a speed test's server takes what it is sent.
    #[test]
    #[ignore = "uploads a few megabytes of zeros to a public speed test"]
    fn a_large_body_arrives_in_parts() {
        let body = vec![0u8; (BODY_PART * 5) + 7];
        let post = |body: &[u8], going: &(dyn Fn() -> bool + Sync)| {
            exchange(
                "speed.cloudflare.com",
                "POST",
                "/__up",
                body,
                body.len() as u32,
                "Content-Type: application/octet-stream\r\n",
                AGENT,
                64 * 1024,
                60_000,
                None,
                Instant::now(),
                &mut None,
                false,
                None,
                going,
            )
        };
        let started = Instant::now();
        let (status, _) = post(&body, &|| true).map_err(|failed| failed.text).unwrap();
        assert_eq!(status, 200);
        println!("{} bytes in {} ms", body.len(), started.elapsed().as_millis());
        let asked = AtomicU64::new(0);
        let stopped = post(&body, &|| asked.fetch_add(1, Ordering::Relaxed) < 2);
        assert_eq!(stopped.map(|_| ()).map_err(|failed| failed.text), Err(UNWANTED.to_owned()));
        assert!(asked.load(Ordering::Relaxed) <= 3);
        // The connection it was on is not left in a state that breaks the
        // next request.
        assert_eq!(post(&body[..100], &|| true).map(|(status, _)| status).map_err(|failed| failed.text), Ok(200));
    }
}
