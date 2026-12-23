//! Authenticated in-process loopback HTTP/1.1 media server for decrypted
//! attachments (images, videos, audio, and files).
//!
//! Plaintext bytes live strictly in memory, zeroized on eviction or plugin
//! unload, bound to `127.0.0.1:0` and gated by a fresh 256-bit random token per registration.
//! Supports `GET`, `HEAD`, and `Range: bytes=...` so Phoenix's native image
//! loader, video player, audio player, and download handler work natively.
//!
//! It also takes the uploads of drafts in protected conversations (`PUT`),
//! which Phoenix would otherwise send to Discord unencrypted; see
//! `crate::drafts`.

use std::{
    collections::{HashMap, HashSet, VecDeque},
    ffi::c_void,
    io::{BufRead, BufReader, ErrorKind, Read, Write},
    net::{Shutdown, SocketAddr, TcpListener, TcpStream},
    os::windows::io::AsRawSocket,
    ptr::null_mut,
    sync::{
        Arc, LazyLock, Mutex, OnceLock, PoisonError,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use subtle::ConstantTimeEq;
use windows_sys::Win32::{
    Foundation::{HANDLE_FLAG_INHERIT, SetHandleInformation},
    Security::Cryptography::{BCRYPT_USE_SYSTEM_PREFERRED_RNG, BCryptGenRandom},
    System::{
        Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize},
        LibraryLoader::{GetProcAddress, LoadLibraryA},
    },
    UI::Shell::SHCreateMemStream,
};
use windows_sys::core::GUID;
use zeroize::Zeroizing;

/// What decrypted files are kept for, at most. A 500 MiB video fits with
/// the pictures around it: a smaller store dropped every picture of the
/// conversation for one large file, and they were fetched again on the next
/// frame, which dropped the file.
const MAX_CACHE_BYTES: usize = 1 << 30;
const MAX_CACHE_ENTRIES: usize = 512;
/// The longest request, header or chunk-size line the server reads.
const MAX_LINE: usize = 8 * 1024;
/// The most header lines one request may carry.
const MAX_HEADERS: usize = 64;
/// The most connections served at once; more are closed unanswered.
const MAX_CONNECTIONS: usize = 128;
/// What a served file may do if a browser ever opens its URL: nothing. A
/// decrypted file comes from the other side of the conversation, and this
/// origin holds every other decrypted file.
const CONTENT_POLICY: &str =
    "sandbox; default-src 'none'; img-src 'self'; media-src 'self'; style-src 'unsafe-inline'";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct Key {
    channel: u64,
    message: u64,
    index: usize,
}

struct Entry {
    owner: u64,
    token: Zeroizing<String>,
    name: String,
    mime: String,
    data: Zeroizing<Vec<u8>>,
    /// Where the file starts in `data`: what is before it is never served.
    offset: usize,
    /// Lazily extracted PNG thumbnail for `video/*` entries when Phoenix
    /// requests `?format=webp` (its video poster URL convention).
    poster: OnceLock<Option<Arc<Zeroizing<Vec<u8>>>>>,
}

impl Entry {
    fn body(&self) -> &[u8] {
        &self.data[self.offset..]
    }
}

#[derive(Default)]
struct Cache {
    entries: HashMap<Key, Arc<Entry>>,
    order: VecDeque<Key>,
    total_bytes: usize,
}

impl Cache {
    /// Adds `entry`: the other messages whose files made room for it, and
    /// the files dropped, for the caller to erase once the cache is unlocked.
    fn insert(&mut self, key: Key, entry: Arc<Entry>) -> (HashSet<u64>, Vec<Arc<Entry>>) {
        let mut retired = Vec::new();
        if let Some(old) = self.entries.remove(&key) {
            self.total_bytes = self.total_bytes.saturating_sub(old.data.len());
            retired.push(old);
            self.order.retain(|k| *k != key);
        }
        let needed = entry.data.len();
        let mut evicted_messages = HashSet::new();
        while !self.order.is_empty()
            && (self.entries.len() >= MAX_CACHE_ENTRIES
                || self.total_bytes.saturating_add(needed) > MAX_CACHE_BYTES)
        {
            if let Some(oldest) = self.order.pop_front()
                && let Some(removed) = self.entries.remove(&oldest)
            {
                self.total_bytes = self.total_bytes.saturating_sub(removed.data.len());
                retired.push(removed);
                if oldest.message != key.message {
                    evicted_messages.insert(oldest.message);
                }
            }
        }
        self.total_bytes = self.total_bytes.saturating_add(needed);
        self.entries.insert(key, entry);
        self.order.push_back(key);
        (evicted_messages, retired)
    }

    fn get(&mut self, key: &Key, token: &str) -> Option<Arc<Entry>> {
        let entry = self.entries.get(key)?;
        if token.len() != entry.token.len() || !bool::from(token.as_bytes().ct_eq(entry.token.as_bytes())) {
            return None;
        }
        let entry = entry.clone();
        if self.order.back() != Some(key) {
            self.order.retain(|k| k != key);
            self.order.push_back(*key);
        }
        Some(entry)
    }

    /// Takes out `owner`'s files, for the caller to erase once the cache is
    /// unlocked.
    fn revoke(&mut self, owner: u64) -> Vec<Arc<Entry>> {
        let mut retired = Vec::new();
        let mut kept = VecDeque::with_capacity(self.order.len());
        for key in self.order.drain(..) {
            if let Some(entry) = self.entries.get(&key) {
                if entry.owner == owner {
                    if let Some(removed) = self.entries.remove(&key) {
                        self.total_bytes = self.total_bytes.saturating_sub(removed.data.len());
                        retired.push(removed);
                    }
                } else {
                    kept.push_back(key);
                }
            }
        }
        self.order = kept;
        if self.entries.is_empty() {
            self.entries.shrink_to_fit();
            self.order.shrink_to_fit();
        }
        retired
    }
}

struct Server {
    port: u16,
    token: String,
}

static SERVER: OnceLock<Result<Server, String>> = OnceLock::new();
static CACHE: LazyLock<Mutex<Cache>> = LazyLock::new(|| Mutex::new(Cache::default()));
/// Drafts' uploads by sink name; empty until Phoenix uploads.
static DRAFTS: LazyLock<Mutex<HashMap<String, Option<crate::drafts::File>>>> = LazyLock::new(Default::default);
const MAX_DRAFTS: usize = 64;

pub(crate) fn random_token() -> Result<String, String> {
    let mut bytes = [0u8; 32];
    // SAFETY: valid buffer with system preferred CSPRNG.
    let status = unsafe {
        BCryptGenRandom(
            std::ptr::null_mut(),
            bytes.as_mut_ptr(),
            bytes.len() as u32,
            BCRYPT_USE_SYSTEM_PREFERRED_RNG,
        )
    };
    if status != 0 {
        return Err(format!("BCryptGenRandom failed: {status:#x}"));
    }
    let mut hex = String::with_capacity(64);
    for b in bytes {
        use std::fmt::Write as _;
        let _ = write!(hex, "{b:02x}");
    }
    Ok(hex)
}

fn disable_inherit(sock: &impl AsRawSocket) {
    unsafe {
        let _ = SetHandleInformation(sock.as_raw_socket() as *mut c_void, HANDLE_FLAG_INHERIT, 0);
    }
}

fn ensure_server() -> Result<&'static Server, &'static str> {
    SERVER
        .get_or_init(|| {
            let token = random_token()?;
            let listener = TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], 0)))
                .map_err(|e| format!("cannot bind loopback media server: {e}"))?;
            disable_inherit(&listener);
            let port = listener
                .local_addr()
                .map_err(|e| format!("cannot read loopback media port: {e}"))?
                .port();
            let expected = token.clone();
            std::thread::Builder::new()
                .name("protoncord-media".into())
                .stack_size(128 * 1024)
                .spawn(move || serve_loop(listener, expected))
                .map_err(|e| format!("cannot start loopback media thread: {e}"))?;
            crate::log(
                "media",
                "INFO",
                &format!("loopback decrypted media server listening on 127.0.0.1:{port}"),
            );
            Ok(Server { port, token })
        })
        .as_ref()
        .map_err(|_| "loopback media server unavailable")
}

/// Registers a decrypted attachment in memory and returns its authenticated
/// loopback URL for Phoenix's native image/video/audio/download loaders.
pub(crate) fn register(
    owner: u64,
    channel: u64,
    message: u64,
    index: usize,
    name: &str,
    mime: &str,
    bytes: Vec<u8>,
) -> Result<String, &'static str> {
    register_from(owner, channel, message, index, name, mime, Zeroizing::new(bytes), 0)
}

/// [`register`] for a file that starts `offset` bytes into `data`, which is
/// kept as it is rather than moved down.
#[allow(clippy::too_many_arguments)]
pub(crate) fn register_from(
    owner: u64,
    channel: u64,
    message: u64,
    index: usize,
    name: &str,
    mime: &str,
    data: Zeroizing<Vec<u8>>,
    offset: usize,
) -> Result<String, &'static str> {
    if offset > data.len() {
        return Err("the offset is past the file's end");
    }
    let server = ensure_server()?;
    let safe_name = sanitize_name(name);
    let safe_mime = sanitize_mime(mime);
    // A URL given to a viewer must authorize only this file, even after an
    // edit or an account change reuses the same message and attachment slot.
    let token = Zeroizing::new(random_token().map_err(|_| "no randomness for a media URL")?);
    let entry = Arc::new(Entry {
        owner,
        token: token.clone(),
        name: safe_name.clone(),
        mime: safe_mime,
        data,
        offset,
        poster: OnceLock::new(),
    });
    let (evicted, retired) = CACHE
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .insert(Key { channel, message, index }, entry);
    if !evicted.is_empty() {
        crate::projection::evict_messages(&evicted);
    }
    drop(retired);
    Ok(format!(
        "http://127.0.0.1:{}/{}/{}/{}/{}/{}",
        server.port,
        token.as_str(),
        channel,
        message,
        index,
        percent_encode(&safe_name),
    ))
}

/// A new place on the loopback server for one draft's upload: its name and
/// the URL Phoenix uploads to.
pub(crate) fn draft_sink() -> Result<(String, String), &'static str> {
    let server = ensure_server()?;
    let sink = random_token().map_err(|_| "no randomness for a draft upload")?;
    let mut drafts = DRAFTS.lock().unwrap_or_else(PoisonError::into_inner);
    if drafts.len() >= MAX_DRAFTS {
        return Err("too many drafts are waiting");
    }
    drafts.insert(sink.clone(), None);
    let url = format!("http://127.0.0.1:{}/{}/draft/{sink}", server.port, server.token);
    Ok((sink, url))
}

/// Removes a draft's upload, returning the file if Phoenix uploaded it.
pub(crate) fn take_draft(sink: &str) -> Option<crate::drafts::File> {
    DRAFTS.lock().unwrap_or_else(PoisonError::into_inner).remove(sink).flatten()
}

/// A draft's file, which stays where it is, if Phoenix uploaded it.
pub(crate) fn draft(sink: &str) -> Option<crate::drafts::File> {
    DRAFTS.lock().unwrap_or_else(PoisonError::into_inner).get(sink).cloned().flatten()
}

/// Receives a draft's upload: the body of a `PUT` to its sink.
fn receive_draft(
    reader: &mut BufReader<TcpStream>,
    path: &str,
    expected_token: &str,
    length: Option<usize>,
    chunked: bool,
) -> &'static str {
    let mut parts = path.trim_start_matches('/').split('/');
    let (Some(token), Some("draft"), Some(sink), None) = (parts.next(), parts.next(), parts.next(), parts.next()) else {
        return "404 Not Found";
    };
    if token.len() != expected_token.len() || !bool::from(token.as_bytes().ct_eq(expected_token.as_bytes())) {
        return "404 Not Found";
    }
    if !matches!(DRAFTS.lock().unwrap_or_else(PoisonError::into_inner).get(sink), Some(None)) {
        return "404 Not Found";
    }
    let limit = protonncord_pcem::attachment::LIMIT;
    let mut body = Zeroizing::new(Vec::new());
    let read = if chunked {
        read_chunked(reader, &mut body, limit)
    } else {
        match length {
            Some(length) if length <= limit => {
                body.resize(length, 0);
                reader.read_exact(&mut body).is_ok()
            }
            _ => false,
        }
    };
    if !read {
        return "400 Bad Request";
    }
    match DRAFTS.lock().unwrap_or_else(PoisonError::into_inner).get_mut(sink) {
        Some(slot @ None) => *slot = Some(Arc::new(body)),
        _ => return "404 Not Found",
    }
    crate::drafts::arrived(sink);
    "200 OK"
}

/// Reads one line of at most `MAX_LINE` bytes into `line`, returning its
/// length. `None` is a longer line, which is left half read.
fn read_line(reader: &mut impl BufRead, line: &mut String) -> std::io::Result<Option<usize>> {
    line.clear();
    let read = (&mut *reader).take(MAX_LINE as u64).read_line(line)?;
    Ok((read < MAX_LINE || line.ends_with('\n')).then_some(read))
}

fn read_chunked(reader: &mut impl BufRead, body: &mut Vec<u8>, limit: usize) -> bool {
    let mut line = String::new();
    loop {
        let Ok(Some(_)) = read_line(reader, &mut line) else {
            return false;
        };
        let Ok(size) = usize::from_str_radix(line.trim().split(';').next().unwrap_or(""), 16) else {
            return false;
        };
        if size == 0 {
            // Trailers end with an empty line.
            for _ in 0..=MAX_HEADERS {
                match read_line(reader, &mut line) {
                    Ok(Some(0)) => return true,
                    Ok(Some(_)) if line.trim().is_empty() => return true,
                    Ok(Some(_)) => {}
                    _ => return false,
                }
            }
            return false;
        }
        if size > limit.saturating_sub(body.len()) {
            return false;
        }
        let start = body.len();
        body.resize(start + size, 0);
        let mut crlf = [0u8; 2];
        if reader.read_exact(&mut body[start..]).is_err() || reader.read_exact(&mut crlf).is_err() {
            return false;
        }
    }
}

/// Ends every file URL given so far, along with the projections that own
/// them, and returns the files for the caller to drop: erasing them takes a
/// while. Draft uploads have a separate lifetime and cache.
pub(crate) fn take_decrypted() -> impl Sized {
    std::mem::take(&mut *CACHE.lock().unwrap_or_else(PoisonError::into_inner))
}

pub(crate) fn revoke_generation(owner: u64) {
    let retired = CACHE
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .revoke(owner);
    drop(retired);
}

/// Whether `url` gives a file: one of this server's does until the file is
/// dropped, and of any other the host cannot say.
pub(crate) fn serves(url: &str) -> bool {
    let Some(Ok(server)) = SERVER.get() else { return true };
    let Some(path) = url.strip_prefix(&format!("http://127.0.0.1:{}", server.port)) else { return true };
    parse_media_path(path.split('?').next().unwrap_or(path)).is_some_and(|(key, token)| {
        CACHE.lock().unwrap_or_else(PoisonError::into_inner).get(&key, token).is_some()
    })
}

fn sanitize_name(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .filter(|&c| !c.is_control() && !matches!(c, '/' | '\\' | '"' | '\r' | '\n'))
        .take(180)
        .collect();
    if cleaned.is_empty() {
        "file.bin".into()
    } else {
        cleaned
    }
}

fn sanitize_mime(mime: &str) -> String {
    let base = mime.split(';').next().unwrap_or("").trim();
    if !base.is_empty()
        && base.len() <= 128
        && base
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"/+-._".contains(&b))
    {
        base.to_ascii_lowercase()
    } else {
        "application/octet-stream".into()
    }
}

/// Whether a browser given the URL shows the file or saves it. Only pictures,
/// video and sound are shown: a page or an SVG could run a script.
fn disposition(mime: &str) -> &'static str {
    let shown = mime != "image/svg+xml"
        && ["image/", "video/", "audio/"].iter().any(|kind| mime.starts_with(kind));
    if shown { "inline" } else { "attachment" }
}

fn percent_encode(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    for &b in name.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            use std::fmt::Write as _;
            let _ = write!(out, "%{b:02X}");
        }
    }
    out
}

fn is_benign_disconnect(err: &std::io::Error) -> bool {
    matches!(
        err.kind(),
        ErrorKind::TimedOut
            | ErrorKind::WouldBlock
            | ErrorKind::ConnectionReset
            | ErrorKind::ConnectionAborted
            | ErrorKind::BrokenPipe
            | ErrorKind::UnexpectedEof
    )
}

/// One of the `MAX_CONNECTIONS` places for a connection being served.
struct Place(&'static AtomicUsize);

impl Place {
    // Newer Rust calls it `try_update`; the workspace builds from 1.89 on.
    #[allow(deprecated)]
    fn take(taken: &'static AtomicUsize) -> Option<Self> {
        taken
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |n| (n < MAX_CONNECTIONS).then_some(n + 1))
            .ok()
            .map(|_| Self(taken))
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

fn serve_loop(listener: TcpListener, expected_token: String) {
    static CONNECTIONS: AtomicUsize = AtomicUsize::new(0);
    for stream in listener.incoming().flatten() {
        // Anything on this machine can connect; without a bound, connections
        // held open would each keep a thread.
        let Some(place) = Place::take(&CONNECTIONS) else {
            continue;
        };
        let token = expected_token.clone();
        // Spawn per-connection so simultaneous video streaming + image loading
        // never head-of-line block each other.
        let _ = std::thread::Builder::new()
            .name("protoncord-media-conn".into())
            .stack_size(256 * 1024)
            .spawn(move || {
                let _place = place;
                if let Err(err) = handle_connection(stream, &token)
                    && !is_benign_disconnect(&err)
                {
                    crate::log("media", "WARN", &format!("connection error: {err}"));
                }
            });
    }
}

fn query_wants_image_format(query: Option<&str>) -> bool {
    let Some(q) = query else { return false };
    q.split('&').any(|pair| {
        pair.split_once('=').is_some_and(|(k, v)| {
            k.eq_ignore_ascii_case("format")
                && matches!(
                    v.to_ascii_lowercase().as_str(),
                    "webp" | "png" | "jpeg" | "jpg" | "bmp"
                )
        })
    })
}

fn entry_poster(entry: &Entry) -> Option<Arc<Zeroizing<Vec<u8>>>> {
    entry
        .poster
        .get_or_init(|| {
            extract_video_poster_png(entry.body(), &entry.name, &entry.mime)
                .map(|bytes| Arc::new(Zeroizing::new(bytes)))
        })
        .clone()
}

fn handle_connection(mut stream: TcpStream, expected_token: &str) -> std::io::Result<()> {
    disable_inherit(&stream);
    let _ = stream.set_read_timeout(Some(Duration::from_secs(30)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(30)));
    let _ = stream.set_nodelay(true);
    let cloned = stream.try_clone()?;
    disable_inherit(&cloned);
    let mut reader = BufReader::new(cloned);
    let mut request_line = String::new();
    let mut line = String::new();
    loop {
        let Some(n) = read_line(&mut reader, &mut request_line)? else {
            write_simple(&mut stream, "414 URI Too Long")?;
            return Ok(());
        };
        if n == 0 {
            return Ok(());
        }
        let mut parts = request_line.split_whitespace();
        let (Some(method), Some(target)) = (parts.next(), parts.next()) else {
            crate::log("media", "WARN", "400 Bad Request");
            write_simple(&mut stream, "400 Bad Request")?;
            return Ok(());
        };
        let version = parts.next().unwrap_or("HTTP/1.1");
        let mut range_header: Option<String> = None;
        let mut close_requested = version.eq_ignore_ascii_case("HTTP/1.0");
        let mut content_length = None;
        let mut chunked = false;
        let mut ended = false;
        for _ in 0..=MAX_HEADERS {
            let Some(read) = read_line(&mut reader, &mut line)? else {
                break;
            };
            if read == 0 || line == "\r\n" || line == "\n" {
                ended = true;
                break;
            }
            if let Some((name, val)) = line.split_once(':') {
                if name.eq_ignore_ascii_case("range") {
                    range_header = Some(val.trim().to_owned());
                } else if name.eq_ignore_ascii_case("content-length") {
                    content_length = val.trim().parse().ok();
                } else if name.eq_ignore_ascii_case("transfer-encoding") {
                    chunked = val.to_ascii_lowercase().contains("chunked");
                } else if name.eq_ignore_ascii_case("connection") {
                    let lower = val.to_ascii_lowercase();
                    if lower.contains("close") {
                        close_requested = true;
                    } else if lower.contains("keep-alive") {
                        close_requested = false;
                    }
                }
            }
        }
        if !ended {
            // What follows would be read as the next request.
            write_simple(&mut stream, "431 Request Header Fields Too Large")?;
            return Ok(());
        }
        let (path, query) = match target.split_once('?') {
            Some((p, q)) => (p, Some(q)),
            None => (target, None),
        };
        if method == "PUT" {
            let status = receive_draft(&mut reader, path, expected_token, content_length, chunked);
            crate::log("media", "INFO", &format!("draft upload: {status}"));
            write_simple(&mut stream, status)?;
            return Ok(());
        }
        if method == "OPTIONS" {
            let resp = "HTTP/1.1 204 No Content\r\nAllow: GET, HEAD, OPTIONS\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
            stream.write_all(resp.as_bytes())?;
            return Ok(());
        }
        if method != "GET" && method != "HEAD" {
            crate::log("media", "WARN", &format!("405 {method}"));
            write_simple(&mut stream, "405 Method Not Allowed")?;
            return Ok(());
        }
        let Some((key, token)) = parse_media_path(path) else {
            crate::log("media", "WARN", &format!("404 unauthorized path (segments={})", path.split('/').count()));
            write_simple(&mut stream, "404 Not Found")?;
            return Ok(());
        };
        let entry = CACHE
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&key, token);
        let Some(entry) = entry else {
            crate::log("media", "WARN", &format!("404 cache miss ch={} msg={} idx={}", key.channel, key.message, key.index));
            write_simple(&mut stream, "404 Not Found")?;
            return Ok(());
        };
        // Phoenix appends `?format=webp` to a video's `proxy_url` to fetch a
        // poster image. Serving raw `video/mp4` bytes breaks its image decoder
        // and leaves a permanent grey box; extract and cache a PNG frame in RAM.
        let poster_buf: Option<Arc<Zeroizing<Vec<u8>>>>;
        let (body_bytes, mime, filename): (&[u8], &str, String) =
            if entry.mime.starts_with("video/") && query_wants_image_format(query) {
                let Some(poster) = entry_poster(&entry) else {
                    crate::log(
                        "media",
                        "WARN",
                        &format!("video poster unavailable for ch={} msg={} idx={}", key.channel, key.message, key.index),
                    );
                    write_simple(&mut stream, "404 Not Found")?;
                    return Ok(());
                };
                poster_buf = Some(poster);
                (
                    poster_buf.as_deref().unwrap().as_slice(),
                    "image/png",
                    format!("{}.png", entry.name),
                )
            } else {
                poster_buf = None;
                let _ = &poster_buf;
                (entry.body(), &entry.mime, entry.name.clone())
            };

        let total = body_bytes.len();
        let (status, start, end, content_range) = if let Some(ref raw_range) = range_header {
            match parse_range(raw_range, total) {
                Some((s, e)) => (
                    "206 Partial Content",
                    s,
                    e,
                    Some(format!("bytes {s}-{e}/{total}")),
                ),
                None => {
                    let resp = format!(
                        "HTTP/1.1 416 Range Not Satisfiable\r\nContent-Range: bytes */{total}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    );
                    stream.write_all(resp.as_bytes())?;
                    return Ok(());
                }
            }
        } else {
            ("200 OK", 0, total.saturating_sub(1), None)
        };
        let slice = if total == 0 {
            &[][..]
        } else {
            &body_bytes[start..=end]
        };
        let connection = if close_requested { "close" } else { "keep-alive" };
        let disposition = disposition(mime);
        let mut header = format!(
            "HTTP/1.1 {status}\r\n\
             Content-Type: {mime}\r\n\
             Content-Length: {}\r\n\
             Accept-Ranges: bytes\r\n\
             Cache-Control: private, no-store\r\n\
             X-Content-Type-Options: nosniff\r\n\
             Content-Security-Policy: {CONTENT_POLICY}\r\n\
             Cross-Origin-Resource-Policy: same-origin\r\n\
             Content-Disposition: {disposition}; filename=\"{filename}\"\r\n\
             Connection: {connection}\r\n",
            slice.len(),
        );
        if let Some(cr) = content_range {
            header.push_str(&format!("Content-Range: {cr}\r\n"));
        }
        header.push_str("\r\n");
        stream.write_all(header.as_bytes())?;
        if method == "GET" && !slice.is_empty() {
            stream.write_all(slice)?;
        }
        stream.flush()?;
        if close_requested {
            let _ = stream.shutdown(Shutdown::Write);
            return Ok(());
        }
    }
}

// ---------------------------------------------------------------------------
// In-memory Windows Media Foundation first-frame poster extractor (zero disk I/O)

struct ComPtr(*mut c_void);

impl Drop for ComPtr {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                let vtbl = *(self.0 as *const *const *const c_void);
                let release: unsafe extern "system" fn(*mut c_void) -> u32 =
                    std::mem::transmute(*vtbl.add(2));
                release(self.0);
            }
        }
    }
}

struct MfFns {
    startup: unsafe extern "system" fn(u32, u32) -> i32,
    shutdown: unsafe extern "system" fn() -> i32,
    create_attributes: unsafe extern "system" fn(*mut *mut c_void, u32) -> i32,
    create_media_type: unsafe extern "system" fn(*mut *mut c_void) -> i32,
    create_bytestream_on_stream: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> i32,
    create_source_reader:
        unsafe extern "system" fn(*mut c_void, *mut c_void, *mut *mut c_void) -> i32,
}

static MF_FNS: OnceLock<Option<MfFns>> = OnceLock::new();

fn mf_fns() -> Option<&'static MfFns> {
    MF_FNS
        .get_or_init(|| unsafe {
            let mfplat = LoadLibraryA(c"mfplat.dll".as_ptr().cast());
            let mfread = LoadLibraryA(c"mfreadwrite.dll".as_ptr().cast());
            if mfplat.is_null() || mfread.is_null() {
                return None;
            }
            let sym = |h, name: &std::ffi::CStr| {
                let p = GetProcAddress(h, name.as_ptr().cast())?;
                Some(p as *const c_void)
            };
            Some(MfFns {
                startup: std::mem::transmute(sym(mfplat, c"MFStartup")?),
                shutdown: std::mem::transmute(sym(mfplat, c"MFShutdown")?),
                create_attributes: std::mem::transmute(sym(mfplat, c"MFCreateAttributes")?),
                create_media_type: std::mem::transmute(sym(mfplat, c"MFCreateMediaType")?),
                create_bytestream_on_stream: std::mem::transmute(sym(
                    mfplat,
                    c"MFCreateMFByteStreamOnStream",
                )?),
                create_source_reader: std::mem::transmute(sym(
                    mfread,
                    c"MFCreateSourceReaderFromByteStream",
                )?),
            })
        })
        .as_ref()
}

fn extract_video_poster_png(data: &[u8], name: &str, mime: &str) -> Option<Vec<u8>> {
    const MF_VERSION: u32 = (0x0002 << 16) | 0x0070;
    const MFSTARTUP_LITE: u32 = 1;
    const FIRST_VIDEO_STREAM: u32 = 0xffff_fffc;
    const MAX_POSTER_SIDE: u32 = 640;

    const IID_IMF_ATTRIBUTES: GUID = GUID::from_u128(0x2cd2d921_c447_44a7_a13c_4adabfc247e3);
    const MF_BYTESTREAM_ORIGIN_NAME: GUID =
        GUID::from_u128(0xfc358288_3cb6_460c_a424_b6681260375a);
    const MF_BYTESTREAM_CONTENT_TYPE: GUID =
        GUID::from_u128(0xfc358289_3cb6_460c_a424_b6681260375a);
    const MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING: GUID =
        GUID::from_u128(0xfb394f3d_ccf1_42ee_bbb3_f9b845d5681d);
    const MF_MT_MAJOR_TYPE: GUID = GUID::from_u128(0x48eba18e_f8c9_4687_bf11_0a74c9f96a8f);
    const MF_MT_SUBTYPE: GUID = GUID::from_u128(0xf7e34c9a_42e8_4714_b74b_cb29d72c35e5);
    const MF_MT_FRAME_SIZE: GUID = GUID::from_u128(0x1652c33d_d6b2_4012_b834_72030849a37d);
    const MF_MT_DEFAULT_STRIDE: GUID = GUID::from_u128(0x644b4e48_1e02_4516_b0eb_c01ca9d49ac6);
    const MF_MEDIA_TYPE_VIDEO: GUID = GUID::from_u128(0x73646976_0000_0010_8000_00aa00389b71);
    const MF_VIDEO_FORMAT_RGB32: GUID = GUID::from_u128(0x00000016_0000_0010_8000_00aa00389b71);

    let len = u32::try_from(data.len()).ok()?;
    if len == 0 {
        return None;
    }
    let mf = mf_fns()?;
    unsafe {
        let co_hr = CoInitializeEx(null_mut(), COINIT_MULTITHREADED as u32);
        struct CoGuard(bool);
        impl Drop for CoGuard {
            fn drop(&mut self) {
                if self.0 {
                    unsafe { CoUninitialize() };
                }
            }
        }
        // S_OK (0) or S_FALSE (1) must be balanced with CoUninitialize.
        let _co = CoGuard(co_hr == 0 || co_hr == 1);

        if (mf.startup)(MF_VERSION, MFSTARTUP_LITE) < 0 {
            return None;
        }
        struct MfGuard(unsafe extern "system" fn() -> i32);
        impl Drop for MfGuard {
            fn drop(&mut self) {
                unsafe { (self.0)() };
            }
        }
        let _mf = MfGuard(mf.shutdown);

        let istream = ComPtr(SHCreateMemStream(data.as_ptr(), len));
        if istream.0.is_null() {
            return None;
        }
        let mut bs_raw = null_mut();
        if (mf.create_bytestream_on_stream)(istream.0, &mut bs_raw) < 0 || bs_raw.is_null() {
            return None;
        }
        let bytestream = ComPtr(bs_raw);

        // Provide filename and MIME hints via IMFAttributes so MF picks the right demuxer.
        let mut bs_attrs_raw = null_mut();
        let bs_vtbl = *(bytestream.0 as *const *const *const c_void);
        let qi: unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> i32 =
            std::mem::transmute(*bs_vtbl.add(0));
        if qi(bytestream.0, &IID_IMF_ATTRIBUTES, &mut bs_attrs_raw) >= 0 && !bs_attrs_raw.is_null()
        {
            let bs_attrs = ComPtr(bs_attrs_raw);
            let avtbl = *(bs_attrs.0 as *const *const *const c_void);
            let set_string: unsafe extern "system" fn(*mut c_void, *const GUID, *const u16) -> i32 =
                std::mem::transmute(*avtbl.add(25));
            let name_w: Vec<u16> = name.encode_utf16().chain([0]).collect();
            let mime_w: Vec<u16> = mime.encode_utf16().chain([0]).collect();
            let _ = set_string(bs_attrs.0, &MF_BYTESTREAM_ORIGIN_NAME, name_w.as_ptr());
            let _ = set_string(bs_attrs.0, &MF_BYTESTREAM_CONTENT_TYPE, mime_w.as_ptr());
        }

        let mut attrs_raw = null_mut();
        if (mf.create_attributes)(&mut attrs_raw, 1) < 0 || attrs_raw.is_null() {
            return None;
        }
        let attrs = ComPtr(attrs_raw);
        {
            let avtbl = *(attrs.0 as *const *const *const c_void);
            let set_u32: unsafe extern "system" fn(*mut c_void, *const GUID, u32) -> i32 =
                std::mem::transmute(*avtbl.add(21));
            let _ = set_u32(attrs.0, &MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING, 1);
        }

        let mut reader_raw = null_mut();
        if (mf.create_source_reader)(bytestream.0, attrs.0, &mut reader_raw) < 0
            || reader_raw.is_null()
        {
            return None;
        }
        let reader = ComPtr(reader_raw);

        let mut req_type_raw = null_mut();
        if (mf.create_media_type)(&mut req_type_raw) < 0 || req_type_raw.is_null() {
            return None;
        }
        let req_type = ComPtr(req_type_raw);
        {
            let tvtbl = *(req_type.0 as *const *const *const c_void);
            let set_guid: unsafe extern "system" fn(*mut c_void, *const GUID, *const GUID) -> i32 =
                std::mem::transmute(*tvtbl.add(24));
            if set_guid(req_type.0, &MF_MT_MAJOR_TYPE, &MF_MEDIA_TYPE_VIDEO) < 0
                || set_guid(req_type.0, &MF_MT_SUBTYPE, &MF_VIDEO_FORMAT_RGB32) < 0
            {
                return None;
            }
        }

        let rvtbl = *(reader.0 as *const *const *const c_void);
        let set_cur_type: unsafe extern "system" fn(
            *mut c_void,
            u32,
            *mut u32,
            *mut c_void,
        ) -> i32 = std::mem::transmute(*rvtbl.add(7));
        if set_cur_type(reader.0, FIRST_VIDEO_STREAM, null_mut(), req_type.0) < 0 {
            return None;
        }

        let read_sample: unsafe extern "system" fn(
            *mut c_void,
            u32,
            u32,
            *mut u32,
            *mut u32,
            *mut i64,
            *mut *mut c_void,
        ) -> i32 = std::mem::transmute(*rvtbl.add(9));

        let mut sample_opt = None;
        for _ in 0..12 {
            let (mut actual_idx, mut flags, mut ts) = (0u32, 0u32, 0i64);
            let mut sample_raw = null_mut();
            if read_sample(
                reader.0,
                FIRST_VIDEO_STREAM,
                0,
                &mut actual_idx,
                &mut flags,
                &mut ts,
                &mut sample_raw,
            ) < 0
            {
                return None;
            }
            if !sample_raw.is_null() {
                sample_opt = Some(ComPtr(sample_raw));
                break;
            }
            // MF_SOURCE_READERF_ENDOFSTREAM (0x2) or ERROR (0x1)
            if flags & 0x3 != 0 {
                return None;
            }
        }
        let sample = sample_opt?;

        // Read actual decoded frame dimensions and stride from the active output type.
        let get_cur_type: unsafe extern "system" fn(*mut c_void, u32, *mut *mut c_void) -> i32 =
            std::mem::transmute(*rvtbl.add(6));
        let mut cur_type_raw = null_mut();
        if get_cur_type(reader.0, FIRST_VIDEO_STREAM, &mut cur_type_raw) < 0
            || cur_type_raw.is_null()
        {
            return None;
        }
        let cur_type = ComPtr(cur_type_raw);
        let ctvtbl = *(cur_type.0 as *const *const *const c_void);
        let get_u64: unsafe extern "system" fn(*mut c_void, *const GUID, *mut u64) -> i32 =
            std::mem::transmute(*ctvtbl.add(8));
        let get_u32: unsafe extern "system" fn(*mut c_void, *const GUID, *mut u32) -> i32 =
            std::mem::transmute(*ctvtbl.add(7));

        let mut packed_size = 0u64;
        if get_u64(cur_type.0, &MF_MT_FRAME_SIZE, &mut packed_size) < 0 {
            return None;
        }
        let src_w = (packed_size >> 32) as u32;
        let src_h = (packed_size & 0xffff_ffff) as u32;
        if !(1..=16_384).contains(&src_w) || !(1..=16_384).contains(&src_h) {
            return None;
        }
        let mut stride_raw = 0u32;
        let stride = if get_u32(cur_type.0, &MF_MT_DEFAULT_STRIDE, &mut stride_raw) >= 0 {
            stride_raw as i32
        } else {
            (src_w as i32).checked_mul(4)?
        };
        let abs_stride = stride.unsigned_abs() as usize;
        if abs_stride < (src_w as usize).checked_mul(4)? {
            return None;
        }

        let svtbl = *(sample.0 as *const *const *const c_void);
        let convert_buf: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> i32 =
            std::mem::transmute(*svtbl.add(41));
        let mut buf_raw = null_mut();
        if convert_buf(sample.0, &mut buf_raw) < 0 || buf_raw.is_null() {
            return None;
        }
        let buf = ComPtr(buf_raw);
        let bvtbl = *(buf.0 as *const *const *const c_void);
        let lock_fn: unsafe extern "system" fn(
            *mut c_void,
            *mut *mut u8,
            *mut u32,
            *mut u32,
        ) -> i32 = std::mem::transmute(*bvtbl.add(3));
        let unlock_fn: unsafe extern "system" fn(*mut c_void) -> i32 =
            std::mem::transmute(*bvtbl.add(4));

        let mut ptr = null_mut();
        let mut max_len = 0u32;
        let mut cur_len = 0u32;
        if lock_fn(buf.0, &mut ptr, &mut max_len, &mut cur_len) < 0 || ptr.is_null() {
            return None;
        }
        struct UnlockGuard(
            *mut c_void,
            unsafe extern "system" fn(*mut c_void) -> i32,
        );
        impl Drop for UnlockGuard {
            fn drop(&mut self) {
                unsafe { (self.1)(self.0) };
            }
        }
        let _unlock = UnlockGuard(buf.0, unlock_fn);

        let required = abs_stride.checked_mul(src_h as usize)?;
        if (cur_len as usize) < required {
            return None;
        }
        let frame = std::slice::from_raw_parts(ptr, required);

        // Downscale proportionally if larger than MAX_POSTER_SIDE to keep PNG small and fast.
        let (dst_w, dst_h) = if src_w.max(src_h) > MAX_POSTER_SIDE {
            if src_w >= src_h {
                (
                    MAX_POSTER_SIDE,
                    ((u64::from(src_h) * u64::from(MAX_POSTER_SIDE)) / u64::from(src_w)).max(1)
                        as u32,
                )
            } else {
                (
                    ((u64::from(src_w) * u64::from(MAX_POSTER_SIDE)) / u64::from(src_h)).max(1)
                        as u32,
                    MAX_POSTER_SIDE,
                )
            }
        } else {
            (src_w, src_h)
        };
        let mut rgb = Zeroizing::new(Vec::with_capacity((dst_w * dst_h * 3) as usize));
        for dy in 0..dst_h {
            let sy = ((u64::from(dy) * u64::from(src_h)) / u64::from(dst_h)) as usize;
            let row_idx = if stride < 0 {
                (src_h as usize - 1) - sy
            } else {
                sy
            };
            let row = &frame[row_idx * abs_stride..row_idx * abs_stride + src_w as usize * 4];
            for dx in 0..dst_w {
                let sx = ((u64::from(dx) * u64::from(src_w)) / u64::from(dst_w)) as usize;
                let px = &row[sx * 4..sx * 4 + 3]; // BGRX
                rgb.push(px[2]); // R
                rgb.push(px[1]); // G
                rgb.push(px[0]); // B
            }
        }
        Some(encode_rgb_png(dst_w, dst_h, &rgb))
    }
}

/// Encodes an opaque 24-bit RGB image as a valid PNG using stored zlib blocks
/// (zero external dependencies, fast, and decodable by every image decoder).
fn encode_rgb_png(width: u32, height: u32, rgb: &[u8]) -> Vec<u8> {
    fn crc32(data: &[u8]) -> u32 {
        let mut crc = 0xffff_ffffu32;
        for &b in data {
            crc ^= u32::from(b);
            for _ in 0..8 {
                crc = if crc & 1 != 0 {
                    (crc >> 1) ^ 0xedb8_8320
                } else {
                    crc >> 1
                };
            }
        }
        !crc
    }
    fn push_chunk(out: &mut Vec<u8>, kind: &[u8; 4], payload: &[u8]) {
        out.extend_from_slice(&(payload.len() as u32).to_be_bytes());
        let start = out.len();
        out.extend_from_slice(kind);
        out.extend_from_slice(payload);
        let crc = crc32(&out[start..]);
        out.extend_from_slice(&crc.to_be_bytes());
    }

    let row_bytes = width as usize * 3;
    let raw_len = (row_bytes + 1) * height as usize;
    let mut raw = Vec::with_capacity(raw_len);
    for y in 0..height as usize {
        raw.push(0); // filter type None
        raw.extend_from_slice(&rgb[y * row_bytes..(y + 1) * row_bytes]);
    }

    // Write the stored zlib stream directly into IDAT rather than copying it.
    let blocks = raw.len().div_ceil(65_535);
    let zlib_len = raw.len() + blocks * 5 + 6;
    let mut png = Vec::with_capacity(zlib_len + 57);
    png.extend_from_slice(b"\x89PNG\r\n\x1a\n");
    let mut ihdr = [0u8; 13];
    ihdr[0..4].copy_from_slice(&width.to_be_bytes());
    ihdr[4..8].copy_from_slice(&height.to_be_bytes());
    ihdr[8] = 8; // bit depth
    ihdr[9] = 2; // color type RGB
    push_chunk(&mut png, b"IHDR", &ihdr);
    png.extend_from_slice(&(zlib_len as u32).to_be_bytes());
    let idat_start = png.len();
    png.extend_from_slice(b"IDAT");
    png.extend_from_slice(&[0x78, 0x01]);
    let mut adler_a = 1u32;
    let mut adler_b = 0u32;
    for &b in &raw {
        adler_a = (adler_a + u32::from(b)) % 65_521;
        adler_b = (adler_b + adler_a) % 65_521;
    }
    for (i, chunk) in raw.chunks(65_535).enumerate() {
        png.push(u8::from(i + 1 == blocks));
        let len = chunk.len() as u16;
        png.extend_from_slice(&len.to_le_bytes());
        png.extend_from_slice(&(!len).to_le_bytes());
        png.extend_from_slice(chunk);
    }
    png.extend_from_slice(&((adler_b << 16) | adler_a).to_be_bytes());
    let idat_crc = crc32(&png[idat_start..]);
    png.extend_from_slice(&idat_crc.to_be_bytes());
    push_chunk(&mut png, b"IEND", &[]);
    png
}

fn write_simple(stream: &mut TcpStream, status: &str) -> std::io::Result<()> {
    let resp = format!(
        "HTTP/1.1 {status}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
    );
    stream.write_all(resp.as_bytes())?;
    let _ = stream.shutdown(Shutdown::Write);
    Ok(())
}

fn parse_media_path(path: &str) -> Option<(Key, &str)> {
    let mut parts = path.trim_start_matches('/').split('/');
    let token = parts.next()?;
    let channel = parts.next()?.parse().ok()?;
    let message = parts.next()?.parse().ok()?;
    let index = parts.next()?.parse().ok()?;
    // Filename tail is optional/ignored for lookup (used by Phoenix for extension hints).
    Some((Key { channel, message, index }, token))
}

fn parse_range(header: &str, total: usize) -> Option<(usize, usize)> {
    if total == 0 {
        return None;
    }
    let spec = header.strip_prefix("bytes=")?.split(',').next()?.trim();
    let (start_s, end_s) = spec.split_once('-')?;
    if start_s.is_empty() {
        let suffix: usize = end_s.parse().ok()?;
        if suffix == 0 {
            return None;
        }
        let start = total.saturating_sub(suffix);
        return Some((start, total - 1));
    }
    let start: usize = start_s.parse().ok()?;
    if start >= total {
        return None;
    }
    let end = if end_s.is_empty() {
        total - 1
    } else {
        end_s.parse::<usize>().ok()?.min(total - 1)
    };
    (start <= end).then_some((start, end))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;

    fn http_get(url: &str, extra_headers: &str) -> (String, Vec<u8>) {
        let rest = url.strip_prefix("http://").unwrap();
        let (host_port, path) = rest.split_once('/').unwrap();
        let mut stream = TcpStream::connect(host_port).unwrap();
        let req = format!(
            "GET /{path} HTTP/1.1\r\nHost: {host_port}\r\n{extra_headers}Connection: close\r\n\r\n"
        );
        stream.write_all(req.as_bytes()).unwrap();
        let mut buf = Vec::new();
        stream.read_to_end(&mut buf).unwrap();
        let split = buf.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
        (
            String::from_utf8_lossy(&buf[..split]).into_owned(),
            buf[split + 4..].to_vec(),
        )
    }

    #[test]
    fn a_dropped_files_address_is_known_to_be_dead() {
        let url = register(913, 18, 30, 0, "a b.png", "image/png", vec![1, 2, 3]).unwrap();
        assert!(serves(&url) && serves(&format!("{url}?format=webp")));
        let token = url.split('/').nth(3).unwrap();
        assert!(!serves(&url.replace(token, &"0".repeat(64))));
        assert!(serves("https://cdn.discordapp.com/attachments/1/2/a.png"), "not this server's to say");
        revoke_generation(913);
        assert!(!serves(&url));
    }

    #[test]
    fn a_file_is_served_from_where_it_starts_never_what_is_before_it() {
        let held = Zeroizing::new(b"private:hello".to_vec());
        let url = register_from(912, 18, 29, 0, "a.txt", "text/plain", held, 8).unwrap();
        assert_eq!(http_get(&url, "").1, b"hello");
        let (headers, body) = http_get(&url, "Range: bytes=0-2\r\n");
        assert!(headers.contains("Content-Range: bytes 0-2/5"));
        assert_eq!(body, b"hel");
        assert!(register_from(912, 18, 29, 1, "a.txt", "text/plain", Zeroizing::new(vec![1]), 2).is_err());
        revoke_generation(912);
    }

    #[test]
    fn serves_full_range_and_revokes_on_unload() {
        let url = register(
            999,
            10,
            20,
            0,
            "clip.mp4",
            "video/mp4",
            b"0123456789abcdef".to_vec(),
        )
        .unwrap();
        assert!(url.starts_with("http://127.0.0.1:"));
        assert!(url.ends_with("/clip.mp4"));

        let (hdr, body) = http_get(&url, "");
        assert!(hdr.starts_with("HTTP/1.1 200 OK"));
        assert!(hdr.contains("Content-Type: video/mp4"));
        assert!(hdr.contains("Accept-Ranges: bytes"));
        assert_eq!(body, b"0123456789abcdef");

        let (hdr, body) = http_get(&url, "Range: bytes=4-9\r\n");
        assert!(hdr.starts_with("HTTP/1.1 206 Partial Content"));
        assert!(hdr.contains("Content-Range: bytes 4-9/16"));
        assert_eq!(body, b"456789");

        // Wrong token must 404.
        let bad_url = url.replacen(url.split('/').nth(3).unwrap(), &"0".repeat(64), 1);
        let (hdr, _) = http_get(&bad_url, "");
        assert!(hdr.starts_with("HTTP/1.1 404 Not Found"));

        // Revocation removes entry immediately.
        revoke_generation(999);
        let (hdr, _) = http_get(&url, "");
        assert!(hdr.starts_with("HTTP/1.1 404 Not Found"));
    }

    #[test]
    fn a_media_url_authorizes_only_one_registration() {
        let file = |index, bytes: &[u8]| {
            register(996, 14, 24, index, "a.txt", "text/plain", bytes.to_vec()).unwrap()
        };
        let first = file(0, b"first");
        let second = file(1, b"second");
        let other = first.replace("/14/24/0/", "/14/24/1/");
        assert!(http_get(&other, "").0.starts_with("HTTP/1.1 404"));
        assert_eq!(http_get(&second, "").1, b"second");
        let replacement = file(0, b"replacement");
        assert!(http_get(&first, "").0.starts_with("HTTP/1.1 404"));
        assert_eq!(http_get(&replacement, "").1, b"replacement");
        revoke_generation(996);
    }

    /// Sends exactly `request` and returns the status line of the answer.
    fn http_status(request: &[u8]) -> String {
        let server = ensure_server().unwrap();
        let mut stream = TcpStream::connect(("127.0.0.1", server.port)).unwrap();
        stream.write_all(request).unwrap();
        let mut answer = String::new();
        stream.read_to_string(&mut answer).unwrap();
        answer.lines().next().unwrap_or_default().to_owned()
    }

    #[test]
    fn a_file_that_could_run_a_script_is_saved_not_shown() {
        assert_eq!(disposition("image/png"), "inline");
        assert_eq!(disposition("video/mp4"), "inline");
        assert_eq!(disposition("audio/ogg"), "inline");
        assert_eq!(disposition("image/svg+xml"), "attachment");
        assert_eq!(disposition("text/html"), "attachment");
        assert_eq!(disposition("application/pdf"), "attachment");

        let url = register(997, 12, 22, 0, "page.html", "text/html", b"<script>1</script>".to_vec()).unwrap();
        let (hdr, body) = http_get(&url, "");
        assert!(hdr.starts_with("HTTP/1.1 200 OK"));
        assert!(hdr.contains("Content-Disposition: attachment; filename=\"page.html\""));
        assert!(hdr.contains("Content-Security-Policy: sandbox; default-src 'none';"));
        assert!(hdr.contains("X-Content-Type-Options: nosniff"));
        assert_eq!(body, b"<script>1</script>");
        revoke_generation(997);
    }

    #[test]
    fn over_long_lines_and_endless_headers_are_refused() {
        // Each request ends where the server stops reading, so nothing is
        // left unread to reset the connection before the answer arrives.
        let mut long_target = b"GET /".to_vec();
        long_target.resize(MAX_LINE, b'a');
        assert_eq!(http_status(&long_target), "HTTP/1.1 414 URI Too Long");

        let mut long_header = b"GET / HTTP/1.1\r\nX-Pad: ".to_vec();
        long_header.resize(long_header.len() + MAX_LINE - 7, b'a');
        assert_eq!(http_status(&long_header), "HTTP/1.1 431 Request Header Fields Too Large");

        let many = format!("GET / HTTP/1.1\r\n{}", "X-Pad: a\r\n".repeat(MAX_HEADERS + 1));
        assert_eq!(http_status(many.as_bytes()), "HTTP/1.1 431 Request Header Fields Too Large");

        let mut line = String::new();
        let mut short = std::io::Cursor::new(b"ab\r\ncd".to_vec());
        assert_eq!(read_line(&mut short, &mut line).unwrap(), Some(4));
        assert_eq!(read_line(&mut short, &mut line).unwrap(), Some(2));
        assert_eq!(read_line(&mut short, &mut line).unwrap(), Some(0));
        let mut exact = vec![b'a'; MAX_LINE - 1];
        exact.push(b'\n');
        assert_eq!(read_line(&mut std::io::Cursor::new(exact), &mut line).unwrap(), Some(MAX_LINE));
    }

    #[test]
    fn a_chunked_upload_cannot_pass_its_limit() {
        let chunked = |input: &[u8], limit| {
            let mut body = Vec::new();
            read_chunked(&mut std::io::Cursor::new(input.to_vec()), &mut body, limit).then_some(body)
        };
        assert_eq!(chunked(b"4\r\nabcd\r\n2;x=y\r\nef\r\n0\r\nT: 1\r\n\r\n", 6).as_deref(), Some(&b"abcdef"[..]));
        assert_eq!(chunked(b"4\r\nabcd\r\n2\r\nef\r\n0\r\n\r\n", 5), None);
        // A size that would wrap the running total.
        assert_eq!(chunked(b"1\r\na\r\nffffffffffffffff\r\n", 16), None);
        assert_eq!(chunked(&vec![b'1'; MAX_LINE + 1], 16), None);
        // Trailers without end.
        let trailers = format!("0\r\n{}", "T: 1\r\n".repeat(MAX_HEADERS + 2));
        assert_eq!(chunked(trailers.as_bytes(), 16), None);
    }

    #[test]
    fn connections_beyond_the_bound_are_not_served() {
        static TAKEN: AtomicUsize = AtomicUsize::new(0);
        let mut places: Vec<Place> = std::iter::from_fn(|| Place::take(&TAKEN)).take(MAX_CONNECTIONS * 2).collect();
        assert_eq!(places.len(), MAX_CONNECTIONS);
        assert!(Place::take(&TAKEN).is_none());
        places.pop();
        assert!(Place::take(&TAKEN).is_some());
        drop(places);
        assert_eq!(TAKEN.load(Ordering::Acquire), 0);
    }

    #[test]
    fn poster_query_detection_and_png_encoding() {
        assert!(query_wants_image_format(Some("format=webp")));
        assert!(query_wants_image_format(Some("width=400&format=webp&height=225")));
        assert!(query_wants_image_format(Some("FORMAT=PNG")));
        assert!(!query_wants_image_format(Some("width=400&height=225")));
        assert!(!query_wants_image_format(None));

        let png = encode_rgb_png(2, 1, &[255, 0, 0, 0, 255, 0]);
        assert!(png.starts_with(b"\x89PNG\r\n\x1a\n"));
        assert_eq!(
            protonncord_pcem::attachment::encoded_image_dimensions(&png),
            Some((2, 1))
        );
        assert!(png.ends_with(b"IEND\xae\x42\x60\x82"));
    }

    #[test]
    fn video_poster_request_does_not_serve_raw_mp4_bytes() {
        let url = register(
            998,
            11,
            21,
            0,
            "broken.mp4",
            "video/mp4",
            b"not a real mp4 stream".to_vec(),
        )
        .unwrap();
        let (hdr, _) = http_get(&format!("{url}?format=webp"), "");
        assert!(hdr.starts_with("HTTP/1.1 404 Not Found"));
        revoke_generation(998);
    }
}
