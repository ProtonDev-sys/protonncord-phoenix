//! Native menu injection and message-body projection on the checked Phoenix ABI.

use super::{Action, MAX_TEXT, Message, TOUCHED, action, invoke, rebuild, registered, replacement};
use crate::{
    code, send,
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
    MENU_MESSAGE.with(|slot| {
        let previous = slot.replace(message);
        let result = unsafe {
            MENU.get().expect("menu original")(out, options, source, cx, rem, a, b, window)
        };
        slot.replace(previous);
        result
    })
}

#[repr(C)]
struct MenuCallback {
    strong: usize,
    weak: usize,
    message: MenuMessage,
}

type Click = unsafe extern "C" fn(*const MenuMessage, Ptr, Ptr, Ptr);

#[repr(C)]
struct Vtable {
    drop: unsafe extern "C" fn(*mut MenuMessage),
    size: usize,
    alignment: usize,
    click: [Click; 3],
}

unsafe extern "C" fn drop_callback(message: *mut MenuMessage) {
    let _ = std::panic::catch_unwind(|| unsafe { std::ptr::drop_in_place(message) });
}

unsafe extern "C" fn click(message: *const MenuMessage, _: Ptr, _: Ptr, _: Ptr) {
    let _ = std::panic::catch_unwind(|| {
        // SAFETY: the native menu keeps the owning Rc alive for the callback.
        let message = unsafe { &*message };
        if action(message.key, &message.source) == Some(message.action)
            && message.action != Action::Pending
        {
            invoke(message.key, message.source.clone());
        }
    });
}

static VTABLE: Vtable = Vtable {
    drop: drop_callback,
    size: size_of::<MenuMessage>(),
    alignment: align_of::<MenuMessage>(),
    click: [click; 3],
};

#[repr(C, align(16))]
struct Item([u8; 0x1f8]);

unsafe fn add_item(orig: AppendFn, list: Ptr, message: MenuMessage) {
    let (label, id, disabled) = match message.action {
        Action::Translate => ("Translate", "protoncord-translate", 0),
        Action::Pending => ("Translating…", "protoncord-translating", 1),
        Action::Undo => ("Untranslate", "protoncord-untranslate", 0),
    };
    let Some(rc) = settings::phoenix_alloc(size_of::<MenuCallback>()) else {
        return;
    };
    let mut item = Item([0; 0x1f8]);
    let mut identified = Item([0; 0x1f8]);
    let mut label = SharedString::from_static(label);
    // SAFETY: native item variant 2 owns an Rc callback followed by its
    // 0x1c8-byte base. Its ID setter and push move the completed item.
    unsafe {
        rc.cast::<MenuCallback>().write(MenuCallback {
            strong: 1,
            weak: 1,
            message,
        });
        let ptr = item.0.as_mut_ptr();
        ptr.cast::<[usize; 4]>()
            .write([2, 0, rc as usize, &raw const VTABLE as usize]);
        BASE.get().expect("item base")(ptr.add(0x20).cast(), &raw mut label, 0, 0);
        ptr.add(0x1e5).write(disabled);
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
        let _ = std::panic::catch_unwind(|| unsafe { add_item(orig, list, message) });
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
