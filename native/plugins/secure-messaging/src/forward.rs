//! Forwards into a protected conversation. Discord's own forward would put
//! a readable snapshot of the message there, so the host hands the message
//! over instead and sends what this makes of it: a new encrypted message
//! holding a copy, written the way the Electron client writes one.
use super::*;
use pcem::forward::{self, Mention};
use serde_json::Value;
use zeroize::Zeroizing;

const GONE: &str = "The forwarded content is no longer available";
const UNAUTHENTICATED: &str = "The encrypted message could not be authenticated for forwarding";
const UNLOADED: &str = "A file of the message could not be loaded from Discord";
const UNREADABLE: &str = "This message could not be authenticated, so it cannot be edited";

/// Keep the same sticker labels as the decrypted row, even for a sticker-only copy.
fn copy_text(mut text: Zeroizing<String>, stickers: &[String]) -> Zeroizing<String> {
    Zeroizing::new(files::with_stickers(std::mem::take(&mut *text), stickers))
}

/// The text of a message that is not encrypted, with a line for each of its
/// stickers as an encrypted one has. Its names are Discord's, so they are
/// held to what a sealed body may carry.
fn plain_text(body: &Value) -> Zeroizing<String> {
    let stickers: Vec<String> = body["sticker_items"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|sticker| sticker["name"].as_str())
        .filter(|name| pcem::attachment::sticker_name(name))
        .take(pcem::attachment::MAX_STICKERS)
        .map(str::to_owned)
        .collect();
    copy_text(Zeroizing::new(body["content"].as_str().unwrap_or("").to_owned()), &stickers)
}

/// The text of a message sent as a file. Only the file the Electron client
/// writes for it is read as text, as its row reads it (`files.rs`): a copy
/// never shows as the message's text a file the row refuses.
pub(super) fn detached_text(file: &pcem::attachment::OpenFile) -> Option<&str> {
    if file.name != pcem::attachment::DETACHED_NAME || file.mime != pcem::attachment::DETACHED_MIME {
        return None;
    }
    std::str::from_utf8(&file.data).ok()
}

/// A file of the copy, as it is sealed again.
pub(super) struct Copied {
    name: String,
    mime: String,
    data: Zeroizing<Vec<u8>>,
    spoiler: bool,
}

impl Copied {
    fn of(file: pcem::attachment::OpenFile) -> Self {
        let mime = effective_mime(&file.mime, &file.name, &file.data);
        Self { name: file.name, mime, data: file.data, spoiler: file.spoiler }
    }

    pub(super) fn to_seal(&self) -> FileToSeal<'_> {
        FileToSeal { name: &self.name, mime: &self.mime, data: &self.data, spoiler: self.spoiler }
    }
}

/// What a forwarded message says, and where its text and files are from.
struct Original<'a> {
    /// The message whose text, files and embeds are copied: the message
    /// itself, or the snapshot it carries if it is a forward.
    body: &'a Value,
    channel: u64,
    id: u64,
    author: &'a str,
    label: String,
}

fn snowflake(value: &Value) -> Option<u64> {
    value.as_str().filter(|id| pcem::snowflake(id))?.parse().ok()
}

/// The name shown for a Discord user object.
fn user_label(user: &Value) -> Option<&str> {
    ["global_name", "username"].iter().find_map(|key| user[*key].as_str().filter(|name| !name.is_empty()))
}

impl<'a> Original<'a> {
    fn of(message: &'a Value) -> Result<Self> {
        let author = message["author"]["id"].as_str().filter(|id| pcem::snowflake(id)).ok_or(GONE)?;
        let label = user_label(&message["author"]).unwrap_or("Unknown sender").to_owned();
        let (id, channel) = (snowflake(&message["id"]).ok_or(GONE)?, snowflake(&message["channel_id"]).ok_or(GONE)?);
        let snapshot = &message["message_snapshots"][0]["message"];
        if !snapshot.is_object() {
            return Ok(Self { body: message, channel, id, author, label });
        }
        // A snapshot has no author, counter or place of its own to
        // authenticate an envelope against.
        if snapshot["content"].as_str().is_some_and(is_envelope) {
            return Err("Forward the encrypted message from the conversation it was written in");
        }
        Ok(Self {
            body: snapshot,
            channel: snowflake(&message["message_reference"]["channel_id"]).unwrap_or(channel),
            id,
            author,
            label,
        })
    }

    fn timestamp_ms(&self) -> Option<u64> {
        use time::{OffsetDateTime, format_description::well_known::Rfc3339};
        let written = OffsetDateTime::parse(self.body["timestamp"].as_str()?, &Rfc3339).ok()?;
        u64::try_from(written.unix_timestamp_nanos() / 1_000_000).ok().filter(|ms| *ms > 0)
    }

    /// The name of a user the text mentions, from Discord's own list.
    fn mentioned(&self, id: &str) -> Option<String> {
        self.body["mentions"]
            .as_array()?
            .iter()
            .find(|user| user["id"].as_str() == Some(id))
            .and_then(user_label)
            .map(str::to_owned)
    }
}

fn is_envelope(text: &str) -> bool {
    pcem::is_wire(text) && !text.starts_with(pcem::ANNOUNCEMENT)
}

/// The conversation and attachment a Discord CDN address names, which the
/// host checks the download against. A forwarded file keeps the address of
/// the conversation it was first posted in.
fn cdn_place(url: &str) -> Option<(u64, u64)> {
    let path = url.split(['?', '#']).next()?.split_once("/attachments/")?.1;
    let mut parts = path.split('/');
    let (channel, attachment) = (parts.next()?, parts.next()?);
    (pcem::snowflake(channel) && pcem::snowflake(attachment)).then_some((channel.parse().ok()?, attachment.parse().ok()?))
}

/// The declared type of a plain attachment, if it can be written down.
fn declared_mime(file: &Value) -> &str {
    file["content_type"]
        .as_str()
        .filter(|mime| mime.len() <= 255 && mime.bytes().all(|byte| (0x20..0x7f).contains(&byte)))
        .unwrap_or("")
}

/// A plain attachment's sizes, checked before anything is downloaded.
fn plain_sizes(files: &[Value]) -> Result<Vec<usize>> {
    if files.len() > pcem::attachment::MAX_FILES {
        return Err("At most 10 files can be forwarded into an encrypted conversation");
    }
    let sizes: Vec<usize> = files
        .iter()
        .map(|file| file["size"].as_u64().and_then(|size| usize::try_from(size).ok()).filter(|size| *size > 0))
        .collect::<Option<_>>()
        .ok_or(GONE)?;
    sizes
        .iter()
        .try_fold(0usize, |total, size| total.checked_add(*size))
        .filter(|total| *total <= pcem::attachment::LIMIT)
        .ok_or("The forwarded files exceed Secure Messaging's 500 MiB limit")?;
    Ok(sizes)
}

impl Shared {
    /// The sealed copy of `source`, a message as Discord's JSON object, that
    /// is sent to `destination` in place of the user's forward of it.
    pub(super) fn seal_forward(&self, user: u64, destination: u64, source: &str) -> Result<SealedFiles> {
        let target = self.check_destination(user, destination)?;
        let message: Value = serde_json::from_str(source).map_err(|_| GONE)?;
        let original = Original::of(&message)?;
        let content = original.body["content"].as_str().unwrap_or("");
        let (text, files, embeds) = if is_envelope(content) {
            let (text, files) = self.opened_original(user, &original, content)?;
            (text, files, Vec::new())
        } else {
            let embeds = original.body["embeds"].as_array().cloned().unwrap_or_default();
            (plain_text(original.body), self.plain_files(&original)?, embeds)
        };
        if text.trim().is_empty() && files.is_empty() && forward::embed_text(&embeds).is_empty() {
            return Err(GONE);
        }
        let resolve = |kind: Mention, id: &str| match kind {
            Mention::User => original.mentioned(id),
            Mention::Role | Mention::Channel => None,
        };
        let copy = Zeroizing::new(forward::compose(&original.label, original.timestamp_ms(), &text, &embeds, &resolve));
        if files.is_empty() {
            match self.seal(&target, &copy) {
                // Sent as a file, below.
                Err(TOO_LONG) => {}
                sealed => return sealed.map(|envelope| SealedFiles { envelope, files: Vec::new() }),
            }
        }
        let files: Vec<FileToSeal> = files.iter().map(Copied::to_seal).collect();
        self.seal_files(&target, &copy, &files)
    }

    /// The body of an encrypted message, opened as what its author wrote in
    /// its conversation.
    fn opened_body(&self, user: u64, channel: u64, author: &str, id: u64, wire: &str) -> Result<pcem::attachment::Content> {
        let state = match self.keys.get(user) {
            Some(state) => state,
            None => {
                let mut slot = self.lock();
                self.open(&mut slot, user)?;
                drop(slot);
                self.keys.get(user).ok_or(UNAUTHENTICATED)?
            }
        };
        let Some(Row::Opened(plain)) = open_row(&state, &user.to_string(), channel, author, id, wire) else {
            return Err(UNAUTHENTICATED);
        };
        pcem::attachment::parse(&plain).map_err(|_| UNAUTHENTICATED)
    }

    /// The files the account's own encrypted message `original` has beside
    /// its text, for an edit that seals them again: as they were kept when
    /// it was sent, or else from Discord.
    pub(super) fn files_of(&self, user: u64, channel: u64, original: &DiscordMessage) -> Result<Vec<Copied>> {
        let id = original.id.parse().map_err(|_| UNREADABLE)?;
        let author = &original.author.id;
        let content = self.opened_body(user, channel, author, id, &original.content).map_err(|_| UNREADABLE)?;
        let Some(bundle) = &content.bundle else { return Ok(Vec::new()) };
        if bundle.count() == usize::from(content.detached.is_some()) {
            return Ok(Vec::new());
        }
        let kept = self.recent_sent.lock().unwrap_or_else(PoisonError::into_inner).get(channel, bundle.id(), bundle.root_hash());
        let files = match kept.filter(|files| files.len() == bundle.count()) {
            Some(files) => files,
            None => self.download_bundle(bundle, &original.attachments, channel, author)?,
        };
        let others = files.into_iter().enumerate().filter(|(index, _)| content.detached != Some(*index));
        Ok(others.map(|(_, file)| Copied::of(file)).collect())
    }

    /// The files of `bundle`, downloaded and opened, in its order.
    fn download_bundle(
        &self,
        bundle: &pcem::attachment::Bundle,
        rows: &[reader::RemoteFile],
        channel: u64,
        author: &str,
    ) -> Result<Vec<pcem::attachment::OpenFile>> {
        let download = |id: u64, url: &str, size: usize| {
            self.messaging.download_attachment(channel, id, url, size).map_err(|_| UNLOADED)
        };
        let opened = reader::download_files_parallel(bundle, rows, channel, author, &download)?;
        Ok(opened.into_iter().map(|(_, file)| file).collect())
    }

    /// The text and files of an encrypted message.
    fn opened_original(&self, user: u64, original: &Original, wire: &str) -> Result<(Zeroizing<String>, Vec<Copied>)> {
        let content = self.opened_body(user, original.channel, original.author, original.id, wire)?;
        let mut text = Zeroizing::new(content.text);
        let Some(bundle) = &content.bundle else {
            return Ok((copy_text(text, &content.stickers), Vec::new()));
        };
        let rows: Vec<reader::RemoteFile> =
            serde_json::from_value(original.body["attachments"].clone()).map_err(|_| UNAUTHENTICATED)?;
        let opened = self.download_bundle(bundle, &rows, original.channel, original.author)?;
        let mut files = Vec::with_capacity(opened.len());
        for (index, file) in opened.into_iter().enumerate() {
            if content.detached == Some(index) {
                text = Zeroizing::new(detached_text(&file).ok_or(UNAUTHENTICATED)?.to_owned());
                continue;
            }
            files.push(Copied::of(file));
        }
        Ok((copy_text(text, &content.stickers), files))
    }

    /// The files of a message that is not encrypted, downloaded from
    /// Discord.
    fn plain_files(&self, original: &Original) -> Result<Vec<Copied>> {
        let Some(listed) = original.body["attachments"].as_array() else {
            return Ok(Vec::new());
        };
        let sizes = plain_sizes(listed)?;
        let mut files = Vec::with_capacity(listed.len());
        for (file, size) in listed.iter().zip(sizes) {
            let url = file["url"].as_str().ok_or(GONE)?;
            let (channel, id) = cdn_place(url).ok_or(UNLOADED)?;
            if file["id"].as_str() != Some(id.to_string().as_str()) {
                return Err(UNLOADED);
            }
            let data =
                Zeroizing::new(self.messaging.download_attachment(channel, id, url, size).map_err(|_| UNLOADED)?);
            if data.len() != size {
                return Err(UNLOADED);
            }
            let given = file["filename"].as_str().unwrap_or("");
            let name =
                if pcem::attachment::safe_filename(given) { given.to_owned() } else { format!("attachment-{id}.bin") };
            let mime = effective_mime(declared_mime(file), &name, &data);
            let spoiler = given.starts_with("SPOILER_") || file["flags"].as_u64().is_some_and(|flags| flags & 8 != 0);
            files.push(Copied { name, mime, data, spoiler });
        }
        Ok(files)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const AUTHOR: &str = "111111111111111111";
    const HERE: &str = "222222222222222222";
    const THERE: &str = "333333333333333333";

    fn message() -> Value {
        json!({
            "id": "444444444444444444",
            "channel_id": HERE,
            "author": { "id": AUTHOR, "username": "ada", "global_name": "Ada" },
            "content": "hello <@555555555555555555>",
            "timestamp": "2023-11-14T22:13:20.999000+00:00",
            "mentions": [{ "id": "555555555555555555", "username": "bob", "global_name": null }],
        })
    }

    #[test]
    fn encrypted_copies_keep_stickers_with_or_without_text() {
        for (caption, expected) in [
            ("", "Sticker · wave\nSticker · smile"),
            ("hello", "hello\nSticker · wave\nSticker · smile"),
        ] {
            let body = json!([caption, null, [[AUTHOR, "wave", 1], [HERE, "smile", 2]]]);
            let content = pcem::attachment::parse(&format!("PCER2:{body}")).unwrap();
            let text = copy_text(Zeroizing::new(content.text), &content.stickers);
            let copy = forward::compose("Ada", None, &text, &[], &|_, _| None);
            assert_eq!(forward::parse(&copy).unwrap().content, expected);
        }
    }

    #[test]
    fn plain_copies_keep_stickers_with_or_without_text() {
        for (caption, expected) in [
            ("", "Sticker · wave\nSticker · smile"),
            ("hello", "hello\nSticker · wave\nSticker · smile"),
        ] {
            let mut message = message();
            message["content"] = json!(caption);
            message["sticker_items"] = json!([
                { "id": "100000000000000001", "name": "wave", "format_type": 1 },
                { "id": "100000000000000002", "name": "smile", "format_type": 2 },
            ]);
            let text = plain_text(Original::of(&message).unwrap().body);
            let copy = forward::compose("Ada", None, &text, &[], &|_, _| None);
            assert_eq!(forward::parse(&copy).unwrap().content, expected);
        }
    }

    #[test]
    fn plain_sticker_names_are_held_to_what_a_sealed_body_carries() {
        let mut message = message();
        message["content"] = json!("");
        let long = "x".repeat(100);
        message["sticker_items"] = json!([
            { "name": "a\nb" },
            { "name": "" },
            { "name": "x".repeat(101) },
            { "name": 5 },
            "wave",
            null,
            { "name": long },
            { "name": "b" },
            { "name": "c" },
            { "name": "d" },
        ]);
        assert_eq!(*plain_text(&message), format!("Sticker · {long}\nSticker · b\nSticker · c"));
        for items in [json!({ "name": "wave" }), json!("wave"), json!(null)] {
            message["sticker_items"] = items;
            assert_eq!(*plain_text(&message), "");
        }
    }

    #[test]
    fn only_a_detached_message_file_is_read_as_forwarded_text() {
        let file = pcem::attachment::File {
            name: "message.txt", mime: pcem::attachment::DETACHED_MIME, data: b"hello", spoiler: false,
        };
        let (body, blobs) = pcem::attachment::seal(HERE, AUTHOR, "", &[file]).unwrap();
        let bundle = pcem::attachment::parse(&body).unwrap().bundle.unwrap();
        let mut opened = bundle.open(HERE, AUTHOR, &blobs).unwrap();
        let file = &mut opened[0];
        assert_eq!(detached_text(file), Some("hello"));
        file.name = "other.txt".into();
        assert_eq!(detached_text(file), None);
        file.name = "message.txt".into();
        file.mime = "text/plain".into();
        assert_eq!(detached_text(file), None);
    }

    #[test]
    fn a_message_is_copied_from_where_it_was_written() {
        let message = message();
        let original = Original::of(&message).unwrap();
        assert_eq!((original.channel, original.id), (222222222222222222, 444444444444444444));
        assert_eq!((original.author, original.label.as_str()), (AUTHOR, "Ada"));
        assert_eq!(original.timestamp_ms(), Some(1_700_000_000_999));
        assert_eq!(original.mentioned("555555555555555555").as_deref(), Some("bob"));
        assert_eq!(original.mentioned("666666666666666666"), None);
    }

    #[test]
    fn a_forward_is_copied_from_its_snapshot() {
        let mut message = message();
        message["content"] = json!("");
        message["message_reference"] = json!({ "type": 1, "channel_id": THERE, "message_id": "777777777777777777" });
        message["message_snapshots"] =
            json!([{ "message": { "content": "the original", "timestamp": "2020-01-01T00:00:00+00:00" } }]);
        let original = Original::of(&message).unwrap();
        assert_eq!(original.body["content"], "the original");
        assert_eq!(original.channel, 333333333333333333);
        assert_eq!(original.timestamp_ms(), Some(1_577_836_800_000));
        // The copy is still named after who forwarded it, as the Electron
        // client names it.
        assert_eq!(original.label, "Ada");
    }

    #[test]
    fn a_message_without_an_author_or_place_is_not_forwarded() {
        for key in ["id", "channel_id", "author"] {
            let mut message = message();
            message.as_object_mut().unwrap().remove(key);
            assert!(Original::of(&message).is_err(), "{key}");
        }
        let mut unnamed = message();
        unnamed["author"] = json!({ "id": AUTHOR, "username": "" });
        assert_eq!(Original::of(&unnamed).unwrap().label, "Unknown sender");
    }

    #[test]
    fn a_file_is_downloaded_from_the_conversation_its_address_names() {
        assert_eq!(
            cdn_place("https://cdn.discordapp.com/attachments/222222222222222222/888888888888888888/a.png?ex=1&is=2"),
            Some((222222222222222222, 888888888888888888))
        );
        assert_eq!(cdn_place("https://cdn.discordapp.com/attachments/222222222222222222/a.png"), None);
        assert_eq!(cdn_place("https://cdn.discordapp.com/emojis/222222222222222222.png"), None);
    }

    #[test]
    fn plain_files_are_counted_before_any_is_downloaded() {
        let file = |size: u64| json!({ "size": size });
        assert_eq!(plain_sizes(&[file(1), file(20)]).unwrap(), [1, 20]);
        assert!(plain_sizes(&[file(0)]).is_err());
        assert!(plain_sizes(&[json!({})]).is_err());
        assert!(plain_sizes(&vec![file(1); 11]).is_err());
        assert!(plain_sizes(&[file(400 << 20), file(101 << 20)]).is_err());
        assert_eq!(declared_mime(&json!({ "content_type": "image/png" })), "image/png");
        assert_eq!(declared_mime(&json!({ "content_type": "image/\u{e9}" })), "");
    }
}
