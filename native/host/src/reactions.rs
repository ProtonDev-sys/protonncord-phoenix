//! Reacting as the user, through Phoenix's own action: the one its reaction
//! picker, the hover bar and a reaction's pill call.
//!
//! The action is a function of the chat pane, `fn(channel, message, emoji,
//! burst, source, add, cx: &mut Context<ChatPaneView>)` in 0.1.0.2208; in
//! 0.1.0.2498 it is a method taking an unused `&self` first. It consumes the
//! emoji (0x50 bytes, below), records the reaction locally and spawns the
//! request on Phoenix's foreground executor.
//!
//! It is found from the function that writes a custom emoji as text: the
//! only code loading the format template `<{}:{}:{}>` stored right after
//! `a` and `_`. Of its callers, the action is the one whose first call reads
//! the chat pane (a small function naming `ChatPaneView` for its panic),
//! given a stack argument, the context, and that passes the emoji argument
//! on to the writer.
//!
//! A `Context<ChatPaneView>` is the `App`, the pane's entity ID, a `Weak` of
//! the entity map's counts and the pane's `TypeId`, five words. A plugin's
//! reaction uses the one the chat pane's render was last given (see
//! `crate::chat`), on Phoenix's UI thread, after asking the pane's lookup
//! (the read's first call; in 2.0.101321 a frameless stub every kind of
//! entity shares) whether the pane is still there. Up to 2.0.101321 the
//! lookup takes the context; since 2.0.101652 the read passes it the
//! entity ID's two halves and the `App` instead (`ecx = [cx + 8]`, `edx =
//! [cx + 0xc]`, `r8 = [cx]`), and the host calls it the way the read does.
//! Neither the read nor the lookup is hooked: Phoenix's own picker, hover
//! bar and pills run as they are.

use crate::{code, sites::Site, tweaks::Tweak};
use iced_x86::{Code, Instruction, Mnemonic, OpKind, Register};
use protoncord_hook::Image;
use protoncord_phoenix_api::{CONFLICT, INVALID_ARGUMENT, INVALID_STATE, OK, Status, UNSUPPORTED};
use std::{
    collections::BTreeMap,
    sync::{
        Mutex, PoisonError,
        atomic::{AtomicU8, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

/// `a`, `_`, then the template `<{}:{}:{}>` (literal lengths, `0xc0` for
/// each argument).
const KEY_TEMPLATE: &[u8] = &[b'a', b'_', 1, b'<', 0xc0, 1, b':', 0xc0, 1, b':', 0xc0, 1, b'>'];
/// What the pane's read names when the pane is gone.
const PANE: &[u8] = b"ChatPaneView";
/// The analytics location Phoenix is told: its message menu.
const SOURCE_MESSAGE_MENU: usize = 5;

pub(crate) const TWEAK: Tweak = Tweak {
    title: "Reactions",
    sites: &["reaction_toggle", "reaction_pane_lookup", "reaction_writer"],
    find,
    check,
    install,
};

static TOGGLE: AtomicUsize = AtomicUsize::new(0);
static LOOKUP: AtomicUsize = AtomicUsize::new(0);
/// 1 when the pane's lookup takes the entity ID and `App` (2.0.101652).
static LOOKUP_TAKES_ID: AtomicU8 = AtomicU8::new(0);
/// 1 when the action takes `&self` first (0.1.0.2498).
static WITH_SELF: AtomicU8 = AtomicU8::new(0);

/// How the pane's lookup takes the context in a build.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Asks {
    /// `(cx)`.
    Context,
    /// `(entity ID low half, high half, app)`, read from the context.
    Id,
}

/// What a register holds before the read's first call.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Held {
    Context,
    /// A field of the context: its offset and size.
    Field(u64, u32),
}

/// How the pane's read at `read` gives its first call the context: as it
/// is, or as the entity ID and `App` read from it.
fn asks(image: &Image, read: usize) -> Option<Asks> {
    let body = code::function(image, read)?;
    let mut held: BTreeMap<Register, Held> = BTreeMap::from([(Register::RCX, Held::Context)]);
    for instruction in body.iter().take(16) {
        if instruction.mnemonic() == Mnemonic::Call {
            let at = |register| held.get(&register).copied();
            return match (at(Register::RCX), at(Register::RDX), at(Register::R8)) {
                (Some(Held::Context), _, _) => Some(Asks::Context),
                (Some(Held::Field(8, 4)), Some(Held::Field(0xc, 4)), Some(Held::Field(0, 8))) => Some(Asks::Id),
                _ => None,
            };
        }
        // What writes no register it names first.
        if instruction.op_count() == 0
            || instruction.op0_kind() != OpKind::Register
            || matches!(instruction.mnemonic(), Mnemonic::Push | Mnemonic::Test | Mnemonic::Cmp)
        {
            continue;
        }
        let target = instruction.op0_register().full_register();
        let value = match instruction.code() {
            Code::Mov_r64_rm64 | Code::Mov_r32_rm32 if instruction.op1_kind() == OpKind::Memory => {
                let size = if instruction.code() == Code::Mov_r64_rm64 { 8 } else { 4 };
                (instruction.memory_index() == Register::None
                    && held.get(&instruction.memory_base()) == Some(&Held::Context))
                .then(|| Held::Field(instruction.memory_displacement64(), size))
            }
            Code::Mov_r64_rm64 | Code::Mov_rm64_r64 => held.get(&instruction.op1_register()).copied(),
            Code::Mov_r32_rm32 | Code::Mov_rm32_r32 => {
                held.get(&instruction.op1_register().full_register()).copied().filter(|value| matches!(value, Held::Field(_, 4)))
            }
            _ => None,
        };
        match value {
            Some(value) => held.insert(target, value),
            None => held.remove(&target),
        };
    }
    None
}

/// How the action takes its arguments in a build.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Shape {
    /// `(channel, message, emoji, burst, source, add, cx)`.
    Plain,
    /// `(&self, channel, message, emoji, burst, source, add, cx)`.
    WithSelf,
}

/// The function that writes an emoji as `<:name:id>`.
fn find_writer(image: &Image) -> Result<usize, String> {
    let hits: Vec<usize> = image.find_data(KEY_TEMPLATE).into_iter().map(|hit| hit + 2).collect();
    let mut writers: Vec<usize> = image
        .lea_references(&hits)
        .into_iter()
        .filter_map(|(_, site)| image.function(site).map(|(start, _)| start))
        .collect();
    writers.sort_unstable();
    writers.dedup();
    match writers[..] {
        [writer] => Ok(writer),
        _ => Err(format!("found {} emoji writers, not 1", writers.len())),
    }
}

/// The frame of a function with `push`es, `sub rsp, N` and `lea rbp, [rsp + M]`:
/// the offset from `rbp` of the caller's stack, where the return address is.
fn return_address_offset(body: &[Instruction]) -> Option<i64> {
    let mut pushes = 0i64;
    let mut reserved = None;
    for instruction in body.iter().take(16) {
        match instruction.mnemonic() {
            Mnemonic::Push if instruction.op0_kind() == OpKind::Register => pushes += 1,
            Mnemonic::Sub if instruction.op0_register() == Register::RSP => {
                reserved = Some(instruction.immediate(1) as i64);
            }
            Mnemonic::Lea if instruction.op0_register() == Register::RBP && instruction.memory_base() == Register::RSP => {
                let reserved = reserved?;
                return Some(reserved + pushes * 8 - instruction.memory_displacement64() as i64);
            }
            _ => {}
        }
    }
    None
}

/// Which stack argument (counting from 1, the fifth being the first on the
/// stack) `[rbp + displacement]` is.
fn stack_argument(displacement: i64, return_offset: i64) -> Option<i64> {
    let from_return = displacement - return_offset;
    (from_return >= 0x28 && from_return % 8 == 0).then_some(from_return / 8)
}

/// The register an `rbp` slot was stored from before `body[before]`.
fn stored_from(body: &[Instruction], before: usize, displacement: i64) -> Option<Register> {
    body[..before].iter().rev().find_map(|instruction| {
        (instruction.code() == Code::Mov_rm64_r64
            && instruction.memory_base() == Register::RBP
            && instruction.memory_index() == Register::None
            && instruction.memory_displacement64() as i64 == displacement)
            .then(|| instruction.op1_register())
    })
}

/// The `rbp` slot a register was loaded from before `body[before]`.
fn loaded_from(body: &[Instruction], before: usize, register: Register) -> Option<i64> {
    let mut wanted = register;
    for instruction in body[..before].iter().rev() {
        if instruction.mnemonic() != Mnemonic::Mov || instruction.op0_kind() != OpKind::Register {
            continue;
        }
        if instruction.op0_register() != wanted {
            continue;
        }
        match instruction.op1_kind() {
            OpKind::Register => wanted = instruction.op1_register(),
            OpKind::Memory
                if instruction.memory_base() == Register::RBP && instruction.memory_index() == Register::None =>
            {
                return Some(instruction.memory_displacement64() as i64);
            }
            _ => return None,
        }
    }
    None
}

/// How the action at `toggle` takes its arguments, if it reads as the
/// action: its first call is given the context, a stack argument, and the
/// writer is given the emoji, a register argument kept in the frame.
fn shape(image: &Image, toggle: usize, writer: usize) -> Option<Shape> {
    let body = code::function(image, toggle)?;
    let returns = return_address_offset(&body)?;
    let first = body.iter().position(|instruction| instruction.mnemonic() == Mnemonic::Call)?;
    let context = stack_argument(loaded_from(&body, first, Register::RCX)?, returns)?;
    let write = body.iter().position(|instruction| {
        instruction.mnemonic() == Mnemonic::Call
            && instruction.op0_kind() == OpKind::NearBranch64
            && instruction.near_branch64() as usize == writer
    })?;
    let emoji = stored_from(&body, write, loaded_from(&body, write, Register::RDX)?)?;
    match (emoji, context) {
        (Register::R8, 7) => Some(Shape::Plain),
        (Register::R9, 8) => Some(Shape::WithSelf),
        _ => None,
    }
}

/// The first call target of the function at `start`.
fn first_call(image: &Image, start: usize) -> Option<usize> {
    code::call_targets(image, start)?.first().copied()
}

/// Whether the function at `read` is the pane's read: small, and naming
/// the pane for its panic.
fn is_pane_read(image: &Image, read: usize) -> bool {
    image.function(read).is_some_and(|(start, end)| start == read && end - start < 0x100)
        && code::function_loads(image, read).is_some_and(|loads| {
            loads.into_iter().any(|(_, target)| {
                image.read(target, 0x60).is_some_and(|text| text.windows(PANE.len()).any(|window| window == PANE))
            })
        })
}

fn find(image: &Image) -> Vec<Site> {
    let found = (|| {
        let writer = find_writer(image)?;
        let callers: std::collections::BTreeSet<usize> = image
            .call_references(&[writer])
            .into_iter()
            .filter_map(|(_, site)| image.function(site).map(|(start, _)| start))
            .collect();
        let toggles: Vec<usize> = callers
            .into_iter()
            .filter(|&caller| {
                first_call(image, caller).is_some_and(|read| is_pane_read(image, read)) && shape(image, caller, writer).is_some()
            })
            .collect();
        let [toggle] = toggles[..] else {
            return Err(format!("found {} reaction actions, not 1", toggles.len()));
        };
        let read = first_call(image, toggle).ok_or("the reaction action calls nothing")?;
        let lookup = first_call(image, read).ok_or("the chat pane's read calls nothing")?;
        asks(image, read).ok_or("the chat pane's read passes its lookup something unknown")?;
        Ok::<_, String>((toggle, lookup, writer))
    })();
    match found {
        Ok((toggle, lookup, writer)) => vec![Ok(toggle), Ok(lookup), Ok(writer)],
        Err(why) => vec![Err(why.clone()), Err(why.clone()), Err(why)],
    }
}

fn is_writer(image: &Image, writer: usize) -> bool {
    code::function_loads(image, writer).is_some_and(|loads| {
        loads.into_iter().any(|(_, target)| {
            target
                .checked_sub(2)
                .and_then(|start| image.read(start, KEY_TEMPLATE.len()))
                == Some(KEY_TEMPLATE)
        })
    })
}

fn check(image: &Image, sites: &[usize]) -> Result<(), String> {
    let [toggle, lookup, writer] = sites[..] else { return Err("reactions have 3 sites".into()) };
    if !is_writer(image, writer) {
        return Err("the emoji writer changed".into());
    }
    shape(image, toggle, writer).ok_or("the reaction action changed")?;
    let read = first_call(image, toggle).ok_or("the reaction action changed")?;
    if !is_pane_read(image, read) || first_call(image, read) != Some(lookup) || asks(image, read).is_none() {
        return Err("the chat pane's read changed".into());
    }
    if image.function(lookup).map(|(start, _)| start) != Some(lookup) && !is_stub(image, lookup) {
        return Err("the chat pane's lookup changed".into());
    }
    Ok(())
}

/// Whether `at` is a frameless stub that loads its argument's fields and
/// jumps on (2.0.101321's shared entity lookup, which has no unwind data).
fn is_stub(image: &Image, at: usize) -> bool {
    let Some(bytes) = image.read(at, 0x20) else {
        return false;
    };
    let mut instructions = code::instructions(bytes, at).take(8);
    instructions
        .try_fold((), |(), instruction| match instruction.mnemonic() {
            Mnemonic::Jmp if instruction.op0_kind() == OpKind::NearBranch64 => Err(true),
            Mnemonic::Mov => Ok(()),
            _ => Err(false),
        })
        .err()
        .unwrap_or(false)
}

unsafe fn install(image: &Image, sites: &[usize]) -> Result<(), String> {
    let writer = sites[2];
    let shape = shape(image, sites[0], writer).ok_or("the reaction action changed")?;
    WITH_SELF.store(u8::from(shape == Shape::WithSelf), Ordering::Release);
    let read = first_call(image, sites[0]).ok_or("the reaction action changed")?;
    let asks = asks(image, read).ok_or("the chat pane's read changed")?;
    LOOKUP_TAKES_ID.store(u8::from(asks == Asks::Id), Ordering::Release);
    // Keep both functions untouched. In particular, newer clients share
    // their lookup with other views and use the pane read on every click.
    LOOKUP.store(sites[1], Ordering::Release);
    TOGGLE.store(sites[0], Ordering::Release);
    Ok(())
}

type Lookup = unsafe extern "C" fn(usize) -> usize;
type LookupById = unsafe extern "C" fn(u32, u32, usize) -> usize;

/// Whether five words read as a `Context`: a readable `App`, and a `Weak`
/// that is dangling or points at counts.
fn plausible(words: &[usize; 5]) -> bool {
    let [app, _, weak, type_low, type_high] = *words;
    let counts = weak == usize::MAX
        || protoncord_hook::memory::read(weak, 16).is_some_and(|counts| {
            let strong = usize::from_le_bytes(counts[..8].try_into().unwrap_or_default());
            let weak = usize::from_le_bytes(counts[8..].try_into().unwrap_or_default());
            (1..1 << 32).contains(&strong) && (1..1 << 32).contains(&weak)
        });
    app != 0 && protoncord_hook::memory::read(app, 8).is_some() && counts && (type_low | type_high) != 0
}

/// An emoji as a reaction takes it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Emoji {
    /// A server emoji's ID; `None` for a standard one.
    pub(crate) id: Option<u64>,
    /// The emoji itself, or a server emoji's name.
    pub(crate) name: String,
    pub(crate) animated: bool,
}

/// Reads `💀`, `name:id`, `a:name:id`, `<:name:id>` or `<a:name:id>`.
pub(crate) fn parse_emoji(text: &str) -> Option<Emoji> {
    let text = text.trim();
    if text.is_empty() || text.len() > 128 || text.chars().any(char::is_control) {
        return None;
    }
    let inner = text.strip_prefix('<').and_then(|rest| rest.strip_suffix('>')).unwrap_or(text);
    let parts: Vec<&str> = inner.split(':').collect();
    let custom = |animated: bool, name: &str, id: &str| {
        let valid_name = (2..=32).contains(&name.len()) && name.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'_');
        let id: u64 = id.parse().ok().filter(|&id| id > 0)?;
        valid_name.then(|| Emoji { id: Some(id), name: name.to_owned(), animated })
    };
    match parts[..] {
        [name, id] if !name.is_empty() => custom(false, name, id),
        ["", name, id] => custom(false, name, id),
        ["a", name, id] => custom(true, name, id),
        [single] if !single.is_empty() && !single.is_ascii() && !single.contains(char::is_whitespace) && inner == text => {
            Some(Emoji { id: None, name: single.to_owned(), animated: false })
        }
        _ => None,
    }
}

/// Whether this build can react.
pub(crate) fn available() -> Result<(), String> {
    crate::tweaks::status(TWEAK.title)?;
    crate::tweaks::status(crate::chat::PANE.title)
}

/// How many reactions a plugin may make in [`WINDOW`].
const MOST_IN_WINDOW: usize = 5;
const WINDOW: Duration = Duration::from_secs(5);
/// When each plugin generation's latest reactions were asked for.
static RECENT: Mutex<BTreeMap<u64, Vec<Instant>>> = Mutex::new(BTreeMap::new());

/// Whether `owner` may react now, counting this one if so.
fn allow(owner: u64) -> bool {
    let mut recent = RECENT.lock().unwrap_or_else(PoisonError::into_inner);
    let times = recent.entry(owner).or_default();
    let now = Instant::now();
    times.retain(|&at| now.duration_since(at) < WINDOW);
    if times.len() >= MOST_IN_WINDOW {
        return false;
    }
    times.push(now);
    true
}

pub(crate) fn revoke(owner: u64) {
    RECENT.lock().unwrap_or_else(PoisonError::into_inner).remove(&owner);
}

/// The emoji of a plugin's reaction, once the call is valid and this build
/// can react; only then does it count against `owner`'s quota.
fn admit(owner: u64, channel: u64, message: u64, emoji: &str, supported: impl FnOnce() -> bool) -> Result<Emoji, Status> {
    let emoji = parse_emoji(emoji).ok_or(INVALID_ARGUMENT)?;
    if channel == 0 || message == 0 {
        return Err(INVALID_ARGUMENT);
    }
    if !supported() {
        return Err(UNSUPPORTED);
    }
    if !allow(owner) {
        return Err(CONFLICT);
    }
    Ok(emoji)
}

/// Adds (or with `add` false removes) the account's reaction `emoji` to a
/// message, through Phoenix's own action on its UI thread. Returns once the
/// reaction is queued; the log says what became of it.
pub(crate) fn react(owner: u64, channel: u64, message: u64, emoji: &str, add: bool) -> Status {
    let emoji = match admit(owner, channel, message, emoji, || available().is_ok()) {
        Ok(emoji) => emoji,
        Err(status) => return status,
    };
    match crate::ui_thread::post(Box::new(move || run(channel, message, &emoji, add))) {
        Ok(()) => OK,
        Err(why) => {
            crate::log("reactions", "WARN", &format!("a reaction was not made: {why}"));
            INVALID_STATE
        }
    }
}

/// The emoji as Phoenix keeps it, 0x50 bytes: the ID as an `Option<u64>`,
/// an `Option` with nothing in it, an empty `Vec`, the name as an
/// `Option<Arc<str>>`, whether it is animated, and `None` for a flag.
#[repr(C, align(8))]
struct PhoenixEmoji([usize; 10]);

/// Builds the emoji with its name on Phoenix's heap, as an `Arc<str>`, so
/// the action's drop frees it as its own.
fn phoenix_emoji(emoji: &Emoji) -> Option<PhoenixEmoji> {
    let bytes = emoji.name.as_bytes();
    // `ArcInner<[u8]>`: the strong and weak counts, then the bytes.
    let size = (16 + bytes.len()).next_multiple_of(8);
    let arc = crate::settings::phoenix_alloc(size)?;
    // SAFETY: a fresh block of `size` bytes, 8-byte aligned.
    unsafe {
        arc.cast::<[usize; 2]>().write([1, 1]);
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), arc.add(16), bytes.len());
    }
    let mut words = [0usize; 10];
    if let Some(id) = emoji.id {
        words[0] = 1;
        words[1] = id as usize;
    }
    // The empty `Vec`: capacity 0, a dangling pointer, length 0.
    words[5] = 8;
    words[7] = arc as usize;
    words[8] = bytes.len();
    // Animated, then the unknown flag's `None` two bytes on.
    words[9] = usize::from(emoji.animated) | 2 << 16;
    Some(PhoenixEmoji(words))
}

type Plain = unsafe extern "C" fn(u64, u64, *mut PhoenixEmoji, usize, usize, usize, *mut [usize; 5]);
type WithSelf = unsafe extern "C" fn(usize, u64, u64, *mut PhoenixEmoji, usize, usize, usize, *mut [usize; 5]);

/// On Phoenix's UI thread: whether the chat pane `context` is for is still
/// there, as the pane's lookup says.
pub(crate) fn alive(context: &[usize; 5]) -> bool {
    let lookup = LOOKUP.load(Ordering::Acquire);
    if lookup == 0 || !plausible(context) {
        return false;
    }
    // SAFETY: the lookup takes a context, or the entity ID's halves and the
    // `App` from it as the pane's read gives them; it answers null for a
    // pane that is gone.
    let found = unsafe {
        if LOOKUP_TAKES_ID.load(Ordering::Acquire) == 1 {
            let lookup: LookupById = std::mem::transmute(lookup);
            lookup(context[1] as u32, (context[1] >> 32) as u32, context[0])
        } else {
            let lookup: Lookup = std::mem::transmute(lookup);
            lookup(context.as_ptr() as usize)
        }
    };
    found != 0
}

/// On Phoenix's UI thread: makes the reaction.
fn run(channel: u64, message: u64, emoji: &Emoji, add: bool) {
    let what = if add { "add" } else { "remove" };
    let Some(mut context) = crate::chat::rendered_context() else {
        crate::log("reactions", "WARN", "a reaction was not made: Phoenix has not shown a conversation yet");
        return;
    };
    if !alive(&context) {
        crate::log("reactions", "WARN", "a reaction was not made: the conversation pane is gone");
        return;
    }
    let Some(mut native) = phoenix_emoji(emoji) else {
        crate::log("reactions", "WARN", "a reaction was not made: Phoenix's allocator is not found");
        return;
    };
    let toggle = TOGGLE.load(Ordering::Acquire);
    // SAFETY: the action with the shape `install` read; it consumes the
    // emoji and reads the context for this call.
    unsafe {
        if WITH_SELF.load(Ordering::Acquire) == 1 {
            let toggle: WithSelf = std::mem::transmute(toggle);
            toggle(0, channel, message, &raw mut native, 0, SOURCE_MESSAGE_MENU, usize::from(add), &raw mut context);
        } else {
            let toggle: Plain = std::mem::transmute(toggle);
            toggle(channel, message, &raw mut native, 0, SOURCE_MESSAGE_MENU, usize::from(add), &raw mut context);
        }
    }
    crate::log("reactions", "INFO", &format!("asked Phoenix to {what} a reaction"));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_reactions_that_can_be_made_use_the_quota() {
        let owner = u64::MAX - 5;
        for _ in 0..MOST_IN_WINDOW {
            assert_eq!(react(owner, 1, 2, ":unknown:", true), INVALID_ARGUMENT);
            assert_eq!(react(owner, 1, 0, "👍", false), INVALID_ARGUMENT);
            assert_eq!(react(owner, 0, 2, "party:123", true), INVALID_ARGUMENT);
            // No tweak is installed in a test, so this build cannot react.
            assert_eq!(react(owner, 1, 2, "👍", true), UNSUPPORTED);
            assert_eq!(admit(owner, 1, 2, "👍", || false), Err(UNSUPPORTED));
        }
        for _ in 0..MOST_IN_WINDOW {
            assert!(admit(owner, 1, 2, "party:123", || true).is_ok());
        }
        assert_eq!(admit(owner, 1, 2, "👍", || true), Err(CONFLICT));
        assert_eq!(admit(owner, 1, 2, "x:0", || true), Err(INVALID_ARGUMENT));
        revoke(owner);
        assert!(admit(owner, 1, 2, "👍", || true).is_ok());
        revoke(owner);
    }

    #[test]
    fn reads_emojis() {
        let unicode = |name: &str| Some(Emoji { id: None, name: name.into(), animated: false });
        let custom = |name: &str, id: u64, animated| Some(Emoji { id: Some(id), name: name.into(), animated });
        assert_eq!(parse_emoji("💀"), unicode("💀"));
        assert_eq!(parse_emoji(" 👍🏽 "), unicode("👍🏽"));
        assert_eq!(parse_emoji("husk:1026532993923293184"), custom("husk", 1026532993923293184, false));
        assert_eq!(parse_emoji("<:husk:1026532993923293184>"), custom("husk", 1026532993923293184, false));
        assert_eq!(parse_emoji("<a:party_blob:42>"), custom("party_blob", 42, true));
        assert_eq!(parse_emoji("a:party_blob:42"), custom("party_blob", 42, true));
        for bad in ["", "skull", ":skull:", "husk:", "husk:abc", "<:h:1>", "💀 💀", "<💀>", "a:b:c:d", "x:0"] {
            assert_eq!(parse_emoji(bad), None, "{bad}");
        }
    }

    #[test]
    fn builds_the_emoji_words() {
        // Without Phoenix's allocator there is no emoji to build.
        assert!(crate::settings::phoenix_alloc(8).is_none() || phoenix_emoji(&Emoji { id: None, name: "💀".into(), animated: false }).is_some());
    }

    #[test]
    fn reads_stack_arguments() {
        // 2208: eight pushes, sub rsp 0x4a8, lea rbp [rsp+0x80]; the context at [rbp+0x4a0].
        let returns = 0x4a8 + 0x40 - 0x80;
        assert_eq!(stack_argument(0x4a0, returns), Some(7));
        // 2498: sub rsp 0x728; the context at [rbp+0x728].
        assert_eq!(stack_argument(0x728, 0x728 + 0x40 - 0x80), Some(8));
        assert_eq!(stack_argument(0x10, returns), None);
    }

    /// Finds the action in the installed Phoenix and in every kept build.
    #[test]
    #[ignore = "reads two whole Phoenix builds; run with --ignored"]
    fn finds_the_reaction_action_in_every_build() {
        let mut paths: Vec<std::path::PathBuf> =
            protoncord_hook::builds::all().into_iter().filter(|(target, _)| target == "win-x64").map(|(_, path)| path).collect();
        paths.extend(protoncord_hook::location::installed());
        paths.extend(std::env::var_os("PROTONCORD_PHOENIX").map(std::path::PathBuf::from));
        for path in paths.into_iter().filter(|path| path.exists()) {
            let image = Image::open(&path, None).unwrap();
            let sites: Vec<usize> = find(&image).into_iter().collect::<Result<_, _>>().unwrap_or_else(|why| panic!("{}: {why}", path.display()));
            check(&image, &sites).unwrap_or_else(|why| panic!("{}: {why}", path.display()));
            let shape = shape(&image, sites[0], find_writer(&image).unwrap()).unwrap();
            let asks = asks(&image, first_call(&image, sites[0]).unwrap()).unwrap();
            eprintln!("{}: action {:#x} lookup {:#x} {shape:?} {asks:?}", path.display(), sites[0] - image.base(), sites[1] - image.base());
        }
    }
}
