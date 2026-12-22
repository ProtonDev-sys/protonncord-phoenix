//! Encrypted files a plugin has the host fetch and open
//! (`messaging.open_sealed`), so a large file never crosses into the
//! plugin's process and back: the host downloads the ciphertext, opens it
//! in place with the key the plugin gives, and keeps the plaintext under a
//! handle. The plugin checks what it was told (the ciphertext's digest and
//! the start of the plaintext) and then has the host serve it on the
//! loopback media server (`serve_opened`) or drop it (`discard_opened`).
//!
//! Plaintext is zeroized when dropped. What a plugin leaves open is dropped
//! after `UNUSED_FOR`, when it unloads, and first when it holds too much.

use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    sync::{
        LazyLock, Mutex, PoisonError,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};
use zeroize::Zeroizing;

/// The most plaintext all plugins may have open and unserved at once.
const MOST_HELD: usize = 1 << 30;
/// The most files open and unserved at once.
const MOST_OPEN: usize = 64;
/// How long an opened file waits to be served before it is dropped. A
/// message's files are served together, so a small one waits for the largest,
/// which may take over an hour on a slow line (`net::download_cdn_exact`).
const UNUSED_FOR: Duration = Duration::from_secs(3 * 60 * 60);
/// The longest associated data a plugin may give.
pub(crate) const MAX_AAD: usize = 4096;

struct Opened {
    owner: u64,
    channel: u64,
    data: Zeroizing<Vec<u8>>,
    made: Instant,
}

#[derive(Default)]
struct Held {
    files: HashMap<u64, Opened>,
    bytes: usize,
}

impl Held {
    fn remove(&mut self, handle: u64) -> Option<Opened> {
        let opened = self.files.remove(&handle)?;
        self.bytes = self.bytes.saturating_sub(opened.data.len());
        Some(opened)
    }

    /// Takes out what has waited too long, then the oldest until `room` more
    /// bytes and one more file fit, for the caller to erase once unlocked.
    fn make_room(&mut self, room: usize) -> Vec<Opened> {
        let now = Instant::now();
        let stale: Vec<u64> = self
            .files
            .iter()
            .filter(|(_, opened)| now.duration_since(opened.made) >= UNUSED_FOR)
            .map(|(handle, _)| *handle)
            .collect();
        let mut retired: Vec<Opened> = stale.into_iter().filter_map(|handle| self.remove(handle)).collect();
        while !self.files.is_empty() && (self.files.len() >= MOST_OPEN || self.bytes.saturating_add(room) > MOST_HELD) {
            let Some(oldest) = self.files.iter().min_by_key(|(_, opened)| opened.made).map(|(handle, _)| *handle) else {
                break;
            };
            retired.extend(self.remove(oldest));
        }
        retired
    }
}

static HELD: LazyLock<Mutex<Held>> = LazyLock::new(Default::default);
static NEXT: AtomicU64 = AtomicU64::new(1);

/// What [`open`] gives the plugin.
pub(crate) struct Answer {
    pub(crate) handle: u64,
    pub(crate) digest: [u8; 32],
    pub(crate) length: usize,
    pub(crate) prefix: Vec<u8>,
}

impl Answer {
    /// As the plugin's sink is given it: the handle and the length
    /// little-endian, the digest between them, then the prefix.
    pub(crate) fn packed(&self) -> Zeroizing<Vec<u8>> {
        let mut out = Zeroizing::new(Vec::with_capacity(48 + self.prefix.len()));
        out.extend_from_slice(&self.handle.to_le_bytes());
        out.extend_from_slice(&self.digest);
        out.extend_from_slice(&(self.length as u64).to_le_bytes());
        out.extend_from_slice(&self.prefix);
        out
    }
}

impl Drop for Answer {
    fn drop(&mut self) {
        zeroize::Zeroize::zeroize(&mut self.prefix);
    }
}

/// Why a file did not open.
#[derive(Debug)]
pub(crate) enum OpenError {
    /// Its size is out of bounds.
    Size,
    /// It could not be fetched; it may be later.
    Fetch(String),
    /// It was fetched and did not open under its key: it is not what was
    /// sealed, and fetching it again does not change that.
    NotSealed,
}

impl std::fmt::Display for OpenError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Size => f.write_str("the file's size is out of bounds"),
            Self::Fetch(error) => f.write_str(error),
            Self::NotSealed => f.write_str("the file did not open: it is not what was sealed"),
        }
    }
}

/// Downloads attachment `attachment` of `channel` (exactly `size` bytes)
/// and opens it with AES-256-GCM, keeping the plaintext for `owner`. The
/// download ends soon after `going` says that nobody waits for it.
#[allow(clippy::too_many_arguments)]
pub(crate) fn open(
    owner: u64,
    channel: u64,
    attachment: u64,
    url: &str,
    size: usize,
    key: &[u8; 32],
    nonce: &[u8; 12],
    aad: &[u8],
    prefix: usize,
    going: &(dyn Fn() -> bool + Sync),
) -> Result<Answer, OpenError> {
    if !(17..=crate::net::MAX_DOWNLOAD).contains(&size) || aad.len() > MAX_AAD {
        return Err(OpenError::Size);
    }
    let mut blob = crate::net::download_cdn_exact(url, channel, attachment, size, going).map_err(OpenError::Fetch)?;
    let digest: [u8; 32] = Sha256::digest(&blob).into();
    protonncord_pcem::attachment::open_in_place(key, nonce, aad, &mut blob).map_err(|_| OpenError::NotSealed)?;
    let data = Zeroizing::new(blob);
    let length = data.len();
    let shown = data[..prefix.min(length)].to_vec();
    let handle = NEXT.fetch_add(1, Ordering::Relaxed);
    let mut held = HELD.lock().unwrap_or_else(PoisonError::into_inner);
    let retired = held.make_room(length);
    held.bytes = held.bytes.saturating_add(length);
    held.files.insert(handle, Opened { owner, channel, data, made: Instant::now() });
    drop(held);
    drop(retired);
    Ok(Answer { handle, digest, length, prefix: shown })
}

/// Serves what `handle` holds from `offset` on as file `index` of
/// `message`. Writes the URL and, for a picture or video, its size.
pub(crate) fn serve(
    owner: u64,
    handle: u64,
    message: u64,
    index: usize,
    offset: usize,
    name: &str,
    mime: &str,
) -> Result<String, &'static str> {
    let opened = {
        let mut held = HELD.lock().unwrap_or_else(PoisonError::into_inner);
        match held.files.get(&handle) {
            Some(opened) if opened.owner == owner => {}
            _ => return Err("no such opened file"),
        }
        held.remove(handle).ok_or("no such opened file")?
    };
    let Opened { channel, data, .. } = opened;
    if offset >= data.len() {
        return Err("the offset is past the file's end");
    }
    // Served from where it is: a file of hundreds of megabytes is neither
    // copied nor moved.
    let file = &data[offset..];
    let kind = mime.to_ascii_lowercase();
    let size = if kind.starts_with("image/") {
        protonncord_pcem::attachment::encoded_image_dimensions(file)
    } else if kind.starts_with("video/") {
        protonncord_pcem::attachment::encoded_video_dimensions(file)
    } else {
        None
    };
    let url = crate::media::register_from(owner, channel, message, index, name, mime, data, offset)?;
    Ok(serde_json::json!({
        "url": url,
        "width": size.map(|(width, _)| width),
        "height": size.map(|(_, height)| height),
    })
    .to_string())
}

/// Drops what `handle` holds, if it is `owner`'s.
pub(crate) fn discard(owner: u64, handle: u64) -> bool {
    let mut held = HELD.lock().unwrap_or_else(PoisonError::into_inner);
    let mine = held.files.get(&handle).is_some_and(|opened| opened.owner == owner);
    let retired = if mine { held.remove(handle) } else { None };
    drop(held);
    retired.is_some()
}

/// Drops everything a plugin that unloads left open.
pub(crate) fn revoke(owner: u64) {
    let mut held = HELD.lock().unwrap_or_else(PoisonError::into_inner);
    let mine: Vec<u64> = held.files.iter().filter(|(_, opened)| opened.owner == owner).map(|(handle, _)| *handle).collect();
    let retired: Vec<_> = mine.into_iter().filter_map(|handle| held.remove(handle)).collect();
    drop(held);
    drop(retired);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hold(owner: u64, bytes: usize) -> u64 {
        let handle = NEXT.fetch_add(1, Ordering::Relaxed);
        let mut held = HELD.lock().unwrap_or_else(PoisonError::into_inner);
        held.make_room(bytes);
        held.bytes += bytes;
        held.files.insert(handle, Opened { owner, channel: 1, data: Zeroizing::new(vec![7; bytes]), made: Instant::now() });
        handle
    }

    #[test]
    fn only_the_owner_discards_and_unloading_drops_the_rest() {
        let (mine, other) = (hold(901, 10), hold(902, 10));
        assert!(!discard(902, mine), "another plugin's handle is refused");
        assert!(discard(901, mine));
        assert!(!discard(901, mine), "a handle is used once");
        revoke(902);
        assert!(!discard(902, other), "unloading dropped it");
    }

    #[test]
    fn serving_is_refused_past_the_end_and_for_another_owner() {
        let handle = hold(903, 8);
        assert!(serve(904, handle, 1, 0, 0, "a.bin", "application/octet-stream").is_err());
        assert!(serve(903, handle, 1, 0, 8, "a.bin", "application/octet-stream").is_err());
        assert!(!discard(903, handle), "a refused serve still used the handle up");
    }

    #[test]
    fn a_size_out_of_bounds_is_refused_before_anything_is_fetched() {
        let url = "https://cdn.discordapp.com/attachments/1/2/a.bin";
        let refused = open(905, 1, 2, url, 16, &[0; 32], &[0; 12], b"", 0, &|| true);
        assert!(matches!(refused, Err(OpenError::Size)));
    }

    #[test]
    fn a_full_store_drops_the_oldest() {
        let mut held = Held::default();
        for handle in 0..MOST_OPEN as u64 {
            held.files.insert(handle, Opened { owner: 1, channel: 1, data: Zeroizing::new(vec![0; 1]), made: Instant::now() });
            held.bytes += 1;
        }
        held.make_room(1);
        assert_eq!(held.files.len(), MOST_OPEN - 1);
        assert_eq!(held.bytes, MOST_OPEN - 1);
    }
}
