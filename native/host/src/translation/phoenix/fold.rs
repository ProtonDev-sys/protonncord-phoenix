//! Puts a built native menu in the order `menus::order` gives it, with what
//! is rarely used in a submenu of Phoenix's own at the end.
//!
//! A submenu is an item too: its variant, then the `Rc<dyn Fn>` that lists
//! it, and its base 0x10 further on than an action item's. Phoenix makes
//! one of a list with `fn(out, &mut label, &mut Vec<Item>) -> out`, which
//! boxes the list into a closure that clones it.
//!
//! The variant says how it is listed: 0 inside an update of the Workspace,
//! 1 by itself. Phoenix lists every submenu as a menu opens, and a message's
//! menu opens inside an update of the Workspace, where a second one panics:
//! there Phoenix has variant 1 alone. That constructor makes a 0, but its
//! closure takes nothing from its caller, so it is as good as a 1, which is
//! right in every menu.

use super::*;
use super::apps::Holds;
use crate::{
    menus::order::{self, Entry, Menu, Order, Place},
    tweaks::Tweak,
};

/// The end of a submenu's constructor: `mov qword [out], 0; mov [out + 8],
/// rc; lea vtable; mov [out + 0x10], vtable; mov qword [out + 0x18], 2`,
/// where 2 says that the item does nothing itself when clicked.
const SUBMENU_WRITES: Pattern =
    Pattern::new("48 C7 ?? 00 00 00 00 48 89 ?? 08 48 8D ?? ?? ?? ?? ?? 48 89 ?? 10 48 C7 ?? 18 02 00 00 00");
/// Where the pattern has the vtable's displacement.
const SUBMENU_VTABLE: usize = 14;
/// How far into a submenu its base is; an action item's is 0x20 in.
const SUBMENU_BASE: usize = 0x30;
/// The base's place in a submenu, from its place in an action item.
const SUBMENU_SHIFT: usize = SUBMENU_BASE - 0x20;
/// The variant of a submenu listed outside any update.
pub(super) const LISTED_BY_ITSELF: usize = 1;
/// A list is a `Vec`: what the submenu's closure keeps.
const VEC: usize = 0x18;
/// `call` in a `dyn Fn` vtable, after drop, size, alignment, `call_once`
/// and `call_mut`.
pub(super) const VTABLE_CALL: usize = 0x28;

pub(crate) const TWEAK: Tweak = Tweak {
    title: "Short menus",
    sites: &["menu_submenu"],
    find: find_sites,
    check,
    install: install_constructor,
};

pub(crate) const PATTERNS: [Pattern; 1] = [SUBMENU_WRITES];

type SubmenuFn = unsafe extern "C" fn(Ptr, *mut SharedString, *mut [usize; 3]) -> Ptr;
static SUBMENU: OnceLock<SubmenuFn> = OnceLock::new();
/// `drop` of the submenu's closure, which keeps the list alone: it drops a
/// `Vec` of items.
type DropFn = unsafe extern "C" fn(*mut [usize; 3]);
static DROP: OnceLock<DropFn> = OnceLock::new();
/// `call` of a closure that lists a submenu. The third argument is the
/// application's context.
type ListsFn = unsafe extern "C" fn(Ptr, Ptr, usize, usize) -> Ptr;
static LISTS: OnceLock<ListsFn> = OnceLock::new();
/// The vtable of the submenu's closure with [`lists_with_apps`] for `call`.
static LISTS_WITH_APPS: OnceLock<[usize; 6]> = OnceLock::new();

/// Whether `function` multiplies by `size`, as what walks a list of items
/// of that size does.
fn strides(image: &Image, function: usize, size: usize) -> bool {
    code::function(image, function).is_some_and(|body| {
        body.iter()
            .any(|instruction| instruction.code() == Code::Imul_r64_rm64_imm32 && instruction.immediate(2) as usize == size)
    })
}

/// The size of the items `function` makes, if it makes a submenu of a list
/// of them (see `SUBMENU_WRITES`), and the vtable of its closure.
fn submenu_items(image: &Image, function: usize) -> Option<(usize, usize)> {
    if image.function(function).is_none_or(|(start, end)| start != function || end - start > 0x100) {
        return None;
    }
    let writes = first_match(image, function, SUBMENU_WRITES)?;
    // The base is built in the frame and copied in: `lea rcx, [out + 0x30];
    // mov r8d, size of the base; call memcpy`.
    let body = code::function(image, function)?;
    body.iter().find(|instruction| {
        instruction.code() == Code::Lea_r64_m
            && instruction.op0_register() == Register::RCX
            && !matches!(instruction.memory_base(), Register::RBP | Register::RSP | Register::RIP)
            && instruction.memory_displacement64() as usize == SUBMENU_BASE
    })?;
    let base = body
        .iter()
        .find(|instruction| instruction.code() == Code::Mov_r32_imm32 && instruction.op0_register() == Register::R8D)?
        .immediate(1) as usize;
    let size = SUBMENU_BASE + base;
    let vtable = image.rel32(writes + SUBMENU_VTABLE)?;
    let shaped = image.read_usize(vtable + 8)? == VEC && image.read_usize(vtable + 16)? == 8;
    if !shaped || !image.is_code(image.read_usize(vtable)?) {
        return None;
    }
    // The closure clones the list it keeps, by way of a jump.
    let mut lists = image.read_usize(vtable + VTABLE_CALL)?;
    if image.read(lists, 1)? == [0xe9] {
        lists = image.rel32(lists + 1)?;
    }
    strides(image, lists, size).then_some((size, vtable))
}

fn find_sites(image: &Image) -> Vec<Site> {
    let writing = image.scan(SUBMENU_WRITES).into_iter().filter_map(|site| image.function(site).map(|(start, _)| start));
    vec![unique(writing.filter(|&function| submenu_items(image, function).is_some()), "submenu constructor")]
}

fn check(image: &Image, sites: &[usize]) -> Result<(), String> {
    let &[submenu] = sites else { return Err("one site is needed".into()) };
    submenu_items(image, submenu).map(|_| ()).ok_or_else(|| "the submenu constructor changed".into())
}

unsafe fn install_constructor(image: &Image, sites: &[usize]) -> Result<(), String> {
    let changed = "the submenu constructor changed";
    let (_, at) = submenu_items(image, sites[0]).ok_or(changed)?;
    let mut vtable = [0; 6];
    for (slot, word) in vtable.iter_mut().enumerate() {
        *word = image.read_usize(at + slot * 8).ok_or(changed)?;
    }
    // SAFETY: the check found the functions to be these.
    unsafe {
        let _ = DROP.set(std::mem::transmute::<usize, DropFn>(vtable[0]));
        let _ = LISTS.set(std::mem::transmute::<usize, ListsFn>(vtable[VTABLE_CALL / 8]));
        vtable[VTABLE_CALL / 8] = lists_with_apps as *const () as usize;
        let _ = LISTS_WITH_APPS.set(vtable);
        let _ = SUBMENU.set(std::mem::transmute::<usize, SubmenuFn>(sites[0]));
    }
    Ok(())
}

/// Where an item keeps what this reads, as Phoenix's own setters write it.
#[derive(Clone, Copy, Debug)]
struct Fields {
    /// The ID in an action item.
    id: usize,
    /// The icon of an item without one.
    no_icon: u16,
}

/// The text of the `SmolStr` at `at`, `None` where there is none.
///
/// # Safety
/// `at` must be readable for 24 bytes, and hold a `SmolStr` if its tag says
/// so.
unsafe fn small_text<'a>(at: *const u8) -> Option<&'a str> {
    // SAFETY: passed on from the caller. A text of up to 23 bytes is
    // inline; a static one is its pointer and length, a shared one its
    // `Arc<str>`'s, whose text follows the counts.
    let bytes = unsafe {
        let [pointer, length] = at.add(8).cast::<[usize; 2]>().read_unaligned();
        match at.read() {
            length @ 0..=23 => std::slice::from_raw_parts(at.add(1), usize::from(length)),
            0x18 if menus::readable(pointer, length) => std::slice::from_raw_parts(pointer as *const u8, length),
            0x19 if menus::readable(pointer, length.checked_add(16)?) => {
                std::slice::from_raw_parts((pointer + 16) as *const u8, length)
            }
            _ => return None,
        }
    };
    std::str::from_utf8(bytes).ok()
}

/// `item` with this ID, by Phoenix's setter, which moves it.
pub(super) unsafe fn identified(item: &mut Item, id: &'static str) -> Item {
    let mut identified = Item([0; MAX_ITEM]);
    // SAFETY: the setter takes any item that has a base.
    unsafe { ID.get().expect("item id")(identified.0.as_mut_ptr().cast(), item.0.as_mut_ptr().cast(), id.as_ptr(), id.len()) };
    identified
}

/// A submenu of the items in `list`, which it takes.
unsafe fn submenu(make: SubmenuFn, label: &'static str, mut list: [usize; 3], id: &'static str) -> Item {
    let mut item = Item([0; MAX_ITEM]);
    let mut label = SharedString::from_static(label);
    // SAFETY: the checked constructor, which moves both into `item`.
    unsafe {
        make(item.0.as_mut_ptr().cast(), &raw mut label, &raw mut list);
        item.0.as_mut_ptr().cast::<usize>().write(LISTED_BY_ITSELF);
        identified(&mut item, id)
    }
}

/// Learns [`Fields`] from an item and a submenu made for it: the ID's place
/// is the one that reads as the ID they were given.
unsafe fn learn(make: SubmenuFn) -> Option<Fields> {
    // Each gets an ID of its own: `make` builds the submenu's base on the
    // stack without zeroing `None` fields' payloads, so reusing the action
    // item's ID can leave a stale copy inside an empty field (at +0xd8 in
    // 2.0.102223).
    const ACTION_ID: &str = "protoncord-action-id";
    const SUBMENU_ID: &str = "protoncord-submenu-id";
    let layout = layout();
    let mut action = Item([0; MAX_ITEM]);
    let mut label = SharedString::from_static("");
    let place = |item: &Item, want: &str| {
        let size = layout.size.saturating_sub(24);
        // SAFETY: inside the item; its other texts are inline or static.
        let mut places = (0x20..=size).step_by(8).filter(|&at| {
            item.0[at] == want.len() as u8 && unsafe { small_text(item.0.as_ptr().add(at)) } == Some(want)
        });
        places.next().filter(|_| places.next().is_none())
    };
    // SAFETY: as in `add_item`. Neither is ever given to Phoenix or dropped,
    // so the action's closure is never read.
    unsafe {
        let pointer = action.0.as_mut_ptr();
        pointer.cast::<[usize; 4]>().write([2, 0, 0, 0]);
        BASE.get()?(pointer.add(0x20).cast(), &raw mut label, 0, 0);
        let no_icon = pointer.add(layout.icon).cast::<u16>().read_unaligned();
        let id = place(&identified(&mut action, ACTION_ID), ACTION_ID)?;
        let submenu = submenu(make, "", [0, 8, 0], SUBMENU_ID);
        let shifted = submenu.0.as_ptr().add(layout.icon + SUBMENU_SHIFT).cast::<u16>().read_unaligned();
        (place(&submenu, SUBMENU_ID)? == id + SUBMENU_SHIFT && shifted == no_icon).then_some(Fields { id, no_icon })
    }
}

fn fields(make: SubmenuFn) -> Option<Fields> {
    static FIELDS: OnceLock<Option<Fields>> = OnceLock::new();
    *FIELDS.get_or_init(|| {
        // SAFETY: a menu was built, so the plan's functions are Phoenix's.
        let fields = unsafe { learn(make) };
        if fields.is_none() {
            crate::log("menus", "WARN", "menu items changed: menus stay as Phoenix orders them");
        }
        fields
    })
}

/// Phoenix's icon of three dots, by its name, as `translate_icon`.
fn more_icon() -> Option<u16> {
    static ICON: OnceLock<Option<u16>> = OnceLock::new();
    *ICON.get_or_init(|| {
        let copy = crate::composer::icon_name(COPY_TEXT_ICON);
        copy.filter(|name| name.starts_with("Copy")).and_then(|_| crate::composer::icon_id("MoreHorizontal"))
    })
}

/// What the native item at `item` is.
///
/// # Safety
/// `item` must be a built native menu item.
unsafe fn entry(item: *const u8, fields: Fields) -> Entry {
    // SAFETY: an item starts with its variant; those with a base have the
    // ID where it was learned.
    unsafe {
        let base = match item.cast::<usize>().read() {
            2 => 0,
            0 | 1 => SUBMENU_SHIFT,
            SEPARATOR => return Entry::Line,
            5 => return Entry::Title,
            _ => return Entry::Custom,
        };
        Entry::Item(small_text(item.add(fields.id + base)).map(str::to_owned))
    }
}

/// The IDs in the finished menu in `list`, if this build's items are known.
///
/// # Safety
/// `list` must be the `Vec` of native items a menu's builder returned.
pub(super) unsafe fn ids(list: Ptr) -> Option<Vec<Option<String>>> {
    let fields = fields(*SUBMENU.get()?)?;
    // SAFETY: passed on from the caller.
    let (pointer, length) = unsafe { item_list(list) }?;
    let ids = (0..length).map(|index| match unsafe { entry((pointer + index * layout().size) as *const u8, fields) } {
        Entry::Item(id) => id,
        _ => None,
    });
    Some(ids.collect())
}

/// The item of a list with just one, which is then dropped without it.
///
/// # Safety
/// `list` must be a `Vec` of native items, which this takes.
pub(super) unsafe fn take_only(list: &mut [usize; 3]) -> Option<Item> {
    let drop = DROP.get()?;
    // SAFETY: passed on from the caller. An item is moved by copying its
    // bytes; the list then drops its buffer alone.
    unsafe {
        let only = item_list((&raw mut *list).cast()).filter(|&(_, length)| length == 1).map(|(pointer, _)| {
            let mut item = Item([0; MAX_ITEM]);
            std::ptr::copy_nonoverlapping(pointer as *const u8, item.0.as_mut_ptr(), layout().size);
            list[2] = 0;
            item
        });
        drop(list);
        only
    }
}

/// Memory of Phoenix's allocator, for what Phoenix will free.
pub(super) fn room(size: usize) -> Option<*mut u8> {
    #[cfg(test)]
    // SAFETY: neither empty nor oddly sized. No test has it freed.
    return Some(unsafe { std::alloc::alloc(std::alloc::Layout::from_size_align(size, 8).ok()?) });
    #[cfg(not(test))]
    settings::phoenix_alloc(size)
}

/// Drops an item left out of its menu, as Phoenix drops a list of items.
unsafe fn discard(item: &Item) {
    let size = layout().size;
    if let Some((drop, buffer)) = DROP.get().zip(room(size)) {
        // SAFETY: a `Vec` of the one item, in a buffer of Phoenix's.
        unsafe {
            std::ptr::copy_nonoverlapping(item.0.as_ptr(), buffer, size);
            drop(&mut [1, buffer as usize, 1]);
        }
    }
}

thread_local! {
    /// The Apps left out of the last menu whose apps Phoenix did not know,
    /// until the menu's submenu is listed.
    static UNKNOWN_APPS: RefCell<Option<Item>> = const { RefCell::new(None) };
}

/// Lists the host's submenu, which Phoenix does as the menu opens. It would
/// have listed the Apps left out then too, and so fetched what is in it:
/// that is done here, so that the next menu knows.
unsafe extern "C" fn lists_with_apps(out: Ptr, closure: Ptr, context: usize, rest: usize) -> Ptr {
    // SAFETY: the closure's own function, called as Phoenix called this.
    let listed = unsafe { LISTS.get().expect("submenu's list")(out, closure, context, rest) };
    let _ = std::panic::catch_unwind(|| {
        let Some(apps) = UNKNOWN_APPS.take() else { return };
        // SAFETY: Phoenix's Apps, listed by itself like the host's submenu
        // and so with the same arguments, then dropped with its list.
        unsafe {
            let [_, rc, vtable] = apps.0.as_ptr().cast::<[usize; 3]>().read();
            let lists: ListsFn = std::mem::transmute(((vtable + VTABLE_CALL) as *const usize).read());
            let mut apps_list = [0usize, 8, 0];
            lists((&raw mut apps_list).cast(), (rc + 16) as Ptr, context, rest);
            DROP.get().expect("list's drop")(&raw mut apps_list);
            discard(&apps);
        }
    });
    listed
}

/// Arranges the finished menu in `list`, if this build's submenus are known
/// and the menu has anything to arrange.
///
/// # Safety
/// `list` must be the `Vec` of native items a menu's builder returned, on
/// Phoenix's UI thread.
pub(super) unsafe fn arrange(list: Ptr, menu: Menu) {
    // SAFETY: passed on from the caller.
    let _ = std::panic::catch_unwind(|| unsafe { arrange_now(list, menu) });
}

unsafe fn arrange_now(list: Ptr, menu: Menu) -> Option<()> {
    let make = *SUBMENU.get()?;
    let append = *APPEND.get()?;
    let fields = fields(make)?;
    let layout = layout();
    // SAFETY: passed on from the caller.
    let (pointer, length) = unsafe { item_list(list) }?;
    let item = |index: usize| (pointer + index * layout.size) as *const u8;
    let mut unknown = None;
    let read = |index: usize| {
        // SAFETY: every index is below the list's length.
        let holds = unsafe { apps::holds(item(index)) };
        if holds == Some(Holds::Unknown) {
            unknown = Some(index);
        }
        match holds {
            Some(Holds::Apps) => Entry::Item(Some(order::APPS.to_owned())),
            Some(_) => Entry::LeftOut,
            // SAFETY: as above.
            None => order::wanted(menu, unsafe { entry(item(index), fields) }),
        }
    };
    let mut entries: Vec<Entry> = (0..length).map(read).collect();
    let mut order = order::order(menu, &entries)?;
    // Only the host's submenu can have Phoenix fetch what is in Apps.
    if order.folded.is_empty()
        && let Some(index) = unknown.take()
    {
        entries[index] = Entry::Item(Some(order::APPS.to_owned()));
        order = order::order(menu, &entries)?;
    }
    note(menu, &entries, &order);
    let folded = match order.folded.len() {
        0 => None,
        count => Some((room(count * layout.size)?, count)),
    };
    // SAFETY: as above. Phoenix moves an item by copying its bytes; all are
    // lifted out here, the list is emptied without dropping them, and
    // `order` names each once. The lines have nothing to drop.
    unsafe {
        let mut lifted: Vec<Item> = (0..length)
            .map(|index| {
                let mut lifted = Item([0; MAX_ITEM]);
                std::ptr::copy_nonoverlapping(item(index), lifted.0.as_mut_ptr(), layout.size);
                lifted
            })
            .collect();
        let has_icon = |item: &Item| {
            item.0.as_ptr().cast::<usize>().read() == 2
                && item.0.as_ptr().add(layout.icon).cast::<u16>().read_unaligned() != fields.no_icon
        };
        let icon = more_icon().filter(|_| lifted.iter().any(has_icon));
        let mut line = Item([0; MAX_ITEM]);
        line.0.as_mut_ptr().cast::<usize>().write(SEPARATOR);

        let mut waits = None;
        let more = folded.map(|(buffer, count)| {
            for (at, place) in order.folded.iter().enumerate() {
                let from = match place {
                    Place::Line => &line,
                    Place::Entry(index) => &lifted[*index],
                };
                std::ptr::copy_nonoverlapping(from.0.as_ptr(), buffer.add(at * layout.size), layout.size);
            }
            let mut more = submenu(make, order.label, [count, buffer as usize, count], order::MORE);
            let lists_itself = |index: &usize| lifted[*index].0.as_ptr().cast::<usize>().read() == LISTED_BY_ITSELF;
            if let Some(index) = unknown.filter(lists_itself)
                && let Some(vtable) = LISTS_WITH_APPS.get()
            {
                more.0.as_mut_ptr().cast::<usize>().add(2).write(vtable.as_ptr() as usize);
                let mut kept = Item([0; MAX_ITEM]);
                std::mem::swap(&mut kept, &mut lifted[index]);
                if let Some(before) = UNKNOWN_APPS.replace(Some(kept)) {
                    discard(&before);
                }
                waits = Some(index);
            }
            if let Some(icon) = icon {
                more.0.as_mut_ptr().add(layout.icon + SUBMENU_SHIFT).cast::<u16>().write_unaligned(icon);
            }
            more
        });
        for (index, _) in entries.iter().enumerate().filter(|(_, entry)| **entry == Entry::LeftOut) {
            if waits != Some(index) {
                discard(&lifted[index]);
            }
        }
        list.cast::<usize>().add(2).write(0);
        for place in &order.front {
            let from = match place {
                Place::Line => &mut line,
                Place::Entry(index) => &mut lifted[*index],
            };
            append(list, from.0.as_mut_ptr().cast());
        }
        if let Some(mut more) = more {
            append(list, more.0.as_mut_ptr().cast());
        }
    }
    Some(())
}

/// The most orders written to the log in a run.
const MOST_NOTES: usize = 16;

/// Writes each order to the log the first time a menu is given it, so what
/// a new Phoenix adds to its menus can be seen there.
fn note(menu: Menu, entries: &[Entry], order: &Order) {
    static SEEN: Mutex<Vec<String>> = Mutex::new(Vec::new());
    let write = |places: &[Place]| {
        let words = places.iter().map(|place| match place {
            Place::Line => "-".to_owned(),
            Place::Entry(index) => match &entries[*index] {
                Entry::Item(Some(id)) => without_numbers(id),
                Entry::Item(None) => "?".into(),
                Entry::Title => "#".into(),
                Entry::Line | Entry::Custom | Entry::LeftOut => "*".into(),
            },
        });
        words.collect::<Vec<_>>().join(" ")
    };
    let text = format!("{menu:?} menu: {} > {}: {}", write(&order.front), order.label, write(&order.folded));
    let mut seen = SEEN.lock().unwrap_or_else(PoisonError::into_inner);
    if seen.len() < MOST_NOTES && !seen.contains(&text) {
        crate::log("menus", "INFO", &text);
        seen.push(text);
    }
}

/// An item's ID without the user, channel or role in it.
fn without_numbers(id: &str) -> String {
    let named = id.split('-').map(|word| if word.len() > 4 && word.bytes().all(|byte| byte.is_ascii_digit()) { "n" } else { word });
    named.collect::<Vec<_>>().join("-")
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    fn sites(image: &Image) -> Result<Vec<usize>, String> {
        let sites = find_sites(image).into_iter().collect::<Result<Vec<_>, _>>()?;
        check(image, &sites)?;
        Ok(sites)
    }

    /// The first build with a constructor that takes any list. The menus of
    /// those before it stay as Phoenix orders them.
    const SINCE: [u64; 3] = [2, 0, 101989];

    pub(crate) fn orders_menus(path: &std::path::Path) -> bool {
        crate::message_limit::tests::version(path)
            .map_or_else(|| !path.ends_with("DiscordDevelopment.exe"), |version| version >= SINCE)
    }

    #[test]
    fn finds_submenus_on_every_windows_build() {
        for path in crate::windows_builds() {
            let image = Image::open(&path, None).unwrap();
            let name = path.display();
            match sites(&image) {
                Ok(sites) => eprintln!("{name}: {:x?}", sites.iter().map(|site| site - image.base()).collect::<Vec<_>>()),
                Err(error) => {
                    eprintln!("{name}: {error}");
                    assert!(!orders_menus(&path), "{name}: {error}");
                }
            }
        }
    }

    #[test]
    fn a_noted_id_names_nobody() {
        assert_eq!(without_numbers("edit-channel-1152921504606846977"), "edit-channel-n");
        assert_eq!(without_numbers("devmode-copy-id-0"), "devmode-copy-id-0");
    }

    /// What was asked to list its apps, by the context it was given.
    static LISTED: Mutex<Vec<usize>> = Mutex::new(Vec::new());

    unsafe extern "C" fn lists_apps(out: Ptr, _: Ptr, context: usize, _: usize) -> Ptr {
        LISTED.lock().unwrap().push(context);
        // SAFETY: the list its caller reads, of nothing.
        unsafe { out.cast::<[usize; 3]>().write([0, 8, 0]) };
        out
    }

    unsafe extern "C" fn keeps(_: *mut u8) {
        panic!("a closure that is still used was dropped");
    }

    /// An action item, whose closure has `counts` for its `Rc`.
    unsafe fn action(id: &'static str, counts: &'static mut [usize; 3]) -> Item {
        let mut item = Item([0; MAX_ITEM]);
        let mut label = SharedString::from_static("An item");
        // SAFETY: as in `add_item`; the closure is never called.
        unsafe {
            let pointer = item.0.as_mut_ptr();
            pointer.cast::<[usize; 4]>().write([2, 0, counts.as_mut_ptr() as usize, &raw const VTABLE as usize]);
            BASE.get().unwrap()(pointer.add(0x20).cast(), &raw mut label, 0, 0);
            identified(&mut item, id)
        }
    }

    /// The host object of a person's menu, with a DM open.
    #[unsafe(naked)]
    unsafe extern "C" fn opened() {
        std::arch::naked_asm!("mov eax, 1", "mov edx, 42", "ret")
    }

    unsafe extern "C" fn makes(out: *mut [usize; 3], object: usize, request: *mut [usize; 32]) -> Ptr {
        // SAFETY: called by `mention`, as Phoenix's builder calls it.
        unsafe {
            let [kind, named, channel, capacity, text, length] = request.cast::<[usize; 6]>().read();
            let text = std::slice::from_raw_parts(text as *const u8, length);
            assert_eq!((kind, named, channel, capacity, text), (6, 1, 42, 5, &b"<@77>"[..]));
            assert_eq!((object as *const usize).read(), 0x1234);
            let buffer = room(layout().size).unwrap();
            let item = action("made", Box::leak(Box::new([1, 1, 0])));
            std::ptr::copy_nonoverlapping(item.0.as_ptr(), buffer, layout().size);
            out.write([1, buffer as usize, 1]);
        }
        out.cast()
    }

    /// Phoenix's own functions, run from its image: items are built, the
    /// menu arranged, and the submenu asked for its list as Phoenix asks.
    #[test]
    #[ignore = "changes the mapped Phoenix other tests read; run it alone with --ignored"]
    fn phoenix_lists_what_was_folded() {
        type Alloc = unsafe extern "C" fn(usize, usize) -> *mut u8;
        unsafe extern "C" fn alloc(size: usize, align: usize) -> *mut u8 {
            // SAFETY: a size and alignment of Phoenix's; nothing here is freed.
            unsafe { std::alloc::alloc(std::alloc::Layout::from_size_align(size, align).unwrap()) }
        }
        let newest = crate::windows_builds()
            .into_iter()
            .filter(|path| orders_menus(path))
            .max_by_key(|path| crate::message_limit::tests::version(path));
        let Some(path) = newest else { return eprintln!("no Phoenix to run here") };
        let image = Image::map(&path).unwrap();
        let found = sites(&image).unwrap();
        let all = crate::sites::Sites::find(&image, crate::startup::UiFeatures { messaging: true, translation: true, theme: true });
        let others = [&all.menu_user, &all.menu_channel, &all.menu_guild, &all.menu_role, &all.menu_profile_role];
        let plan = plan(&image, &all.translation_menu, &all.translation_content, &all.translation_row, others).unwrap();
        // The constructor boxes the list with Phoenix's allocator, which is
        // not running: this process's stands in.
        let boxes = code::call_targets(&image, found[0]).unwrap()[1];
        let allocator = code::call_targets(&image, boxes).unwrap()[1];
        let as_alloc: Alloc = alloc;
        // SAFETY: nothing runs in the mapped image but what is called here:
        // the functions the plan and the check found.
        unsafe {
            // mov rax, alloc; jmp rax
            let address = (as_alloc as usize).to_le_bytes();
            image.patch(allocator, &[&[0x48, 0xb8][..], &address, &[0xff, 0xe0]].concat()).unwrap();
            // The function after it frees. Here nothing is: ret.
            let (_, end) = image.function(allocator).unwrap();
            let free = (end..end + 0x80).find(|&at| image.function(at).is_some_and(|(start, _)| start == at)).unwrap();
            image.patch(free, &[0xc3]).unwrap();
            install_constructor(&image, &found).unwrap();
            let _ = BASE.set(std::mem::transmute::<usize, BaseFn>(plan.item_base));
            let _ = ID.set(std::mem::transmute::<usize, IdFn>(plan.item_id));
            let _ = LAYOUT.set(plan.layout);
            let _ = APPEND.set(push_inlined as AppendFn);
        }
        let size = plan.layout.size;
        let ids = [
            "add-reaction", "-", "reply", "forward", "thread", "-", "copy-text", "pin", "-", "copy-native-link", "open-native-link", "-",
            "apps", "an-id-too-long-to-be-kept-inside-the-item", "report",
        ];
        const ROOM: usize = 32;
        // SAFETY: as above; the list has room for more than the menu needs.
        unsafe {
            let clicked = Arc::new(());
            let buffer = alloc(ROOM * size, 8);
            let mut list = [ROOM, buffer as usize, 0];
            let list = (&raw mut list).cast::<c_void>();
            for (at, id) in ids.into_iter().enumerate() {
                let mut item = Item([0; MAX_ITEM]);
                if id == "-" {
                    item.0.as_mut_ptr().cast::<usize>().write(SEPARATOR);
                } else {
                    item = action(id, Box::leak(Box::new([1, 1, at])));
                    if id == "add-reaction" {
                        // Left out, so its closure is one that can be dropped.
                        let clicked = Arc::clone(&clicked);
                        let on_click: OnClick = Box::new(move || drop(Arc::clone(&clicked)));
                        let callback = Box::leak(Box::new(MenuCallback { strong: 1, weak: 1, on_click }));
                        item.0.as_mut_ptr().cast::<usize>().add(2).write(&raw mut *callback as usize);
                    }
                }
                push_inlined(list, item.0.as_mut_ptr().cast());
            }
            assert_eq!(Arc::strong_count(&clicked), 2);
            arrange_now(list, Menu::Message).expect("arranged");
            assert_eq!(Arc::strong_count(&clicked), 1, "Phoenix dropped what was left out, once");

            let fields = fields(*SUBMENU.get().unwrap()).unwrap();
            let read = |list: Ptr| {
                let (pointer, length) = item_list(list).expect("a list of items");
                let items = (0..length).map(|index| (pointer + index * size) as *const u8);
                let ids = items.clone().map(|item| match entry(item, fields) {
                    Entry::Line => "-".to_owned(),
                    Entry::Item(Some(id)) => id,
                    other => panic!("{other:?}"),
                });
                (ids.collect::<Vec<_>>().join(" "), items.last().unwrap())
            };
            let (front, more) = read(list);
            assert_eq!(front, "copy-native-link open-native-link - apps protoncord-more");
            // The submenu's closure, called as `dyn Fn() -> Vec<Item>` is.
            let [variant, rc, vtable, own_click] = more.cast::<[usize; 4]>().read();
            // Listing any other kind here would update the Workspace twice.
            assert_eq!((variant, own_click), (LISTED_BY_ITSELF, 2));
            let lists: unsafe extern "C" fn(Ptr, usize) -> Ptr =
                std::mem::transmute(((vtable + VTABLE_CALL) as *const usize).read());
            for _ in 0..2 {
                let mut listed = [0usize; 3];
                lists((&raw mut listed).cast(), rc + 16);
                let (ids, _) = read((&raw mut listed).cast());
                assert_eq!(ids, "reply forward thread - copy-text pin - an-id-too-long-to-be-kept-inside-the-item report");
            }
            // The items listed are clones that share their closures.
            let (pointer, _) = item_list(list).unwrap();
            assert_eq!((pointer as *const usize).read(), 2);

            // A message's Apps with apps, without any, and not known.
            let nothing: usize = 0;
            let vtable = Box::leak(Box::new([keeps as usize, 24, 8, nothing, nothing, lists_apps as usize]));
            apps::tests::stand_in(lists_apps as usize);
            for (answer, shown) in [(5, true), (0, false), (usize::MAX, false)] {
                let [answer, channel, kind] = apps::tests::closure(answer);
                let closure = Box::leak(Box::new([2usize, 1, answer, channel, kind]));
                let mut menu = [ROOM, alloc(ROOM * size, 8) as usize, 0];
                let menu = (&raw mut menu).cast::<c_void>();
                for id in ["reply", "copy-text", "apps", "pin", "tts", "copy-id"] {
                    let mut item = action(id, Box::leak(Box::new([1, 1, 0])));
                    if id == "apps" {
                        item = submenu(*SUBMENU.get().unwrap(), "Apps", [0, 8, 0], order::MORE);
                        let words = item.0.as_mut_ptr().cast::<usize>();
                        words.add(1).write(closure.as_ptr() as usize);
                        words.add(2).write(vtable.as_ptr() as usize);
                        item = identified(&mut item, id);
                    }
                    push_inlined(menu, item.0.as_mut_ptr().cast());
                }
                arrange_now(menu, Menu::Message).expect("arranged");
                let (front, more) = read(menu);
                let apps = if shown { "apps " } else { "" };
                assert_eq!(front, format!("reply copy-text - {apps}protoncord-more"));
                // Phoenix lists the submenu as the menu opens, twice here.
                let [_, rc, vtable] = more.cast::<[usize; 3]>().read();
                let lists: ListsFn = std::mem::transmute(((vtable + VTABLE_CALL) as *const usize).read());
                for _ in 0..2 {
                    let mut listed = [0usize; 3];
                    lists((&raw mut listed).cast(), (rc + 16) as Ptr, answer, 0);
                    assert_eq!(read((&raw mut listed).cast()).0, "pin tts copy-id");
                }
                // Left out, it is dropped, once it was listed if it has to be.
                assert_eq!(closure[0], if shown { 2 } else { 1 }, "{answer}");
                assert_eq!(*LISTED.lock().unwrap(), if answer == usize::MAX { vec![answer] } else { Vec::new() });
            }

            // Mention, asked of the object a person's menu was given.
            let mut host = [opened as usize; 15];
            [host[1], host[2], host[14]] = [16, 8, makes as usize];
            mention::tests::anywhere();
            for (ids, arranged) in [
                (&["user-profile", "close-dm", "note"][..], "user-profile row-mention close-dm note"),
                (&["row-user-profile", "row-mention"], "row-user-profile row-mention"),
                (&["close-dm"], "close-dm"),
            ] {
                let mut menu = [ROOM, alloc(ROOM * size, 8) as usize, 0];
                let menu = (&raw mut menu).cast::<c_void>();
                for id in ids {
                    push_inlined(menu, action(id, Box::leak(Box::new([1, 1, 0]))).0.as_mut_ptr().cast());
                }
                let object = [0x1234usize, 0];
                let _ = mention::add_to(menu, 77, (object.as_ptr() as usize, host.as_ptr() as usize), |channel| channel == 42);
                assert_eq!(read(menu).0, arranged);
            }
        }
    }
}
