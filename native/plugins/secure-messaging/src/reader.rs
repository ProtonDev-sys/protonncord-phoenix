//! A conversation's verified history: which fetched envelopes are current
//! records Phoenix may show decrypted, and the encrypted files they carry.
use super::*;
use pcem::attachment::{self, Bundle, OpenFile};
use std::{collections::BTreeSet, fmt::Write as _};
use zeroize::Zeroizing;

#[cfg(test)]
mod tests;

#[derive(Clone, Deserialize, PartialEq, Eq)]
pub(super) struct RemoteFile {
    id: String,
    filename: String,
    size: usize,
    url: String,
}

/// The newest page of the conversation, at most 50 records.
pub(super) fn fetch_page(fetch: impl FnOnce(u64) -> Option<String>) -> Option<Vec<DiscordMessage>> {
    let records: Vec<DiscordMessage> = serde_json::from_str(&fetch(0)?).ok()?;
    (records.len() <= 50).then_some(records)
}

pub(super) fn accept_history(
    state: &mut State,
    local: &str,
    channel: &str,
    peers: &[String],
    mut messages: Vec<DiscordMessage>,
) -> (bool, Vec<DiscordMessage>) {
    // A page containing contradictory versions of one server record has no
    // authoritative current version. Identical duplicates coalesce.
    messages.sort_by(|a, b| a.id.cmp(&b.id));
    let ambiguous: BTreeSet<_> = messages
        .windows(2)
        .filter(|p| p[0].id == p[1].id && p[0] != p[1])
        .map(|p| p[0].id.clone())
        .collect();
    messages.dedup();
    messages.retain(|m| !ambiguous.contains(&m.id) && m.incoming(channel).is_some());
    messages.sort_by_key(|m| {
        (
            m.incoming(channel).unwrap().published(),
            m.id.parse::<u64>().unwrap(),
        )
    });
    let mut changed = false;
    for message in &messages {
        let input = message.incoming(channel).unwrap();
        if input.author != local
            && peers.iter().any(|p| p == input.author)
            && input.content.starts_with(pcem::ANNOUNCEMENT)
            && let Ok((key, created)) = pcem::verify_announcement(input.content, input.author)
        {
            changed |= state.observe_announcement(key, created, input.published(), pcem::now());
        }
    }
    if !state.conversations.contains_key(channel) {
        return (changed, Vec::new());
    }
    messages.retain(|message| {
        let input = message.incoming(channel).unwrap();
        let Ok(envelope) = pcem::Envelope::parse(input.content, channel, input.author) else {
            return false;
        };
        if state
            .open_message(local, &input, &envelope)
            .map(Zeroizing::new)
            .is_err()
        {
            return false;
        }
        let Ok(recorded) = state.record(&input, &envelope) else {
            return false;
        };
        changed |= recorded;
        true
    });
    messages.sort_by_key(|m| std::cmp::Reverse(m.id.parse::<u64>().unwrap()));
    (changed, messages)
}

fn validate_and_order<'a>(
    bundle: &Bundle,
    rows: &'a [RemoteFile],
    channel: u64,
) -> Result<Vec<(u64, &'a RemoteFile)>> {
    const INVALID: &str = "Encrypted file list is invalid or exceeds the 500 MiB limit";
    if rows.len() != bundle.count() {
        return Err(INVALID);
    }
    let mut ids = BTreeSet::new();
    let mut total = 0usize;
    let mut ordered = Vec::with_capacity(bundle.count());
    for i in 0..bundle.count() {
        let name = bundle.filename(i);
        let row = rows.iter().find(|r| r.filename == name).ok_or(INVALID)?;
        let id: u64 = row.id.parse().map_err(|_| INVALID)?;
        if !pcem::snowflake(&row.id) || id.to_string() != row.id || !ids.insert(id) || row.size < 21
        {
            return Err(INVALID);
        }
        total = total
            .checked_add(row.size)
            .filter(|&v| v <= attachment::LIMIT)
            .ok_or(INVALID)?;
        // Match the raw origin and path before any URL normalization. Only the CDN
        // signature query may vary. The host independently enforces origin and IDs.
        let path = row.url.split('?').next().ok_or(INVALID)?;
        if row.url.len() > 4096
            || !row.url.bytes().all(|b| (33..127).contains(&b))
            || row.url.contains(['\\', '#'])
            || !["cdn.discordapp.com", "media.discordapp.net"]
                .iter()
                .any(|host| path == format!("https://{host}/attachments/{channel}/{id}/{name}"))
        {
            return Err(INVALID);
        }
        ordered.push((id, row));
    }
    Ok(ordered)
}

pub(super) fn download_files_with_ids(
    bundle: &Bundle,
    rows: &[RemoteFile],
    channel: u64,
    author: &str,
    active: impl Fn() -> bool,
    mut download: impl FnMut(u64, &str, usize) -> Result<Vec<u8>>,
) -> Result<Vec<(u64, OpenFile)>> {
    let ordered = validate_and_order(bundle, rows, channel)?;
    let mut blobs = Vec::with_capacity(ordered.len());
    let mut ordered_ids = Vec::with_capacity(ordered.len());
    for (id, row) in ordered {
        if !active() {
            return Err("File request closed");
        }
        let bytes = download(id, &row.url, row.size)?;
        if bytes.len() != row.size {
            return Err("Encrypted file download is incomplete");
        }
        ordered_ids.push(id);
        blobs.push(bytes);
    }
    if !active() {
        return Err("File request closed");
    }
    let opened = bundle
        .open(&channel.to_string(), author, &blobs)
        .map_err(|_| "Encrypted file authentication or metadata validation failed")?;
    if !active() {
        return Err("File request closed");
    }
    Ok(ordered_ids.into_iter().zip(opened).collect())
}

/// Downloads all files in `bundle` concurrently when `bundle.count() > 1`, then
/// authenticates and decrypts the complete bundle in exact manifest order.
pub(super) fn download_files_parallel(
    bundle: &Bundle,
    rows: &[RemoteFile],
    channel: u64,
    author: &str,
    download: &(impl Fn(u64, &str, usize) -> Result<Vec<u8>> + Sync),
) -> Result<Vec<(u64, OpenFile)>> {
    let ordered = validate_and_order(bundle, rows, channel)?;
    if ordered.len() <= 1 {
        return download_files_with_ids(bundle, rows, channel, author, || true, |id, url, cap| {
            download(id, url, cap)
        });
    }
    let downloaded: Vec<Result<(u64, Vec<u8>)>> = std::thread::scope(|scope| {
        let handles: Vec<_> = ordered
            .iter()
            .map(|&(id, row)| {
                scope.spawn(move || {
                    let bytes = download(id, &row.url, row.size)?;
                    if bytes.len() != row.size {
                        return Err("Encrypted file download is incomplete");
                    }
                    Ok((id, bytes))
                })
            })
            .collect();
        handles
            .into_iter()
            .map(|h| h.join().map_err(|_| "Encrypted file download failed")?)
            .collect()
    });
    let mut ordered_ids = Vec::with_capacity(downloaded.len());
    let mut blobs = Vec::with_capacity(downloaded.len());
    for item in downloaded {
        let (id, bytes) = item?;
        ordered_ids.push(id);
        blobs.push(bytes);
    }
    let opened = bundle
        .open(&channel.to_string(), author, &blobs)
        .map_err(|_| "Encrypted file authentication or metadata validation failed")?;
    Ok(ordered_ids.into_iter().zip(opened).collect())
}

#[cfg(test)]
fn download_files(
    bundle: &Bundle,
    rows: &[RemoteFile],
    channel: u64,
    author: &str,
    active: impl Fn() -> bool,
    download: impl FnMut(u64, &str, usize) -> Result<Vec<u8>>,
) -> Result<Vec<OpenFile>> {
    download_files_with_ids(bundle, rows, channel, author, active, download)
        .map(|items| items.into_iter().map(|(_, file)| file).collect())
}

/// What Phoenix shows in place of each verified envelope in `accepted`.
pub(super) fn revealed(
    state: &State,
    local: &str,
    channel: &str,
    accepted: &[DiscordMessage],
) -> Vec<(String, Zeroizing<String>)> {
    accepted
        .iter()
        .filter_map(|message| {
            let input = message.incoming(channel)?;
            let envelope = pcem::Envelope::parse(input.content, channel, input.author).ok()?;
            let plain = Zeroizing::new(state.open_message(local, &input, &envelope).ok()?);
            Some((input.content.to_owned(), display(&plain)?))
        })
        .collect()
}

/// The chat text for a decrypted body: its text, or a brief placeholder when
/// an attachment-only message is still decrypting in the background.
pub(super) fn display(plain: &str) -> Option<Zeroizing<String>> {
    let content = attachment::parse(plain).ok()?;
    let mut text = Zeroizing::new(content.text.clone());
    if text.is_empty()
        && let Some(bundle) = &content.bundle
    {
        let _ = match bundle.count() {
            1 => write!(text, "📎 Encrypted file · decrypting…"),
            n => write!(text, "📎 {n} encrypted files · decrypting…"),
        };
    }
    for name in &content.stickers {
        if !text.is_empty() {
            text.push('\n');
        }
        let _ = write!(text, "Sticker · {name}");
    }
    (!text.is_empty()).then_some(text)
}
