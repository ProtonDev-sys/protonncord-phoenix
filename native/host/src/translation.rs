//! Generation-owned message translations. Phoenix's message objects remain
//! borrowed read-only. The menu, the message row and the Markdown cache use
//! this session state.
//!
//! A translated message is drawn by giving its row a `Message` and
//! `PreparedMessage` rebuilt with the translation, as renderers do
//! (render.rs): a row drawn again with its own message keeps what it laid
//! out before, so text swapped in only where it is parsed shows once the
//! conversation is opened again. The Markdown cache still swaps it, for
//! the other places a message is parsed.

mod phoenix;
pub(crate) use phoenix::{
    CHANNEL_MENU_ANCHORS, CONTENT_ANCHOR, COPY_ROLE_ID_ANCHOR, GUILD_MENU_ANCHORS, MENU_ANCHOR, Plan, ROLE_MENU_ANCHOR, USER_MENU_ANCHOR, apps, find,
    fold, install, mention,
    menu_status, plan, prepare_row, should_force_row, translate_status,
};

use crate::{policy, send, window};
use protoncord_phoenix_api::{CONFLICT, INVALID_STATE, NOT_FOUND, Status};
use std::{
    collections::{HashMap, HashSet},
    sync::{
        Arc, LazyLock, Mutex, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
};

const MAX_ENTRIES: usize = 256;
const MAX_TOUCHED: usize = 4096;
const MAX_PENDING: usize = 8;
pub(super) const MAX_TEXT: usize = 32_000;

pub(crate) type Handler = Arc<dyn Fn(u64, &str) -> Result<(), Status> + Send + Sync>;

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct Message {
    account: u64,
    channel: u64,
    id: u64,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Action {
    Translate,
    Pending,
    Undo,
}

/// The `Arc<Message>` and `Arc<PreparedMessage>` built with a translation
/// for its message's row, kept for the life of Phoenix.
type Built = crate::projection::RebuiltRow;

struct Entry {
    source: Arc<str>,
    request: u64,
    translation: Option<Arc<str>>,
    built: Option<Built>,
}

impl Entry {
    /// The message built with the translation from the message at `msg`,
    /// the one its row is given now, if it is kept. A new message from
    /// Phoenix (a reaction) is built again with the same translation.
    fn built_from(&self, msg: *const u8) -> Option<&Built> {
        self.built.as_ref().filter(|row| row.matches(msg))
    }
}

#[derive(Default)]
struct State {
    handler: Option<(u64, Handler)>,
    entries: HashMap<Message, Entry>,
    touched: HashSet<u64>,
    request: u64,
}

static STATE: LazyLock<Mutex<State>> = LazyLock::new(|| Mutex::new(State::default()));
static REGISTERED: AtomicBool = AtomicBool::new(false);
static TOUCHED: AtomicBool = AtomicBool::new(false);

fn registered() -> bool {
    REGISTERED.load(Ordering::Acquire)
}

fn state() -> std::sync::MutexGuard<'static, State> {
    STATE.lock().unwrap_or_else(PoisonError::into_inner)
}

pub(crate) fn set_handler(owner: u64, handler: Handler) -> Result<(), Status> {
    let mut state = state();
    if state
        .handler
        .as_ref()
        .is_some_and(|(current, _)| *current != owner)
    {
        return Err(CONFLICT);
    }
    state.handler = Some((owner, handler));
    REGISTERED.store(true, Ordering::Release);
    Ok(())
}

pub(crate) fn revoke(owner: u64) {
    let mut state = state();
    if state
        .handler
        .as_ref()
        .is_some_and(|(current, _)| *current == owner)
    {
        state.handler = None;
        REGISTERED.store(false, Ordering::Release);
        let redraw = !state.entries.is_empty();
        state.entries.clear();
        drop(state);
        if redraw {
            window::refresh();
        }
    }
}

pub(crate) fn active(owner: u64, request: u64) -> bool {
    let account = send::account();
    let state = state();
    state
        .handler
        .as_ref()
        .is_some_and(|(current, _)| *current == owner)
        && state.entries.iter().any(|(key, entry)| {
            Some(key.account) == account && request == entry.request && entry.translation.is_none()
        })
}

pub(crate) fn finish(owner: u64, request: u64, text: &str) -> Result<(), Status> {
    let account = send::account();
    let mut state = state();
    if state
        .handler
        .as_ref()
        .is_none_or(|(current, _)| *current != owner)
    {
        return Err(INVALID_STATE);
    }
    let key = state
        .entries
        .iter()
        .find_map(|(key, entry)| {
            (request == entry.request && entry.translation.is_none()).then_some(*key)
        })
        .ok_or(NOT_FOUND)?;
    let entry = state.entries.get_mut(&key).expect("request entry exists");
    if Some(key.account) == account && !text.trim().is_empty() && entry.source.as_ref() != text {
        entry.translation = Some(Arc::from(text));
        state.touched.insert(key.id);
        TOUCHED.store(true, Ordering::Release);
    } else {
        state.entries.remove(&key);
    }
    drop(state);
    window::refresh();
    Ok(())
}

fn may_translate(key: Message, source: &str) -> bool {
    translatable_content(key, source) && !policy::channel_protected(key.channel)
}

fn translatable_content(key: Message, source: &str) -> bool {
    key.account != 0
        && key.channel != 0
        && key.id != 0
        && !source.trim().is_empty()
        && !send::looks_encrypted(source)
}

fn action(key: Message, source: &str) -> Option<Action> {
    if !translatable_content(key, source)
        || policy::try_channel_protected(key.channel) != Some(false)
    {
        return None;
    }
    let state = state();
    state.handler.as_ref()?;
    match state
        .entries
        .get(&key)
        .filter(|entry| entry.source.as_ref() == source)
    {
        Some(entry) if entry.translation.is_some() => Some(Action::Undo),
        Some(_) => Some(Action::Pending),
        None if (state.entries.len() < MAX_ENTRIES || state.entries.contains_key(&key))
            && (state.touched.len() < MAX_TOUCHED || state.touched.contains(&key.id)) =>
        {
            Some(Action::Translate)
        }
        None => None,
    }
}

fn invoke(key: Message, source: Arc<str>) {
    if Some(key.account) != send::account() || !may_translate(key, &source) {
        return;
    }
    let (owner, handler, request) = {
        let mut state = state();
        let Some((owner, handler)) = state.handler.clone() else {
            return;
        };
        if let Some(entry) = state
            .entries
            .get(&key)
            .filter(|entry| entry.source == source)
        {
            if entry.translation.is_some() {
                state.entries.remove(&key);
                drop(state);
                window::refresh();
            }
            return;
        }
        if (state.entries.len() >= MAX_ENTRIES && !state.entries.contains_key(&key))
            || (!state.touched.contains(&key.id) && state.touched.len() >= MAX_TOUCHED)
            || state
                .entries
                .values()
                .filter(|entry| entry.translation.is_none())
                .count()
                >= MAX_PENDING
        {
            return;
        }
        state.request = state.request.wrapping_add(1).max(1);
        let request = state.request;
        state.entries.insert(
            key,
            Entry {
                source: source.clone(),
                request,
                translation: None,
                built: None,
            },
        );
        (owner, handler, request)
    };
    if handler(request, &source).is_err() {
        let _ = finish(owner, request, "");
    }
}

/// What `draw` makes of the translation the row of message `id`, whose
/// text is `source`, draws in `channel`, and of its entry, if there is one.
fn row_translation<T>(id: u64, channel: u64, source: &str, draw: impl FnOnce(&Arc<str>, &Entry) -> T) -> Option<T> {
    if !registered() {
        return None;
    }
    let account = send::account()?;
    let state = state();
    let (translation, entry) = state.entries.iter().find_map(|(key, entry)| {
        let translation = entry.translation.as_ref()?;
        (key.id == id
            && key.account == account
            && key.channel == channel
            && entry.source.as_ref() == source
            && !policy::channel_protected(key.channel))
        .then_some((translation, entry))
    })?;
    Some(draw(translation, entry))
}

/// Keeps `built`, made with `translation`, for the row of message `id`.
fn keep_built(id: u64, translation: &Arc<str>, built: Built) {
    state().keep_built(id, translation, built);
}

impl State {
    fn keep_built(&mut self, id: u64, translation: &Arc<str>, built: Built) {
        if let Some(entry) = self
            .entries
            .iter_mut()
            .find(|(key, entry)| key.id == id && entry.translation.as_ref().is_some_and(|kept| Arc::ptr_eq(kept, translation)))
            .map(|(_, entry)| entry)
        {
            entry.built = Some(built);
        }
    }
}

fn rebuild(id: u64) -> bool {
    TOUCHED.load(Ordering::Acquire) && state().touched.contains(&id)
}

fn replacement(id: u64, source: &str) -> Option<Arc<str>> {
    if !registered() {
        return None;
    }
    let account = send::account()?;
    let state = state();
    state.entries.iter().find_map(|(key, entry)| {
        (key.id == id
            && key.account == account
            && entry.source.as_ref() == source
            && !policy::channel_protected(key.channel))
        .then(|| entry.translation.clone())
        .flatten()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::projection::TestMessage;

    #[test]
    fn a_translated_row_is_built_again_when_phoenix_gives_it_a_new_message() {
        let original = TestMessage::new();
        let reacted = TestMessage::new();
        let translation: Arc<str> = Arc::from("hello");
        let mut state = State::default();
        let key = Message { account: 1, channel: 2, id: 3 };
        state.entries.insert(
            key,
            Entry { source: Arc::from("hola"), request: 1, translation: Some(Arc::clone(&translation)), built: None },
        );
        state.keep_built(3, &translation, original.rebuilt());
        let entry = &state.entries[&key];
        assert!(entry.built_from(original.ptr()).is_some());
        // A reaction: the copy has the old message's reactions.
        assert!(entry.built_from(reacted.ptr()).is_none());
        state.keep_built(3, &translation, reacted.rebuilt());
        let entry = &state.entries[&key];
        assert!(entry.built_from(reacted.ptr()).is_some());
        assert!(entry.translation.as_ref().is_some_and(|kept| Arc::ptr_eq(kept, &translation)));
        assert_eq!((original.weak(), reacted.weak()), (1, 2));
        // A row built with an older translation is not kept.
        state.keep_built(3, &Arc::from("hello"), original.rebuilt());
        assert!(state.entries[&key].built_from(reacted.ptr()).is_some());
    }
}
