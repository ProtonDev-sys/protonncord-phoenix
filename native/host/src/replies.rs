//! Secure Messaging in reply headers and Copy Text.
//!
//! The header above a reply quotes the message it answers. Phoenix builds it
//! when it prepares the reply, parsing the quoted message's text through the
//! markdown hook (`reveal.rs`), and keeps it until the reply is prepared
//! again. Copy Text in a message's menu copies the stored text, which for an
//! encrypted message is its envelope.
//!
//! Both show a message's plaintext only when the row projection opened that
//! very message: its conversation, ID, author and envelope, as the text its
//! projection says it is quoted as (`quote`, for a `row_only` row). A copy of an
//! envelope under another message, or under another author, is quoted with
//! its label. A quoted message no row has opened yet is opened on its own,
//! and the replies quoting it are prepared again once it is.

use crate::{projection, reveal, window};
use sha2::{Digest, Sha256};
use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
    sync::{
        LazyLock, Mutex, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
};
use zeroize::Zeroizing;

/// The most messages remembered as opened, and the most text kept for
/// them; the whole list goes when either is reached.
const MOST_OPENED: usize = 4096;
const MOST_OPENED_BYTES: usize = 16 << 20;
/// The most quoted messages replies wait for, and replies waiting for one.
const MOST_WAITED: usize = 1024;
const MOST_WAITING: usize = 64;

/// A message a reply quotes, as the reply holds it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Quoted {
    pub(crate) channel: u64,
    pub(crate) message: u64,
    pub(crate) author: u64,
    /// The SHA-256 of its envelope.
    pub(crate) envelope: [u8; 32],
}

/// A message the row projection opened.
struct Opened {
    author: u64,
    envelope: [u8; 32],
    /// What it shows where it is quoted.
    text: Zeroizing<String>,
}

#[derive(Default)]
struct State {
    /// By conversation and message ID.
    opened: HashMap<(u64, u64), Opened>,
    /// The bytes of text in `opened`.
    opened_bytes: usize,
    /// For each quoted message not opened yet, the replies (conversation
    /// and ID) quoting it.
    waiting: HashMap<(u64, u64), HashSet<(u64, u64)>>,
    /// Replies to prepare again: the message they quote was opened.
    redraw: HashSet<u64>,
}

static STATE: LazyLock<Mutex<State>> = LazyLock::new(Default::default);
/// Whether any reply is to be prepared again, so rows check nothing more
/// until one is.
static ANY_REDRAW: AtomicBool = AtomicBool::new(false);

fn state() -> std::sync::MutexGuard<'static, State> {
    STATE.lock().unwrap_or_else(PoisonError::into_inner)
}

fn sha256(bytes: &[u8]) -> [u8; 32] {
    Sha256::digest(bytes).into()
}

/// Whether `bytes` is a message envelope (not a key announcement).
fn is_envelope(bytes: &[u8]) -> bool {
    matches!(bytes.get(..6), Some(b"PCEM3:" | b"PCEM2:" | b"PCEM1:"))
}

impl Quoted {
    /// The quoted message with this text, if the text is an envelope.
    pub(crate) fn new(channel: u64, message: u64, author: u64, content: &[u8]) -> Option<Self> {
        (channel != 0 && message != 0 && author != 0 && is_envelope(content)).then(|| Self {
            channel,
            message,
            author,
            envelope: sha256(content),
        })
    }
}

/// Notes that the row projection opened `message` of `channel`, written by
/// `author`, as a row that shows `quote` where the message is quoted, or
/// nothing (a row that is no text of the message: a failure, a warning).
/// The replies that waited for it are returned, to be prepared again.
pub(crate) fn opened(channel: u64, message: u64, author: u64, envelope: &str, quote: Option<&str>) -> Vec<(u64, u64)> {
    if !is_envelope(envelope.as_bytes()) {
        return Vec::new();
    }
    let mut state = state();
    if let Some(old) = state.opened.remove(&(channel, message)) {
        state.opened_bytes -= old.text.len();
    }
    let Some(text) = quote.filter(|text| !text.is_empty()) else {
        return Vec::new();
    };
    if state.opened.len() >= MOST_OPENED || state.opened_bytes + text.len() > MOST_OPENED_BYTES {
        state.opened.clear();
        state.opened_bytes = 0;
    }
    state.opened_bytes += text.len();
    state.opened.insert(
        (channel, message),
        Opened {
            author,
            envelope: sha256(envelope.as_bytes()),
            text: Zeroizing::new(text.to_owned()),
        },
    );
    let replies: Vec<(u64, u64)> = state.waiting.remove(&(channel, message)).into_iter().flatten().collect();
    if !replies.is_empty() {
        state.redraw.extend(replies.iter().map(|&(_, reply)| reply));
        ANY_REDRAW.store(true, Ordering::Release);
    }
    replies
}

/// Forgets every message opened: trust changed, or the projector went.
pub(crate) fn forget() {
    let mut state = state();
    state.opened.clear();
    state.opened.shrink_to_fit();
    state.opened_bytes = 0;
    state.waiting.clear();
    state.waiting.shrink_to_fit();
}

/// What `quoted` shows, if the projection opened that very message.
fn open_text(state: &State, quoted: &Quoted) -> Option<Zeroizing<String>> {
    state
        .opened
        .get(&(quoted.channel, quoted.message))
        .filter(|opened| opened.author == quoted.author && opened.envelope == quoted.envelope)
        .map(|opened| opened.text.clone())
}

/// The plaintext of `quoted`, if the projection opened that very message.
pub(crate) fn text_of(quoted: &Quoted) -> Option<Zeroizing<String>> {
    open_text(&state(), quoted)
}

/// The header of a reply being built on this thread: the reply, and the
/// messages it may quote (the copy it holds and the one in Phoenix's store).
struct Header {
    reply: (u64, u64),
    quoted: Vec<Quoted>,
}

thread_local! {
    static HEADER: RefCell<Option<Header>> = const { RefCell::new(None) };
}

/// Phoenix starts building the header of the reply `reply` (conversation
/// and ID), quoting one of `quoted`. Kept until the next header, or until a
/// row is drawn ([`leave`]).
pub(crate) fn enter(reply: (u64, u64), quoted: impl IntoIterator<Item = Quoted>) {
    let mut found: Vec<Quoted> = Vec::new();
    for one in quoted {
        if !found.contains(&one) {
            found.push(one);
        }
    }
    let header = (!found.is_empty()).then_some(Header { reply, quoted: found });
    HEADER.with(|slot| *slot.borrow_mut() = header);
}

/// Whether a reply header being built on this thread quotes `message`.
pub(crate) fn quotes(message: u64) -> bool {
    message != 0
        && HEADER.with(|slot| {
            slot.try_borrow()
                .ok()
                .is_some_and(|header| header.as_ref().is_some_and(|header| header.quoted.iter().any(|quoted| quoted.message == message)))
        })
}

/// No reply header is being built on this thread.
pub(crate) fn leave() {
    HEADER.with(|slot| {
        if let Ok(mut slot) = slot.try_borrow_mut() {
            *slot = None;
        }
    });
}

/// What a reply header being built on this thread shows for the text
/// `bytes`, if it is the envelope of a message the header quotes: its
/// plaintext when that message was opened, else the envelope's label (and
/// the message is opened, the reply then prepared again). `None` for any
/// other text.
pub(crate) fn quoted_text(bytes: &[u8]) -> Option<String> {
    let header = HEADER.with(|slot| {
        let slot = slot.try_borrow().ok()?;
        let header = slot.as_ref()?;
        Some((header.reply, header.quoted.clone()))
    });
    let (reply, copies) = header?;
    let digest = sha256(bytes);
    let quoted = *copies.iter().find(|quoted| quoted.envelope == digest)?;
    if let Some(text) = header_text(&quoted, &copies) {
        return Some(text.to_string());
    }
    {
        let mut state = state();
        if state.waiting.len() < MOST_WAITED || state.waiting.contains_key(&(quoted.channel, quoted.message)) {
            let replies = state.waiting.entry((quoted.channel, quoted.message)).or_default();
            if replies.len() < MOST_WAITING {
                replies.insert(reply);
            }
        }
    }
    // A message opened since the check above has already let its replies
    // go: ask whether that happened before asking for it to be opened.
    if let Some(text) = header_text(&quoted, &copies) {
        return Some(text.to_string());
    }
    if let Ok(envelope) = std::str::from_utf8(bytes) {
        projection::request(quoted.channel, quoted.message, quoted.author, envelope);
    }
    Some(reveal::label(bytes).unwrap_or_else(|| LABEL.to_owned()))
}

/// What a header quoting `quoted` shows, if it is open: the message as it
/// was opened or, when the copy a reply holds is older than an edit, the
/// message as Phoenix's store holds it (`copies`: the same conversation,
/// message and author), if the projection opened that.
fn header_text(quoted: &Quoted, copies: &[Quoted]) -> Option<Zeroizing<String>> {
    let state = state();
    open_text(&state, quoted).or_else(|| {
        copies
            .iter()
            .filter(|copy| copy.channel == quoted.channel && copy.message == quoted.message && copy.author == quoted.author)
            .find_map(|copy| open_text(&state, copy))
    })
}

/// What a quoted envelope shows when no plugin labels it.
const LABEL: &str = "🔒 Encrypted message";

/// Whether the row of `this` is a reply whose quoted message was opened
/// since it was prepared: it is prepared again, once.
pub(crate) fn should_force_row(this: *const std::ffi::c_void) -> bool {
    if !ANY_REDRAW.load(Ordering::Acquire) {
        return false;
    }
    let Some(msg) = projection::row_message(this) else {
        return false;
    };
    let layout = projection::message_layout();
    // SAFETY: `row_message` checked the whole message is readable.
    let id = unsafe { msg.add(layout.message_id).cast::<u64>().read() };
    take_redraw(id)
}

fn take_redraw(id: u64) -> bool {
    let mut state = state();
    let taken = state.redraw.remove(&id);
    if state.redraw.is_empty() {
        ANY_REDRAW.store(false, Ordering::Release);
    }
    taken
}

/// Prepares the replies in `replies` again: projected ones are built again
/// from their message, the others are compared unequal once.
pub(crate) fn redraw(replies: &[(u64, u64)]) {
    if replies.is_empty() {
        return;
    }
    for &(channel, message) in replies {
        projection::reaction_changed(channel, message);
    }
    window::refresh();
}

#[cfg(test)]
mod tests {
    use super::*;

    const ENVELOPE: &str = "PCEM3:eyJ2IjozLCJ0ZXN0IjoicXVvdGVkIn0";

    fn quoted(channel: u64, message: u64, author: u64) -> Quoted {
        Quoted::new(channel, message, author, ENVELOPE.as_bytes()).expect("an envelope")
    }

    #[test]
    fn only_envelopes_are_quoted() {
        assert!(Quoted::new(1, 2, 3, b"PCEK1:{\"key\":1}").is_none());
        assert!(Quoted::new(1, 2, 3, b"hello").is_none());
        assert!(Quoted::new(0, 2, 3, ENVELOPE.as_bytes()).is_none());
        assert!(Quoted::new(1, 2, 3, ENVELOPE.as_bytes()).is_some());
    }

    #[test]
    fn a_quote_is_open_only_as_the_message_that_was_opened() {
        let mut state = State::default();
        let text = Zeroizing::new("hello".to_owned());
        state.opened.insert((10, 20), Opened { author: 30, envelope: sha256(ENVELOPE.as_bytes()), text });
        assert_eq!(open_text(&state, &quoted(10, 20, 30)).as_deref().map(String::as_str), Some("hello"));
        // Another author, message or conversation holding the same envelope.
        assert!(open_text(&state, &quoted(10, 20, 31)).is_none());
        assert!(open_text(&state, &quoted(10, 21, 30)).is_none());
        assert!(open_text(&state, &quoted(11, 20, 30)).is_none());
        // Another envelope under the same message ID.
        let other = Quoted { envelope: sha256(b"PCEM3:other"), ..quoted(10, 20, 30) };
        assert!(open_text(&state, &other).is_none());
    }

    #[test]
    fn a_row_that_is_no_text_of_the_message_is_not_quoted() {
        let (channel, message, author) = (6_000_000_001, 6_000_000_002, 6_000_000_003);
        // A row-only projection of the message's own text says what to quote.
        opened(channel, message, author, ENVELOPE, Some("hello"));
        assert_eq!(text_of(&quoted(channel, message, author)).as_deref().map(String::as_str), Some("hello"));
        // A failure or a warning says nothing: what was quoted before goes.
        opened(channel, message, author, ENVELOPE, None);
        assert!(text_of(&quoted(channel, message, author)).is_none());
        opened(channel, message, author, ENVELOPE, Some(""));
        assert!(text_of(&quoted(channel, message, author)).is_none());
    }

    #[test]
    fn a_reply_holding_a_copy_older_than_an_edit_quotes_the_edited_message() {
        let (channel, message, author) = (5_000_000_001, 5_000_000_002, 5_000_000_003);
        const EDITED: &str = "PCEM3:eyJ2IjozLCJ0ZXN0IjoiZWRpdGVkIn0";
        let edited = Quoted::new(channel, message, author, EDITED.as_bytes()).unwrap();
        opened(channel, message, author, EDITED, Some("edited"));
        // The reply's own copy is the envelope from before the edit.
        enter((channel, 5_000_000_004), [quoted(channel, message, author), edited]);
        assert_eq!(quoted_text(ENVELOPE.as_bytes()).as_deref(), Some("edited"));
        assert_eq!(quoted_text(EDITED.as_bytes()).as_deref(), Some("edited"));
        // Never another author's message under the same ID.
        enter((channel, 5_000_000_004), [quoted(channel, message, author + 1), edited]);
        assert_ne!(quoted_text(ENVELOPE.as_bytes()).as_deref(), Some("edited"));
        leave();
    }

    #[test]
    fn opening_a_quoted_message_lets_its_replies_be_prepared_again() {
        let (channel, message) = (7_000_000_001, 7_000_000_002);
        state().waiting.entry((channel, message)).or_default().insert((channel, 7_000_000_003));
        let replies = opened(channel, message, 9, ENVELOPE, Some("hello"));
        assert_eq!(replies, [(channel, 7_000_000_003)]);
        assert!(take_redraw(7_000_000_003));
        assert!(!take_redraw(7_000_000_003), "once");
        assert!(opened(channel, message, 9, ENVELOPE, Some("hello")).is_empty());
        // A key announcement is not a message to quote.
        assert!(opened(channel, 7_000_000_004, 9, "PCEK1:{}", Some("key")).is_empty());
        assert!(!state().opened.contains_key(&(channel, 7_000_000_004)));
    }

    #[test]
    fn a_header_answers_only_for_the_envelopes_it_quotes() {
        leave();
        assert_eq!(quoted_text(ENVELOPE.as_bytes()), None, "no header");
        enter((1, 2), []);
        assert_eq!(quoted_text(ENVELOPE.as_bytes()), None, "a header quoting nothing encrypted");
        enter((8_000_000_001, 8_000_000_002), [quoted(8_000_000_001, 8_000_000_003, 5)]);
        assert!(quotes(8_000_000_003), "the quoted message");
        assert!(!quotes(8_000_000_002), "the reply itself");
        assert!(!quotes(0));
        assert_eq!(quoted_text(b"PCEM3:another"), None, "another envelope");
        // Not opened: the label, and the reply waits for the message.
        let shown = quoted_text(ENVELOPE.as_bytes()).expect("the header's quote");
        assert_ne!(shown, "hello");
        assert!(
            state()
                .waiting
                .get(&(8_000_000_001, 8_000_000_003))
                .is_some_and(|replies| replies.contains(&(8_000_000_001, 8_000_000_002)))
        );
        leave();
        assert_eq!(quoted_text(ENVELOPE.as_bytes()), None);
        assert!(!quotes(8_000_000_003), "no header");
    }
}
