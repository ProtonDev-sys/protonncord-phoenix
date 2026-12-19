//! `protoncord.chat`: acting on the messages in Phoenix's chat as the user.
//!
//! Edits go to Discord's API the way the host's other requests do
//! (`session::api`), as the signed-in account. Phoenix learns of them from
//! the gateway's `MESSAGE_UPDATE`, as it does of an edit made elsewhere.
//!
//! Moving chat to a message goes two ways. A channel that is not open is
//! opened at the message through the client's channel operation, as a link
//! does (see `crate::navigation`). The channel already open is moved by the
//! chat pane itself: `<ChatPaneView as HistoryPane>` has a jump, `fn(&mut
//! ChatPaneView, channel, message, u8, u8, &mut Context<ChatPaneView>)`,
//! that jumps there and marks the message, as a click on a reply's quote
//! does. Phoenix calls it through a guard that does nothing unless the pane
//! shows `channel` (its first words are `1` and the channel's ID), with the
//! flags 1 and 0. The host makes the guard's test itself and calls the jump
//! as the guard does, on Phoenix's UI thread, with the pane and context the
//! pane's render was last given: the render, `fn(out, &mut ChatPaneView,
//! &mut Window, &mut Context<ChatPaneView>)`, is the one function loading
//! the element ID `chat-pane`, and is hooked to keep them. Before the call,
//! the reactions tweak's lookup says whether the pane is still there (see
//! `crate::reactions::alive`).
//!
//! The jump is found from the name of the closure it spawns,
//! `<..ChatPaneView as ..HistoryPane>::chat_jump_as::{{closure}}`: the one
//! function loading it is called by one function, which is called by the
//! jump itself. The guard confirms how the jump is called. Before
//! 2.0.101652 the guard (`sub rsp, 0x28; cmp dword [rcx], 1; jne; cmp
//! [rcx + 8], rdx; jne; mov [rsp + 0x20], r9; mov r9b, 1; call`) calls a
//! wrapper that passes a `0` byte and then the context on to the jump;
//! since then Phoenix has inlined that wrapper into its guards, which call
//! the jump with the `0` byte and the context themselves.

use crate::{policy, session, tweaks::Tweak};
use protoncord_hook::{Image, Pattern};
use protoncord_phoenix_api::{
    DENIED, ERROR, INVALID_ARGUMENT, INVALID_STATE, MAX_CHAT_EDIT, NOT_FOUND, OK, Status, UNSUPPORTED,
};
use serde_json::{Map, Value};
use std::{
    cell::Cell,
    collections::{BTreeSet, HashMap},
    sync::{
        Mutex, PoisonError,
        atomic::{AtomicU64, AtomicUsize, Ordering},
    },
    time::Duration,
};

pub(crate) const TWEAK: Tweak = Tweak {
    title: "Moving chat",
    sites: &["chat_pane_jump"],
    find: |image| vec![locate(image)],
    check: check_jump,
    install: |_, sites| {
        PANE_JUMP.store(sites[0], Ordering::Release);
        Ok(())
    },
};

// Reactions can use the rendered pane even on a build where jumping to a
// message is unavailable. Keep the two sites in their original cache order.
pub(crate) const PANE: Tweak = Tweak {
    title: "Chat pane",
    sites: &["chat_pane_render"],
    find: |image| vec![locate_render(image)],
    check: check_render,
    install: install_render,
};

/// The end of the name of the closure the pane's jump spawns; the name
/// starts with `<` and the pane's crate, which moved between builds.
const CLOSURE: &[u8] =
    b"::ChatPaneView as discord_desktop_chat::chat::history_pane::HistoryPane>::chat_jump_as::{{closure}}";
/// The guard before 2.0.101652, up to its call of a wrapper of the jump:
/// `sub rsp, 0x28; cmp dword [rcx], 1; jne; cmp [rcx + 8], rdx; jne; mov
/// [rsp + 0x20], r9; mov r9b, 1; call`.
const GUARDED: Pattern = Pattern::new("48 83 EC 28 83 39 01 75 ?? 48 39 51 08 75 ?? 4C 89 4C 24 20 41 B1 01 E8");
/// That wrapper, up to its call of the jump: the context it was given
/// fifth goes sixth, after a `0` byte (`sub rsp, 0x38; mov rax, [rsp +
/// 0x60]; mov [rsp + 0x28], rax; mov byte [rsp + 0x20], 0; call`).
const GUARD_WRAPPER: Pattern = Pattern::new("48 83 EC 38 48 8B 44 24 60 48 89 44 24 28 C6 44 24 20 00 E8");
/// The guard since 2.0.101652, which calls the jump itself: `sub rsp, 0x38;
/// cmp dword [rcx], 1; jne; cmp [rcx + 8], rdx; jne; mov [rsp + 0x28], r8;
/// mov byte [rsp + 0x20], 0;` the message into `r8`, `mov r9b, 1; call`.
const GUARDED_DIRECT: Pattern =
    Pattern::new("48 83 EC 38 83 39 01 75 ?? 48 39 51 08 75 ?? 4C 89 44 24 28 C6 44 24 20 00 ?? ?? ?? 41 B1 01 E8");

static PANE_JUMP: AtomicUsize = AtomicUsize::new(0);
/// The pane's render, as the hook calls it on.
static RENDER: AtomicUsize = AtomicUsize::new(0);
/// The element ID the pane's render gives its root.
const PANE_ID: &[u8] = b"chat-pane";
/// The channel the main chat pane showed when it was last rendered, or 0.
static SHOWN: AtomicU64 = AtomicU64::new(0);

/// The channel Phoenix's main chat pane shows, once it has been rendered.
/// Builds whose pane is not found never tell.
pub(crate) fn shown() -> Option<u64> {
    Some(SHOWN.load(Ordering::Acquire)).filter(|&channel| channel != 0)
}

thread_local! {
    /// The pane and its context the render was last given, on the UI thread.
    static RENDERED: Cell<Option<(usize, [usize; 5])>> = const { Cell::new(None) };
}

/// The same UI-thread context for plugin reactions and navigation. Callers
/// must still check that the pane is alive before using it.
pub(crate) fn rendered_context() -> Option<[usize; 5]> {
    RENDERED.with(Cell::get).map(|(_, context)| context)
}

/// The functions that call `function`.
fn callers(image: &Image, function: usize) -> BTreeSet<usize> {
    image
        .call_references(&[function])
        .into_iter()
        .filter_map(|(_, site)| image.function(site).map(|(start, _)| start))
        .collect()
}

fn only(found: BTreeSet<usize>, what: &str) -> Result<usize, String> {
    let mut found = found.into_iter();
    match (found.next(), found.next()) {
        (Some(one), None) => Ok(one),
        (None, _) => Err(format!("found no {what}")),
        (Some(_), Some(_)) => Err(format!("found more than one {what}")),
    }
}

/// Whether `function` starts as `pattern`, ending in a call of one of
/// `targets`.
fn starts_as(image: &Image, function: usize, pattern: Pattern, targets: &BTreeSet<usize>) -> bool {
    image.read(function, pattern.span()).is_some_and(|bytes| pattern.matches(bytes))
        && image.call_target(function + pattern.span() - 1).is_some_and(|target| targets.contains(&target))
}

/// Whether the function at `function` loads the name of the jump's closure.
fn names_closure(image: &Image, function: usize) -> bool {
    crate::code::function_loads(image, function).is_some_and(|loads| {
        loads.into_iter().any(|(_, text)| {
            image.read(text, 96 + CLOSURE.len()).is_some_and(|bytes| {
                bytes.first() == Some(&b'<') && bytes.windows(CLOSURE.len()).any(|window| window == CLOSURE)
            })
        })
    })
}

/// Whether `jump` calls a function that calls the one naming its closure.
fn spawns_closure(image: &Image, jump: usize) -> bool {
    let spawns: BTreeSet<usize> = crate::code::call_targets(image, jump).unwrap_or_default().into_iter().collect();
    spawns.into_iter().any(|spawn| {
        let loaders: BTreeSet<usize> = crate::code::call_targets(image, spawn).unwrap_or_default().into_iter().collect();
        loaders.into_iter().any(|loader| names_closure(image, loader))
    })
}

/// The pane's jump, called as its guard calls it.
fn locate(image: &Image) -> Result<usize, String> {
    let names: Vec<usize> = image
        .find_data(CLOSURE)
        .into_iter()
        .filter_map(|hit| (1..96).map(|back| hit - back).find(|&start| image.read(start, 1) == Some(b"<")))
        .collect();
    let loaders = image
        .lea_references(&names)
        .into_iter()
        .filter_map(|(_, site)| image.function(site).map(|(start, _)| start))
        .collect();
    let loader = only(loaders, "function naming the pane's jump closure")?;
    let spawn = only(callers(image, loader), "caller of the jump closure's spawn")?;
    let jump = only(callers(image, spawn), "pane jump")?;
    let jumps = BTreeSet::from([jump]);
    let wrappers: BTreeSet<usize> =
        callers(image, jump).into_iter().filter(|&wrapper| starts_as(image, wrapper, GUARD_WRAPPER, &jumps)).collect();
    let guarded = callers(image, jump).into_iter().any(|guard| starts_as(image, guard, GUARDED_DIRECT, &jumps))
        || wrappers.iter().flat_map(|&wrapper| callers(image, wrapper)).any(|guard| starts_as(image, guard, GUARDED, &wrappers));
    if !guarded {
        return Err("found no pane jump that checks the channel".into());
    }
    Ok(jump)
}

/// The pane's render: the one function loading its element ID.
fn locate_render(image: &Image) -> Result<usize, String> {
    let functions = image
        .lea_references(&image.find_data(PANE_ID))
        .into_iter()
        .filter_map(|(_, site)| image.function(site).map(|(start, _)| start))
        .collect();
    only(functions, "function naming the chat pane")
}

fn check_jump(image: &Image, sites: &[usize]) -> Result<(), String> {
    let &[jump] = sites else { return Err("expected a chat jump".into()) };
    if image.function(jump).map(|(start, _)| start) != Some(jump) || !spawns_closure(image, jump) {
        return Err("the pane's jump changed".into());
    }
    Ok(())
}

fn check_render(image: &Image, sites: &[usize]) -> Result<(), String> {
    let &[render] = sites else { return Err("expected a chat pane render".into()) };
    if crate::code::loads_text(image, render, PANE_ID).is_none() {
        return Err("the pane's render changed".into());
    }
    Ok(())
}

unsafe fn install_render(image: &Image, sites: &[usize]) -> Result<(), String> {
    // SAFETY: the caller guarantees no thread runs the render; the detour
    // has its signature.
    let original = unsafe { protoncord_hook::hook(image, sites[0], protoncord_hook::detour!(render_detour, 4))? };
    RENDER.store(original, Ordering::Release);
    Ok(())
}

type Render = unsafe extern "C" fn(usize, usize, usize, *const [usize; 5]) -> usize;

/// The pane's render: keeps the pane and its context, then renders.
unsafe extern "C" fn render_detour(out: usize, pane: usize, window: usize, context: *const [usize; 5]) -> usize {
    // SAFETY: Phoenix's own `&mut Context`, five words, if present.
    let rendered = unsafe { context.as_ref() }.map(|words| (pane, *words));
    RENDERED.with(|last| last.set(rendered));
    SHOWN.store(shown_channel(pane).unwrap_or(0), Ordering::Release);
    // SAFETY: installed only once RENDER holds the original.
    let original: Render = unsafe { std::mem::transmute(RENDER.load(Ordering::Acquire)) };
    // SAFETY: Phoenix's own call.
    unsafe { original(out, pane, window, context) }
}

/// Whether this build can move chat: the pane's jump and render, the
/// reactions tweak's lookup and the channel operation.
pub(crate) fn can_jump() -> Result<(), String> {
    crate::tweaks::status(TWEAK.title)?;
    crate::reactions::available()?;
    crate::tweaks::status(crate::navigation::TWEAK.title)
}

/// Moves Phoenix's main view to `message` in `channel`, or to its newest
/// messages for 0. Returns once Phoenix has been asked; the log says what
/// became of it.
pub(crate) fn jump(channel: u64, message: u64) -> Status {
    if channel == 0 {
        return INVALID_ARGUMENT;
    }
    if can_jump().is_err() {
        return UNSUPPORTED;
    }
    match crate::ui_thread::post(Box::new(move || move_to(channel, message))) {
        Ok(()) => OK,
        Err(why) => {
            crate::log("chat", "WARN", &format!("chat was not moved: {why}"));
            INVALID_STATE
        }
    }
}

/// The jump: the pane, the channel, the message (0 for the newest), two
/// flags its guard passes as 1 and 0, and the context.
type PaneJump = unsafe extern "C" fn(usize, u64, u64, usize, usize, *mut [usize; 5]);

/// The channel the pane shows: its first words are 1 and the channel.
fn shown_channel(pane: usize) -> Option<u64> {
    let words = protoncord_hook::memory::read(pane, 16)?;
    let tag = u32::from_le_bytes(words[..4].try_into().ok()?);
    (tag == 1).then(|| u64::from_le_bytes(words[8..].try_into().unwrap_or_default()))
}

/// On Phoenix's UI thread: moves the pane if it shows the channel, or
/// opens the channel at the message.
fn move_to(channel: u64, message: u64) {
    let at = if message == 0 { "its newest messages" } else { "a message" };
    if let Some((pane, mut context)) = RENDERED.with(Cell::get)
        && crate::reactions::alive(&context)
        && shown_channel(pane) == Some(channel)
    {
        let jump = PANE_JUMP.load(Ordering::Acquire);
        // SAFETY: the jump found and checked at install, called as its
        // guard calls it, given the pane and context its render was last
        // given, the pane still there and showing the channel (the guard's
        // own test), on Phoenix's UI thread.
        unsafe {
            let jump: PaneJump = std::mem::transmute(jump);
            jump(pane, channel, message, 1, 0, &raw mut context);
        }
        crate::log("chat", "INFO", &format!("moved the open channel to {at}"));
        return;
    }
    match crate::navigation::open(channel, message) {
        Ok(()) => crate::log("chat", "INFO", &format!("opened a channel at {at}")),
        Err(why) => crate::log("chat", "WARN", &format!("chat was not moved: {why}")),
    }
}

/// The longest text Discord takes in a message (with Nitro).
const MAX_CONTENT: usize = 4000;

/// The PATCH body for `edit`, a JSON object holding `content`, `flags` or
/// both and nothing else.
fn body(edit: &str) -> Result<(Map<String, Value>, bool), Status> {
    if edit.len() > MAX_CHAT_EDIT {
        return Err(INVALID_ARGUMENT);
    }
    let Ok(Value::Object(object)) = serde_json::from_str::<Value>(edit) else { return Err(INVALID_ARGUMENT) };
    if object.is_empty() || object.keys().any(|key| key != "content" && key != "flags") {
        return Err(INVALID_ARGUMENT);
    }
    let content = match object.get("content") {
        None => false,
        Some(Value::String(text)) if text.chars().count() <= MAX_CONTENT => true,
        Some(_) => return Err(INVALID_ARGUMENT),
    };
    if object.get("flags").is_some_and(|flags| flags.as_u64().is_none()) {
        return Err(INVALID_ARGUMENT);
    }
    Ok((object, content))
}

/// What Discord's answer means for the plugin.
fn status_of(http: u32) -> Status {
    match http {
        200..=299 => OK,
        400 => INVALID_ARGUMENT,
        401 | 403 => DENIED,
        404 => NOT_FOUND,
        _ => ERROR,
    }
}

/// Edits `message` in `channel` as the account.
pub(crate) fn edit_message(channel: u64, message: u64, edit: &str) -> Status {
    if channel == 0 || message == 0 {
        return INVALID_ARGUMENT;
    }
    let (object, content) = match body(edit) {
        Ok(parsed) => parsed,
        Err(status) => return status,
    };
    if session::account_for(channel).is_none() {
        return session::absent();
    }
    // New text in a protected conversation would leave unencrypted; rows
    // open with any signed-in account's keys, so one protected for any.
    if content && policy::channel_protected(channel) {
        crate::log("chat", "WARN", "refused a plugin's edit in a protected conversation");
        return DENIED;
    }
    let body = Value::Object(object).to_string();
    match session::api("PATCH", &format!("/channels/{channel}/messages/{message}"), Some(&body)) {
        Ok((http, _)) => {
            let status = status_of(http);
            if status == OK {
                crate::log("chat", "INFO", "a plugin edited a message");
            } else {
                crate::log("chat", "WARN", &format!("Discord refused a plugin's edit with HTTP {http}"));
            }
            status
        }
        Err(why) => {
            crate::log("chat", "WARN", &format!("a plugin's edit did not reach Discord: {why}"));
            ERROR
        }
    }
}

/// What a message in a protected conversation keeps: where and when it
/// is, never what it says.
const PROTECTED_KEEPS: [&str; 8] =
    ["id", "channel_id", "author", "timestamp", "edited_timestamp", "type", "flags", "message_reference"];
/// The most bytes of a query.
const MAX_QUERY: usize = 1024;

/// A message ID given as a string or a number.
fn snowflake(value: &Value) -> Option<u64> {
    match value {
        Value::String(text) => text.parse().ok(),
        Value::Number(number) => number.as_u64(),
        _ => None,
    }
    .filter(|&id| id != 0)
}

/// The query of a `history` call: `/channels/{channel}/messages?...`.
fn history_path(channel: u64, query: &str) -> Result<String, Status> {
    let Ok(Value::Object(query)) = serde_json::from_str::<Value>(query) else { return Err(INVALID_ARGUMENT) };
    if query.keys().any(|key| !["before", "after", "around", "limit"].contains(&key.as_str())) {
        return Err(INVALID_ARGUMENT);
    }
    let limit = match query.get("limit") {
        None => u64::from(protoncord_phoenix_api::MAX_CHAT_HISTORY),
        Some(limit) => limit
            .as_u64()
            .filter(|limit| (1..=u64::from(protoncord_phoenix_api::MAX_CHAT_HISTORY)).contains(limit))
            .ok_or(INVALID_ARGUMENT)?,
    };
    let mut path = format!("/channels/{channel}/messages?limit={limit}");
    let mut anchors = 0;
    for key in ["before", "after", "around"] {
        if let Some(value) = query.get(key) {
            let id = snowflake(value).ok_or(INVALID_ARGUMENT)?;
            path.push_str(&format!("&{key}={id}"));
            anchors += 1;
        }
    }
    if anchors > 1 {
        return Err(INVALID_ARGUMENT);
    }
    Ok(path)
}

/// The query string of a `search` call, after the channel or server.
fn search_query(query: &str) -> Result<String, Status> {
    let Ok(Value::Object(query)) = serde_json::from_str::<Value>(query) else { return Err(INVALID_ARGUMENT) };
    let mut out = Vec::new();
    for (key, value) in &query {
        match key.as_str() {
            "author_id" | "mentions" => out.push(format!("{key}={}", snowflake(value).ok_or(INVALID_ARGUMENT)?)),
            "sort_order" => match value.as_str() {
                Some(order @ ("asc" | "desc")) => out.push(format!("sort_by=timestamp&sort_order={order}")),
                _ => return Err(INVALID_ARGUMENT),
            },
            "offset" => out.push(format!("offset={}", value.as_u64().filter(|&offset| offset <= 9975).ok_or(INVALID_ARGUMENT)?)),
            _ => return Err(INVALID_ARGUMENT),
        }
    }
    Ok(out.join("&"))
}

/// A message with only what [`PROTECTED_KEEPS`] names.
fn trimmed(message: &Value) -> Value {
    let Value::Object(fields) = message else { return Value::Null };
    Value::Object(fields.iter().filter(|(key, _)| PROTECTED_KEEPS.contains(&key.as_str())).map(|(key, value)| (key.clone(), value.clone())).collect())
}

/// Discord's answer for a read, or the status a plugin is given.
fn read(path: &str) -> Result<Value, Status> {
    for attempt in 0..3 {
        match session::api("GET", path, None) {
            // The search index is still being built: Discord asks to retry.
            Ok((202, body)) if attempt < 2 => {
                let wait = serde_json::from_slice::<Value>(&body).ok().and_then(|body| body["retry_after"].as_f64());
                std::thread::sleep(Duration::from_secs_f64(wait.unwrap_or(2.0).clamp(0.5, 5.0)));
            }
            Ok((202, _)) => return Err(NOT_FOUND),
            Ok((http, body)) if (200..300).contains(&http) => {
                return serde_json::from_slice(&body).map_err(|_| ERROR);
            }
            Ok((http, _)) => {
                crate::log("chat", "WARN", &format!("Discord refused a plugin's read with HTTP {http}"));
                return Err(status_of(http));
            }
            Err(why) => {
                crate::log("chat", "WARN", &format!("a plugin's read did not reach Discord: {why}"));
                return Err(if session::account().is_none() { session::absent() } else { ERROR });
            }
        }
    }
    Err(NOT_FOUND)
}

/// Whether a channel's messages must be trimmed.
fn protected(channel: u64) -> bool {
    session::account().is_none() || policy::channel_protected(channel)
}

/// Up to 50 of a channel's messages, as Discord's JSON array.
pub(crate) fn history(channel: u64, query: &str) -> Result<String, Status> {
    if channel == 0 || query.len() > MAX_QUERY {
        return Err(INVALID_ARGUMENT);
    }
    let path = history_path(channel, query)?;
    let Value::Array(messages) = read(&path)? else { return Err(ERROR) };
    let messages = if protected(channel) { messages.iter().map(trimmed).collect() } else { messages };
    Ok(Value::Array(messages).to_string())
}

/// Each channel's server, `None` for a DM, as Discord gave it.
static SERVERS: Mutex<Option<HashMap<u64, Option<u64>>>> = Mutex::new(None);

/// The server `channel` is in, or `None` for a DM or group DM.
fn server_of(channel: u64) -> Result<Option<u64>, Status> {
    if let Some(&server) = SERVERS.lock().unwrap_or_else(PoisonError::into_inner).get_or_insert_default().get(&channel) {
        return Ok(server);
    }
    let found = read(&format!("/channels/{channel}"))?;
    let server = found.get("guild_id").and_then(snowflake);
    SERVERS.lock().unwrap_or_else(PoisonError::into_inner).get_or_insert_default().insert(channel, server);
    Ok(server)
}

/// The messages of Discord's search answer: each result is a list holding
/// the message found and, in older answers, those around it.
fn search_results(answer: &Value, trim: bool) -> Value {
    let messages: Vec<Value> = answer["messages"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|result| match result {
            Value::Array(group) => group.iter().find(|message| message["hit"] == true).or(group.first()).cloned(),
            message @ Value::Object(_) => Some(message.clone()),
            _ => None,
        })
        .map(|message| if trim { trimmed(&message) } else { message })
        .collect();
    serde_json::json!({ "total_results": answer["total_results"], "messages": messages })
}

/// Discord's search in one channel.
pub(crate) fn search(channel: u64, query: &str) -> Result<String, Status> {
    if channel == 0 || query.len() > MAX_QUERY {
        return Err(INVALID_ARGUMENT);
    }
    let query = search_query(query)?;
    let path = match server_of(channel)? {
        Some(server) => format!("/guilds/{server}/messages/search?channel_id={channel}&{query}"),
        None => format!("/channels/{channel}/messages/search?{query}"),
    };
    let answer = read(path.trim_end_matches('&'))?;
    Ok(search_results(&answer, protected(channel)).to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reactions_see_only_the_last_pane_rendered_on_this_thread() {
        let first = [1, 2, 3, 4, 5];
        let second = [1, 6, 7, 8, 9];
        RENDERED.with(|last| {
            let previous = last.replace(Some((10, first)));
            assert_eq!(rendered_context(), Some(first));
            assert_eq!(std::thread::spawn(rendered_context).join().unwrap(), None);
            last.set(Some((11, second)));
            assert_eq!(rendered_context(), Some(second));
            last.set(None);
            assert_eq!(rendered_context(), None);
            last.set(previous);
        });
    }

    #[test]
    fn history_queries_become_paths() {
        assert_eq!(history_path(5, "{}"), Ok("/channels/5/messages?limit=50".into()));
        assert_eq!(history_path(5, r#"{"after":"7","limit":10}"#), Ok("/channels/5/messages?limit=10&after=7".into()));
        assert_eq!(history_path(5, r#"{"around":9}"#), Ok("/channels/5/messages?limit=50&around=9".into()));
        for refused in [r#"{"before":"1","after":"2"}"#, r#"{"limit":0}"#, r#"{"limit":51}"#, r#"{"after":"x"}"#, r#"{"q":1}"#, "[]"] {
            assert_eq!(history_path(5, refused), Err(INVALID_ARGUMENT), "{refused}");
        }
    }

    #[test]
    fn search_queries_take_only_what_is_known() {
        assert_eq!(search_query("{}"), Ok(String::new()));
        assert_eq!(
            search_query(r#"{"author_id":"3","sort_order":"asc"}"#),
            Ok("author_id=3&sort_by=timestamp&sort_order=asc".into())
        );
        for refused in [r#"{"content":"x"}"#, r#"{"sort_order":"up"}"#, r#"{"author_id":"me"}"#, r#"{"offset":-1}"#] {
            assert_eq!(search_query(refused), Err(INVALID_ARGUMENT), "{refused}");
        }
    }

    #[test]
    fn search_answers_list_the_messages_found() {
        let answer = serde_json::json!({
            "total_results": 2,
            "messages": [
                [{"id": "1", "content": "before"}, {"id": "2", "content": "hit", "hit": true}],
                [{"id": "3", "content": "only"}],
            ],
        });
        let found = search_results(&answer, false);
        assert_eq!(found["total_results"], 2);
        assert_eq!(found["messages"][0]["id"], "2");
        assert_eq!(found["messages"][1]["id"], "3");
        let trimmed = search_results(&answer, true);
        assert!(trimmed["messages"][0].get("content").is_none());
        assert_eq!(trimmed["messages"][0]["id"], "2");
    }

    #[test]
    fn only_text_and_flags_may_change() {
        assert!(matches!(body(r#"{"content":"hi"}"#), Ok((_, true))));
        assert!(matches!(body(r#"{"flags":0}"#), Ok((_, false))));
        assert!(matches!(body(r#"{"content":"hi","flags":4}"#), Ok((_, true))));
        for refused in [r#"{}"#, r#"[]"#, "", r#"{"embeds":[]}"#, r#"{"content":1}"#, r#"{"flags":-1}"#, r#"{"flags":"4"}"#] {
            assert_eq!(body(refused).err(), Some(INVALID_ARGUMENT), "{refused}");
        }
        let long = format!(r#"{{"content":"{}"}}"#, "x".repeat(MAX_CONTENT + 1));
        assert_eq!(body(&long).err(), Some(INVALID_ARGUMENT));
    }

    /// Finds the pane's jump and render in the installed Phoenix and in
    /// every kept build.
    #[test]
    #[ignore = "reads whole Phoenix builds; run with --ignored"]
    fn finds_the_pane_jump_and_render_in_every_build() {
        let mut paths: Vec<std::path::PathBuf> = protoncord_hook::builds::all()
            .into_iter()
            .filter(|(target, _)| target == "win-x64")
            .map(|(_, path)| path)
            .collect();
        paths.extend(protoncord_hook::location::installed());
        for path in paths.into_iter().filter(|path| path.exists()) {
            let image = Image::open(&path, None).unwrap();
            let jump = locate(&image).unwrap_or_else(|why| panic!("{}: {why}", path.display()));
            let render = locate_render(&image).unwrap_or_else(|why| panic!("{}: {why}", path.display()));
            (TWEAK.check)(&image, &[jump]).unwrap();
            (PANE.check)(&image, &[render]).unwrap();
            eprintln!("{}: pane jump {:#x}, render {:#x}", path.display(), jump - image.base(), render - image.base());
        }
    }

    #[test]
    fn the_guard_patterns_match_the_guards() {
        let old = [0x48, 0x83, 0xec, 0x28, 0x83, 0x39, 1, 0x75, 0x14, 0x48, 0x39, 0x51, 8, 0x75, 0x0e, 0x4c, 0x89, 0x4c, 0x24, 0x20, 0x41, 0xb1, 1, 0xe8];
        assert!(GUARDED.matches(&old) && GUARDED.span() == old.len());
        let wrapper = [0x48, 0x83, 0xec, 0x38, 0x48, 0x8b, 0x44, 0x24, 0x60, 0x48, 0x89, 0x44, 0x24, 0x28, 0xc6, 0x44, 0x24, 0x20, 0, 0xe8];
        assert!(GUARD_WRAPPER.matches(&wrapper) && GUARD_WRAPPER.span() == wrapper.len());
        // `xor r8d, r8d` for the newest messages, `mov r8, rdx` for a message.
        for message in [[0x45, 0x31, 0xc0], [0x49, 0x89, 0xd0]] {
            let mut direct = vec![0x48, 0x83, 0xec, 0x38, 0x83, 0x39, 1, 0x75, 0x1c, 0x48, 0x39, 0x51, 8, 0x75, 0x16, 0x4c, 0x89, 0x44, 0x24, 0x28];
            direct.extend([0xc6, 0x44, 0x24, 0x20, 0]);
            direct.extend(message);
            direct.extend([0x41, 0xb1, 1, 0xe8]);
            assert!(GUARDED_DIRECT.matches(&direct) && GUARDED_DIRECT.span() == direct.len());
        }
        assert!(!GUARDED_DIRECT.matches(&old) && !GUARDED.matches(&wrapper));
    }

    #[test]
    fn discord_answers_become_statuses() {
        assert_eq!(status_of(200), OK);
        assert_eq!(status_of(403), DENIED);
        assert_eq!(status_of(404), NOT_FOUND);
        assert_eq!(status_of(500), ERROR);
    }
}
