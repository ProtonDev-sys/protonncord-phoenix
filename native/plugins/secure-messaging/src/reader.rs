//! Local-only reader. Phoenix's markdown hook has no reliable Discord record ID.
use super::*;
use pcem::attachment::{self, Bundle, Content, OpenFile};
use std::{collections::BTreeSet, fmt::Write as _};
use zeroize::Zeroizing;

mod dialog;
mod preview;

#[cfg(test)]
mod tests;

#[derive(Clone, Deserialize, PartialEq, Eq)]
pub(super) struct RemoteFile {
    id: String,
    filename: String,
    size: usize,
    url: String,
}

/// An older record is requested by its predecessor. A deleted or absent record
/// never falls through to a different message in the returned page.
pub(super) fn fetch_page(
    target: Option<u64>,
    mut fetch: impl FnMut(u64) -> Option<String>,
) -> Option<Vec<DiscordMessage>> {
    let mut page = |after| {
        let json = fetch(after)?;
        let records: Vec<DiscordMessage> = serde_json::from_str(&json).ok()?;
        (records.len() <= 50).then_some(records)
    };
    let mut newest = page(0)?;
    if let Some(id) = target {
        let exact = id.to_string();
        if !newest.iter().any(|m| m.id == exact) {
            let older = page(id.checked_sub(1)?)?;
            newest.extend(older.into_iter().filter(|m| m.id == exact));
        }
    }
    Some(newest)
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

// Render link intent locally. Code spans and angle-bracket suppression keep their
// original text. Cards contain only addresses from the authenticated plaintext.
fn link_cards(text: &str) -> Vec<String> {
    let mut cards = Vec::new();
    let mut rest = text;
    let mut code = 0;
    let mut previous = ' ';
    while !rest.is_empty() && cards.len() < 10 {
        if rest.starts_with('\x60') {
            let n = rest.bytes().take_while(|&c| c == 96).count();
            if code == 0 {
                code = n;
            } else if code == n {
                code = 0;
            }
            rest = &rest[n..];
            previous = '\x60';
            continue;
        }
        if code == 0
            && previous != '<'
            && (rest.starts_with("https://") || rest.starts_with("http://"))
        {
            let token = rest
                .split(|c: char| c.is_whitespace() || "<>\"'\x60".contains(c))
                .next()
                .unwrap();
            let mut link = token.trim_end_matches([',', '.', '!', '?', ';', ':', '*', '~']);
            while link.ends_with(')') && link.matches(')').count() > link.matches('(').count() {
                link = &link[..link.len() - 1];
            }
            if link.len() <= 2048
                && !link.contains('\\')
                && let Ok(url) = url::Url::parse(link)
                && url.username().is_empty()
                && url.password().is_none()
                && let Some(host) = url.host_str()
            {
                let card = format!("{host}\n{url}");
                if !cards.contains(&card) {
                    cards.push(card);
                }
            }
            rest = &rest[token.len()..];
            previous = ' ';
        } else {
            previous = rest.chars().next().unwrap();
            rest = &rest[previous.len_utf8()..];
        }
    }
    cards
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

fn message_body(content: &Content) -> String {
    let mut body = content.text.clone();
    for card in link_cards(&content.text) {
        let _ = write!(body, "\n\nLink\n{card}");
    }
    for name in &content.stickers {
        let _ = write!(body, "\n\nSticker · {name}");
    }
    if let Some(bundle) = &content.bundle {
        let _ = write!(
            body,
            "\n\n{} encrypted file(s). Open files to verify and inspect locally.",
            bundle.count()
        );
    }
    body
}

fn file_header(file: &OpenFile) -> String {
    format!("{}\n{} bytes · {}", file.name, file.data.len(), file.mime)
}

fn file_body(file: &OpenFile, detached: bool) -> String {
    let mut body = file_header(file);
    body.push_str("\n\n");
    if file
        .mime
        .split(';')
        .next()
        .is_some_and(|m| m.eq_ignore_ascii_case("text/plain"))
        || detached
    {
        let len = file.data.len().min(16 * 1024);
        let mut sample = &file.data[..len];
        if let Err(e) = std::str::from_utf8(sample)
            && len < file.data.len()
            && e.error_len().is_none()
        {
            sample = &sample[..e.valid_up_to()];
        }
        if let Ok(s) = std::str::from_utf8(sample) {
            body.push_str(s);
            if len < file.data.len() {
                body.push_str("\n[First 16 KiB shown]");
            }
            return body;
        }
    }
    body.push_str("Binary preview (first 256 bytes)\n");
    for chunk in file.data[..file.data.len().min(256)].chunks(16) {
        for byte in chunk {
            let _ = write!(body, "{byte:02x} ");
        }
        body.push('\n');
    }
    body
}

pub(super) struct Session {
    pub user: u64,
    pub channel: u64,
    pub target: Option<u64>,
    pub cancelled: bool,
}

impl Session {
    fn active_for(&self, user: u64, channel: u64) -> bool {
        !self.cancelled && self.user == user && self.channel == channel
    }
}

struct CloseReader<'a>(&'a Mutex<Option<Session>>);

impl Drop for CloseReader<'_> {
    fn drop(&mut self) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = None;
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Selection {
    Latest,
    Older(String),
    Exact(String),
}

#[derive(Debug, PartialEq, Eq)]
struct Navigation {
    number: usize,
    total: usize,
    newer: Option<Selection>,
    older: Option<Selection>,
}

impl Selection {
    fn resolve<'a>(
        &self,
        rows: Option<&'a [DiscordMessage]>,
    ) -> Result<(&'a DiscordMessage, Navigation)> {
        let rows = rows.ok_or("Verified history is unavailable")?;
        let index = match self {
            Self::Latest => 0,
            Self::Older(id) | Self::Exact(id) => rows.iter().position(|r| r.id == *id).ok_or(
                "That message is unavailable or could not be verified in this conversation",
            )?,
        };
        let row = rows
            .get(index)
            .ok_or("No verified messages in the latest 50 records")?;
        let nav = if matches!(self, Self::Exact(_)) {
            Navigation {
                number: 1,
                total: 1,
                newer: None,
                older: None,
            }
        } else {
            Navigation {
                number: index + 1,
                total: rows.len(),
                newer: match index {
                    0 => None,
                    1 => Some(Self::Latest),
                    _ => Some(Self::Older(rows[index - 1].id.clone())),
                },
                older: rows.get(index + 1).map(|r| Self::Older(r.id.clone())),
            }
        };
        Ok((row, nav))
    }
}

fn history_rows(account: &Account, channel: u64) -> Option<&[DiscordMessage]> {
    account
        .history
        .as_ref()
        .filter(|(c, _)| *c == channel)
        .map(|(_, rows)| rows.as_slice())
}

struct HistoryPage {
    revision: u64,
    selection: Selection,
    record: Result<DisplayedRecord>,
}

struct DisplayedRecord {
    row: DiscordMessage,
    nav: Navigation,
    content: Option<Content>,
}

impl HistoryPage {
    fn open(
        account: &Account,
        channel: u64,
        cid: &str,
        local: &str,
        selection: &Selection,
    ) -> Result<Self> {
        let record = match selection.resolve(history_rows(account, channel)) {
            Ok((row, nav)) => {
                let input = row.incoming(cid).ok_or("Invalid message context")?;
                let envelope = pcem::Envelope::parse(&row.content, cid, &row.author.id)
                    .map_err(|_| "Invalid encrypted message")?;
                if !account.state.current_record(&input, &envelope) {
                    return Err("This record is no longer current");
                }
                let plain = Zeroizing::new(
                    account
                        .state
                        .open_message(local, &input, &envelope)
                        .map_err(|_| "Message verification failed")?,
                );
                Ok(DisplayedRecord {
                    row: row.clone(),
                    nav,
                    content: attachment::parse(&plain).ok(),
                })
            }
            Err(reason) => Err(reason),
        };
        Ok(Self {
            revision: account.revision,
            selection: selection.clone(),
            record,
        })
    }

    fn current(&self, revision: u64, rows: Option<&[DiscordMessage]>) -> bool {
        revision == self.revision
            && match (&self.record, self.selection.resolve(rows)) {
                (Ok(record), Ok((row, nav))) => record.row == *row && record.nav == nav,
                (Err(old), Err(current)) => *old == current,
                _ => false,
            }
    }
}

// Once cancellation or invalidation is observed, a later successful check
// cannot revive the session or release a discarded preview or export.
fn while_valid(check: impl Fn() -> bool) -> impl Fn() -> bool {
    let discarded = std::cell::Cell::new(false);
    move || {
        let valid = !discarded.get() && check();
        discarded.set(!valid);
        valid
    }
}

impl Shared {
    pub(super) fn read_history(&self, channel: u64, lookup: bool) -> Result<()> {
        let user = self.user()?;
        {
            let mut slot = self.reader.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some(session) = slot.as_mut() {
                session.cancelled = true;
                return Ok(());
            }
            *slot = Some(Session {
                user,
                channel,
                target: None,
                cancelled: false,
            });
        }
        let _close = CloseReader(&self.reader);
        let session_active = while_valid(|| {
            self.user() == Ok(user)
                && self
                    .reader
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .as_ref()
                    .is_some_and(|s| s.active_for(user, channel))
                && *self.focus.lock().unwrap_or_else(PoisonError::into_inner) == Some(channel)
        });
        let target = if lookup {
            let Some(input) = dialog::input(
                self.desktop,
                "Find an encrypted message: enter its Discord message ID",
                "Find",
                &session_active,
            )?
            else {
                return Ok(());
            };
            let id = input.trim().to_owned();
            let numeric = id
                .parse::<u64>()
                .ok()
                .filter(|n| *n > 0 && n.to_string() == id && pcem::snowflake(&id))
                .ok_or("Invalid Discord message ID")?;
            self.reader
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .as_mut()
                .ok_or("Reader closed")?
                .target = Some(numeric);
            Some(id)
        } else {
            None
        };
        let local = user.to_string();
        let cid = channel.to_string();
        if !session_active() {
            return Ok(());
        }
        if !self.poll_channel(user, channel, &cid, &local) {
            return Err("Verified history is unavailable");
        }
        let mut selection = target.map_or(Selection::Latest, Selection::Exact);
        let desktop = self.desktop;
        use dialog::Outcome::{Button, Closed, Invalidated};
        while session_active() {
            let page = {
                let slot = self.lock();
                let account = slot
                    .as_ref()
                    .filter(|a| a.user == user && !a.write_failed)
                    .ok_or("The reader session changed")?;
                HistoryPage::open(account, channel, &cid, &local, &selection)?
            };
            let active = while_valid(|| {
                session_active()
                    && self.lock().as_ref().is_some_and(|a| {
                        a.user == user
                            && !a.write_failed
                            && page.current(a.revision, history_rows(a, channel))
                    })
            });
            let record = match &page.record {
                Ok(selected) => selected,
                Err(reason) => {
                    if dialog::page(desktop, "Secure Messaging", reason, &[], &active, false)?
                        == Invalidated
                    {
                        continue;
                    }
                    break;
                }
            };
            let DisplayedRecord { row, nav, content } = record;
            let title = format!("Secure Messaging · channel {channel} · message {}", row.id);
            let description = content
                .as_ref()
                .map(message_body)
                .unwrap_or_else(|| "Unsupported encrypted content".into());
            let body = Zeroizing::new(format!(
                "From {} · {}/{}\n\n{}",
                row.author.id, nav.number, nav.total, description
            ));
            let mut options = vec![];
            if nav.newer.is_some() {
                options.push((10, "Newer"));
            }
            if nav.older.is_some() {
                options.push((11, "Older"));
            }
            if content.as_ref().is_some_and(|c| c.bundle.is_some()) {
                options.push((12, "Open files"));
            }
            match dialog::page(desktop, &title, &body, &options, &active, true)? {
                Invalidated => continue,
                Closed => break,
                Button(_) if !active() => continue,
                Button(10) => {
                    if let Some(newer) = &nav.newer {
                        selection = newer.clone();
                    }
                }
                Button(11) => {
                    if let Some(older) = &nav.older {
                        selection = older.clone();
                    }
                }
                Button(12) => match self.read_files(channel, &title, record, &active) {
                    Ok(Closed) => break,
                    Err(reason) if active() => return Err(reason),
                    _ => continue,
                },
                _ => return Ok(()),
            }
        }
        Ok(())
    }

    fn read_files(
        &self,
        channel: u64,
        title: &str,
        record: &DisplayedRecord,
        active: &dyn Fn() -> bool,
    ) -> Result<dialog::Outcome> {
        use dialog::Outcome::{Button, Invalidated};
        let desktop = self.desktop;
        let content = record.content.as_ref().ok_or("Invalid encrypted content")?;
        let bundle = content
            .bundle
            .as_ref()
            .ok_or("Missing encrypted file list")?;
        let files = download_files(
            bundle,
            &record.row.attachments,
            channel,
            &record.row.author.id,
            active,
            |id, url, cap| {
                self.messaging
                    .download_attachment(channel, id, url, cap)
                    .map_err(|_| "Encrypted file download failed")
            },
        )?;
        if let Some(i) = content.detached
            && (files[i].name != "message.txt"
                || files[i].mime != attachment::DETACHED_MIME
                || std::str::from_utf8(&files[i].data).is_err())
        {
            return Err("Invalid detached text metadata");
        }
        let mut i = content.detached.unwrap_or(0);
        loop {
            if !active() {
                return Ok(Invalidated);
            }
            let file = &files[i];
            if file.spoiler {
                match dialog::page(
                    desktop,
                    title,
                    "Spoiler attachment",
                    &[(12, "Reveal"), (15, "Back")],
                    active,
                    false,
                )? {
                    Button(12) if active() => (),
                    Button(12) => return Ok(Invalidated),
                    outcome => return Ok(outcome),
                }
            }
            let mut buttons = vec![(15, "Back")];
            if i > 0 {
                buttons.push((10, "Previous"));
            }
            if i + 1 < files.len() {
                buttons.push((11, "Next"));
            }
            buttons.push((13, "Save copy"));
            let detached = content.detached == Some(i);
            let image = preview::picture(file);
            let with_picture = match &image {
                Some(image) => {
                    let body = Zeroizing::new(format!(
                        "{} · {} × {} pixels",
                        file_header(file),
                        image.width,
                        image.height
                    ));
                    match dialog::file_page(desktop, title, &body, &buttons, active, Some(&image.bytes)) {
                        Err(dialog::NO_PICTURE) => None,
                        shown => Some(shown?),
                    }
                }
                None => None,
            };
            let outcome = match with_picture {
                Some(outcome) => outcome,
                None => {
                    let body = Zeroizing::new(file_body(file, detached));
                    dialog::file_page(desktop, title, &body, &buttons, active, None)?
                }
            };
            match outcome {
                Button(_) if !active() => return Ok(Invalidated),
                Button(10) if i > 0 => i -= 1,
                Button(11) if i + 1 < files.len() => i += 1,
                Button(13) => dialog::save(desktop, &file.name, &file.data, active)?,
                outcome => return Ok(outcome),
            }
        }
    }
}
