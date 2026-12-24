//! Phoenix's Apps submenu, left out of a menu while it has nothing in it.
//!
//! Phoenix puts Apps in the menu of every message and person. It asks the
//! client state for the apps' commands only to list them, and without any
//! lists one greyed line saying so. The state is asked here before the menu
//! opens. It answers with nothing at all until Discord has sent the
//! commands, which Phoenix fetches while it builds a person's menu, but for
//! a message only as Apps is listed: see `fold`, which then lists the Apps
//! it left out.

use super::*;
use crate::{compatibility, tweaks::Tweak};
use std::collections::BTreeSet;

/// What fetches the commands and forgets them again: `mov rcx, out; mov r9,
/// app; call fetch; cmp qword [out], -1; je; lea rcx, out; call drop`.
const FETCH_AND_DROP: Pattern = Pattern::new("48 89 F1 49 89 C1 E8 ?? ?? ?? ?? 48 83 3E FF 74 ?? 48 8D 4C 24 28 E8");
/// The two calls in it.
const FETCH: usize = 6;
const DROP: usize = 22;
/// `fetch` begins by taking the client state out of its context, `mov rax,
/// [r9 + state]; lock inc [rax]`, and asks it first, by its first call.
const STATE: Pattern = Pattern::new("49 8B 41 ?? F0 48 FF 00");
/// The state's answer: `fn(out, &state, channel, kind: u8)`, which spills
/// the last two.
const LOOKUP: Pattern = Pattern::new("4C 89 44 24 ?? 44 88 4C 24 ??");
/// How a person's Apps lists: `mov rsi, rcx; mov rbx, [rdx + channel]; mov
/// rdi, [rdx + user]; call`, of its own context, channel and user.
const PERSON: Pattern = Pattern::new("48 89 CE 48 8B 5A ?? 48 8B 7A ?? E8 ?? ?? ?? ?? 49 8B 4E ?? 48 85 C9");
/// The kind of command it asks for, then the call that asks: `mov r8b,
/// kind; mov r9, rdi; call`.
const PERSON_KIND: Pattern = Pattern::new("41 B0 ?? 49 89 F9 E8");
/// How a message's lists: `mov rbx, [r9 + channel]; mov r14b, [r9 + kind];
/// mov [rsp + 0x20], rsi; lea rcx, out; mov rdx, rbx; mov r8d, r14d; call
/// fetch`.
const MESSAGE: Pattern =
    Pattern::new("49 8B 59 ?? 45 8A 71 ?? 48 89 74 24 20 48 8D 8D ?? ?? ?? ?? 48 89 DA 45 89 F0 E8");

pub(crate) const TWEAK: Tweak = Tweak {
    title: "Empty Apps menus",
    sites: &["menu_apps_fetch", "menu_apps_person", "menu_apps_message"],
    find: find_sites,
    check,
    install: install_lookup,
};

pub(crate) const PATTERNS: [Pattern; 3] = [FETCH_AND_DROP, PERSON, MESSAGE];

type LookupFn = unsafe extern "C" fn(*mut [usize; 3], *const usize, u64, u8) -> Ptr;
type DropFn = unsafe extern "C" fn(*mut [usize; 3]);

/// The checked code, and where the closures keep what it takes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Found {
    lookup: usize,
    drop: usize,
    state: usize,
    person: usize,
    person_channel: usize,
    person_kind: u8,
    message: usize,
    message_channel: usize,
    message_kind: usize,
}

static FOUND: OnceLock<Found> = OnceLock::new();

fn find_sites(image: &Image) -> Vec<Site> {
    let with = |pattern, name| {
        unique(image.scan(pattern).into_iter().filter_map(|at| image.function(at).map(|(start, _)| start)), name)
    };
    vec![
        with(FETCH_AND_DROP, "the apps' commands"),
        with(PERSON, "a person's Apps"),
        with(MESSAGE, "a message's Apps"),
    ]
}

fn read(image: &Image, sites: &[usize]) -> Option<Found> {
    let &[fetches, person, message] = sites else { return None };
    let at = |address: usize| image.read(address, 1).map(|byte| byte[0]);
    let offset = |address: usize| at(address).filter(|&offset| offset < 0x80 && offset.is_multiple_of(8)).map(usize::from);

    let asks = first_match(image, fetches, FETCH_AND_DROP)?;
    let fetch = image.call_target(asks + FETCH)?;
    let state = first_match(image, fetch, STATE).filter(|&at| at - fetch < 0x80)?;
    let lookup = *code::call_targets(image, fetch)?.first()?;
    first_match(image, lookup, LOOKUP).filter(|&at| at - lookup < 0x20)?;

    let person_reads = first_match(image, person, PERSON)?;
    let person_asks = first_match(image, person, PERSON_KIND)?;
    let maker = image.call_target(person_asks + 6)?;
    code::call_targets(image, maker)?.contains(&fetches).then_some(())?;

    let message_reads = first_match(image, message, MESSAGE)?;
    (image.call_target(message_reads + 26)? == fetch).then_some(())?;
    Some(Found {
        lookup,
        drop: image.call_target(asks + DROP)?,
        state: offset(state + 3)?,
        person,
        person_channel: offset(person_reads + 6)?,
        person_kind: at(person_asks + 2)?,
        message,
        message_channel: offset(message_reads + 3)?,
        message_kind: usize::from(at(message_reads + 7)?),
    })
}

fn check(image: &Image, sites: &[usize]) -> Result<(), String> {
    read(image, sites).map(|_| ()).ok_or_else(|| "how Apps asks for commands changed".into())
}

unsafe fn install_lookup(image: &Image, sites: &[usize]) -> Result<(), String> {
    let _ = FOUND.set(read(image, sites).ok_or("how Apps asks for commands changed")?);
    Ok(())
}

/// The variant of an item asked for as the menu is drawn, which a person's
/// Apps is: then its boxed trait object, whose `call` slot makes the item.
const ASKED_FOR: usize = 6;

/// What an Apps submenu has in it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Holds {
    Apps,
    Nothing,
    /// Phoenix does not know yet, and nothing is known from before.
    Unknown,
}

/// What the item at `item` holds, or `None` if it is not an Apps submenu.
///
/// # Safety
/// `item` must be a built native menu item, on Phoenix's UI thread.
pub(super) unsafe fn holds(item: *const u8) -> Option<Holds> {
    let found = FOUND.get()?;
    // SAFETY: both variants are followed by an `Rc<dyn Trait>`: its counts
    // and then its value, and its vtable. Which value it is, the function
    // in the vtable says, which the check read these offsets from.
    unsafe {
        let [variant, rc, vtable] = item.cast::<[usize; 3]>().read();
        if !matches!(variant, fold::LISTED_BY_ITSELF | ASKED_FOR) {
            return None;
        }
        let call = target(((vtable + fold::VTABLE_CALL) as *const usize).read());
        let value = (rc + 16) as *const u8;
        let (channel, kind) = match variant {
            ASKED_FOR if call == found.person => (found.person_channel, found.person_kind),
            fold::LISTED_BY_ITSELF if call == found.message => (found.message_channel, value.add(found.message_kind).read()),
            _ => return None,
        };
        let channel = value.add(channel).cast::<u64>().read();
        let mut commands = [usize::MAX, 8, 0];
        let lookup: LookupFn = std::mem::transmute(found.lookup);
        lookup(&raw mut commands, value.add(found.state).cast(), channel, kind);
        let answer = (commands[0] != usize::MAX).then_some(commands[2] > 0);
        if answer.is_some() {
            let drop: DropFn = std::mem::transmute(found.drop);
            drop(&raw mut commands);
        }
        Some(remembered(kind, place(channel), answer))
    }
}

/// Where the function at `call` is, past a jump to it.
///
/// # Safety
/// `call` must be a function.
unsafe fn target(call: usize) -> usize {
    // SAFETY: a function is at least a byte long, and a near jump five.
    unsafe {
        match (call as *const u8).read() {
            0xe9 => (call + 5).wrapping_add_signed(((call + 1) as *const i32).read_unaligned() as isize),
            _ => call,
        }
    }
}

/// The server of `channel`, whose apps all its channels share, or 0 in a
/// DM, where they are the account's own.
fn place(channel: u64) -> u64 {
    crate::members::server_of(channel).or_else(|| crate::member_lists::guild_of(channel)).unwrap_or(0)
}

/// The kind of command and the place of every Apps seen with apps in it.
type Known = BTreeSet<(u8, u64)>;

/// The most places kept.
const MOST_PLACES: usize = 1024;

/// What to go by: the state's answer, noted for the next start, or until
/// it has one what it was before.
fn remembered(kind: u8, place: u64, answer: Option<bool>) -> Holds {
    thread_local!(static KNOWN: RefCell<Option<Known>> = const { RefCell::new(None) });
    KNOWN.with_borrow_mut(|known| {
        let known = known.get_or_insert_with(read_known);
        if note(known, (kind, place), answer) {
            let bytes = serde_json::to_vec(&known);
            // Only a hint: a write that fails costs one menu its Apps.
            let write = move || bytes.ok().and_then(|bytes| compatibility::write(&path()?, &bytes).ok());
            let _ = std::thread::Builder::new().name("protoncord-apps".into()).spawn(write);
        }
        match answer.unwrap_or_else(|| known.contains(&(kind, place))) {
            true => Holds::Apps,
            false if answer.is_some() => Holds::Nothing,
            false => Holds::Unknown,
        }
    })
}

/// Brings `known` up to the answer; whether that changed it.
fn note(known: &mut Known, place: (u8, u64), answer: Option<bool>) -> bool {
    match answer {
        Some(true) => known.len() < MOST_PLACES && known.insert(place),
        Some(false) => known.remove(&place),
        None => false,
    }
}

fn path() -> Option<std::path::PathBuf> {
    // Tests must not write among the user's files.
    let directory = (!cfg!(test)).then(crate::local_directory)?.ok()?;
    Some(directory.join("cache").join("apps.json"))
}

fn read_known() -> Known {
    let bytes = path().and_then(|path| compatibility::read(&path, 256 * 1024).ok());
    bytes.and_then(|bytes| serde_json::from_slice(&bytes).ok()).unwrap_or_default()
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    #[test]
    fn finds_what_apps_asks_on_every_windows_build() {
        for path in crate::windows_builds() {
            let image = Image::open(&path, None).unwrap();
            let sites: Result<Vec<_>, _> = find_sites(&image).into_iter().collect();
            let found = sites.and_then(|sites| read(&image, &sites).ok_or_else(|| "changed".to_owned()));
            eprintln!("{}: {found:x?}", path.display());
            assert!(found.is_ok() || !fold::tests::orders_menus(&path), "{}: {found:x?}", path.display());
        }
    }

    #[test]
    fn apps_seen_once_are_shown_until_phoenix_knows() {
        assert_eq!(remembered(2, 7, None), Holds::Unknown);
        assert_eq!(remembered(2, 7, Some(true)), Holds::Apps);
        assert_eq!(remembered(2, 7, None), Holds::Apps);
        // Of a message's apps in a server, not a person's or a DM's.
        assert_eq!(remembered(1, 7, None), Holds::Unknown);
        assert_eq!(remembered(2, 0, None), Holds::Unknown);
        assert_eq!(remembered(2, 7, Some(false)), Holds::Nothing);
        assert_eq!(remembered(2, 7, None), Holds::Unknown);
    }

    #[test]
    fn only_what_changes_is_written() {
        let mut known = Known::new();
        assert!(note(&mut known, (1, 0), Some(true)));
        assert!(!note(&mut known, (1, 0), Some(true)));
        assert!(!note(&mut known, (1, 0), None));
        assert!(note(&mut known, (1, 0), Some(false)));
        assert!(!note(&mut known, (1, 0), Some(false)));
    }

    /// A client state that answers as its first word says: the number of
    /// commands, or -1 for not knowing.
    unsafe extern "C" fn answers(out: *mut [usize; 3], state: *const usize, channel: u64, kind: u8) -> Ptr {
        assert_eq!((channel, kind), (42, 2));
        // SAFETY: called by `holds`, with a closure of `closure`'s.
        unsafe {
            let count = state.read();
            out.write(if count == usize::MAX { [usize::MAX, 0, 0] } else { [count, 8, count] });
        }
        out.cast()
    }

    unsafe extern "C" fn dropped(_: *mut [usize; 3]) {}

    /// Has a message's Apps listed by `lists` ask a state of the test's:
    /// its closure is the state's answer, the channel and the kind.
    pub(in super::super) fn stand_in(lists: usize) {
        let unused = 0;
        let _ = FOUND.set(Found {
            lookup: answers as usize,
            drop: dropped as usize,
            state: 0,
            person: unused,
            person_channel: 0,
            person_kind: 0,
            message: lists,
            message_channel: 8,
            message_kind: 16,
        });
    }

    pub(in super::super) fn closure(answer: usize) -> [usize; 3] {
        [answer, 42, 2]
    }
}
