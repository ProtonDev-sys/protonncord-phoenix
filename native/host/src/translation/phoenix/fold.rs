//! Puts a built native menu in the order `menus::order` gives it, with what
//! is rarely used in a submenu of Phoenix's own at the end.
//!
//! A submenu is an item too: variant 0 or 1, then the `Rc<dyn Fn() ->
//! Vec<Item>>` that lists it, and its base 0x10 further on than an action
//! item's. Phoenix makes one of a list with `fn(out, &mut label, &mut
//! Vec<Item>) -> out`, which boxes the list into a closure that clones it.
//!
//! Phoenix shows a submenu in a submenu and no deeper: the function that
//! makes an open menu's rows, `fn(out, items, len, path, path_len, depth,
//! state)`, leaves out submenus at a depth of 2 and more. An app's commands
//! are that deep already (Apps, the app), so once Apps is itself in a
//! submenu the rows are made for one depth less.

use super::*;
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
/// A list is a `Vec`: what the submenu's closure keeps.
const VEC: usize = 0x18;
/// `call` in a `dyn Fn` vtable, after drop, size, alignment, `call_once`
/// and `call_mut`.
const VTABLE_CALL: usize = 0x28;

/// `cmp depth, 1; jbe; cmp dword [item], 2; jb`: a submenu at a depth of 2
/// or more is passed over.
const ROWS_DEPTH: Pattern = Pattern::new("49 83 FE 01 76 09 83 3A 02 0F 82");
/// Its prologue: eight pushes and `sub rsp, frame`.
const ROWS_ENTRY: Pattern = Pattern::new("55 41 57 41 56 41 55 41 54 56 57 53 48 81 EC ?? ?? 00 00");

pub(crate) const TWEAK: Tweak = Tweak {
    title: "Short menus",
    sites: &["menu_submenu", "menu_rows"],
    find: find_sites,
    check,
    install: install_hooks,
};

pub(crate) const PATTERNS: [Pattern; 2] = [SUBMENU_WRITES, ROWS_DEPTH];

type SubmenuFn = unsafe extern "C" fn(Ptr, *mut SharedString, *mut [usize; 3]) -> Ptr;
static SUBMENU: OnceLock<SubmenuFn> = OnceLock::new();
type RowsFn = unsafe extern "C" fn(Ptr, Ptr, usize, Ptr, usize, usize, Ptr) -> Ptr;
static ROWS: OnceLock<RowsFn> = OnceLock::new();

/// Whether `function` multiplies by `size`, as what walks a list of items
/// of that size does.
fn strides(image: &Image, function: usize, size: usize) -> bool {
    code::function(image, function).is_some_and(|body| {
        body.iter()
            .any(|instruction| instruction.code() == Code::Imul_r64_rm64_imm32 && instruction.immediate(2) as usize == size)
    })
}

/// The size of the items `function` makes, if it makes a submenu of a list
/// of them (see `SUBMENU_WRITES`).
fn submenu_item_size(image: &Image, function: usize) -> Option<usize> {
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
    if image.read_usize(vtable + 8)? != VEC || image.read_usize(vtable + 16)? != 8 {
        return None;
    }
    // The closure clones the list it keeps, by way of a jump.
    let mut lists = image.read_usize(vtable + VTABLE_CALL)?;
    if image.read(lists, 1)? == [0xe9] {
        lists = image.rel32(lists + 1)?;
    }
    strides(image, lists, size).then_some(size)
}

/// Whether `function` makes a menu's rows and is given the depth sixth.
fn makes_rows(image: &Image, function: usize) -> bool {
    let frame = at(image, function, ROWS_ENTRY).then(|| image.read_u32(function + 15)).flatten();
    let (Some(frame), Some(body)) = (frame, code::function(image, function)) else { return false };
    let Some(test) = first_match(image, function, ROWS_DEPTH) else { return false };
    // `lea rbp, [rsp + 0x80]` after the pushes and the frame: the sixth
    // argument is 0x30 above the return address.
    let sixth = (frame as usize + 0x40 + 0x30).wrapping_sub(0x80);
    let loads: Vec<_> = body
        .iter()
        .take_while(|instruction| (instruction.ip() as usize) < test)
        .filter(|instruction| instruction.op0_kind() == OpKind::Register && instruction.op0_register().full_register() == Register::R14)
        .filter(|instruction| instruction.mnemonic() != iced_x86::Mnemonic::Push)
        .collect();
    matches!(loads[..], [load] if load.code() == Code::Mov_r64_rm64 && code::displacement(load, Register::RBP) == Some(sixth))
}

fn containing(image: &Image, pattern: Pattern) -> impl Iterator<Item = usize> {
    image.scan(pattern).into_iter().filter_map(|site| image.function(site).map(|(start, _)| start))
}

fn find_sites(image: &Image) -> Vec<Site> {
    vec![
        unique(containing(image, SUBMENU_WRITES).filter(|&function| submenu_item_size(image, function).is_some()), "submenu constructor"),
        unique(containing(image, ROWS_DEPTH).filter(|&function| makes_rows(image, function)), "menu rows"),
    ]
}

fn check(image: &Image, sites: &[usize]) -> Result<(), String> {
    let &[submenu, rows] = sites else { return Err("two sites are needed".into()) };
    let size = submenu_item_size(image, submenu).ok_or("the submenu constructor changed")?;
    if !makes_rows(image, rows) || !strides(image, rows, size) {
        return Err("a menu's rows changed".into());
    }
    Ok(())
}

unsafe fn install_hooks(image: &Image, sites: &[usize]) -> Result<(), String> {
    // SAFETY: the caller guarantees no thread runs the function, which the
    // check found to be this one.
    unsafe {
        let original = protoncord_hook::hook(image, sites[1], protoncord_hook::detour!(rows, 7))?;
        let _ = ROWS.set(std::mem::transmute::<usize, RowsFn>(original));
        let _ = SUBMENU.set(std::mem::transmute::<usize, SubmenuFn>(sites[0]));
    }
    Ok(())
}

/// A menu's rows, with submenus one level deeper than Phoenix has them.
unsafe extern "C" fn rows(out: Ptr, items: Ptr, len: usize, path: Ptr, path_len: usize, depth: usize, state: Ptr) -> Ptr {
    // SAFETY: Phoenix's own call; it only compares the depth.
    unsafe { ROWS.get().expect("menu rows original")(out, items, len, path, path_len, depth.saturating_sub(1), state) }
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
unsafe fn identified(item: &mut Item, id: &'static str) -> Item {
    let mut identified = Item([0; MAX_ITEM]);
    // SAFETY: the setter takes any item that has a base.
    unsafe { ID.get().expect("item id")(identified.0.as_mut_ptr().cast(), item.0.as_mut_ptr().cast(), id.as_ptr(), id.len()) };
    identified
}

/// A submenu of the items in `list`, which it takes.
unsafe fn submenu(make: SubmenuFn, label: &'static str, mut list: [usize; 3]) -> Item {
    let mut item = Item([0; MAX_ITEM]);
    let mut label = SharedString::from_static(label);
    // SAFETY: the checked constructor, which moves both into `item`.
    unsafe {
        make(item.0.as_mut_ptr().cast(), &raw mut label, &raw mut list);
        identified(&mut item, order::MORE)
    }
}

/// Learns [`Fields`] from an item and a submenu made for it: the ID's place
/// is the one that reads as the ID they were given.
unsafe fn learn(make: SubmenuFn) -> Option<Fields> {
    let layout = layout();
    let mut action = Item([0; MAX_ITEM]);
    let mut label = SharedString::from_static("");
    let place = |item: &Item| {
        let size = layout.size.saturating_sub(24);
        // SAFETY: inside the item; its other texts are inline or static.
        let mut places = (0x20..=size).step_by(8).filter(|&at| {
            item.0[at] == order::MORE.len() as u8 && unsafe { small_text(item.0.as_ptr().add(at)) } == Some(order::MORE)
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
        let id = place(&identified(&mut action, order::MORE))?;
        let submenu = submenu(make, "", [0, 8, 0]);
        let shifted = submenu.0.as_ptr().add(layout.icon + SUBMENU_SHIFT).cast::<u16>().read_unaligned();
        (place(&submenu)? == id + SUBMENU_SHIFT && shifted == no_icon).then_some(Fields { id, no_icon })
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

/// Arranges the finished menu in `list`, if this build's submenus are known
/// and the menu has anything to arrange.
///
/// # Safety
/// `list` must be the `Vec` of native items a menu's builder returned, on
/// Phoenix's UI thread.
pub(super) unsafe fn arrange(list: Ptr, menu: Menu) {
    // SAFETY: passed on from the caller.
    let _ = std::panic::catch_unwind(|| unsafe { arrange_with(list, menu, settings::phoenix_alloc) });
}

unsafe fn arrange_with(list: Ptr, menu: Menu, alloc: impl Fn(usize) -> Option<*mut u8>) -> Option<()> {
    let make = *SUBMENU.get()?;
    let append = *APPEND.get()?;
    let fields = fields(make)?;
    let layout = layout();
    // SAFETY: passed on from the caller.
    let (pointer, length) = unsafe { item_list(list) }?;
    let item = |index: usize| (pointer + index * layout.size) as *const u8;
    // SAFETY: every index is below the list's length.
    let entries: Vec<Entry> = (0..length).map(|index| unsafe { entry(item(index), fields) }).collect();
    let order = order::order(menu, &entries)?;
    note(menu, &entries, &order);
    let folded = match order.folded.len() {
        0 => None,
        count => Some((alloc(count * layout.size)?, count)),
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

        let more = folded.map(|(buffer, count)| {
            for (at, place) in order.folded.iter().enumerate() {
                let from = match place {
                    Place::Line => &line,
                    Place::Entry(index) => &lifted[*index],
                };
                std::ptr::copy_nonoverlapping(from.0.as_ptr(), buffer.add(at * layout.size), layout.size);
            }
            let mut more = submenu(make, order.label, [count, buffer as usize, count]);
            if let Some(icon) = icon {
                more.0.as_mut_ptr().add(layout.icon + SUBMENU_SHIFT).cast::<u16>().write_unaligned(icon);
            }
            more
        });
        list.cast::<usize>().add(2).write(0);
        for place in &order.front {
            let from = match place {
                Place::Line => &mut line,
                Place::Entry(index) => &mut lifted[*index],
            };
            append(list, from.0.as_mut_ptr().cast());
        }
        if let Some(mut more) = more {
            append(list, line.0.as_mut_ptr().cast());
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
                Entry::Line | Entry::Custom => "*".into(),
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
            install_hooks(&image, &found).unwrap();
            let _ = BASE.set(std::mem::transmute::<usize, BaseFn>(plan.item_base));
            let _ = ID.set(std::mem::transmute::<usize, IdFn>(plan.item_id));
            let _ = LAYOUT.set(plan.layout);
            let _ = APPEND.set(push_inlined as AppendFn);
        }
        let size = plan.layout.size;
        let ids = [
            "add-reaction", "-", "reply", "forward", "thread", "-", "copy-text", "pin", "-", "copy-native-link", "open-native-link", "-",
            "an-id-too-long-to-be-kept-inside-the-item", "report",
        ];
        const ROOM: usize = 32;
        // SAFETY: as above; the list has room for more than the menu needs.
        unsafe {
            let buffer = alloc(ROOM * size, 8);
            let mut list = [ROOM, buffer as usize, 0];
            let list = (&raw mut list).cast::<c_void>();
            for (at, id) in ids.into_iter().enumerate() {
                let mut item = Item([0; MAX_ITEM]);
                let pointer = item.0.as_mut_ptr();
                if id == "-" {
                    pointer.cast::<usize>().write(SEPARATOR);
                } else {
                    let rc = Box::leak(Box::new([1usize, 1, at])).as_ptr() as usize;
                    pointer.cast::<[usize; 4]>().write([2, 0, rc, &raw const VTABLE as usize]);
                    let mut label = SharedString::from_static("An item");
                    BASE.get().unwrap()(pointer.add(0x20).cast(), &raw mut label, 0, 0);
                    item = identified(&mut item, id);
                }
                push_inlined(list, item.0.as_mut_ptr().cast());
            }
            arrange_with(list, Menu::Message, |size| Some(alloc(size, 8))).expect("arranged");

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
            assert_eq!(front, "copy-native-link open-native-link - protoncord-more");
            // The submenu's closure, called as `dyn Fn() -> Vec<Item>` is.
            let [variant, rc, vtable, own_click] = more.cast::<[usize; 4]>().read();
            assert!(variant == 0 && own_click == 2);
            let lists: unsafe extern "C" fn(Ptr, usize) -> Ptr =
                std::mem::transmute(((vtable + VTABLE_CALL) as *const usize).read());
            for _ in 0..2 {
                let mut listed = [0usize; 3];
                lists((&raw mut listed).cast(), rc + 16);
                let (ids, _) = read((&raw mut listed).cast());
                assert_eq!(ids, "add-reaction - reply forward thread - copy-text pin - an-id-too-long-to-be-kept-inside-the-item report");
            }
            // The items listed are clones that share their closures.
            let (pointer, _) = item_list(list).unwrap();
            assert_eq!((pointer as *const usize).read(), 2);
        }
    }
}
