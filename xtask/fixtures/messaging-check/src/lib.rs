//! Test only, for `cargo xtask live-messaging`: a live round trip of the
//! messaging API with a throwaway identity, in the @Protonn test DM and
//! nowhere else. It posts a key announcement, an encrypted text and an
//! encrypted file, reads them back from history, decrypts both, and shows
//! the text decrypted in Phoenix. It logs `PASS` or `FAIL: <step>`.

use protoncord_phoenix_api::{Host, LogLevel, PcStr, Plugin, Status, export_plugin};
use protonncord_pcem::{self as pcem, attachment};
use serde_json::Value;
use std::{
    sync::LazyLock,
    time::{Duration, Instant},
};

/// The only conversation this plugin may touch: the test DM, whose ID the
/// harness passes and `confirm` checks is the DM with @Protonn. 0 without
/// one, which is no conversation.
static CHANNEL: LazyLock<u64> =
    LazyLock::new(|| std::env::var("PROTONCORD_LIVE_CHANNEL").ok().and_then(|id| id.parse().ok()).unwrap_or(0));
const PEER: &str = "protonn";

/// The media probe's image: one flat colour the harness finds on screen.
const IMAGE_NAME: &str = "protoncord-probe.png";
const IMAGE_WIDTH: u32 = 320;
const IMAGE_HEIGHT: u32 = 200;
const IMAGE_COLOR: [u8; 3] = [255, 0, 255];

struct Check {
    host: Host,
}

/// An uncompressed PNG of one colour.
fn solid_png(width: u32, height: u32, color: [u8; 3]) -> Vec<u8> {
    fn crc(bytes: &[u8]) -> u32 {
        let mut crc = !0u32;
        for &byte in bytes {
            crc ^= u32::from(byte);
            for _ in 0..8 {
                crc = (crc >> 1) ^ (0xEDB8_8320 & (crc & 1).wrapping_neg());
            }
        }
        !crc
    }
    fn chunk(png: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
        png.extend_from_slice(&(data.len() as u32).to_be_bytes());
        let start = png.len();
        png.extend_from_slice(kind);
        png.extend_from_slice(data);
        let sum = crc(&png[start..]);
        png.extend_from_slice(&sum.to_be_bytes());
    }
    let mut raw = Vec::new();
    for _ in 0..height {
        raw.push(0);
        for _ in 0..width {
            raw.extend_from_slice(&color);
        }
    }
    let (mut a, mut b) = (1u32, 0u32);
    for &byte in &raw {
        a = (a + u32::from(byte)) % 65_521;
        b = (b + a) % 65_521;
    }
    let mut zlib = vec![0x78, 0x01];
    let mut blocks = raw.chunks(0xFFFF).peekable();
    while let Some(block) = blocks.next() {
        zlib.push(u8::from(blocks.peek().is_none()));
        zlib.extend_from_slice(&(block.len() as u16).to_le_bytes());
        zlib.extend_from_slice(&(!(block.len() as u16)).to_le_bytes());
        zlib.extend_from_slice(block);
    }
    zlib.extend_from_slice(&((b << 16) | a).to_be_bytes());
    let mut header = Vec::new();
    header.extend_from_slice(&width.to_be_bytes());
    header.extend_from_slice(&height.to_be_bytes());
    header.extend_from_slice(&[8, 2, 0, 0, 0]);
    let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
    chunk(&mut png, b"IHDR", &header);
    chunk(&mut png, b"IDAT", &zlib);
    chunk(&mut png, b"IEND", &[]);
    png
}

type Result<T> = std::result::Result<T, String>;

/// Waits for the signed-in account and confirms that the test channel is
/// the DM with @Protonn. Returns the account and @Protonn's ID.
fn confirm(host: Host) -> Result<(u64, u64)> {
    let messaging = host.messaging().map_err(|s| format!("messaging interface: {s}"))?;
    let log = |text: &str| host.log(LogLevel::INFO, text);

    // The session appears once Phoenix has made a signed-in request.
    let deadline = Instant::now() + Duration::from_secs(90);
    let account = loop {
        match messaging.account() {
            Ok(account) => break account,
            Err(_) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(500)),
            Err(status) => return Err(format!("account: status {status}")),
        }
    };
    log("session: account available");

    let info: Value = serde_json::from_str(
        &messaging.channel_info(*CHANNEL).map_err(|s| format!("channel_info: status {s}"))?,
    )
    .map_err(|_| "channel_info: not JSON")?;
    let peer = &info["recipients"][0];
    if info["type"].as_u64() != Some(1)
        || info["recipients"].as_array().map(Vec::len) != Some(1)
        || !peer["username"].as_str().is_some_and(|name| name.eq_ignore_ascii_case(PEER))
    {
        return Err("channel_info: the test channel is not the DM with @Protonn".into());
    }
    let peer_id: u64 = peer["id"].as_str().and_then(|id| id.parse().ok()).ok_or("peer ID")?;
    log("channel_info: DM with @Protonn confirmed");

    let (group, members) = messaging.recipients(*CHANNEL).map_err(|s| format!("recipients: status {s}"))?;
    if group || members != [peer_id] {
        return Err("recipients: unexpected members".into());
    }
    log("recipients: one member, @Protonn");
    Ok((account, peer_id))
}

/// For `cargo xtask live-edit`: posts one encrypted text, opens and seals
/// its edits with a throwaway key, and watches the message until it holds
/// the sealed edit. `mode` leaves a hook out to show what the test catches:
/// `no-editor` registers none, `no-open` never opens a message.
fn edit(host: Host, mode: &str) -> Result<()> {
    use std::sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    };
    let messaging = host.messaging().map_err(|s| format!("messaging interface: {s}"))?;
    let log = |text: &str| host.log(LogLevel::INFO, text);
    let (account, _) = confirm(host)?;
    let (local, channel) = (account.to_string(), CHANNEL.to_string());
    messaging
        .set_protected(account, *CHANNEL, true)
        .map_err(|s| format!("set_protected: status {s}"))?;

    let now = pcem::now();
    let identity = Arc::new(pcem::Identity::generate(now).map_err(|_| "identity")?);
    let open = |identity: &pcem::Identity, local: &str, envelope: &str| {
        let own = identity.public(local).ok()?;
        let plain = pcem::Envelope::parse(envelope, &CHANNEL.to_string(), local)
            .and_then(|envelope| envelope.decrypt(identity, local, &own))
            .ok()?;
        Some(attachment::parse(&plain).ok()?.text)
    };
    // Only the plugin that encrypts messages may hold the hooks for edits.
    let counter = Arc::new(AtomicU64::new(2));
    let (sending, sent) = (identity.clone(), counter.clone());
    messaging
        .set_encryptor(move |account, channel, text| {
            if channel != *CHANNEL {
                return None;
            }
            let next = sent.fetch_add(1, Ordering::Relaxed);
            pcem::encrypt(&sending, &account.to_string(), &channel.to_string(), &[], text, &[], pcem::now(), next).ok()
        })
        .map_err(|s| format!("set_encryptor: status {s}"))?;
    if mode != "no-editor" {
        let (opening, sealing) = (identity.clone(), identity.clone());
        let opens = mode != "no-open";
        messaging
            .set_editor(
                move |account, channel, _, envelope| {
                    if channel != *CHANNEL || !opens {
                        return None;
                    }
                    open(&opening, &account.to_string(), envelope)
                },
                move |account, channel, message, text| {
                    if channel != *CHANNEL {
                        return None;
                    }
                    // Secure Messaging reads the message being edited from
                    // Discord here, on the thread sending the edit.
                    let page = host.messaging().ok()?.fetch(channel, message.checked_sub(1)?).ok()?;
                    let rows: Vec<Value> = serde_json::from_str(&page).ok()?;
                    let original = rows.iter().find(|row| row["id"].as_str() == Some(&message.to_string()))?;
                    open(&sealing, &account.to_string(), original["content"].as_str()?)?;
                    let next = counter.fetch_add(1, Ordering::Relaxed);
                    pcem::encrypt(&sealing, &account.to_string(), &channel.to_string(), &[], text, &[], pcem::now(), next).ok()
                },
            )
            .map_err(|s| format!("set_editor: status {s}"))?;
    }

    let marker = format!("ProtonnCord edit check {now}");
    let envelope = pcem::encrypt(&identity, &local, &channel, &[], &marker, &[], now, 1).map_err(|_| "encrypt text")?;
    messaging.post(*CHANNEL, &envelope).map_err(|s| format!("post text: status {s}"))?;
    let history = |after: u64| -> Result<Vec<Value>> {
        serde_json::from_str(&messaging.fetch(*CHANNEL, after).map_err(|s| format!("fetch: status {s}"))?)
            .map_err(|_| "fetch: not a JSON array".to_owned())
    };
    let id: u64 = history(0)?
        .iter()
        .find(|m| m["content"].as_str() == Some(&envelope) && m["author"]["id"].as_str() == Some(&local))
        .and_then(|m| m["id"].as_str()?.parse().ok())
        .ok_or("fetch: the posted message is missing from history")?;
    log(&format!("edit: posted {marker}"));

    // The xtask opens the message's editor, types " edited" and saves.
    let expected = format!("{marker} edited");
    let deadline = Instant::now() + Duration::from_secs(240);
    while Instant::now() < deadline {
        std::thread::sleep(Duration::from_secs(2));
        let messages = history(id - 1)?;
        let message = messages
            .iter()
            .find(|m| m["id"].as_str() == Some(&id.to_string()))
            .ok_or("fetch: the posted message is gone")?;
        let content = message["content"].as_str().ok_or("fetch: no content")?;
        if content == envelope {
            log("edit: message unchanged");
            continue;
        }
        // Anything but a sealed edit here would be a leak.
        if open(&identity, &local, content).as_deref() != Some(expected.as_str()) {
            return Err("the message changed to something other than the sealed edit".into());
        }
        if message["edited_timestamp"].is_null() {
            return Err("the changed message is not marked as edited".into());
        }
        log("edit: the message holds the sealed edit");
        return Ok(());
    }
    Err("the message was never edited".into())
}

/// For `cargo xtask live-reply`: posts one encrypted text, the quoted
/// message, and shows it only as a row of its own (`row_only` with no
/// `quote`: nothing a reply quoting it may show) until the harness has
/// replied to it from Phoenix. The reply must be sealed and answer that
/// message. Some seconds later the quoted message is opened for real, as
/// Secure Messaging opens one (`row_only`, quoted as its text), and the
/// harness reads the reply's header and Copy Text before and after.
fn reply(host: Host) -> Result<()> {
    use std::sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    };
    let messaging = host.messaging().map_err(|s| format!("messaging interface: {s}"))?;
    let log = |text: &str| host.log(LogLevel::INFO, text);
    let (account, _) = confirm(host)?;
    let (local, channel) = (account.to_string(), CHANNEL.to_string());
    messaging
        .set_protected(account, *CHANNEL, true)
        .map_err(|s| format!("set_protected: status {s}"))?;
    let now = pcem::now();
    let identity = Arc::new(pcem::Identity::generate(now).map_err(|_| "identity")?);
    let open = move |identity: &pcem::Identity, envelope: &str| {
        let local = account.to_string();
        let own = identity.public(&local).ok()?;
        let plain = pcem::Envelope::parse(envelope, &CHANNEL.to_string(), &local)
            .and_then(|envelope| envelope.decrypt(identity, &local, &own))
            .ok()?;
        Some(attachment::parse(&plain).ok()?.text)
    };
    let counter = Arc::new(AtomicU64::new(2));
    let sending = identity.clone();
    messaging
        .set_encryptor(move |account, channel, text| {
            if channel != *CHANNEL {
                return None;
            }
            let next = counter.fetch_add(1, Ordering::Relaxed);
            pcem::encrypt(&sending, &account.to_string(), &channel.to_string(), &[], text, &[], pcem::now(), next).ok()
        })
        .map_err(|s| format!("set_encryptor: status {s}"))?;

    let marker = format!("ProtonnCord reply check {now}");
    let envelope = pcem::encrypt(&identity, &local, &channel, &[], &marker, &[], now, 1).map_err(|_| "encrypt text")?;
    // Whether the quoted message is opened for real yet.
    let opened = Arc::new(AtomicBool::new(false));
    let (projecting, quoted, showing) = (identity.clone(), envelope.clone(), opened.clone());
    messaging
        .set_projector(move |channel, _, author, wire| {
            if channel != *CHANNEL || author != account {
                return None;
            }
            let text = open(&projecting, wire)?;
            let json = if wire == quoted && !showing.load(Ordering::Acquire) {
                serde_json::json!({ "text": format!("reply target {now}"), "row_only": true })
            } else {
                serde_json::json!({ "text": text, "row_only": true, "tone": "secure", "quote": text })
            };
            Some(json.to_string())
        })
        .map_err(|s| format!("set_projector: status {s}"))?;
    let history = |after: u64| -> Result<Vec<Value>> {
        serde_json::from_str(&messaging.fetch(*CHANNEL, after).map_err(|s| format!("fetch: status {s}"))?)
            .map_err(|_| "fetch: not a JSON array".to_owned())
    };
    messaging.post(*CHANNEL, &envelope).map_err(|s| format!("post text: status {s}"))?;
    let id: u64 = history(0)?
        .iter()
        .find(|m| m["content"].as_str() == Some(&envelope) && m["author"]["id"].as_str() == Some(&local))
        .and_then(|m| m["id"].as_str()?.parse().ok())
        .ok_or("fetch: the posted message is missing from history")?;
    log(&format!("reply: posted {marker}"));

    // The harness replies to it from the message's menu.
    let deadline = Instant::now() + Duration::from_secs(300);
    let typed = loop {
        if Instant::now() > deadline {
            return Err("nothing answered the quoted message".into());
        }
        std::thread::sleep(Duration::from_secs(2));
        let answer = history(id)?
            .into_iter()
            .find(|m| m["message_reference"]["message_id"].as_str() == Some(&id.to_string()));
        let Some(answer) = answer else { continue };
        let content = answer["content"].as_str().ok_or("fetch: the reply has no content")?;
        // Anything but a sealed reply here would be a leak.
        break open(&identity, content).ok_or("the reply left unsealed")?;
    };
    log(&format!("reply: sealed: {typed}"));
    std::thread::sleep(Duration::from_secs(15));
    opened.store(true, Ordering::Release);
    messaging.reproject(*CHANNEL, id).map_err(|s| format!("reproject: status {s}"))?;
    log("reply: the quoted message is opened");
    Ok(())
}

/// A short checksum of a file, for the harness to compare with its own.
fn checksum(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |hash, &byte| (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3))
}

/// A text and files sealed as one message of the test DM: the envelope, and
/// each encrypted file under its bundle name.
fn seal_bundle(
    identity: &pcem::Identity,
    counter: u64,
    local: &str,
    channel: &str,
    text: &str,
    files: &[attachment::File],
) -> Option<protoncord_phoenix_api::SealedFiles> {
    let (descriptor, blobs) = attachment::seal(channel, local, text, files).ok()?;
    let bundle = attachment::parse(&descriptor).ok()?.bundle?;
    let envelope = pcem::encrypt(identity, local, channel, &[], &descriptor, &[], pcem::now(), counter).ok()?;
    Some(protoncord_phoenix_api::SealedFiles {
        envelope,
        files: blobs.into_iter().enumerate().map(|(index, blob)| (bundle.filename(index), blob)).collect(),
    })
}

/// For `cargo xtask live-attach` and `live-forward`: protects the test DM
/// with a throwaway key, so what the harness types, attaches and forwards
/// there in Phoenix's own windows must leave sealed, and reads back every
/// message the account posts from then on. One that is not an envelope, or
/// has a file that is not part of its sealed bundle, fails the check.
fn attach(host: Host) -> Result<()> {
    use protoncord_phoenix_api::SealedFiles;
    use std::sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    };
    let messaging = host.messaging().map_err(|s| format!("messaging interface: {s}"))?;
    let log = |text: &str| host.log(LogLevel::INFO, text);
    let (account, _) = confirm(host)?;
    let (local, channel) = (account.to_string(), CHANNEL.to_string());
    messaging
        .set_protected(account, *CHANNEL, true)
        .map_err(|s| format!("set_protected: status {s}"))?;

    let identity = Arc::new(pcem::Identity::generate(pcem::now()).map_err(|_| "identity")?);
    let counter = Arc::new(AtomicU64::new(1));
    let (sending, sent) = (identity.clone(), counter.clone());
    messaging
        .set_encryptor(move |account, channel, text| {
            if channel != *CHANNEL {
                return None;
            }
            let next = sent.fetch_add(1, Ordering::Relaxed);
            let envelope =
                pcem::encrypt(&sending, &account.to_string(), &channel.to_string(), &[], text, &[], pcem::now(), next)
                    .ok()?;
            // Shown as its text, so the harness can find the message.
            let _ = messaging.reveal(&envelope, text);
            Some(envelope)
        })
        .map_err(|s| format!("set_encryptor: status {s}"))?;
    let (sealing, sealed) = (identity.clone(), counter.clone());
    messaging
        .set_file_sealer(move |account, channel, text, files| {
            if channel != *CHANNEL {
                return None;
            }
            let (local, id) = (account.to_string(), channel.to_string());
            let files: Vec<_> = files
                .iter()
                .map(|file| attachment::File {
                    name: file.name,
                    mime: if file.mime.is_empty() { "application/octet-stream" } else { file.mime },
                    data: file.data,
                    spoiler: file.spoiler,
                })
                .collect();
            let sealed = seal_bundle(&sealing, sealed.fetch_add(1, Ordering::Relaxed), &local, &id, text, &files)?;
            let _ = messaging.reveal(&sealed.envelope, text);
            Some(sealed)
        })
        .map_err(|s| format!("set_file_sealer: status {s}"))?;
    let own = identity.public(&local).map_err(|_| "public identity")?;
    // A forward of one of this run's own messages, which its key opens,
    // becomes a copy the way Secure Messaging writes one.
    let (forwarding, forwarded, opener) = (identity.clone(), counter.clone(), own.clone());
    messaging
        .set_forwarder(move |account, destination, source| {
            if destination != *CHANNEL {
                return None;
            }
            let (local, id) = (account.to_string(), destination.to_string());
            let message: Value = serde_json::from_str(source).ok()?;
            let (from, author) = (message["channel_id"].as_str()?, message["author"]["id"].as_str()?);
            let plain = pcem::Envelope::parse(message["content"].as_str()?, from, author)
                .and_then(|envelope| envelope.decrypt(&forwarding, &local, &opener))
                .ok()?;
            let opened = attachment::parse(&plain).ok()?;
            let files = match &opened.bundle {
                None => Vec::new(),
                Some(bundle) => {
                    let mut blobs = Vec::new();
                    for (index, row) in message["attachments"].as_array()?.iter().enumerate() {
                        if row["filename"].as_str() != Some(bundle.filename(index).as_str()) {
                            return None;
                        }
                        let file: u64 = row["id"].as_str()?.parse().ok()?;
                        blobs.push(
                            messaging.download_attachment(from.parse().ok()?, file, row["url"].as_str()?, 8 << 20).ok()?,
                        );
                    }
                    bundle.open(from, author, &blobs).ok()?
                }
            };
            let label = message["author"]["username"].as_str().unwrap_or("Unknown sender");
            let copy = pcem::forward::compose(label, None, &opened.text, &[], &|_, _| None);
            let next = forwarded.fetch_add(1, Ordering::Relaxed);
            let sealed = if files.is_empty() {
                let envelope = pcem::encrypt(&forwarding, &local, &id, &[], &copy, &[], pcem::now(), next).ok()?;
                SealedFiles { envelope, files: Vec::new() }
            } else {
                let files: Vec<_> = files
                    .iter()
                    .map(|file| attachment::File {
                        name: &file.name,
                        mime: &file.mime,
                        data: &file.data,
                        spoiler: file.spoiler,
                    })
                    .collect();
                seal_bundle(&forwarding, next, &local, &id, &copy, &files)?
            };
            let _ = messaging.reveal(&sealed.envelope, &copy);
            Some(sealed)
        })
        .map_err(|s| format!("set_forwarder: status {s}"))?;

    let history = |after: u64| -> Result<Vec<Value>> {
        serde_json::from_str(&messaging.fetch(*CHANNEL, after).map_err(|s| format!("fetch: status {s}"))?)
            .map_err(|_| "fetch: not a JSON array".to_owned())
    };
    let id_of = |row: &Value| row["id"].as_str().and_then(|id| id.parse::<u64>().ok());
    let mut seen = history(0)?.iter().filter_map(id_of).max().unwrap_or(0);
    // A forwarded copy is logged by the first line of what it copies.
    let said = |text: &str| match pcem::forward::parse(text) {
        Some(copy) => format!("forwarded copy {}", copy.content.lines().next().unwrap_or_default()),
        None => text.to_owned(),
    };
    log("attach: ready");

    // The harness ends this Phoenix when it has seen what it waits for.
    let deadline = Instant::now() + Duration::from_secs(900);
    while Instant::now() < deadline {
        std::thread::sleep(Duration::from_secs(2));
        let mut rows = history(seen)?;
        rows.sort_by_key(|row| id_of(row));
        for row in rows {
            let Some(id) = id_of(&row).filter(|id| *id > seen) else { continue };
            seen = id;
            if row["author"]["id"].as_str() != Some(&local) {
                continue;
            }
            let content = row["content"].as_str().unwrap_or_default();
            let files = row["attachments"].as_array().cloned().unwrap_or_default();
            let forwarded = row["message_snapshots"].as_array().is_some_and(|snapshots| !snapshots.is_empty());
            // Anything but an envelope here is a leak.
            let plain = pcem::Envelope::parse(content, &channel, &local)
                .and_then(|envelope| envelope.decrypt(&identity, &local, &own))
                .map_err(|_| {
                    format!(
                        "a message reached Discord unsealed: {} bytes of text, {} attachment(s), forwarded: {forwarded}",
                        content.len(),
                        files.len()
                    )
                })?;
            if forwarded {
                return Err("a sealed message carries a forwarded copy".into());
            }
            let opened = attachment::parse(&plain).map_err(|_| "a sealed message's body is unreadable")?;
            if files.is_empty() {
                if opened.bundle.is_some() {
                    return Err("a sealed bundle arrived without its files".into());
                }
                log(&format!("attach: text envelope {}", said(&opened.text)));
                continue;
            }
            let bundle = opened.bundle.ok_or("a sealed text arrived with files it does not name")?;
            let mut blobs = Vec::new();
            for (index, file) in files.iter().enumerate() {
                if file["filename"].as_str() != Some(bundle.filename(index).as_str()) {
                    return Err("a file of a sealed message is not part of its bundle".into());
                }
                let file_id: u64 = file["id"].as_str().and_then(|id| id.parse().ok()).ok_or("attachment ID")?;
                let url = file["url"].as_str().ok_or("attachment URL")?;
                blobs.push(
                    messaging
                        .download_attachment(*CHANNEL, file_id, url, 8 << 20)
                        .map_err(|s| format!("download_attachment: status {s}"))?,
                );
            }
            let files = bundle.open(&channel, &local, &blobs).map_err(|_| "open downloaded files")?;
            let listed: Vec<String> = files
                .iter()
                .map(|file| format!("{}:{}:{}:{:016x}", file.name, file.mime, file.data.len(), checksum(&file.data)))
                .collect();
            log(&format!("attach: sealed {} | {}", said(&opened.text), listed.join(" ")));
        }
    }
    Ok(())
}

fn run(host: Host) -> Result<()> {
    let messaging = host.messaging().map_err(|s| format!("messaging interface: {s}"))?;
    let log = |text: &str| host.log(LogLevel::INFO, text);
    let (account, _) = confirm(host)?;

    // Ciphertext only: the host must refuse plaintext.
    if messaging.post(*CHANNEL, "protoncord live check plaintext").is_ok() {
        return Err("post: the host accepted plaintext".into());
    }

    let (local, channel) = (account.to_string(), CHANNEL.to_string());
    let now = pcem::now();
    let identity = pcem::Identity::generate(now).map_err(|_| "identity")?;
    let announcement = pcem::announce(&identity, &local).map_err(|_| "announce")?;
    messaging.post(*CHANNEL, &announcement).map_err(|s| format!("post announcement: status {s}"))?;
    log("post: key announcement sent");

    let marker = format!("ProtonnCord live check {now}");
    let text = pcem::encrypt(&identity, &local, &channel, &[], &marker, &[], now, 1)
        .map_err(|_| "encrypt text")?;
    messaging.post(*CHANNEL, &text).map_err(|s| format!("post text: status {s}"))?;
    log("post: encrypted text sent");

    let file = format!("encrypted attachment for {marker}\n").repeat(64).into_bytes();
    let (descriptor, mut blobs) = attachment::seal(
        &channel,
        &local,
        "",
        &[attachment::File { name: "live-check.txt", mime: "text/plain", data: &file, spoiler: false }],
    )
    .map_err(|_| "seal file")?;
    let transport_name = attachment::parse(&descriptor)
        .ok()
        .and_then(|content| content.bundle)
        .map(|bundle| bundle.filename(0))
        .ok_or("descriptor")?;
    let file_envelope = pcem::encrypt(&identity, &local, &channel, &[], &descriptor, &[], pcem::now(), 2)
        .map_err(|_| "encrypt descriptor")?;
    let blob = blobs.pop().ok_or("blob")?;
    messaging
        .post_file(*CHANNEL, &file_envelope, &transport_name, &blob)
        .map_err(|s| format!("post_file: status {s}"))?;
    log("post_file: encrypted file sent");

    // Read both back from Discord and open them as a recipient would.
    let history: Vec<Value> = serde_json::from_str(
        &messaging.fetch(*CHANNEL, 0).map_err(|s| format!("fetch: status {s}"))?,
    )
    .map_err(|_| "fetch: not a JSON array")?;
    let find = |content: &str| {
        history
            .iter()
            .find(|m| m["content"].as_str() == Some(content) && m["author"]["id"].as_str() == Some(&local))
            .ok_or_else(|| "fetch: a sent message is missing from history".to_owned())
    };
    let own = identity.public(&local).map_err(|_| "public identity")?;

    find(&text)?;
    let opened = pcem::Envelope::parse(&text, &channel, &local)
        .and_then(|envelope| envelope.decrypt(&identity, &local, &own))
        .map_err(|_| "decrypt text from history")?;
    if opened != marker {
        return Err("decrypt text: wrong plaintext".into());
    }
    log("fetch: encrypted text read back and decrypted");

    let record = find(&file_envelope)?;
    let descriptor_back = pcem::Envelope::parse(&file_envelope, &channel, &local)
        .and_then(|envelope| envelope.decrypt(&identity, &local, &own))
        .map_err(|_| "decrypt descriptor from history")?;
    let bundle = attachment::parse(&descriptor_back).ok().and_then(|c| c.bundle).ok_or("descriptor from history")?;
    let row = &record["attachments"][0];
    if row["filename"].as_str() != Some(transport_name.as_str()) {
        return Err("fetch: attachment name changed".into());
    }
    let attachment_id: u64 = row["id"].as_str().and_then(|id| id.parse().ok()).ok_or("attachment ID")?;
    let url = row["url"].as_str().ok_or("attachment URL")?;
    let downloaded = messaging
        .download_attachment(*CHANNEL, attachment_id, url, 1 << 20)
        .map_err(|s| format!("download_attachment: status {s}"))?;
    let files = bundle.open(&channel, &local, &[downloaded]).map_err(|_| "open downloaded file")?;
    if files.len() != 1 || files[0].name != "live-check.txt" || files[0].data.as_slice() != file.as_slice() {
        return Err("open file: contents differ".into());
    }
    log("download: encrypted file read back, authenticated and decrypted");

    // Inline display: register the text; the xtask reads it on screen.
    messaging.reveal(&text, &marker).map_err(|s| format!("reveal: status {s}"))?;
    log(&format!("reveal: registered {marker}"));
    Ok(())
}

/// UI events: the click of the projected rows' menu item is logged, for
/// `live-image` to wait for. `user` is the plugin's leaked `Host`.
unsafe extern "C" fn on_event(user: *mut std::ffi::c_void, id: PcStr, channel: u64, value: u8) {
    // SAFETY: `user` is the `Host` leaked in `start`; the ID is valid for
    // this call.
    let (host, id) = unsafe { (*user.cast::<Host>(), id.as_str()) };
    if let Ok(id) = id
        && channel == *CHANNEL
    {
        host.log(LogLevel::INFO, &format!("row item clicked: {id} {value}"));
    }
}

impl Plugin for Check {
    fn new(host: Host) -> std::result::Result<Self, Status> {
        Ok(Self { host })
    }

    fn start(&mut self) -> std::result::Result<(), Status> {
        let host = self.host;
        if *CHANNEL == 0 {
            host.log(LogLevel::ERROR, "FAIL: PROTONCORD_LIVE_CHANNEL does not name the test DM");
            return Ok(());
        }
        // For the media probe: every envelope already in the test DM is
        // drawn as one plain image, so its click path can be watched, in
        // the green band of an opened message, with an item in its menu.
        // Nothing is sent or decrypted.
        if std::env::var_os("PROTONCORD_LIVE_PROJECT_IMAGE").is_some() {
            // SAFETY: the leaked `Host` outlives every event.
            unsafe {
                host.settings()?
                    .set_handler(Some(on_event), Box::into_raw(Box::new(host)).cast())?;
            }
            let image = solid_png(IMAGE_WIDTH, IMAGE_HEIGHT, IMAGE_COLOR);
            host.messaging()?.set_projector(move |channel, message, _, _| {
                if channel != *CHANNEL {
                    return None;
                }
                let url = host
                    .messaging()
                    .ok()?
                    .serve_media(channel, message, 0, IMAGE_NAME, "image/png", &image)
                    .ok()?;
                Some(
                    serde_json::json!({
                        "text": "",
                        "attachments": [{
                            "id": (message + 1).to_string(),
                            "filename": IMAGE_NAME,
                            "size": image.len(),
                            "url": url,
                            "proxy_url": url,
                            "content_type": "image/png",
                            "original_content_type": "image/png",
                            "width": IMAGE_WIDTH,
                            "height": IMAGE_HEIGHT,
                            "flags": 0,
                        }],
                        "replace_attachments": true,
                        "tone": "secure",
                        "menu": [{ "id": "live-row-item", "label": "Live row item" }],
                    })
                    .to_string(),
                )
            })?;
            host.log(LogLevel::INFO, "image projector registered");
            return Ok(());
        }
        if std::env::var_os("PROTONCORD_LIVE_ATTACH").is_some() {
            self.host
                .tasks()?
                .spawn(move || match attach(host) {
                    Ok(()) => host.log(LogLevel::INFO, "PASS"),
                    Err(step) => host.log(LogLevel::ERROR, &format!("FAIL: {step}")),
                })?
                .detach();
            return Ok(());
        }
        if std::env::var_os("PROTONCORD_LIVE_REPLY").is_some() {
            self.host
                .tasks()?
                .spawn(move || match reply(host) {
                    Ok(()) => host.log(LogLevel::INFO, "PASS"),
                    Err(step) => host.log(LogLevel::ERROR, &format!("FAIL: {step}")),
                })?
                .detach();
            return Ok(());
        }
        if let Ok(mode) = std::env::var("PROTONCORD_LIVE_EDIT") {
            self.host
                .tasks()?
                .spawn(move || match edit(host, &mode) {
                    Ok(()) => host.log(LogLevel::INFO, "PASS"),
                    Err(step) => host.log(LogLevel::ERROR, &format!("FAIL: {step}")),
                })?
                .detach();
            return Ok(());
        }
        self.host
            .tasks()?
            .spawn(move || match run(host) {
                Ok(()) => host.log(LogLevel::INFO, "PASS"),
                Err(step) => host.log(LogLevel::ERROR, &format!("FAIL: {step}")),
            })?
            .detach();
        Ok(())
    }

    fn stop(&mut self) -> std::result::Result<(), Status> {
        Ok(())
    }
}

export_plugin! {
    type: Check,
    id: "protoncord.messaging-check",
    name: "Messaging live check",
    version: "0.2.0",
    capabilities: ["messaging", "settings", "tasks"]
}
