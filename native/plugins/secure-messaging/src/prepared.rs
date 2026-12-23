//! Files sealed apart from their message. Sealing and uploading files is
//! what takes long about a message with files, and neither needs to know its
//! text: the host has the files sealed as soon as the user has added them,
//! and only the text is left to seal when the message is sent.
use super::*;
use zeroize::Zeroizing;

/// The most messages being written whose files are kept sealed.
const MOST: usize = 4;

/// Encrypted files as the host uploads them: each one's name and bytes.
type Files = Vec<(String, Vec<u8>)>;

/// A message's sealed files, without their ciphertext.
pub(crate) struct Bundle {
    /// The message's body, which holds the files' key.
    pub(crate) body: Zeroizing<String>,
    id: [u8; 16],
    root: [u8; 32],
    /// Copies for the sender's own row, unless they are too large to keep.
    sent: Option<Vec<SentFile>>,
    /// The message's text, if it is one of the bundle's files.
    text: Option<Zeroizing<String>>,
}

impl Bundle {
    /// Seals `files` for a message of `user` in `channel` with the text
    /// `caption`.
    pub(crate) fn seal(user: u64, channel: u64, caption: &str, files: &[FileToSeal]) -> Result<(Self, Files)> {
        Self::seal_as(files, None, |plain| {
            pcem::attachment::seal(&channel.to_string(), &user.to_string(), caption, plain)
        })
    }

    /// As [`Bundle::seal`], for a text too long for the envelope: it is one
    /// more file, after `files`.
    pub(crate) fn seal_detached(user: u64, channel: u64, text: &str, files: &[FileToSeal]) -> Result<(Self, Files)> {
        Self::seal_as(files, Some(text), |plain| {
            pcem::attachment::seal_detached(&channel.to_string(), &user.to_string(), text, plain)
        })
    }

    fn seal_as(
        files: &[FileToSeal],
        detached: Option<&str>,
        seal: impl FnOnce(&[pcem::attachment::File]) -> std::result::Result<(Zeroizing<String>, Vec<Vec<u8>>), pcem::Error>,
    ) -> Result<(Self, Files)> {
        if files.iter().any(|file| !pcem::attachment::safe_filename(file.name)) {
            return Err("A file name cannot be sent. Rename the file and try again");
        }
        let mimes: Vec<String> = files.iter().map(|file| effective_mime(file.mime, file.name, file.data)).collect();
        let plain: Vec<_> = files
            .iter()
            .zip(&mimes)
            .map(|(file, mime)| pcem::attachment::File { name: file.name, mime, data: file.data, spoiler: file.spoiler })
            .collect();
        let (body, blobs) = seal(&plain)
            .map_err(|error| match error {
                pcem::Error::TooLong => "Encrypted files must total less than 500 MiB",
                _ => "Cannot encrypt these files",
            })?;
        let parsed = pcem::attachment::parse(&body).map_err(|_| "Cannot encrypt these files")?;
        let bundle = parsed.bundle.ok_or("Cannot encrypt these files")?;
        // Skip the plaintext copy entirely when the cache would reject it.
        let own = detached.map(|text| FileToSeal {
            name: pcem::attachment::DETACHED_NAME,
            mime: pcem::attachment::DETACHED_MIME,
            data: text.as_bytes(),
            spoiler: false,
        });
        let sent = RecentSentBundles::fits(files.iter().chain(&own).map(|file| file.data.len())).then(|| {
            let own = own.iter().map(|text| SentFile::of(text, text.mime.to_owned()));
            files.iter().zip(mimes).map(|(file, mime)| SentFile::of(file, mime)).chain(own).collect()
        });
        let sealed = blobs.into_iter().enumerate().map(|(index, blob)| (bundle.filename(index), blob)).collect();
        let text = detached.map(|text| Zeroizing::new(text.to_owned()));
        Ok((Self { body, id: bundle.id(), root: bundle.root_hash(), sent, text }, sealed))
    }

    /// The same files with the text `caption`. None if it cannot be sent.
    pub(crate) fn with_text(mut self, caption: &str) -> Option<Self> {
        self.body = pcem::attachment::retext(&self.body, caption).ok()?;
        Some(self)
    }
}

impl SentFile {
    fn of(file: &FileToSeal, mime: String) -> Self {
        let size = if mime.starts_with("image/") {
            pcem::attachment::encoded_image_dimensions(file.data)
        } else if mime.starts_with("video/") {
            video_dimensions(file.data)
        } else {
            None
        };
        Self {
            name: file.name.to_owned(),
            mime,
            data: Zeroizing::new(file.data.to_vec()),
            spoiler: file.spoiler,
            width: size.map(|(width, _)| width),
            height: size.map(|(_, height)| height),
        }
    }
}

/// The sealed files of messages that are still being written.
#[derive(Default)]
pub(crate) struct Shelf {
    last: u64,
    kept: VecDeque<Kept>,
}

struct Kept {
    number: u64,
    user: u64,
    channel: u64,
    bundle: Bundle,
}

impl Shelf {
    /// Keeps `bundle` for the message `user` writes in `channel`, in place
    /// of what was sealed for it before, and gives its number.
    fn put(&mut self, user: u64, channel: u64, bundle: Bundle) -> u64 {
        self.kept.retain(|kept| (kept.user, kept.channel) != (user, channel));
        while self.kept.len() >= MOST {
            self.kept.pop_front();
        }
        self.last += 1;
        self.kept.push_back(Kept { number: self.last, user, channel, bundle });
        self.last
    }

    fn take(&mut self, user: u64, channel: u64, number: u64) -> Option<Bundle> {
        let index = self.kept.iter().position(|kept| (kept.number, kept.user, kept.channel) == (number, user, channel))?;
        self.kept.remove(index).map(|kept| kept.bundle)
    }

    pub(crate) fn clear(&mut self) {
        self.kept.clear();
    }
}

impl Shared {
    fn shelf(&self) -> MutexGuard<'_, Shelf> {
        self.prepared.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Seals the files of a message `user` is writing in `channel`. Nothing
    /// is said to the user of what keeps them from being sent: they have
    /// sent nothing yet.
    pub(crate) fn prepare_files(&self, user: u64, channel: u64, files: &[FileToSeal]) -> Option<PreparedFiles> {
        self.check_destination(user, channel).ok()?;
        let (bundle, files) = Bundle::seal(user, channel, "", files).ok()?;
        Some(PreparedFiles { number: self.shelf().put(user, channel, bundle), files })
    }

    /// The envelope of the message `user` sends in `channel` with the files
    /// kept as `number`. None if they are kept no more, or if the message
    /// cannot be sent: the host then has it sealed whole.
    pub(crate) fn finish_files(&self, user: u64, channel: u64, number: u64, text: &str) -> Option<String> {
        let bundle = self.shelf().take(user, channel, number)?.with_text(text)?;
        let envelope = self.check_destination(user, channel).and_then(|target| self.seal_bundle(&target, text, &bundle)).ok()?;
        self.keep_sent(channel, bundle);
        // Why it could not be sent is said by the sealer asked next.
        self.sent(user, channel, Ok(envelope))
    }

    /// Seals the body of a message whose text is `text` and whose files are
    /// `bundle`.
    pub(crate) fn seal_bundle(&self, destination: &Destination, text: &str, bundle: &Bundle) -> Result<String> {
        let (local, id) = (destination.user.to_string(), destination.channel.to_string());
        self.finish_send(destination, |account, members| {
            account.check_membership(&id, || members.ok_or(NO_MEMBERS))?;
            let mentioned = account
                .state
                .selected(&id)
                .map(|recipients| mentions(text, &local, &recipients))
                .unwrap_or_default();
            account.seal_body(&id, &bundle.body, &mentioned)
        })
    }

    /// Keeps what the sender's own row and its editor show of a message just
    /// sealed for `channel`.
    pub(crate) fn keep_sent(&self, channel: u64, bundle: Bundle) {
        if let Some(sent) = bundle.sent {
            self.recent_sent
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .insert(channel, bundle.id, bundle.root, sent);
        }
        if let Some(text) = bundle.text {
            self.long_texts.lock().unwrap_or_else(PoisonError::into_inner).put(bundle.root, text);
        }
    }
}

/// The most texts sent as files that are kept, and the most of them in
/// bytes: past either the oldest go, but never the newest.
const MOST_TEXTS: usize = 64;
const MOST_TEXT_BYTES: usize = 16 << 20;

/// The texts of the account's own messages that were sent as files, by their
/// bundle's commitment. A message's editor opens at once, with what its
/// envelope holds or this.
#[derive(Default)]
pub(crate) struct LongTexts(VecDeque<([u8; 32], Zeroizing<String>)>);

impl LongTexts {
    pub(crate) fn put(&mut self, root: [u8; 32], text: Zeroizing<String>) {
        self.0.retain(|(kept, _)| *kept != root);
        let mut bytes = text.len() + self.0.iter().map(|(_, text)| text.len()).sum::<usize>();
        while self.0.len() >= MOST_TEXTS || bytes > MOST_TEXT_BYTES {
            let Some((_, oldest)) = self.0.pop_front() else { break };
            bytes -= oldest.len();
        }
        self.0.push_back((root, text));
    }

    pub(crate) fn get(&self, root: [u8; 32]) -> Option<String> {
        self.0.iter().find(|(kept, _)| *kept == root).map(|(_, text)| text.to_string())
    }

    pub(crate) fn clear(&mut self) {
        self.0.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CHANNEL: u64 = 1250000000000000001;
    const USER: u64 = 1250000000000000002;

    fn seal(caption: &str) -> (Bundle, Files) {
        let file = |name| FileToSeal { name, mime: "text/plain", data: b"hello", spoiler: false };
        Bundle::seal(USER, CHANNEL, caption, &[file("a.txt"), file("b.txt")]).unwrap()
    }

    #[test]
    fn files_sealed_first_open_as_those_sealed_with_their_text() {
        for text in ["", "look at \"this\" \u{1f512}\n<b>", "PCEA2:[\"not\",\"a body\"]"] {
            let (bundle, files) = seal("");
            let bundle = bundle.with_text(text).unwrap();
            let content = pcem::attachment::parse(&bundle.body).unwrap();
            assert_eq!(content.text, text);
            let opened = content.bundle.unwrap();
            let blobs: Vec<Vec<u8>> = files.iter().map(|(_, blob)| blob.clone()).collect();
            let names: Vec<String> = files.into_iter().map(|(name, _)| name).collect();
            assert_eq!(names, [opened.filename(0), opened.filename(1)]);
            let plain = opened.open(&CHANNEL.to_string(), &USER.to_string(), &blobs).unwrap();
            assert_eq!((plain[0].name.as_str(), plain[1].name.as_str()), ("a.txt", "b.txt"));
            assert_eq!(&plain[0].data[..], b"hello");
            // The body is written as one sealed with its text is, but for
            // the bundle's own random parts.
            let (whole, _) = seal(text);
            let shape = |body: &str| body.split("\",[").next().unwrap().to_owned();
            assert_eq!(shape(&bundle.body), shape(&whole.body));
            assert_eq!(bundle.body.len(), whole.body.len());
        }
        let long = "x".repeat(pcem::MAX_TEXT + 1);
        assert!(seal("").0.with_text(&long).is_none());
    }

    #[test]
    fn a_long_text_is_kept_for_its_row_and_its_editor() {
        let file = FileToSeal { name: "a.txt", mime: "text/plain", data: b"hello", spoiler: false };
        let (alone, files) = Bundle::seal_detached(USER, CHANNEL, "a long text", &[]).unwrap();
        assert_eq!((files.len(), alone.text.as_ref().unwrap().as_str()), (1, "a long text"));
        let (beside, files) = Bundle::seal_detached(USER, CHANNEL, "a long text", &[file]).unwrap();
        assert_eq!(beside.text.as_ref().unwrap().as_str(), "a long text");
        let content = pcem::attachment::parse(&beside.body).unwrap();
        assert_eq!((content.detached, files[1].0.clone()), (Some(1), content.bundle.unwrap().filename(1)));
        let sent = beside.sent.unwrap();
        assert_eq!(sent.iter().map(|file| file.name.as_str()).collect::<Vec<_>>(), ["a.txt", "message.txt"]);
        let mut cache = RecentSentBundles::default();
        cache.insert(CHANNEL, beside.id, beside.root, sent);
        let kept = cache.get(CHANNEL, beside.id, beside.root).unwrap();
        assert_eq!(forward::detached_text(&kept[1]), Some("a long text"));
        assert_eq!(forward::detached_text(&kept[0]), None);
        let mut texts = LongTexts::default();
        texts.put(alone.root, alone.text.unwrap());
        assert_eq!(texts.get(alone.root).as_deref(), Some("a long text"));
        assert_eq!(texts.get(beside.root), None);
        // As long as it is, the newest is kept; those before it make room.
        texts.put([1; 32], Zeroizing::new("x".repeat(MOST_TEXT_BYTES + 1)));
        assert_eq!((texts.0.len(), texts.get([1; 32]).map(|text| text.len())), (1, Some(MOST_TEXT_BYTES + 1)));
        texts.put([1; 32], Zeroizing::new("x".repeat(MOST_TEXT_BYTES - 1)));
        texts.put(alone.root, Zeroizing::new("a".into()));
        assert_eq!(texts.0.len(), 2);
        texts.put(beside.root, Zeroizing::new("b".into()));
        assert_eq!((texts.0.len(), texts.get([1; 32])), (2, None));
        for index in 0..MOST_TEXTS {
            texts.put([index as u8 + 2; 32], Zeroizing::new(String::new()));
        }
        assert_eq!((texts.0.len(), texts.get(alone.root)), (MOST_TEXTS, None));
        texts.clear();
        assert!(texts.0.is_empty());
    }

    #[test]
    fn sealed_files_are_for_one_message_of_one_account() {
        let mut shelf = Shelf::default();
        let first = shelf.put(USER, CHANNEL, seal("").0);
        assert_ne!(first, 0);
        assert!(shelf.take(USER + 1, CHANNEL, first).is_none());
        assert!(shelf.take(USER, CHANNEL + 1, first).is_none());
        let second = shelf.put(USER, CHANNEL, seal("").0);
        assert!(shelf.take(USER, CHANNEL, first).is_none(), "the files changed since");
        assert!(shelf.take(USER, CHANNEL, second).is_some());
        assert!(shelf.take(USER, CHANNEL, second).is_none(), "taken once");
        for channel in 0..=MOST as u64 {
            shelf.put(USER, channel, seal("").0);
        }
        assert_eq!(shelf.kept.len(), MOST);
        shelf.clear();
        assert!(shelf.kept.is_empty());
    }
}
