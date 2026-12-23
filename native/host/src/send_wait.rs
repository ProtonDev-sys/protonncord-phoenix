//! Keeps a message waiting off Discord's thread while plugins work on it.
//!
//! Everything of Discord's core runs on one thread, `libdiscord`: gateway
//! events, state, and every request, each a future that thread polls. The
//! send gates run inside the poll of a request's future, so what a plugin
//! does to a message there once kept that thread, and all of Discord with
//! it, waiting: 200 ms while Secure Messaging sealed a message and saved
//! its counter to disk, up to a second while Translate asked a translator.
//!
//! Here that work is done before the request's first poll, on a thread of
//! the host's, and the future is not polled until it is done: the gate
//! answers "pending" for it, as the executor does while Discord has not
//! answered, and wakes its task, so that it is polled again a moment
//! later. In between the thread runs everything else. When the poll does
//! run the gates find the work done: the envelope is ready
//! ([`sealed`]), and a send hook that asked to be asked ahead answers from
//! what it remembers.
//!
//! What a request needs must be told before its first poll, when its
//! future holds only what it was made with: the route is written in that
//! poll. The body gate notes the text of each message as it is made, and
//! the conversation open then ([`typed`]); the request whose future holds
//! that text is the message's. Its conversation is the one whose ID the
//! future holds, of the open one and those that are protected, or the open
//! one if it holds several and that is protected: a message is sealed ahead
//! for a protected conversation, and given to hooks ahead only for the open
//! one, and only when the future names no protected one. Where any of this cannot be told nothing waits, and the gates do
//! the work in the poll, as they always did.
//!
//! A message with encrypted files waits here too, for their upload: its
//! envelope is made by then, and only the bytes are still on their way.
//!
//! An edit in a protected conversation waits as a message does. No gate
//! sees it made, but Phoenix's length check is given its text just before
//! ([`checked`]), and the message is one whose editor was opened
//! ([`editor_opened`]), whose ID the future holds.

use crate::{log, policy, send, sites::Site, tweaks::Tweak};
use iced_x86::{FlowControl, Instruction, Mnemonic, OpKind, Register};
use protoncord_hook::{Image, memory};
use std::{
    collections::{BTreeSet, VecDeque},
    ffi::c_void,
    sync::{
        Arc, Mutex, MutexGuard, OnceLock, PoisonError,
        atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};
use windows_sys::Win32::System::Memory::{
    MEM_COMMIT, MEM_IMAGE, MEMORY_BASIC_INFORMATION, PAGE_EXECUTE, PAGE_EXECUTE_READ, PAGE_EXECUTE_READWRITE,
    PAGE_EXECUTE_WRITECOPY, PAGE_GUARD, PAGE_NOACCESS, VirtualQuery,
};

pub(crate) const TWEAK: Tweak = Tweak {
    title: "Waiting sends",
    sites: &["send_executor_poll", "send_executor_awaiter"],
    find,
    check,
    install,
};

/// How long the thread rests each time a waiting future is polled, before
/// its task is woken again: the task is polled in a loop meanwhile.
const PAUSE: Duration = Duration::from_millis(1);
/// The longest a message waits for plugins. One that takes longer is waited
/// for in the poll, where the sandbox ends one that does not answer.
const LONGEST: Duration = Duration::from_secs(8);
/// The longest a message waits to be sealed: a text too long for its
/// envelope is uploaded as a file on the way.
const LONGEST_SEALING: Duration = Duration::from_secs(60);
/// The longest a message waits for its encrypted files to be uploaded, which
/// takes as long as the line does.
const LONGEST_UPLOAD: Duration = Duration::from_secs(60 * 60);
/// How often a future that waits for an upload is looked at again: Phoenix
/// may have dropped it, and made another request's where it was.
const LOOKED_AT: Duration = Duration::from_millis(500);
/// How long a text the body gate noted is some request's to find.
const TYPED_FOR: Duration = Duration::from_secs(30);
/// How long a message sealed ahead is the send's to take: longer than it may
/// wait for the upload of its text.
const SEALED_FOR: Duration = Duration::from_secs(120);
/// How many pending answers of the executor must have agreed with what
/// its caller's code says pending is, before the gate gives that answer
/// itself.
const AGREED: u32 = 2;
/// The longest text given to send hooks ahead, and the longest uploaded in
/// a moment where it goes as a file: 4,000 characters of three bytes each,
/// and some of four.
const SHORT_TEXT: usize = 16_000;
/// The most messages kept whose editors were opened.
const MOST_EDITED: usize = 16;
/// The most texts kept that were made or checked and no request held yet.
const MOST_TYPED: usize = 8;
/// How many blocks of memory are read at most to find a text in a future,
/// how much of each the future points at, and how many pointers deep.
const MAX_BLOCKS: usize = 4096;
const BLOCK: usize = 0x200;
const DEPTH: usize = 2;

/// What of the executor's future and output the gate needs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Layout {
    /// Where the future keeps its state: 0 until it is first polled, 1 once
    /// it has answered, 2 after a panic, more while it waits.
    state: usize,
    /// What the executor writes at the start of its output for a request
    /// not yet answered: how many bytes, and their value.
    pending: (usize, u64),
}

/// The layout in use, once the tweak is installed.
static LAYOUT: OnceLock<Layout> = OnceLock::new();
/// The layout as [`check`] read it. The executor is hooked by the time
/// [`install`] runs, and its first bytes are then a jump.
static READ: OnceLock<Layout> = OnceLock::new();
/// Phoenix's image: a waker's functions are in it.
static BASE: AtomicUsize = AtomicUsize::new(0);
/// How many pending answers agreed with [`Layout::pending`].
static AGREEING: AtomicU32 = AtomicU32::new(0);
/// Set when an answer did not: the layout is not what was read.
static WRONG: AtomicBool = AtomicBool::new(false);

/// A future whose first poll is put off.
struct Waiting {
    future: usize,
    since: Instant,
    longest: Duration,
    /// For one that may wait long, the text it holds and when it was last
    /// seen to.
    text: Option<(String, Instant)>,
    done: Arc<AtomicBool>,
}

/// What a message waits for before its request starts.
struct Work {
    run: Box<dyn FnOnce() + Send>,
    longest: Duration,
    /// The text of a message that may wait long.
    text: Option<String>,
}

static WAITING: Mutex<Vec<Waiting>> = Mutex::new(Vec::new());
/// A message just made: its text, and the conversation open then (0 for
/// none). Or a text just checked, which may be an edit's.
struct Typed {
    text: String,
    open: u64,
    edit: bool,
    at: Instant,
}

/// A message of `account`'s own whose editor was opened.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Edited {
    pub(crate) account: u64,
    pub(crate) channel: u64,
    pub(crate) message: u64,
}

static EDITED: Mutex<VecDeque<Edited>> = Mutex::new(VecDeque::new());

static TYPED: Mutex<VecDeque<Typed>> = Mutex::new(VecDeque::new());

/// A message or an edit sealed ahead of its send.
struct Sealed {
    account: u64,
    channel: u64,
    /// The message edited, and whether its files become those it was sealed
    /// with.
    edit: Option<(u64, bool)>,
    text: String,
    sending: send::Sending,
    at: Instant,
}

impl Sealed {
    /// Whether it is still the send's to take: it is while its files are
    /// being uploaded.
    fn fresh(&self) -> bool {
        match self.sending.transfer.as_ref().map(|transfer| transfer.ended()) {
            Some(None) => true,
            Some(Some((_, ended))) => ended.max(self.at).elapsed() < SEALED_FOR,
            None => self.at.elapsed() < SEALED_FOR,
        }
    }
}

static SEALED: Mutex<Vec<Sealed>> = Mutex::new(Vec::new());

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn find(image: &Image) -> Vec<Site> {
    let loaders = |anchor: &[u8]| -> BTreeSet<usize> {
        image
            .lea_references(&image.find_data(anchor))
            .into_iter()
            .filter_map(|(_, site)| image.function(site).map(|(start, _)| start))
            .collect()
    };
    let caller = |target: usize, what: &str| -> Site {
        let callers: BTreeSet<usize> =
            image.call_references(&[target]).into_iter().filter_map(|(_, site)| image.function(site).map(|(start, _)| start)).collect();
        match callers.into_iter().collect::<Vec<_>>()[..] {
            [one] => Ok(one),
            ref found => Err(format!("found {} {what}, not 1", found.len())),
        }
    };
    let second = loaders(send::REST_SECOND_ANCHOR);
    let builders: Vec<usize> = loaders(send::REST_ANCHOR).into_iter().filter(|function| second.contains(function)).collect();
    let executor = match builders[..] {
        [builder] => caller(builder, "callers of the REST request builder"),
        ref found => Err(format!("found {} REST request builders, not 1", found.len())),
    };
    let awaiter = executor.clone().and_then(|executor| caller(executor, "callers of the REST executor"));
    vec![executor, awaiter]
}

fn check(image: &Image, sites: &[usize]) -> Result<(), String> {
    let layout = layout(image, sites[0], sites[1])?;
    let _ = READ.set(layout);
    Ok(())
}

unsafe fn install(image: &Image, _: &[usize]) -> Result<(), String> {
    let layout = *READ.get().ok_or("the REST executor was not read")?;
    BASE.store(image.base(), Ordering::Release);
    let _ = LAYOUT.set(layout);
    Ok(())
}

/// Reads the layout from the executor's code and its caller's.
fn layout(image: &Image, executor: usize, awaiter: usize) -> Result<Layout, String> {
    let body = crate::code::function(image, executor).ok_or("the REST executor is unreadable")?;
    // `movzx eax, byte ptr [future + state]`, and a few instructions on the
    // jump through the table of its states.
    let state = body
        .iter()
        .take(64)
        .enumerate()
        .find_map(|(index, instruction)| {
            let reads = instruction.mnemonic() == Mnemonic::Movzx
                && instruction.op1_kind() == OpKind::Memory
                && instruction.memory_size().size() == 1
                && instruction.memory_index() == Register::None
                && !matches!(instruction.memory_base(), Register::RSP | Register::RBP | Register::RIP | Register::None)
                && (0x40..0x1_0000).contains(&instruction.memory_displacement64());
            // Between them the executor saves a few registers.
            let jumps = body[index + 1..].iter().take(16).any(|next| next.flow_control() == FlowControl::IndirectBranch);
            (reads && jumps).then(|| instruction.memory_displacement64() as usize)
        })
        .ok_or("the REST executor's state is not found")?;
    let caller = crate::code::function(image, awaiter).ok_or("the REST executor's caller is unreadable")?;
    let call = call_to(&caller, executor).ok_or("the REST executor's caller does not call it")?;
    if let Some(pending) = pending_after(&caller, call) {
        return Ok(Layout { state, pending });
    }
    // Since 2.0.101652 the caller is a span's wrapper around the executor
    // (`Instrumented`): it hands the executor the output it was given and
    // tests nothing, and its one caller tests the output after it.
    if crate::code::argument_in(&caller, call, Register::RCX) != Some(Register::RCX) {
        return Err("how the REST executor's caller tells a pending request is not found".into());
    }
    let outer: BTreeSet<usize> =
        image.call_references(&[awaiter]).into_iter().filter_map(|(_, site)| image.function(site).map(|(start, _)| start)).collect();
    let [outer] = outer.into_iter().collect::<Vec<_>>()[..] else {
        return Err("the REST executor's wrapper is not called from one place".into());
    };
    let body = crate::code::function(image, outer).ok_or("the REST executor's wrapper's caller is unreadable")?;
    let call = call_to(&body, awaiter).ok_or("the REST executor's wrapper's caller does not call it")?;
    match pending_after(&body, call) {
        Some(pending) => Ok(Layout { state, pending }),
        None => Err("how the REST executor's caller tells a pending request is not found".into()),
    }
}

/// Where in `body` the direct call to `target` is.
fn call_to(body: &[Instruction], target: usize) -> Option<usize> {
    body.iter().position(|instruction| {
        instruction.mnemonic() == Mnemonic::Call
            && instruction.op0_kind() == OpKind::NearBranch64
            && instruction.near_branch64() as usize == target
    })
}

/// What the call at `body[call]` writes at the start of its output for a
/// request not yet answered, as the code after it tells: how many bytes,
/// and their value, if the code after it tests the output.
fn pending_after(caller: &[Instruction], call: usize) -> Option<(usize, u64)> {
    // After the call, `cmp dword ptr [output], pending` and a branch on it,
    // the output being what the call was given in RCX.
    let mut after = caller[call + 1..].iter().filter(|instruction| instruction.mnemonic() != Mnemonic::Nop);
    let (compare, branch) = (after.next()?, after.next()?);
    let width = compare.memory_size().size();
    let compares = compare.mnemonic() == Mnemonic::Cmp
        && compare.op0_kind() == OpKind::Memory
        && compare.memory_index() == Register::None
        && compare.memory_displacement64() == 0
        && matches!(width, 4 | 8)
        && matches!(
            compare.op1_kind(),
            OpKind::Immediate8to32 | OpKind::Immediate32 | OpKind::Immediate8to64 | OpKind::Immediate32to64
        )
        && branch.flow_control() == FlowControl::ConditionalBranch;
    let given = caller[..call].iter().rev().take(8).any(|instruction| {
        instruction.mnemonic() == Mnemonic::Mov
            && instruction.op0_kind() == OpKind::Register
            && instruction.op0_register() == Register::RCX
            && instruction.op1_kind() == OpKind::Register
            && instruction.op1_register() == compare.memory_base()
    });
    if !compares || !given {
        return None;
    }
    let value = if width == 4 { compare.immediate(1) & 0xffff_ffff } else { compare.immediate(1) };
    Some((width, value))
}

/// Whether a message could be made to wait at all: the layout is known and
/// something works on messages.
fn wanted() -> bool {
    let wanted = LAYOUT.get().is_some() && !WRONG.load(Ordering::Acquire) && (send::has_preparer() || send::any_ahead());
    trace(|| {
        format!(
            "{} for a message; {} pending answers agreed so far",
            if wanted { "ready" } else { "not ready" },
            AGREEING.load(Ordering::Acquire)
        )
    });
    wanted
}

/// The body gate's note of a message being made, at `message`: its text.
pub(crate) fn typed(message: usize) {
    if !wanted() {
        return;
    }
    let Some(text) = send::text_at(message + send::content()) else {
        return trace(|| "a message's text cannot be read as it is made".to_owned());
    };
    trace(|| format!("a message of {} bytes of text is made", text.len()));
    if text.is_empty() {
        return;
    }
    note_typed(text, false);
}

fn note_typed(text: String, edit: bool) {
    let open = crate::navigation::current().unwrap_or(0);
    let mut typed = lock(&TYPED);
    // One checked text is enough: an edit's request follows it.
    typed.retain(|typed| typed.at.elapsed() < TYPED_FOR && !(edit && typed.edit));
    if typed.len() == MOST_TYPED {
        typed.pop_front();
    }
    typed.push_back(Typed { text, open, edit, at: Instant::now() });
}

/// The editor of the account's own encrypted message was opened: a text
/// checked from now on may be an edit of it.
pub(crate) fn editor_opened(edited: Edited) {
    let mut opened = lock(&EDITED);
    opened.retain(|other| other.message != edited.message);
    if opened.len() == MOST_EDITED {
        opened.pop_front();
    }
    opened.push_back(edited);
}

/// Phoenix checks the length of a text before it sends it, a message's or
/// an edit's.
pub(crate) fn checked(text: usize, len: usize) {
    if len == 0
        || len > send::LONGEST_TEXT
        || LAYOUT.get().is_none()
        || WRONG.load(Ordering::Acquire)
        || lock(&EDITED).is_empty()
    {
        return;
    }
    if let Some(text) = memory::read(text, len).and_then(|bytes| String::from_utf8(bytes).ok()) {
        note_typed(text, true);
    }
}

/// Called with the executor's arguments before each poll. True when the
/// poll is put off: `out` then says the request is pending, and its task
/// has been woken to be polled again.
pub(crate) fn before_poll(out: usize, future: usize, context: usize) -> bool {
    let Some(&layout) = LAYOUT.get() else { return false };
    if WRONG.load(Ordering::Acquire) {
        return false;
    }
    let mut waiting = lock(&WAITING);
    if let Some(index) = waiting.iter().position(|waiting| waiting.future == future) {
        let this = &mut waiting[index];
        if let Some((text, seen)) = &mut this.text
            && seen.elapsed() >= LOOKED_AT
        {
            if holds(future, layout.state, &[text.as_bytes()]).is_none() {
                // Another request's by now.
                waiting.swap_remove(index);
                return false;
            }
            *seen = Instant::now();
        }
        let (done, waited) = (this.done.load(Ordering::Acquire), this.since.elapsed());
        let longest = this.longest;
        if !done && waited < longest {
            drop(waiting);
            if put_off(out, context, layout) {
                return true;
            }
            lock(&WAITING).retain(|waiting| waiting.future != future);
            return false;
        }
        waiting.swap_remove(index);
        drop(waiting);
        note_waited(waited, done, longest);
        return false;
    }
    waiting.retain(|waiting| waiting.since.elapsed() < waiting.longest * 4);
    drop(waiting);
    // Nearly every request ends here: no message was just made.
    let none = {
        let mut typed = lock(&TYPED);
        typed.retain(|typed| typed.at.elapsed() < TYPED_FOR);
        typed.is_empty()
    };
    if none || AGREEING.load(Ordering::Acquire) < AGREED {
        return false;
    }
    // Only a future never polled can still be kept from starting.
    if memory::read(future + layout.state, 1).is_none_or(|state| state[0] != 0) {
        return false;
    }
    let Some(Work { run, longest, text }) = work(future, layout) else { return false };
    if waker(context).is_none() {
        note_once(&NO_WAKER, "the task of a request cannot be woken; plugins work on messages on Discord's thread");
        return false;
    }
    let done = Arc::new(AtomicBool::new(false));
    let finished = Arc::clone(&done);
    let spawned = std::thread::Builder::new().name("protoncord-send".into()).spawn(move || {
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(run));
        finished.store(true, Ordering::Release);
    });
    if spawned.is_err() {
        return false;
    }
    trace(|| "the request waits for its plugins".to_owned());
    let since = Instant::now();
    lock(&WAITING).push(Waiting { future, since, longest, text: text.map(|text| (text, since)), done });
    if put_off(out, context, layout) {
        return true;
    }
    lock(&WAITING).retain(|waiting| waiting.future != future);
    false
}

static NO_WAKER: AtomicBool = AtomicBool::new(false);
static UNNAMED: AtomicBool = AtomicBool::new(false);
static NOTED: AtomicU32 = AtomicU32::new(0);

/// With `PROTONCORD_PROBE_TRACE`, logs what became of a message's wait.
/// Never a text or a conversation.
fn trace(what: impl FnOnce() -> String) {
    static TRACING: OnceLock<bool> = OnceLock::new();
    if *TRACING.get_or_init(|| std::env::var_os("PROTONCORD_PROBE_TRACE").is_some()) {
        log("trace", "INFO", &format!("wait: {}", what()));
    }
}

fn note_once(said: &AtomicBool, what: &str) {
    if !said.swap(true, Ordering::AcqRel) {
        log("send", "WARN", what);
    }
}

/// Says, a few times, how long a message waited.
fn note_waited(waited: Duration, done: bool, longest: Duration) {
    let uploads = longest == LONGEST_UPLOAD;
    if !done {
        let what = if uploads { "the upload of its files" } else { "plugins" };
        return log("send", "WARN", &format!("{what} kept a message for over {} s; it goes on without waiting", longest.as_secs()));
    }
    if uploads {
        return log("send", "INFO", &format!("a message waited {} ms for its files, off Discord's thread", waited.as_millis()));
    }
    if NOTED.fetch_add(1, Ordering::Relaxed) < 4 {
        log("send", "INFO", &format!("a message waited {} ms for its plugins, off Discord's thread", waited.as_millis()));
    }
}

/// Called with the executor's output and future after each poll it ran:
/// checks what the executor answered against what was read of its caller.
pub(crate) fn after_poll(out: usize, future: usize) {
    let Some(&layout) = LAYOUT.get() else { return };
    if WRONG.load(Ordering::Acquire) || AGREEING.load(Ordering::Acquire) >= 64 {
        return;
    }
    let (Some(state), Some(answer)) = (memory::read(future + layout.state, 1), memory::read(out, 8)) else { return };
    let answer = u64::from_le_bytes(answer.try_into().expect("eight bytes"));
    let pending = if layout.pending.0 == 4 { answer & 0xffff_ffff } else { answer } == layout.pending.1;
    match state[0] {
        // Answered: not pending.
        1 if pending => wrong("a request the REST executor answered reads as pending"),
        // Waiting at some point of its own: pending.
        3.. if !pending => wrong("a request the REST executor has not answered does not read as pending"),
        3.. => drop(AGREEING.fetch_add(1, Ordering::AcqRel)),
        _ => {}
    }
}

/// Ends the waiting for good: something read from this Phoenix is not as
/// it was taken to be.
fn wrong(what: &str) {
    if !WRONG.swap(true, Ordering::AcqRel) {
        log("send", "WARN", &format!("{what}; plugins work on messages on Discord's thread"));
    }
}

/// The work a request's message needs before its first poll, if any.
fn work(future: usize, layout: Layout) -> Option<Work> {
    let Typed { text, open, edit, .. } = {
        let mut typed = lock(&TYPED);
        let texts: Vec<&[u8]> = typed.iter().map(|typed| typed.text.as_bytes()).collect();
        let index = holds(future, layout.state, &texts)?;
        // A new message's text was checked too, before it was made.
        let made = typed.iter().position(|other| !other.edit && other.text == typed[index].text);
        let taken = typed.remove(made.unwrap_or(index))?;
        typed.retain(|other| !other.edit || other.text != taken.text);
        taken
    };
    trace(|| "a request never polled holds the text of a message just made".to_owned());
    if edit {
        return edit_work(future, layout, text);
    }
    // An envelope typed by hand is sent as it is, and so is one the body
    // gate made of a message with files, once those are uploaded.
    if send::looks_encrypted(&text) {
        let transfer = send::uploading(&text)?;
        let run = Box::new(move || {
            // How it ended is looked at when the message leaves.
            let _ = transfer.wait();
        });
        return Some(Work { run, longest: LONGEST_UPLOAD, text: Some(text) });
    }
    // While the list is not known every conversation is protected and
    // nothing can be told apart.
    let protected = policy::protected_channels()?;
    let mut known = protected.clone();
    if open != 0 && !known.contains(&open) {
        known.push(open);
    }
    let named = ids_held(future, layout.state, &known);
    trace(|| {
        format!(
            "it names {} of the conversations it could be for, {} of them protected",
            named.len(),
            named.iter().filter(|channel| protected.contains(channel)).count()
        )
    });
    let Some(channel) = conversation(&named, open, &protected) else {
        note_once(
            &UNNAMED,
            &format!(
                "a message's conversation cannot be told before its request starts (it names {} of {}); its plugins work on Discord's thread",
                named.len(),
                known.len()
            ),
        );
        return None;
    };
    let account = send::sender_in(future, channel)?;
    let sealed = policy::is_protected(account, channel);
    if !sealed && (policy::channel_protected(channel) || !send::any_ahead()) {
        return None;
    }
    if sealed && !send::has_preparer() {
        return None;
    }
    if !sealed {
        if text.len() > SHORT_TEXT {
            return None;
        }
        let run = Box::new(move || send::ask_ahead(account, channel, &text));
        return Some(Work { run, longest: LONGEST, text: None });
    }
    let held = text.clone();
    let run = Box::new(move || {
        // One that is refused is asked for again where it is sent, and
        // refused there.
        let Ok(sending) = send::seal_message(account, channel, &text) else { return };
        keep(Sealed { account, channel, edit: None, text, sending, at: Instant::now() });
    });
    let longest = if held.len() > SHORT_TEXT { LONGEST_UPLOAD } else { LONGEST_SEALING };
    Some(Work { run, longest, text: Some(held) })
}

/// The conversation of a message whose request names `named`, of those it
/// could be for. Beside its own a request can come upon another's ID, in
/// what it points at: it is then the open one's if that is protected.
/// Sealed for the wrong one it would go nowhere, as a send takes only what
/// was made for its own conversation. But a request that names a protected
/// one beside an open one that is not is given to no hook ahead.
fn conversation(named: &[u64], open: u64, protected: &[u64]) -> Option<u64> {
    match *named {
        [channel] => Some(channel),
        _ => Some(open).filter(|open| named.contains(open) && protected.contains(open)),
    }
}

/// The work of a request that holds `text`, which was checked but is no new
/// message's: an edit, if it names one message whose editor was opened.
fn edit_work(future: usize, layout: Layout, text: String) -> Option<Work> {
    let Edited { account, channel, message } = edited_in(future, layout.state)?;
    if send::looks_encrypted(&text)
        || send::sender_in(future, channel) != Some(account)
        || !policy::is_protected(account, channel)
    {
        return None;
    }
    let held = text.clone();
    let run = Box::new(move || {
        // As for a message, a refusal is said where the edit is sent.
        let Ok((sending, refiles)) = send::seal_edit(account, channel, message, &text) else { return };
        keep(Sealed { account, channel, edit: Some((message, refiles)), text, sending, at: Instant::now() });
    });
    // It may have files to fetch and upload again.
    Some(Work { run, longest: LONGEST_UPLOAD, text: Some(held) })
}

/// The one message whose editor was opened that the future names.
fn edited_in(future: usize, size: usize) -> Option<Edited> {
    let opened = lock(&EDITED).clone();
    let named = ids_held(future, size, &opened.iter().map(|edited| edited.message).collect::<Vec<_>>());
    trace(|| format!("it names {} of the messages whose editors were opened", named.len()));
    let [message] = named[..] else { return None };
    opened.into_iter().find(|edited| edited.message == message)
}

/// Keeps what was sealed for its send, and waits until its files are there.
fn keep(sealed: Sealed) {
    let transfer = sealed.sending.transfer.clone();
    {
        let mut made = lock(&SEALED);
        made.retain(Sealed::fresh);
        made.push(sealed);
    }
    if let Some(transfer) = transfer {
        // How it ended is looked at when the message leaves.
        let _ = transfer.wait();
    }
}

/// Which of `ids` the future at `future`, `size` bytes of it, holds as a
/// word of its own or of what it points at.
fn ids_held(future: usize, size: usize, ids: &[u64]) -> Vec<u64> {
    let Some(bytes) = memory::read(future, size) else { return Vec::new() };
    let mut found = Vec::new();
    let mut seen = BTreeSet::new();
    let mut note = |bytes: &[u8], pointers: Option<&mut Vec<usize>>| {
        let mut pointers = pointers;
        for word in bytes.chunks_exact(8) {
            let word = u64::from_le_bytes(word.try_into().expect("eight bytes"));
            if ids.contains(&word) && !found.contains(&word) {
                found.push(word);
            }
            if let Some(pointers) = pointers.as_deref_mut()
                && word >= 0x10000
                && word >> 47 == 0
                && word % 8 == 0
            {
                pointers.push(word as usize);
            }
        }
    };
    let mut pointers = Vec::new();
    note(&bytes, Some(&mut pointers));
    for pointer in pointers.into_iter().take(MAX_BLOCKS) {
        if seen.insert(pointer)
            && let Some(bytes) = memory::read(pointer, BLOCK).or_else(|| memory::read(pointer, 0x60))
        {
            note(&bytes, None);
        }
    }
    found
}

/// What was sealed ahead for `text` in `channel`. Each is taken once.
pub(crate) fn sealed(account: u64, channel: u64, text: &str) -> Option<send::Sending> {
    take(account, channel, None, text).map(|sealed| sealed.sending)
}

/// The edit of `message` sealed ahead with the new text `text`, and whether
/// the message's files become those it was sealed with.
pub(crate) fn sealed_edit(account: u64, channel: u64, message: u64, text: &str) -> Option<(send::Sending, bool)> {
    let sealed = take(account, channel, Some(message), text)?;
    let (_, refiles) = sealed.edit?;
    Some((sealed.sending, refiles))
}

fn take(account: u64, channel: u64, message: Option<u64>, text: &str) -> Option<Sealed> {
    let mut made = lock(&SEALED);
    made.retain(Sealed::fresh);
    let index = made.iter().position(|sealed| {
        (sealed.account, sealed.channel, sealed.edit.map(|(message, _)| message)) == (account, channel, message)
            && sealed.text == text
    })?;
    Some(made.swap_remove(index))
}

/// Which of `texts` the future at `future`, `size` bytes of it, holds: as
/// a pointer and length in it, or in what it points at, [`DEPTH`] pointers
/// deep, nearest first. The pointer may be to the text or to a counted
/// allocation before it.
fn holds(future: usize, size: usize, texts: &[&[u8]]) -> Option<usize> {
    let mut seen = BTreeSet::new();
    let mut level = vec![(future, size)];
    for depth in 0..=DEPTH {
        let mut next = Vec::new();
        for (address, size) in level {
            if seen.len() >= MAX_BLOCKS {
                return None;
            }
            if !seen.insert(address) {
                continue;
            }
            // A block that ends before its page does is read short.
            let Some(bytes) = memory::read(address, size).or_else(|| memory::read(address, size.min(0x60))) else { continue };
            for at in (0..bytes.len().saturating_sub(15)).step_by(8) {
                let word = |at: usize| usize::from_le_bytes(bytes[at..at + 8].try_into().expect("eight bytes"));
                let (pointer, length) = (word(at), word(at + 8));
                if pointer < 0x10000 || pointer >> 47 != 0 {
                    continue;
                }
                let found = texts.iter().position(|text| {
                    !text.is_empty()
                        && length == text.len()
                        && [pointer, pointer + 16].into_iter().any(|start| memory::read(start, length).is_some_and(|found| found == *text))
                });
                if found.is_some() {
                    return found;
                }
                if depth < DEPTH && pointer % 8 == 0 {
                    next.push((pointer, BLOCK));
                }
            }
        }
        level = next;
    }
    None
}

/// Answers "pending" for the request at `out` and wakes its task. False
/// when the task cannot be woken: the poll must then run.
fn put_off(out: usize, context: usize, layout: Layout) -> bool {
    let Some((wake, data)) = waker(context) else { return false };
    std::thread::sleep(PAUSE);
    // SAFETY: `out` is the executor's output, which it starts with these
    // bytes for a pending request (checked against its own answers, see
    // `after_poll`). `wake` is the `wake_by_ref` of the waker the poll was
    // given, which may be called at any time while the poll runs, with its
    // data.
    unsafe {
        match layout.pending {
            (4, value) => (out as *mut u32).write_unaligned(value as u32),
            (_, value) => (out as *mut u64).write_unaligned(value),
        }
        std::mem::transmute::<usize, unsafe extern "C" fn(usize)>(wake)(data);
    }
    true
}

/// The `wake_by_ref` and the data of the waker in the `Context` at
/// `context`. A `Context` starts with a reference to its `Waker`, which is
/// its data and its table of four functions (clone, wake, wake_by_ref,
/// drop); the table is told from the data by being in Phoenix's image,
/// with its functions.
fn waker(context: usize) -> Option<(usize, usize)> {
    let waker = memory::read_usize(context)?;
    let (first, second) = (memory::read_usize(waker)?, memory::read_usize(waker + 8)?);
    [(second, first), (first, second)].into_iter().find_map(|(table, data)| {
        if !in_image(table, false) {
            return None;
        }
        let functions: Vec<usize> = (0..4).map(|index| memory::read_usize(table + index * 8)).collect::<Option<_>>()?;
        functions.iter().all(|&function| in_image(function, true)).then_some((functions[2], data))
    })
}

/// Whether `address` is in Phoenix's image, in code or in data.
fn in_image(address: usize, code: bool) -> bool {
    let mut region = MEMORY_BASIC_INFORMATION {
        BaseAddress: std::ptr::null_mut(),
        AllocationBase: std::ptr::null_mut(),
        AllocationProtect: 0,
        PartitionId: 0,
        RegionSize: 0,
        State: 0,
        Protect: 0,
        Type: 0,
    };
    // SAFETY: a query about an address, into a local.
    if unsafe { VirtualQuery(address as *const c_void, &mut region, size_of::<MEMORY_BASIC_INFORMATION>()) } == 0 {
        return false;
    }
    let executable = region.Protect & (PAGE_EXECUTE | PAGE_EXECUTE_READ | PAGE_EXECUTE_READWRITE | PAGE_EXECUTE_WRITECOPY) != 0;
    region.State == MEM_COMMIT
        && region.Type == MEM_IMAGE
        && region.AllocationBase as usize == BASE.load(Ordering::Acquire)
        && region.Protect & (PAGE_GUARD | PAGE_NOACCESS) == 0
        && executable == code
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::task::{Context, RawWaker, RawWakerVTable, Waker};

    static WOKEN: AtomicUsize = AtomicUsize::new(0);

    fn clone(data: *const ()) -> RawWaker {
        RawWaker::new(data, &TABLE)
    }
    fn wake(_: *const ()) {}
    fn wake_by_ref(data: *const ()) {
        WOKEN.store(data as usize, Ordering::Release);
    }
    fn drop_waker(_: *const ()) {}

    static TABLE: RawWakerVTable = RawWakerVTable::new(clone, wake, wake_by_ref, drop_waker);

    /// The standard library's `Context` and `Waker` are laid out as the
    /// gate reads Phoenix's, and the third function of the table wakes.
    #[test]
    fn a_task_is_woken_by_the_waker_its_poll_was_given() {
        // SAFETY: a query for this program's own image.
        let module = unsafe { windows_sys::Win32::System::LibraryLoader::GetModuleHandleW(std::ptr::null()) };
        BASE.store(module as usize, Ordering::Release);
        let data = 0x1234_5670usize;
        // SAFETY: the table's functions take any data.
        let waker = unsafe { Waker::from_raw(RawWaker::new(data as *const (), &TABLE)) };
        let context = Context::from_waker(&waker);
        let (wake, found) = super::waker((&raw const context) as usize).expect("the waker is read");
        assert_eq!(found, data);
        // SAFETY: the function found is one of the table's.
        unsafe { std::mem::transmute::<usize, unsafe extern "C" fn(usize)>(wake)(found) };
        assert_eq!(WOKEN.load(Ordering::Acquire), data);
        let mut out = [0u64; 2];
        out[0] = u64::MAX;
        WOKEN.store(0, Ordering::Release);
        assert!(put_off(out.as_mut_ptr() as usize, (&raw const context) as usize, Layout { state: 0x40, pending: (4, 0xffff_fffe) }));
        assert_eq!(out, [0xffff_ffff_ffff_fffe, 0]);
        assert_eq!(WOKEN.load(Ordering::Acquire), data);
    }

    #[test]
    fn a_conversation_is_one_whose_id_a_future_holds() {
        let (open, protected, other) = (1_234_567_890_123_456_789u64, 1_111_111_111_111_111_111u64, 999u64);
        let mut request = vec![0usize; BLOCK / 8];
        request[5] = protected as usize;
        let mut future = vec![0usize; 64];
        future[3] = open as usize;
        let (at, size) = (future.as_ptr() as usize, future.len() * 8);
        assert_eq!(ids_held(at, size, &[protected, open, other]), [open]);
        future[9] = request.as_ptr() as usize;
        let mut both = ids_held(future.as_ptr() as usize, size, &[protected, open, other]);
        both.sort_unstable();
        assert_eq!(both, [protected, open]);
        assert!(ids_held(future.as_ptr() as usize, size, &[other]).is_empty());
    }

    #[test]
    fn a_message_is_for_the_one_conversation_named_or_the_open_protected_one() {
        let protected = [1, 2];
        assert_eq!(conversation(&[], 1, &protected), None);
        assert_eq!(conversation(&[2], 1, &protected), Some(2));
        assert_eq!(conversation(&[3], 3, &protected), Some(3));
        assert_eq!(conversation(&[2, 1], 1, &protected), Some(1));
        assert_eq!(conversation(&[1, 2], 3, &protected), None);
        assert_eq!(conversation(&[1, 3], 3, &protected), None, "a hook must not be given it");
    }

    #[test]
    fn an_edit_is_told_by_the_message_whose_editor_was_opened() {
        let edited = |message| Edited { account: 7, channel: 8, message };
        for message in 0..MOST_EDITED as u64 + 2 {
            editor_opened(edited(1_250_000_000_000_000_000 + message));
        }
        editor_opened(edited(1_250_000_000_000_000_005));
        assert_eq!(lock(&EDITED).len(), MOST_EDITED);
        assert_eq!(lock(&EDITED).back(), Some(&edited(1_250_000_000_000_000_005)));
        let mut future = vec![0usize; 64];
        let size = future.len() * 8;
        let named = |future: &[usize]| edited_in(future.as_ptr() as usize, size);
        assert_eq!(named(&future), None);
        // The first two made room for the last.
        future[4] = 1_250_000_000_000_000_001;
        assert_eq!(named(&future), None);
        future[9] = 1_250_000_000_000_000_005;
        assert_eq!(named(&future), Some(edited(1_250_000_000_000_000_005)));
        future[12] = 1_250_000_000_000_000_006;
        assert_eq!(named(&future), None, "two are no telling");
        // Only the text checked last can be an edit's.
        for text in ["one", "two"] {
            note_typed(text.into(), true);
        }
        note_typed("two".into(), false);
        let kept: Vec<(String, bool)> = lock(&TYPED).drain(..).map(|typed| (typed.text, typed.edit)).collect();
        assert_eq!(kept, [("two".to_owned(), true), ("two".to_owned(), false)]);
    }

    #[test]
    fn a_text_is_found_in_what_a_future_points_at() {
        let text = String::from("good morning my friend");
        // A message: capacity, pointer, length among other words. Blocks
        // are read whole, so these are as large as one.
        let mut message = vec![0usize; BLOCK / 8];
        message[..6].copy_from_slice(&[7, 0, text.capacity(), text.as_ptr() as usize, text.len(), 9]);
        let mut request = vec![0usize; BLOCK / 8];
        request[..4].copy_from_slice(&[1, message.as_ptr() as usize, 3, 4]);
        let mut future = vec![0usize; 64];
        future[10] = request.as_ptr() as usize;
        let (at, size) = (future.as_ptr() as usize, future.len() * 8);
        assert_eq!(holds(at, size, &[b"another", text.as_bytes()]), Some(1));
        assert_eq!(holds(at, size, &[b"good morning my friends"]), None);
        assert_eq!(holds(at, size, &[b""]), None);
        // A counted text: the allocation starts sixteen bytes before it.
        let counted: Vec<u8> = [&[0u8; 16][..], b"buenos dias"].concat();
        future[20] = counted.as_ptr() as usize;
        future[21] = 11;
        assert_eq!(holds(future.as_ptr() as usize, future.len() * 8, &[b"buenos dias"]), Some(0));
    }

    /// This build's executor and its caller are read as the gate needs.
    #[test]
    fn the_installed_phoenix_tells_how_its_requests_wait() {
        let Some(path) = std::env::var_os("PROTONCORD_PHOENIX")
            .map(std::path::PathBuf::from)
            .or_else(protoncord_hook::builds::installed)
        else {
            return;
        };
        let image = Image::open(&path, None).expect("the installed Phoenix");
        let sites: Vec<usize> = find(&image).into_iter().map(|site| site.expect("a site")).collect();
        eprintln!("executor {:x}, its caller {:x}", sites[0] - image.base(), sites[1] - image.base());
        let layout = layout(&image, sites[0], sites[1]).expect("the layout");
        eprintln!("the executor's future keeps its state at {:#x}; pending is {:x?}", layout.state, layout.pending);
        assert!(layout.state > 0x40);
        assert_ne!(layout.pending.1, 0);
    }
}
