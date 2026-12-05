//! Native menu injection and message-body projection on the checked Phoenix ABI.
//!
//! The message menu's builder is hooked here for Translate, and the items
//! plugins add through `protoncord.menus` go into the same menu: after the
//! builder returns its list of items, below a separator.

use super::{Action, MAX_TEXT, Message, TOUCHED, action, invoke, rebuild, registered, replacement};
use crate::{
    code, menus, send,
    settings::{self, SharedString},
    sites::Site,
};
use protoncord_hook::{Image, Pattern};
use std::{
    cell::RefCell,
    ffi::c_void,
    sync::{Arc, OnceLock, atomic::Ordering},
};

pub(crate) const MENU_ANCHOR: &[u8] = b"MessageContextMenu";
pub(crate) const CONTENT_ANCHOR: &[u8] = b"useMessageRenderedContent";
pub(crate) const CONTENT_ID: &[u8] = b"\x10message-content-\xc0\x00";

pub(crate) struct Found {
    pub(crate) menu: Site,
    pub(crate) content: Site,
    pub(crate) row: Site,
}

const LARGE_ENTRY: Pattern = Pattern::new("55 41 57 41 56 41 55 41 54 56 57 53 B8 ?? ?? 00 00 E8");
const MENU_OPTIONS: Pattern = Pattern::new("48 8B 85 98 10 00 00 48 8B 88 88 00 00 00");
const MENU_MESSAGE_FIELD: Pattern = Pattern::new("48 8D 4A 70 E8 ?? ?? ?? ?? 90 48 89 C3");
const MENU_MESSAGE_IDS: Pattern = Pattern::new("4C 8B B8 D8 01 00 00 4C 8B B0 E0 01 00 00");
const MESSAGE_ARC: Pattern =
    Pattern::new("48 8B 85 B0 70 00 00 48 8B 80 C0 07 00 00 48 89 85 08 71 00 00");
const PARSE_MESSAGE: Pattern = Pattern::new("49 81 C2 C8 01 00 00");
const ITEM_BASE: Pattern =
    Pattern::new("48 89 C8 B1 FF 88 88 A8 00 00 00 0F 10 02 0F 11 80 90 00 00 00");

fn unique(candidates: impl IntoIterator<Item = usize>, name: &str) -> Site {
    let mut candidates: Vec<_> = candidates.into_iter().collect();
    candidates.sort_unstable();
    candidates.dedup();
    match candidates.as_slice() {
        [site] => Ok(*site),
        _ => Err(format!("{name} was not found uniquely")),
    }
}

pub(crate) fn find(anchors: &settings::Anchors) -> Found {
    let image = anchors.image;
    let menu = unique(
        anchors.functions_loading(MENU_ANCHOR),
        "message context menu",
    );
    let content = unique(
        anchors
            .functions_loading(CONTENT_ANCHOR)
            .into_iter()
            .filter(|&site| code::loads_text(image, site, b"[Original Message Deleted]").is_some()),
        "message content builder",
    );
    let row = unique(
        anchors
            .functions_loading(CONTENT_ID)
            .into_iter()
            .flat_map(|site| image.call_references(&[site]))
            .filter_map(|(_, at)| image.function(at).map(|(start, _)| start))
            .filter(|&site| has(image, site, MESSAGE_ARC)),
        "message row renderer",
    );
    Found { menu, content, row }
}

fn at(image: &Image, address: usize, pattern: Pattern) -> bool {
    image
        .read(address, pattern.span())
        .is_some_and(|bytes| pattern.matches(bytes))
}

fn has(image: &Image, function: usize, pattern: Pattern) -> bool {
    image
        .function_code(function)
        .is_some_and(|bytes| !pattern.find_in(bytes).is_empty())
}

fn calls_after(image: &Image, function: usize, address: usize) -> Result<Vec<code::Call>, String> {
    let body = code::function(image, function).ok_or("missing native function")?;
    Ok(code::calls(&body)
        .into_iter()
        .filter(|call| call.at > address)
        .collect())
}

pub(crate) struct Plan {
    menu: usize,
    append: usize,
    item_base: usize,
    item_id: usize,
    parse: usize,
}

pub(crate) fn plan(image: &Image, menu: &Site, content: &Site, row: &Site) -> Result<Plan, String> {
    let (menu, content, row) = (menu.clone()?, content.clone()?, row.clone()?);
    if !at(image, menu, LARGE_ENTRY)
        || !at(image, row, LARGE_ENTRY)
        || !has(image, menu, MENU_OPTIONS)
        || !has(image, menu, MENU_MESSAGE_FIELD)
        || !has(image, menu, MENU_MESSAGE_IDS)
        || !has(image, row, MESSAGE_ARC)
        || code::loads_text(image, menu, MENU_ANCHOR).is_none()
    {
        return Err("message menu or row ABI changed".into());
    }

    let copy =
        code::loads_text(image, menu, b"copy-text").ok_or("Copy Text menu item is missing")?;
    let copies = calls_after(image, menu, copy)?;
    let [id, icon, append, ..] = copies.as_slice() else {
        return Err("Copy Text builders changed".into());
    };
    if !at(image, icon.at - 5, Pattern::new("66 41 B8 99 00"))
        || !has(
            image,
            append.target,
            Pattern::new("B9 F8 01 00 00 48 8B 75 F0 F3 A4"),
        )
    {
        return Err("Copy Text menu structure changed".into());
    }
    let chain = |callee, index| {
        code::call_targets(image, callee).and_then(|calls| calls.get(index).copied())
    };
    let copy_builder =
        code::loads_text(image, menu, b"COPY_TEXT").ok_or("Copy Text label is missing")?;
    let copy_builder = calls_after(image, menu, copy_builder)?
        .get(1)
        .ok_or("Copy Text builder is missing")?
        .target;
    let item_base = chain(copy_builder, 1)
        .and_then(|target| chain(target, 0))
        .and_then(|target| chain(target, 0))
        .filter(|&target| at(image, target, ITEM_BASE))
        .ok_or("menu item builder ABI changed")?;

    let content_toggle = code::loads_text(image, content, CONTENT_ANCHOR)
        .ok_or("message rendering anchor changed")?;
    let parser = calls_after(image, content, content_toggle)?
        .get(2)
        .ok_or("message parser is missing")?
        .target;
    if !has(image, parser, PARSE_MESSAGE) {
        return Err("message parser input changed".into());
    }
    let parse = chain(parser, 0).ok_or("message Markdown cache is missing")?;
    if image
        .function_code(parse)
        .is_none_or(|bytes| bytes.len() != 0x784)
        || !has(image, parse, Pattern::new("48 8B 85 C8 01 00 00 4C 8B 20"))
    {
        return Err("message Markdown cache ABI changed".into());
    }

    Ok(Plan {
        menu,
        append: append.target,
        item_base,
        item_id: id.target,
        parse,
    })
}

type Ptr = *mut c_void;
type MenuFn = unsafe extern "C" fn(Ptr, Ptr, Ptr, Ptr, f32, u8, u8, Ptr) -> Ptr;
type AppendFn = unsafe extern "C" fn(Ptr, Ptr);
type BaseFn = unsafe extern "C" fn(Ptr, *mut SharedString, u8, u8) -> Ptr;
type IdFn = unsafe extern "C" fn(Ptr, Ptr, *const u8, usize) -> Ptr;
type ParseFn = unsafe extern "C" fn(Ptr, Ptr, *const u64, *const [usize; 2], u8) -> Ptr;

static MENU: OnceLock<MenuFn> = OnceLock::new();
static APPEND: OnceLock<AppendFn> = OnceLock::new();
static BASE: OnceLock<BaseFn> = OnceLock::new();
static ID: OnceLock<IdFn> = OnceLock::new();
static PARSE: OnceLock<ParseFn> = OnceLock::new();

pub(crate) unsafe fn install(image: &Image, plan: Plan) -> Result<(), String> {
    // SAFETY: all targets were checked by `plan`. Phoenix has not started.
    unsafe {
        let _ = BASE.set(std::mem::transmute::<usize, BaseFn>(plan.item_base));
        let _ = ID.set(std::mem::transmute::<usize, IdFn>(plan.item_id));
        let orig = protoncord_hook::hook(image, plan.menu, menu as *const () as usize)?;
        let _ = MENU.set(std::mem::transmute::<usize, MenuFn>(orig));
        let orig = protoncord_hook::hook(image, plan.append, append as *const () as usize)?;
        let _ = APPEND.set(std::mem::transmute::<usize, AppendFn>(orig));
        let orig = protoncord_hook::hook(image, plan.parse, parse as *const () as usize)?;
        let _ = PARSE.set(std::mem::transmute::<usize, ParseFn>(orig));
    }
    Ok(())
}

struct MenuMessage {
    key: Message,
    source: Arc<str>,
    action: Action,
}

thread_local! {
    static MENU_MESSAGE: RefCell<Option<MenuMessage>> = const { RefCell::new(None) };
}

// Message layout used by the native menu and the text cache. The content
// pair is an Arc<str>, with sixteen bytes of reference counts before the text.
const CONTENT: usize = 0x1c8;
const MESSAGE_ID: usize = 0x1d8;
const CHANNEL_ID: usize = 0x1e0;

unsafe fn menu_message(options: Ptr) -> Option<MenuMessage> {
    if !registered() {
        return None;
    }
    let account = send::account()?;
    // SAFETY: menu construction owns these populated options and keeps the
    // source Message alive until the builder returns.
    let message = unsafe { options.cast::<u8>().add(0x70).cast::<*const u8>().read() };
    if message.is_null() {
        return None;
    }
    let key = unsafe {
        Message {
            account,
            channel: message.add(CHANNEL_ID).cast::<u64>().read(),
            id: message.add(MESSAGE_ID).cast::<u64>().read(),
        }
    };
    let [arc, len] = unsafe { message.add(CONTENT).cast::<[usize; 2]>().read() };
    if arc == 0 || !(1..=MAX_TEXT).contains(&len) {
        return None;
    }
    let source =
        std::str::from_utf8(unsafe { std::slice::from_raw_parts((arc + 16) as *const u8, len) })
            .ok()?;
    Some(MenuMessage {
        key,
        action: action(key, source)?,
        source: Arc::from(source),
    })
}

unsafe extern "C" fn menu(
    out: Ptr,
    options: Ptr,
    source: Ptr,
    cx: Ptr,
    rem: f32,
    a: u8,
    b: u8,
    window: Ptr,
) -> Ptr {
    let message = std::panic::catch_unwind(|| unsafe { menu_message(options) })
        .ok()
        .flatten();
    let target = std::panic::catch_unwind(|| unsafe { plugin_target(options) })
        .ok()
        .flatten();
    let result = MENU_MESSAGE.with(|slot| {
        let previous = slot.replace(message);
        let result = unsafe {
            MENU.get().expect("menu original")(out, options, source, cx, rem, a, b, window)
        };
        slot.replace(previous);
        result
    });
    if let Some(target) = target {
        let _ = std::panic::catch_unwind(|| unsafe { add_plugin_items(out, target) });
    }
    result
}

/// What the plugins' message items are given, if any plugin adds one.
unsafe fn plugin_target(options: Ptr) -> Option<menus::Target> {
    if !menus::wanted(protoncord_phoenix_api::MENU_MESSAGE) {
        return None;
    }
    // SAFETY: as in `menu_message`.
    let message = unsafe { options.cast::<u8>().add(0x70).cast::<*const u8>().read() };
    unsafe { menus::message_target(message, send::account().unwrap_or(0)) }
}

/// The most items a native menu holds that the host will add to.
const MAX_MENU_LENGTH: usize = 256;

/// Adds the plugins' items to the end of the menu the builder returned in
/// `list`, a `Vec` of native items, below a separator.
unsafe fn add_plugin_items(list: Ptr, target: menus::Target) {
    let shown = menus::items(protoncord_phoenix_api::MENU_MESSAGE, &target);
    if shown.is_empty() {
        return;
    }
    // SAFETY: the checked builder returns its items as a `Vec` (capacity,
    // pointer, length) in `out`; each item starts with its variant. Items
    // are 0x1f8 bytes, so eight-byte aligned.
    let [capacity, pointer, length] = unsafe { list.cast::<[usize; 3]>().read() };
    if length > capacity
        || capacity > MAX_MENU_LENGTH
        || pointer == 0
        || pointer % 8 != 0
        || (0..length).any(|index| unsafe { ((pointer + index * ITEM_SIZE) as *const usize).read() } > 8)
    {
        crate::log(
            "menus",
            "WARN",
            &format!("the message menu is not a list of items (capacity {capacity}, length {length}); nothing was added"),
        );
        return;
    }
    let orig = *APPEND.get().expect("append original");
    let target = Arc::new(target);
    // SAFETY: a separator is the variant without a payload.
    let mut separator = Item([0; 0x1f8]);
    unsafe {
        separator.0.as_mut_ptr().cast::<usize>().write(SEPARATOR);
        orig(list, separator.0.as_mut_ptr().cast());
    }
    for (place, item) in shown.into_iter().enumerate() {
        let target = Arc::clone(&target);
        // Phoenix keeps an item's ID for good; by place, there are only as
        // many as the longest list of plugin items ever shown.
        let id = settings::intern(&format!("protoncord-menu-{place}"));
        let (owner, item_id) = (item.owner, item.id);
        let on_click: OnClick = Box::new(move || {
            menus::click(owner, protoncord_phoenix_api::MENU_MESSAGE, &item_id, &target);
        });
        // SAFETY: `list` is the menu's item list, as checked above.
        let label = SharedString::from_str(&item.label);
        unsafe { add_item(orig, list, label, id, Look { disabled: false, icon: native_icon(item.icon) }, on_click) };
    }
}

/// Phoenix's icon for a plugin item's `MENU_ICON_*`: the one its own items
/// of that kind have in the message menu builder.
fn native_icon(icon: u32) -> Option<u16> {
    use protoncord_phoenix_api::{
        MENU_ICON_COPY, MENU_ICON_DETAILS, MENU_ICON_ID, MENU_ICON_LINK, MENU_ICON_OPEN, MENU_ICON_SEARCH,
    };
    Some(match icon {
        MENU_ICON_COPY => 0x99,     // copy-text
        MENU_ICON_LINK => 0x177,    // copy-link
        MENU_ICON_ID => 0x15b,      // copy-id
        MENU_ICON_SEARCH => 0x184,  // search-google
        MENU_ICON_OPEN => 0x2b3,    // open-native-link
        MENU_ICON_DETAILS => 0x7b,  // message-details
        _ => return None,
    })
}

/// What a native menu item does when clicked, on Phoenix's UI thread.
type OnClick = Box<dyn Fn()>;

/// The `Rc<dyn Fn>` a native item owns: the counts, then the closure.
#[repr(C)]
struct MenuCallback {
    strong: usize,
    weak: usize,
    on_click: OnClick,
}

type Click = unsafe extern "C" fn(*const OnClick, Ptr, Ptr, Ptr);

#[repr(C)]
struct Vtable {
    drop: unsafe extern "C" fn(*mut OnClick),
    size: usize,
    alignment: usize,
    click: [Click; 3],
}

unsafe extern "C" fn drop_callback(on_click: *mut OnClick) {
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe { std::ptr::drop_in_place(on_click) }));
}

unsafe extern "C" fn click(on_click: *const OnClick, _: Ptr, _: Ptr, _: Ptr) {
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        // SAFETY: the native menu keeps the owning Rc alive for the callback.
        unsafe { (*on_click)() };
    }));
}

static VTABLE: Vtable = Vtable {
    drop: drop_callback,
    size: size_of::<OnClick>(),
    alignment: align_of::<OnClick>(),
    click: [click; 3],
};

/// A native menu item's size. [`Item`] is a buffer for one, aligned beyond
/// what it needs.
const ITEM_SIZE: usize = 0x1f8;

#[repr(C, align(16))]
struct Item([u8; ITEM_SIZE]);

/// The native item variant that is a separator line.
const SEPARATOR: usize = 4;

unsafe fn add_translate_item(orig: AppendFn, list: Ptr, message: MenuMessage) {
    let (label, id, disabled) = match message.action {
        Action::Translate => ("Translate", "protoncord-translate", false),
        Action::Pending => ("Translating…", "protoncord-translating", true),
        Action::Undo => ("Untranslate", "protoncord-untranslate", false),
    };
    let on_click: OnClick = Box::new(move || {
        if action(message.key, &message.source) == Some(message.action) && message.action != Action::Pending {
            invoke(message.key, message.source.clone());
        }
    });
    // SAFETY: passed on from the caller.
    unsafe { add_item(orig, list, SharedString::from_static(label), id, Look { disabled, icon: None }, on_click) };
}

/// How an added item looks: greyed out or not, and Phoenix's icon beside it.
struct Look {
    disabled: bool,
    icon: Option<u16>,
}

/// Pushes an action item to a native item list.
///
/// # Safety
/// `list` must be a native menu's item list and `orig` its push.
unsafe fn add_item(orig: AppendFn, list: Ptr, mut label: SharedString, id: &'static str, look: Look, on_click: OnClick) {
    let Some(rc) = settings::phoenix_alloc(size_of::<MenuCallback>()) else {
        return;
    };
    let mut item = Item([0; 0x1f8]);
    let mut identified = Item([0; 0x1f8]);
    // SAFETY: native item variant 2 owns an Rc callback followed by its
    // 0x1c8-byte base. Its ID setter and push move the completed item.
    unsafe {
        rc.cast::<MenuCallback>().write(MenuCallback {
            strong: 1,
            weak: 1,
            on_click,
        });
        let ptr = item.0.as_mut_ptr();
        ptr.cast::<[usize; 4]>()
            .write([2, 0, rc as usize, &raw const VTABLE as usize]);
        BASE.get().expect("item base")(ptr.add(0x20).cast(), &raw mut label, 0, 0);
        ptr.add(0x1e5).write(u8::from(look.disabled));
        // Phoenix's icon setter writes the icon here, in the base.
        if let Some(icon) = look.icon {
            ptr.add(0x1d0).cast::<u16>().write_unaligned(icon);
        }
        ID.get().expect("item id")(
            identified.0.as_mut_ptr().cast(),
            ptr.cast(),
            id.as_ptr(),
            id.len(),
        );
        orig(list, identified.0.as_mut_ptr().cast());
    }
}

unsafe extern "C" fn append(list: Ptr, item: Ptr) {
    let orig = *APPEND.get().expect("append original");
    let message = std::panic::catch_unwind(|| {
        MENU_MESSAGE.with(|slot| {
            let mut slot = slot.borrow_mut();
            // SAFETY: append receives a fully built menu item. The Copy Text
            // item is the only plain item with this icon in this builder.
            if slot.is_some()
                && unsafe {
                    item.cast::<usize>().read() == 2
                        && item.cast::<u8>().add(0x1d0).cast::<u16>().read() == 0x99
                }
            {
                slot.take()
            } else {
                None
            }
        })
    })
    .ok()
    .flatten();
    unsafe { orig(list, item) };
    if let Some(message) = message {
        let _ = std::panic::catch_unwind(|| unsafe { add_translate_item(orig, list, message) });
    }
}

unsafe extern "C" fn parse(
    out: Ptr,
    cache: Ptr,
    key: *const u64,
    input: *const [usize; 2],
    track: u8,
) -> Ptr {
    let orig = *PARSE.get().expect("Markdown cache original");
    let translated = std::panic::catch_unwind(|| {
        // SAFETY: the first key field is the message ID. Input is either a
        // borrowed string pair or a null tag followed by an Arc string pair.
        let id = unsafe { key.read() };
        if !rebuild(id) {
            return None;
        }
        let [data, len_or_pair] = unsafe { input.read() };
        let (data, len) = if data == 0 {
            let [arc, len] = unsafe { (len_or_pair as *const [usize; 2]).read() };
            (arc + 16, len)
        } else {
            (data, len_or_pair)
        };
        if data <= 16 || !(1..=MAX_TEXT).contains(&len) {
            return None;
        }
        let source =
            std::str::from_utf8(unsafe { std::slice::from_raw_parts(data as *const u8, len) })
                .ok()?;
        replacement(id, source)
    })
    .ok()
    .flatten();
    if let Some(text) = translated {
        // Phoenix copies a borrowed string when caching it. This stack pair
        // and its backing text stay valid until the parser returns.
        let projected = [text.as_ptr() as usize, text.len()];
        return unsafe { orig(out, cache, key, &raw const projected, track) };
    }
    unsafe { orig(out, cache, key, input, track) }
}

pub(crate) fn should_force_row(this: Ptr) -> bool {
    if !TOUCHED.load(Ordering::Acquire) {
        return false;
    }
    std::panic::catch_unwind(|| {
        // SAFETY: the checked row builder reads this Arc field from `this`.
        let message = unsafe { this.cast::<u8>().add(0x7c0).cast::<*const u8>().read() };
        !message.is_null() && rebuild(unsafe { message.add(16 + MESSAGE_ID).cast::<u64>().read() })
    })
    .unwrap_or(false)
}
