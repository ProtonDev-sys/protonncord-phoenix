//! Files of a message to a protected conversation, sealed and uploaded while
//! the message is still being written.
//!
//! Phoenix uploads a file when the user adds it to a message, and in a
//! protected conversation that upload stays on this computer
//! (`crate::drafts`). What Discord gets, the ciphertext, used to be made and
//! uploaded once the message was sent, inside the request: a message with a
//! 25 MB file kept all of Discord waiting for as long as those 25 MB took.
//!
//! Now it is made here, a moment after the last file was added: the
//! encrypting plugin seals the files, without the message's text, and they
//! are uploaded in the background. When the message is sent the body gate
//! asks for exactly the files it holds ([`take`]), and only the text is left
//! to seal. Files are sealed together and know how many they are, so one
//! more or one less means sealing them all again; a message whose files,
//! names, types or marks are not what was sealed here is sealed whole when
//! it is sent, as every one was before. After a few such changes this waits
//! longer, and then leaves the files to the send.
//!
//! What was uploaded for a message that is never sent is ciphertext nobody
//! has the key of: the plugin forgets it. Discord removes such uploads by
//! itself.

use crate::{
    drafts::{self, Transfer},
    log, policy, send,
};
use std::{
    collections::HashMap,
    sync::{
        Arc, Condvar, LazyLock, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

/// How long a message's files must have been the same before they are
/// sealed: files added together arrive one after another.
const SETTLE: Duration = Duration::from_millis(150);
/// How much longer that is after each sealing that was for nothing.
const SLOWER: u32 = 4;
/// After this many of them the files are sealed when the message is sent.
const MOST_WASTED: u32 = 4;
/// How long after they were uploaded the files are still sent as they are.
/// Discord keeps an upload no message has named for a while, not for ever.
const LIFETIME: Duration = Duration::from_secs(30 * 60);
/// The longest a message waits for its files to be sealed here, before it
/// seals them itself.
const PATIENCE: Duration = Duration::from_secs(60);

/// One of a message's files, as it is sealed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Attached {
    /// The name Phoenix's message knows its upload by.
    pub(crate) uploaded: String,
    pub(crate) name: String,
    pub(crate) mime: String,
    pub(crate) spoiler: bool,
}

/// A message's files, sealed and on their way to Discord.
pub(crate) struct Ahead {
    account: u64,
    files: Vec<Attached>,
    /// The plugin that sealed them, and its number for them.
    pub(crate) generation: u64,
    pub(crate) number: u64,
    /// Each encrypted file's name and the name of its upload.
    pub(crate) sealed: Vec<(String, String)>,
    pub(crate) transfer: Arc<Transfer>,
}

enum Stage {
    /// Nothing is sealed: the files may still change.
    Open,
    /// These files are being sealed for this account.
    Sealing(u64, Vec<Attached>),
    Ready(Ahead),
}

/// The files of the message being written in one conversation.
struct Writing {
    /// Changes with every file added or removed. Never the same for two
    /// messages.
    revision: u64,
    stage: Stage,
    /// How many sealings were for nothing.
    wasted: u32,
}

/// What became of a message's files when it asked for them.
enum Taken {
    Ready(Ahead),
    /// They are being sealed right now.
    Sealing,
    /// They are not, or others were.
    Nothing,
}

#[derive(Default)]
struct Board {
    writing: HashMap<u64, Writing>,
}

static BOARD: LazyLock<Mutex<Board>> = LazyLock::new(Default::default);
/// Said whenever a sealing ends.
static ENDED: Condvar = Condvar::new();
static REVISION: AtomicU64 = AtomicU64::new(1);

fn board() -> MutexGuard<'static, Board> {
    BOARD.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Board {
    /// A file was added in `channel` or removed, and `count` says how many
    /// there are, if all of them are here. Returns what to seal once they
    /// stay the same: for how long they must, and the revision they are then
    /// at.
    fn changed(&mut self, channel: u64, count: Option<usize>) -> Option<(u64, Duration)> {
        let revision = REVISION.fetch_add(1, Ordering::Relaxed);
        let writing =
            self.writing.entry(channel).or_insert(Writing { revision, stage: Stage::Open, wasted: 0 });
        writing.revision = revision;
        match std::mem::replace(&mut writing.stage, Stage::Open) {
            Stage::Open => {}
            Stage::Sealing(..) => writing.wasted += 1,
            Stage::Ready(ahead) => {
                ahead.transfer.abandon();
                writing.wasted += 1;
            }
        }
        let wasted = writing.wasted;
        if count == Some(0) {
            // All were removed: whatever is added next is another message.
            self.writing.remove(&channel);
        }
        (count.is_some_and(|count| count > 0) && wasted < MOST_WASTED).then(|| (revision, SETTLE * SLOWER.pow(wasted)))
    }

    /// Whether `channel`'s files are still those of `revision`. Notes that
    /// they are being sealed if so.
    fn begin(&mut self, channel: u64, revision: u64, account: u64, files: &[Attached]) -> bool {
        match self.writing.get_mut(&channel).filter(|writing| writing.revision == revision) {
            Some(writing) => {
                writing.stage = Stage::Sealing(account, files.to_vec());
                true
            }
            None => false,
        }
    }

    /// Whether what is being sealed at `revision` is still wanted.
    fn wanted(&self, channel: u64, revision: u64) -> bool {
        self.writing
            .get(&channel)
            .is_some_and(|writing| writing.revision == revision && matches!(writing.stage, Stage::Sealing(..)))
    }

    /// The sealing at `revision` ended, with nothing if it failed. False if
    /// nobody wants it by now.
    fn sealed(&mut self, channel: u64, revision: u64, ahead: Option<Ahead>) -> bool {
        let wanted = self.wanted(channel, revision);
        if wanted && let Some(writing) = self.writing.get_mut(&channel) {
            writing.stage = ahead.map_or(Stage::Open, Stage::Ready);
        } else if let Some(ahead) = ahead {
            ahead.transfer.abandon();
        }
        wanted
    }

    /// The files of the message `account` sends in `channel`, if they are
    /// `files`. Whatever else was being made of them is dropped: they are
    /// the message's now.
    fn take(&mut self, channel: u64, account: u64, files: &[Attached], now: Instant) -> Taken {
        let Some(writing) = self.writing.remove(&channel) else { return Taken::Nothing };
        match writing.stage {
            Stage::Sealing(by, ref sealing) if by == account && sealing == files => {
                self.writing.insert(channel, writing);
                Taken::Sealing
            }
            Stage::Ready(ahead) => {
                let good = match ahead.transfer.ended() {
                    None => true,
                    Some((there, at)) => there && now.saturating_duration_since(at) < LIFETIME,
                };
                let fits = good && ahead.account == account && ahead.files == files;
                if fits {
                    return Taken::Ready(ahead);
                }
                ahead.transfer.abandon();
                Taken::Nothing
            }
            Stage::Open | Stage::Sealing(..) => Taken::Nothing,
        }
    }
}

/// Called when a file is added to a message in the protected conversation
/// `channel`, when it is here, and when one is removed.
pub(crate) fn changed(channel: u64) {
    // Before the board is held: what is waiting has a lock of its own.
    let count = drafts::waiting(channel).map(|files| files.len());
    let next = board().changed(channel, count);
    ENDED.notify_all();
    let Some((revision, settle)) = next.filter(|_| send::has_file_preparer()) else { return };
    let _ = std::thread::Builder::new().name("protoncord-ahead".into()).spawn(move || {
        std::thread::sleep(settle);
        let made = std::panic::catch_unwind(|| seal(channel, revision));
        if made.is_err() {
            board().sealed(channel, revision, None);
        }
        ENDED.notify_all();
    });
}

/// Seals the files waiting in `channel` if they are still those of
/// `revision`, and starts uploading them.
fn seal(channel: u64, revision: u64) {
    let Some(waiting) = drafts::waiting(channel).filter(|files| !files.is_empty()) else { return };
    let Some(account) = send::sender(channel).filter(|&account| policy::is_protected(account, channel)) else { return };
    seal_as(
        account,
        channel,
        revision,
        &waiting,
        |files| send::prepare_files(account, channel, files),
        |files| drafts::reserve(Some(account), channel, files),
        Transfer::start,
    );
}

/// [`seal`] for a message of `account`: `prepare` seals the files,
/// `reserve` has Discord say where each goes and `start` uploads them.
fn seal_as(
    account: u64,
    channel: u64,
    revision: u64,
    waiting: &[drafts::Waiting],
    prepare: impl FnOnce(&[send::File]) -> Option<(u64, send::Prepared)>,
    reserve: impl FnOnce(&[(String, Vec<u8>)]) -> Result<Vec<drafts::Slot>, String>,
    start: impl FnOnce(Vec<drafts::Slot>, Vec<(String, Vec<u8>)>) -> Arc<Transfer>,
) {
    let files: Vec<Attached> = waiting
        .iter()
        .map(|file| Attached {
            uploaded: file.uploaded.clone(),
            name: file.name.clone(),
            mime: send::mime_for(&file.data, || file.declared.clone()),
            spoiler: false,
        })
        .collect();
    if !send::sizes_fit(waiting.iter().map(|file| file.data.len())) || !board().begin(channel, revision, account, &files) {
        return;
    }
    let made = (|| {
        let lent: Vec<send::File> = files
            .iter()
            .zip(waiting)
            .map(|(file, waiting)| send::File { name: &file.name, mime: &file.mime, data: &waiting.data, spoiler: false })
            .collect();
        // The plugin refuses a conversation it would not send to. The user
        // is told when they send, not while they write.
        let (generation, prepared) = prepare(&lent).ok_or("Secure Messaging does not seal them yet")?;
        if !board().wanted(channel, revision) {
            return Err("they changed".to_owned());
        }
        let slots = reserve(&prepared.files)?;
        if !board().wanted(channel, revision) {
            return Err("they changed".to_owned());
        }
        let bytes: usize = prepared.files.iter().map(|(_, bytes)| bytes.len()).sum();
        let sealed = prepared.files.iter().zip(&slots).map(|((name, _), slot)| (name.clone(), slot.uploaded.clone())).collect();
        let transfer = start(slots, prepared.files);
        Ok((bytes, Ahead { account, files: files.clone(), generation, number: prepared.number, sealed, transfer }))
    })();
    match made {
        Ok((bytes, ahead)) => {
            if board().sealed(channel, revision, Some(ahead)) {
                log("send", "INFO", &format!("encrypted {} file(s) of a message being written; uploading {bytes} bytes", files.len()));
            }
        }
        Err(error) => {
            if board().sealed(channel, revision, None) {
                log("send", "INFO", &format!("the files of a message being written are encrypted when it is sent: {error}"));
            }
        }
    }
}

/// The sealed files of the message `account` sends in `channel` with
/// `files`, if they were sealed ahead. Waits for them if they are being
/// sealed right now, but not for their upload.
pub(crate) fn take(account: u64, channel: u64, files: &[Attached]) -> Option<Ahead> {
    let until = Instant::now() + PATIENCE;
    let mut board = board();
    loop {
        let now = Instant::now();
        match board.take(channel, account, files, now) {
            Taken::Ready(ahead) => return Some(ahead),
            Taken::Nothing => return None,
            Taken::Sealing if now < until => {
                board = ENDED.wait_timeout(board, until - now).unwrap_or_else(PoisonError::into_inner).0;
            }
            Taken::Sealing => {
                board.writing.remove(&channel);
                return None;
            }
        }
    }
}

/// Drops everything that was sealed ahead: the plugin that sealed it is
/// gone, and only it can finish a message with it.
pub(crate) fn clear() {
    for (_, writing) in board().writing.drain() {
        if let Stage::Ready(ahead) = writing.stage {
            ahead.transfer.abandon();
        }
    }
    ENDED.notify_all();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(name: &str) -> Attached {
        Attached { uploaded: format!("up/{name}"), name: name.into(), mime: "image/png".into(), spoiler: false }
    }

    fn ahead(account: u64, files: &[Attached]) -> Ahead {
        Ahead {
            account,
            files: files.to_vec(),
            generation: 1,
            number: 5,
            sealed: Vec::new(),
            transfer: Transfer::start(Vec::new(), Vec::new()),
        }
    }

    #[test]
    fn a_message_gets_exactly_the_files_that_were_sealed_for_it() {
        let (mut board, now) = (Board::default(), Instant::now());
        let (a, b) = (file("a.png"), file("b.png"));
        let ready = |board: &mut Board, files: &[Attached]| {
            let (revision, _) = board.changed(9, Some(1)).unwrap();
            assert!(board.begin(9, revision, 7, files));
            assert!(matches!(board.take(9, 7, files, now), Taken::Sealing));
            assert!(board.sealed(9, revision, Some(ahead(7, files))));
        };
        ready(&mut board, &[a.clone(), b.clone()]);
        assert!(matches!(board.take(8, 7, &[a.clone(), b.clone()], now), Taken::Nothing), "another conversation");
        let Taken::Ready(taken) = board.take(9, 7, &[a.clone(), b.clone()], now) else { panic!("they are its files") };
        assert_eq!(taken.number, 5);
        assert!(matches!(board.take(9, 7, &[a.clone(), b.clone()], now), Taken::Nothing), "taken once");
        // Anything that is sealed with a file makes it another file.
        let marked = Attached { spoiler: true, ..a.clone() };
        let renamed = Attached { name: "c.png".into(), ..a.clone() };
        let typed = Attached { mime: "text/plain".into(), ..a.clone() };
        for (account, sent) in [
            (7, vec![b.clone(), a.clone()]),
            (7, vec![a.clone()]),
            (7, vec![marked, b.clone()]),
            (7, vec![renamed, b.clone()]),
            (7, vec![typed, b.clone()]),
            (6, vec![a.clone(), b.clone()]),
        ] {
            ready(&mut board, &[a.clone(), b.clone()]);
            assert!(matches!(board.take(9, account, &sent, now), Taken::Nothing));
            assert!(board.writing.is_empty(), "what was not sent is dropped");
        }
        ready(&mut board, &[a.clone()]);
        assert!(matches!(board.take(9, 7, std::slice::from_ref(&a), now + LIFETIME * 2), Taken::Nothing), "too long ago");
    }

    #[test]
    fn a_message_sent_while_its_files_are_sealed_gets_them() {
        const CHANNEL: u64 = 0x5EA1;
        fn put(_: &str, bytes: &[u8], _: &(dyn Fn() -> bool + Sync)) -> Result<u32, String> {
            assert_eq!(bytes, b"sealed");
            Ok(200)
        }
        let png = b"\x89PNG\r\n\x1a\n and more";
        let waiting = |name: &str, declared: &str, data: &[u8]| drafts::Waiting {
            uploaded: format!("up/{name}"),
            name: name.into(),
            declared: declared.into(),
            data: Arc::new(zeroize::Zeroizing::new(data.to_vec())),
        };
        let drafts = [waiting("a.jpg", "image/jpeg", png), waiting("b.txt", "text/plain", b"hello")];
        // What the gate finds in the message: a type from the file's bytes
        // where they say one, else Phoenix's.
        let sent = [
            Attached { uploaded: "up/a.jpg".into(), name: "a.jpg".into(), mime: "image/png".into(), spoiler: false },
            Attached { uploaded: "up/b.txt".into(), name: "b.txt".into(), mime: "text/plain".into(), spoiler: false },
        ];
        let (revision, _) = board().changed(CHANNEL, Some(1)).unwrap();
        let (begun, sealing) = std::sync::mpsc::channel();
        let sealer = std::thread::spawn(move || {
            seal_as(
                7,
                CHANNEL,
                revision,
                &drafts,
                |files| {
                    assert_eq!(files.iter().map(|file| file.mime).collect::<Vec<_>>(), ["image/png", "text/plain"]);
                    begun.send(()).unwrap();
                    std::thread::sleep(Duration::from_millis(50));
                    let files = files.iter().map(|file| (format!("pc-{}", file.name), b"sealed".to_vec())).collect();
                    Some((3, send::Prepared { number: 41, files }))
                },
                |files| Ok(files.iter().map(|(name, _)| drafts::Slot::at(&format!("slot/{name}"), "https://bucket")).collect()),
                |slots, files| Transfer::start_with(slots, files, put),
            );
            ENDED.notify_all();
        });
        sealing.recv().unwrap();
        let ahead = take(7, CHANNEL, &sent).expect("they are its files");
        sealer.join().unwrap();
        assert_eq!((ahead.generation, ahead.number), (3, 41));
        let pair = |name: &str| (format!("pc-{name}"), format!("slot/pc-{name}"));
        assert_eq!(ahead.sealed, [pair("a.jpg"), pair("b.txt")]);
        assert_eq!(ahead.transfer.wait(), Ok(()));
        assert!(take(7, CHANNEL, &sent).is_none());
        // Discord refused the reservation: the send seals them itself, and
        // does not wait for what will not come.
        let (revision, _) = board().changed(CHANNEL, Some(1)).unwrap();
        seal_as(
            7,
            CHANNEL,
            revision,
            &[waiting("b.txt", "text/plain", b"hello")],
            |_| Some((3, send::Prepared { number: 42, files: vec![("pc-b.txt".into(), b"sealed".to_vec())] })),
            |_| Err("too large".into()),
            |_, _| panic!("nothing to upload"),
        );
        assert!(take(7, CHANNEL, &sent[1..]).is_none());
    }

    #[test]
    fn a_change_makes_what_was_sealed_worthless() {
        let mut board = Board::default();
        let a = file("a.png");
        let (first, settle) = board.changed(9, Some(1)).unwrap();
        assert_eq!(settle, SETTLE);
        // Another file came before this one was sealed: nothing was wasted.
        let (second, settle) = board.changed(9, Some(1)).unwrap();
        assert_eq!(settle, SETTLE);
        assert!(!board.begin(9, first, 7, std::slice::from_ref(&a)));
        assert!(board.begin(9, second, 7, std::slice::from_ref(&a)));
        let (third, settle) = board.changed(9, Some(1)).unwrap();
        assert_eq!(settle, SETTLE * SLOWER, "one was");
        assert!(!board.wanted(9, second));
        assert!(!board.sealed(9, second, Some(ahead(7, std::slice::from_ref(&a)))));
        assert!(board.begin(9, third, 7, std::slice::from_ref(&a)));
        assert!(board.sealed(9, third, None), "it failed: the send seals them");
        assert!(matches!(board.take(9, 7, std::slice::from_ref(&a), Instant::now()), Taken::Nothing));
        // Changed again and again: left to the send.
        for _ in 0..MOST_WASTED {
            let (revision, _) = board.changed(9, Some(1)).unwrap();
            assert!(board.begin(9, revision, 7, std::slice::from_ref(&a)));
        }
        assert!(board.changed(9, Some(1)).is_none());
        // The next message starts anew.
        assert!(matches!(board.take(9, 7, &[a], Instant::now()), Taken::Nothing));
        assert_eq!(board.changed(9, Some(1)).unwrap().1, SETTLE);
        assert!(board.changed(9, None).is_none(), "one is still on its way here");
        // Emptied: the next files are another message's, sealed at once.
        let (revision, _) = board.changed(9, Some(1)).unwrap();
        assert!(board.begin(9, revision, 7, &[file("b.png")]));
        assert!(board.changed(9, Some(0)).is_none() && board.writing.is_empty());
        assert_eq!(board.changed(9, Some(1)).unwrap().1, SETTLE);
    }
}
