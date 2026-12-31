//! Adapts ProtonnCord pages to Phoenix's native settings sidebar items.

use super::{PAGE_OFFSET, PAGE_READY, Pages, SIDEBAR_TITLE, gpui, protonncord_page};
use protoncord_hook::{Image, Pattern};
use std::{
    cell::{Cell, RefCell},
    ffi::c_void,
    mem::MaybeUninit,
    slice,
    sync::OnceLock,
    sync::atomic::{AtomicU16, Ordering},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum Page {
    Plugins,
    Themes,
    /// What ProtonnCord found in this Phoenix, and its own checks.
    Developer,
    /// The page of the plugin with this ID.
    Extension(&'static str),
    /// The same before the plugin is first on: what it asks for.
    Review(&'static str),
    /// The editor for the theme with this ID.
    Theme(&'static str),
}

thread_local! {
    static HISTORY: RefCell<History> = RefCell::new(History::default());
    static SELECTED: Cell<Option<Page>> = const { Cell::new(None) };
    static REQUESTED: Cell<Option<Page>> = const { Cell::new(None) };
}

pub(super) fn selected() -> Option<Page> {
    SELECTED.get()
}

#[derive(Default)]
struct History {
    back: Vec<Page>,
    forward: Vec<Page>,
}

impl History {
    fn visit(&mut self, current: Page, next: Page) {
        if current == next { return; }
        if self.back.last() == Some(&next) {
            self.step(current, false);
        } else {
            if self.back.len() == 64 { self.back.remove(0); }
            self.back.push(current);
            self.forward.clear();
        }
    }

    /// `next` takes the place of the page that is open: going back does not
    /// then show it a second time.
    fn replace(&mut self, next: Page) {
        if self.back.last() == Some(&next) {
            self.back.pop();
        }
    }

    fn step(&mut self, current: Page, forward: bool) -> Option<Page> {
        let (from, to) = if forward {
            (&mut self.forward, &mut self.back)
        } else {
            (&mut self.back, &mut self.forward)
        };
        let next = from.pop()?;
        to.push(current);
        Some(next)
    }
}

// The selected page alone can outlive a closed settings modal. Its own
// sidebar callbacks are released when Phoenix discards the rendered rows.
static LIVE_ROWS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Whether one of ProtonnCord's pages is on screen.
pub(super) fn shown() -> bool {
    LIVE_ROWS.load(Ordering::Relaxed) != 0 && selected().is_some()
}

pub(super) fn navigate(forward: bool) -> bool {
    if LIVE_ROWS.load(Ordering::Relaxed) == 0 { return false; }
    let Some(current) = REQUESTED.get().or_else(selected) else { return false };
    let Some(next) = HISTORY.with_borrow_mut(|history| history.step(current, forward)) else { return false };
    super::field::blur();
    super::native::shut();
    request(next, std::ptr::null_mut());
    true
}

#[test]
fn history_retraces_pages_and_discards_a_branch_after_a_new_visit() {
    use Page::*;
    let mut history = History::default();
    history.visit(Plugins, Extension("one"));
    history.visit(Extension("one"), Review("one"));
    assert_eq!(history.step(Review("one"), false), Some(Extension("one")));
    assert_eq!(history.step(Extension("one"), false), Some(Plugins));
    assert_eq!(history.step(Plugins, false), None);
    assert_eq!(history.step(Plugins, true), Some(Extension("one")));
    // Approved, it shows its own page in place of the question, which
    // was opened from there.
    history.visit(Extension("one"), Review("one"));
    history.replace(Extension("one"));
    assert_eq!(history.step(Extension("one"), false), Some(Plugins));
    assert_eq!(history.step(Plugins, true), Some(Extension("one")));
    history.visit(Extension("one"), Developer);
    assert_eq!(history.step(Developer, true), None);
}

/// Shows `page` on the next frame. Runs on the UI thread, like the sidebar's
/// own clicks.
pub(super) fn open(page: Page, app: *mut c_void) {
    if let Some(current) = REQUESTED.get().or_else(selected) {
        HISTORY.with_borrow_mut(|history| history.visit(current, page));
    }
    request(page, app);
}

/// As [`open`], in place of the page that is open, which is then not one to
/// go back to.
pub(super) fn replace(page: Page, app: *mut c_void) {
    HISTORY.with_borrow_mut(|history| history.replace(page));
    request(page, app);
}

/// Shows `page` on the next frame, as [`open`] does, and leaves the pages
/// there are to go back to as they are.
fn request(page: Page, app: *mut c_void) {
    super::set_action_error(super::refresh_catalog_on_open(page).err());
    // A dropdown left open on the page before is not open on this one.
    super::gpui::close_select();
    REQUESTED.set(Some(page));
    if app.is_null() {
        crate::palette::refresh_windows_ui();
    } else {
        crate::palette::refresh_windows(app);
    }
    crate::window::refresh();
}

type Render = unsafe extern "C" fn(
    *mut gpui::RawAnyElement,
    *mut u8,
    *mut c_void,
    *mut c_void,
    *mut c_void,
    *mut c_void,
) -> *mut gpui::RawAnyElement;
type BuildNav = unsafe extern "C" fn(
    *mut c_void,
    *mut c_void,
    *mut c_void,
    *mut NavRows,
    *mut c_void,
    *mut c_void,
) -> *mut c_void;
type Push = unsafe extern "C" fn(*mut NavRows, *mut NavRow);
type ReserveRow = unsafe extern "C" fn(*mut NavRows);
type DropList = unsafe extern "C" fn(*mut NavRows);
type Click = unsafe extern "C" fn(*const Page, *mut c_void, *mut c_void);

const HEADING: u32 = 2;
const DIVIDER: u32 = 7;

#[repr(C)]
struct NavRows {
    capacity: usize,
    entries: *mut NavRow,
    length: usize,
}

#[repr(C, align(8))]
struct NavRow([MaybeUninit<u8>; 0xa8]);

impl NavRow {
    fn empty(tag: u32) -> Self {
        let mut row = Self([MaybeUninit::new(0); 0xa8]);
        row.set(0, tag);
        row
    }

    /// Phoenix builds two heading kinds with the same label payload. Kind 3
    /// (General, Other) is hidden; kind 2 (Billing, Experience) is visible.
    fn heading(title: &'static str) -> Self {
        let mut row = Self::empty(HEADING);
        row.set(8, gpui::SharedString::from_static(title));
        row
    }

    fn action(link: &Link, selected: bool) -> Self {
        let mut row = Self::empty(0);
        row.set(0x08, gpui::SharedString::from_static(link.id));
        row.set(0x20, gpui::SharedString::from_str(&link.title));
        row.set(0x38, 0xffu8);
        let data = gpui::allocate::<Page>();
        // SAFETY: the native Box owns storage with Page's size and alignment.
        // Page is Copy and needs no destructor.
        unsafe { data.write(link.page) };
        LIVE_ROWS.fetch_add(1, Ordering::Relaxed);
        row.set(0x50, data);
        row.set(0x58, &raw const CLICK_VTABLE);
        row.set(0xa0, link.icon);
        row.set(0xa2, u8::from(selected));
        row
    }

    fn set<T>(&mut self, at: usize, value: T) {
        assert!(
            at.checked_add(size_of::<T>())
                .is_some_and(|end| end <= self.0.len())
        );
        // SAFETY: the output is an in-bounds field of this owned byte buffer.
        unsafe {
            self.0
                .as_mut_ptr()
                .add(at)
                .cast::<T>()
                .write_unaligned(value)
        };
    }

    unsafe fn field<T: Copy>(&self, at: usize) -> T {
        // SAFETY: caller checks the native variant and reads an initialized field.
        unsafe { self.0.as_ptr().add(at).cast::<T>().read_unaligned() }
    }

    fn tag(&self) -> u32 {
        // SAFETY: every native NavRow has an initialized discriminant.
        unsafe { self.field(0) }
    }

    unsafe fn string_eq(&self, at: usize, text: &str) -> bool {
        // SAFETY: caller verifies that this field is a live SharedString.
        unsafe {
            let length = self.field::<usize>(at + 16);
            let pointer = self.field::<*const u8>(at + 8);
            if length != text.len() || pointer.is_null() {
                return false;
            }
            let bytes = match self.field::<u8>(at) {
                0x18 => pointer,
                0x19 => pointer.add(16),
                _ => return false,
            };
            slice::from_raw_parts(bytes, length) == text.as_bytes()
        }
    }
}

#[repr(C)]
struct CallbackVtable {
    drop: unsafe extern "C" fn(*mut Page),
    size: usize,
    alignment: usize,
    call_once: Click,
    call_mut: Click,
    call: Click,
}

static CLICK_VTABLE: CallbackVtable = CallbackVtable {
    drop: drop_page,
    size: size_of::<Page>(),
    alignment: align_of::<Page>(),
    call_once: click,
    call_mut: click,
    call: click,
};

unsafe extern "C" fn drop_page(_: *mut Page) {
    LIVE_ROWS.fetch_sub(1, Ordering::Relaxed);
}

unsafe extern "C" fn click(data: *const Page, _window: *mut c_void, app: *mut c_void) {
    let _ = std::panic::catch_unwind(|| {
        // SAFETY: Phoenix passes the boxed page payload from NavRow::action.
        let page = unsafe { data.read() };
        // What the pages draw of their own, and why, is said by now.
        super::native::say_unsaid();
        super::native::shut();
        crate::log(
            "settings",
            "INFO",
            &format!("opened ProtonnCord page {page:?}"),
        );
        if page == Page::Plugins {
            super::gpui::put_plugins_in_order();
        }
        open(page, app);
    });
}

struct Link {
    id: &'static str,
    title: std::borrow::Cow<'static, str>,
    page: Page,
    icon: u16,
}

enum RowInsert {
    Native(Push),
    Reserve(ReserveRow),
}

impl RowInsert {
    /// The live sidebar list and its allocation belong to Phoenix.
    unsafe fn push(&self, rows: *mut NavRows, mut row: NavRow) {
        // SAFETY: the validated callbacks use the same vector and row layout.
        unsafe {
            match self {
                Self::Native(push) => push(rows, &raw mut row),
                Self::Reserve(reserve) => {
                    let index = (*rows).length;
                    if index == (*rows).capacity {
                        reserve(rows);
                    }
                    (*rows).entries.add(index).write(row);
                    (*rows).length = index + 1;
                }
            }
        }
    }
}

struct Backend {
    insert: RowInsert,
    drop_list: DropList,
    /// Phoenix's Developer page's: angle brackets. The Developer link has
    /// it until [`find_icons`] is done, and the Plugins link.
    plugin_icon: u16,
    /// Its Appearance page's: a palette.
    theme_icon: u16,
    /// Its Accessibility page's. With `plugin_icon`, one of the two icons
    /// that [`icon_named`] measures Phoenix's table of icons by.
    accessibility_icon: u16,
}

/// The Developer link's icon, a wrench, once [`find_icons`] has found it.
/// None of Phoenix's own pages has one, so it is not in the table the
/// other two come from. Zero until it is found: the link then has angle
/// brackets.
static DEVELOPER_ICON: AtomicU16 = AtomicU16::new(0);

/// The ID of the icon named `name`. Phoenix keeps a table with an entry
/// for each of its icons, in ID order, and each entry points at its icon's
/// name; the name is followed by the icon's file, which is what is looked
/// for. `known` is two icons whose IDs the sidebar's pages give: where
/// their entries are says how large an entry is and which one is first.
fn icon_named(image: &Image, name: &str, known: [(&str, u16); 2]) -> Result<u16, String> {
    let names = [name, known[0].0, known[1].0];
    let texts: Vec<Vec<u8>> = names.iter().map(|name| format!("{name}icons/{name}.svg").into_bytes()).collect();
    let texts: Vec<&[u8]> = texts.iter().map(Vec::as_slice).collect();
    let mut pointers = Vec::new();
    for (name, found) in names.iter().zip(image.find_data_all(&texts)) {
        // A `&str`: where the name is, then how long.
        let mut pointer = unique(found, "icon name")?.to_le_bytes().to_vec();
        pointer.extend(name.len().to_le_bytes());
        pointers.push(pointer);
    }
    let pointers: Vec<&[u8]> = pointers.iter().map(Vec::as_slice).collect();
    let mut entries = Vec::new();
    for found in image.find_data_all(&pointers) {
        entries.push(unique(found, "icon entry")? as isize);
    }
    let (wanted, first, second) = (entries[0], entries[1], entries[2]);
    let (first_id, second_id) = (known[0].1 as isize, known[1].1 as isize);
    let (bytes, ids) = (first - second, first_id - second_id);
    if ids == 0 || bytes % ids != 0 || !(16..=512).contains(&(bytes / ids)) {
        return Err("Phoenix's icon table is not laid out as expected".into());
    }
    let size = bytes / ids;
    if (wanted - first) % size != 0 {
        return Err(format!("the {name} icon is not in Phoenix's icon table"));
    }
    u16::try_from(first_id + (wanted - first) / size).map_err(|_| format!("the {name} icon has no ID"))
}

impl Backend {
    fn wrench(&self, image: &Image) -> Result<u16, String> {
        icon_named(image, "Wrench", [("AngleBrackets", self.plugin_icon), ("Accessibility", self.accessibility_icon)])
    }
}

/// Stores a cached Developer page icon ID so [`find_icons`] needs no data scan.
pub(super) fn set_cached_developer_icon(icon: u16) {
    if icon != 0 {
        DEVELOPER_ICON.store(icon, Ordering::Release);
    }
}

/// The Developer page icon ID, once known.
pub(super) fn developer_icon() -> u16 {
    DEVELOPER_ICON.load(Ordering::Acquire)
}

/// Finds the icons that are not in the sidebar's own table. It reads all
/// of Phoenix's data once, so it runs off the UI thread, after startup.
pub(super) fn find_icons() -> Result<(), String> {
    if DEVELOPER_ICON.load(Ordering::Acquire) != 0 {
        return Ok(());
    }
    let backend = BACKEND.get().ok_or("the settings sidebar is not installed")?;
    let icon = backend.wrench(&Image::main_module()?)?;
    DEVELOPER_ICON.store(icon, Ordering::Release);
    Ok(())
}

static BACKEND: OnceLock<Backend> = OnceLock::new();
static ORIGINAL_RENDER: OnceLock<Render> = OnceLock::new();
static ORIGINAL_NAV: OnceLock<BuildNav> = OnceLock::new();

/// The renderer's prologue: eight pushes, then a frame large enough for
/// `__chkstk` (0x11A8 bytes in 2208, 0x1898 in 2498), or since 2.0.102306
/// one that is not (0xDF8 bytes).
const HOST_RENDERS: [Pattern; 2] = [
    Pattern::new("55 41 57 41 56 41 55 41 54 56 57 53 B8 ?? ?? 00 00 E8"),
    Pattern::new("55 41 57 41 56 41 55 41 54 56 57 53 48 81 EC ?? ?? 00 00"),
];

fn is_render_prologue(image: &Image, render: usize) -> bool {
    HOST_RENDERS
        .iter()
        .any(|prologue| image.read(render, prologue.span()).is_some_and(|code| prologue.matches(code)))
}
/// `BuildNav`'s prologue when it is a function of its own: 0.1.0.2498's,
/// and 2.0.101989's, which no longer inlines it into the renderer.
const NAV_PROLOGUES: [Pattern; 2] = [
    Pattern::new("55 41 56 56 57 53 48 81 EC B0 00 00 00 48 8D AC 24 80 00 00 00"),
    Pattern::new("55 56 57 53 48 81 EC A8 00 00 00 48 8D AC 24 80 00 00 00"),
];

/// Whether `BuildNav` starts at `target`.
fn is_nav_prologue(image: &Image, target: usize) -> bool {
    NAV_PROLOGUES
        .iter()
        .any(|prologue| image.read(target, prologue.span()).is_some_and(|code| prologue.matches(code)))
}
const PUSH_PROLOGUE: Pattern =
    Pattern::new("55 41 56 56 57 53 48 83 EC 30 48 8D 6C 24 30 48 C7 45 F8 FE FF FF FF");
/// Inlined row insertion reserves one element of size A8h and alignment 8
/// using the full vector's capacity as its length.
const RESERVE_ROW: Pattern = Pattern::new(
    "48 83 EC 28 48 8B 11 48 C7 44 24 20 A8 00 00 00 41 B8 01 00 00 00 \
     41 B9 08 00 00 00 E8 ?? ?? ?? ?? 48 83 F8 FF 75 05 48 83 C4 28 C3",
);
/// `lea rax, [icons]; movzx r9d, word [rax + rdi*2]`: a page's icon (inlined).
const ICONS: Pattern = Pattern::new("48 8D 05 ?? ?? ?? ?? 44 0F B7 0C 78");
/// Helper function `fn(page: u8) -> u16` reading the page icon table (2.0.100863).
const PAGE_ICON_FN: Pattern = Pattern::new("0F B6 C1 48 8D 0D ?? ?? ?? ?? 0F B7 04 41 C3");
/// The renderer walks the page groups' table, six groups of 0x40 bytes
/// (`cmp rsi, 0x180`), reading each group's pages and their count: `mov
/// rax, [table + i + 0x30]; mov rcx, [table + i + 0x38]; add rcx, rax`.
/// Until 2.0.101989 it loads the table's address just before (`lea rcx,
/// [table]`, then `[rsi + rcx + 0x30]`); 2.0.102028 loads it once, before
/// the loop (`lea r14, [table]`, then `[rsi + r14 + 0x30]`). See
/// [`group_tables`].
pub(crate) const GROUP_LOAD: Pattern = Pattern::new("?? 8B 44 ?? 30 ?? 8B 4C ?? 38 48 01 C1");
/// The label of the group that lists the Developer page.
const UTILITY_GROUP: &[u8] = b"USER_SETTINGS_UTILITY_SECTION";
/// The groups in the table, and each one's size.
const GROUPS: usize = 6;
const GROUP_SIZE: usize = 64;
/// With nothing to add, `BuildNav` drops the rows (`mov rcx, r9; call
/// drop_list`) and the content it kept in its frame (`mov rcx, [rbp+0x18]`
/// in 2498, `[rbp+0x10]` in 2.0.101989).
const NAV_DROP: Pattern = Pattern::new("4C 89 C9 E8 ?? ?? ?? ?? 90 48 8B 4D ?? E8 ?? ?? ?? ??");
/// Inlined `BuildNav` indirect call site inside `render` (2.0.100863, and
/// again in 2.0.102306): `mov [rsp+0x20], reg; lea rcx, [rbp+disp32];
/// call [__guard_dispatch_icall_fptr]`. The register, the rows, is rsi in
/// 2.0.100863, r14 in 2.0.101321 and r11 in 2.0.102306 ([`is_stack_store`]
/// checks the first five bytes).
const INLINED_NAV_CALL: Pattern =
    Pattern::new("?? 89 ?? 24 20 48 8D 8D ?? ?? 00 00 FF 15 ?? ?? ?? ??");

/// `mov [rsp+0x20], r64`, which the stub replays as it is.
fn is_stack_store(code: &[u8]) -> bool {
    matches!(code, [0x48 | 0x4c, 0x89, modrm, 0x24, 0x20, ..] if modrm & 0xc7 == 0x44)
}
/// Empty-branch `drop_list` call inside inlined `BuildNav`: `lea rcx, [rbp+disp32]; call rel32; nop`.
const INLINED_DROP_CALL: Pattern = Pattern::new("48 8D 8D ?? ?? 00 00 E8 ?? ?? ?? ?? 90");
/// A sidebar row's size, which the row list's push copies.
const NAV_ROW_SIZE: u64 = 0xa8;

enum NavHook {
    /// Separate `BuildNav` function hooked at its entry (0.1.0.2498).
    Function(usize),
    /// Inlined `BuildNav` CFG call site inside `render` (2.0.100863).
    Inlined {
        site: usize,
        original_prefix: [u8; 12],
        cfg_fptr: usize,
        return_to: usize,
    },
}

/// The sidebar code [`install_hooks`] changes, found without changing it.
pub(super) struct Located {
    render: usize,
    nav: NavHook,
    old_row_count: usize,
    backend: Backend,
}

/// The sidebar builder's call into the row list: in the one renderer that
/// walks the page groups' table, either the direct call to `BuildNav` or its
/// inlined indirect CFG dispatch site.
pub(crate) fn find_call(image: &Image) -> Result<usize, String> {
    let mut renders: Vec<usize> = image
        .scan(GROUP_LOAD)
        .into_iter()
        .filter_map(|site| image.function(site).map(|(start, _)| start))
        .filter(|&render| is_render_prologue(image, render))
        .collect();
    renders.sort_unstable();
    renders.dedup();
    let mut found: Vec<usize> = renders
        .into_iter()
        .filter(|&render| group_tables(image, render).into_iter().any(|table| lists_utility_group(image, table)))
        .filter_map(|render| nav_call(image, render).or_else(|_| inlined_nav_call(image, render)).ok())
        .collect();
    found.sort_unstable();
    found.dedup();
    unique(found, "settings sidebar list call")
}

/// The page groups' tables `render` walks, one per [`GROUP_LOAD`] in it
/// that reads two fields of one group (base and index the same, the index
/// unscaled): the static address the base or the index was last given, by
/// `lea reg, [rip + table]`.
fn group_tables(image: &Image, render: usize) -> Vec<usize> {
    let Some(code) = image.function_code(render) else { return Vec::new() };
    let sites: Vec<usize> = GROUP_LOAD.find_in(code).into_iter().map(|at| render + at).collect();
    if sites.is_empty() {
        return Vec::new();
    }
    let Some(body) = crate::code::function(image, render) else { return Vec::new() };
    let reads = |instruction: &iced_x86::Instruction, displacement: u64| {
        instruction.code() == iced_x86::Code::Mov_r64_rm64
            && instruction.op1_kind() == iced_x86::OpKind::Memory
            && instruction.memory_index() != iced_x86::Register::None
            && instruction.memory_index_scale() == 1
            && instruction.memory_displacement64() == displacement
    };
    let mut tables: Vec<usize> = sites
        .into_iter()
        .filter_map(|site| {
            let at = body.iter().position(|instruction| instruction.ip() as usize == site)?;
            let (pages, count) = (body.get(at)?, body.get(at + 1)?);
            if !reads(pages, 0x30)
                || !reads(count, 0x38)
                || (pages.memory_base(), pages.memory_index()) != (count.memory_base(), count.memory_index())
            {
                return None;
            }
            let mut loaded: Vec<usize> = [pages.memory_base(), pages.memory_index()]
                .into_iter()
                .filter_map(|register| {
                    let lea = body.get(crate::code::last_write(&body, at, register)?)?;
                    (lea.code() == iced_x86::Code::Lea_r64_m && lea.is_ip_rel_memory_operand())
                        .then(|| lea.ip_rel_memory_address() as usize)
                })
                .collect();
            loaded.dedup();
            match loaded[..] {
                [table] => Some(table),
                _ => None,
            }
        })
        .collect();
    tables.sort_unstable();
    tables.dedup();
    tables
}

/// Whether one of the groups at `table` is labelled [`UTILITY_GROUP`].
fn lists_utility_group(image: &Image, table: usize) -> bool {
    (0..GROUPS).any(|index| {
        let group = table + index * GROUP_SIZE;
        image.read_usize(group + 16) == Some(UTILITY_GROUP.len())
            && image
                .read_usize(group + 8)
                .is_some_and(|label| image.read(label, UTILITY_GROUP.len()) == Some(UTILITY_GROUP))
    })
}

/// In `render`, the call of the row builder: its output, state and rows are
/// in the frame, and the builder drops the rows when it has nothing to add.
fn nav_call(image: &Image, render: usize) -> Result<usize, String> {
    if !is_render_prologue(image, render) {
        return Err("settings sidebar renderer changed".into());
    }
    let body = crate::code::function(image, render).ok_or("missing settings host function")?;
    // 2.0.101989 hands the output over from a callee-saved register
    // (`lea rbx, [rbp+x]; ...; mov rcx, rbx`).
    let calls: Vec<usize> = crate::code::calls_with_frame_aliases(&body)
        .into_iter()
        .filter(|call| {
            use crate::code::Value::Frame;
            matches!(call.args, [Frame(..), Frame(..), _, Frame(..)])
                && is_nav_prologue(image, call.target)
                && image
                    .function_code(call.target)
                    .is_some_and(|code| !NAV_DROP.find_in(code).is_empty())
        })
        .map(|call| call.at)
        .collect();
    unique(calls, "settings sidebar list call")
}

/// In `render`, finds the inlined `BuildNav` CFG call site and its preceding
/// pair of `drop_list` calls.
fn inlined_nav_site(image: &Image, render: usize) -> Result<(usize, usize), String> {
    if !is_render_prologue(image, render) {
        return Err("settings sidebar renderer changed".into());
    }
    let code = function_code(image, render)?;
    let mut matches = Vec::new();
    for offset in INLINED_NAV_CALL.find_in(code).into_iter().filter(|&offset| is_stack_store(&code[offset..])) {
        let window_start = offset.saturating_sub(0x140);
        let drops: Vec<usize> = INLINED_DROP_CALL
            .find_in(&code[window_start..offset])
            .into_iter()
            .filter_map(|at| direct_target(image, render + window_start + at + 7).ok())
            .collect();
        if let Some(pair) = drops.windows(2).rev().find(|pair| pair[0] == pair[1]) {
            matches.push((render + offset, pair[0]));
        }
    }
    unique(matches, "settings sidebar list call")
}

fn inlined_nav_call(image: &Image, render: usize) -> Result<usize, String> {
    inlined_nav_site(image, render).map(|(site, _)| site)
}

fn find_icons_table(image: &Image, render: usize, code: &[u8], body: &[iced_x86::Instruction]) -> Result<usize, String> {
    let direct = ICONS.find_in(code);
    if direct.len() == 1 {
        return relative(image, render + direct[0] + 3);
    }
    // Inlined with other registers (2.0.101321: `lea rcx, [icons];
    // mov si, [rcx + rax*2]`): a table of words read by the page.
    let mut inlined: Vec<usize> = body
        .windows(2)
        .filter_map(|pair| {
            let [lea, read] = pair else { return None };
            (lea.code() == iced_x86::Code::Lea_r64_m
                && lea.is_ip_rel_memory_operand()
                && read.op_count() == 2
                && read.op1_kind() == iced_x86::OpKind::Memory
                && read.memory_base() == lea.op0_register()
                && read.memory_index_scale() == 2
                && read.memory_displacement64() == 0
                && read.memory_size().size() == 2)
                .then(|| lea.ip_rel_memory_address() as usize)
        })
        .collect();
    inlined.sort_unstable();
    inlined.dedup();
    if let [table] = inlined[..] {
        return Ok(table);
    }
    let mut helpers: Vec<usize> = crate::code::calls(body)
        .into_iter()
        .map(|call| call.target)
        .filter(|&target| {
            image
                .read(target, PAGE_ICON_FN.span())
                .is_some_and(|bytes| PAGE_ICON_FN.matches(bytes))
        })
        .collect();
    helpers.sort_unstable();
    helpers.dedup();
    let helper = unique(helpers, "settings sidebar icon table")?;
    relative(image, helper + 6)
}

/// Whether the function at `target` copies one sidebar row into a list.
fn is_row_push(image: &Image, target: usize) -> bool {
    image
        .read(target, PUSH_PROLOGUE.span())
        .is_some_and(|code| PUSH_PROLOGUE.matches(code))
        && crate::code::function(image, target).is_some_and(|body| {
            body.iter().any(|instruction| {
                instruction.mnemonic() == iced_x86::Mnemonic::Imul
                    && instruction.op_count() == 3
                    && instruction.immediate(2) == NAV_ROW_SIZE
            })
        })
}

pub(super) fn locate_at(image: &Image, nav_site: usize, pages: Pages) -> Result<Located, String> {
    let (render, _) = image
        .function(nav_site)
        .ok_or("missing settings host function")?;
    let (nav_hook, drop_list) = if nav_call(image, render) == Ok(nav_site) {
        let nav = direct_target(image, nav_site)?;
        let nav_drop = unique(
            NAV_DROP.find_in(function_code(image, nav)?),
            "native sidebar list drop",
        )?;
        let drop_list = direct_target(image, nav + nav_drop + 3)?;
        if !is_nav_prologue(image, nav) {
            return Err("settings sidebar prologues changed".into());
        }
        (NavHook::Function(nav), drop_list)
    } else if let Ok((site, drop_list)) = inlined_nav_site(image, render)
        && site == nav_site
    {
        let bytes = image
            .read(site, INLINED_NAV_CALL.span())
            .ok_or("missing inlined sidebar call")?;
        let original_prefix: [u8; 12] = bytes[..12].try_into().unwrap();
        let cfg_fptr = relative(image, site + 14)?;
        (
            NavHook::Inlined {
                site,
                original_prefix,
                cfg_fptr,
                return_to: site + INLINED_NAV_CALL.span(),
            },
            drop_list,
        )
    } else {
        return Err("settings sidebar list call changed".into());
    };
    let code = function_code(image, render)?;
    let table = unique(group_tables(image, render), "settings sidebar group table")?;
    let count = old_phoenix_group_count(image, table, pages)?;
    let body = crate::code::function(image, render).ok_or("missing settings host function")?;
    let mut targets: Vec<usize> = crate::code::calls(&body)
        .into_iter()
        .map(|call| call.target)
        .collect();
    targets.sort_unstable();
    targets.dedup();
    let pushes: Vec<_> = targets.iter().copied().filter(|&target| is_row_push(image, target)).collect();
    // SAFETY: these function shapes validate the ABI and the native row size.
    let insert = unsafe {
        if pushes.is_empty() {
            let reserves = targets.into_iter().filter(|&target| {
                image.read(target, RESERVE_ROW.span()).is_some_and(|bytes| RESERVE_ROW.matches(bytes))
            }).collect();
            let reserve = unique(reserves, "settings sidebar row capacity helper")?;
            RowInsert::Reserve(std::mem::transmute::<usize, ReserveRow>(reserve))
        } else {
            let push = unique(pushes, "settings sidebar list insertion")?;
            RowInsert::Native(std::mem::transmute::<usize, Push>(push))
        }
    };
    let icons = find_icons_table(image, render, code, &body)?;
    let icon = |page: usize| {
        let bytes = image
            .read(icons + page * 2, 2)
            .ok_or("missing sidebar icon")?;
        Ok::<_, String>(u16::from_le_bytes(bytes.try_into().unwrap()))
    };

    if !is_render_prologue(image, render) {
        return Err("settings sidebar prologues changed".into());
    }
    // SAFETY: each callback's call site and layout were validated above.
    let backend = unsafe {
        Backend {
            insert,
            drop_list: std::mem::transmute::<usize, DropList>(drop_list),
            plugin_icon: icon(pages.developer.into())?,
            theme_icon: icon(pages.appearance.into())?,
            accessibility_icon: icon(pages.accessibility.into())?,
        }
    };
    Ok(Located {
        render,
        nav: nav_hook,
        old_row_count: count,
        backend,
    })
}

impl Located {
    /// The Developer link's icon in `image`, as [`find_icons`] finds it.
    #[cfg(test)]
    pub(super) fn developer_icon(&self, image: &Image) -> Result<u16, String> {
        self.backend.wrench(image)
    }

    /// The old "Other" group's row count, which the caller patches.
    pub(super) fn old_row_count(&self) -> usize {
        self.old_row_count
    }
}

/// Hooks the sidebar builder through the caller's journal.
///
/// # Safety
/// As for [`super::Patches::hook`]: Phoenix must not be running settings code.
pub(super) unsafe fn install_hooks(
    patches: &mut super::Patches<'_>,
    located: Located,
) -> Result<(), String> {
    // SAFETY: the detours have the hooked functions' exact ABIs.
    unsafe {
        let render = patches.hook(located.render, protoncord_hook::detour!(render_detour, 6))?;
        ORIGINAL_RENDER
            .set(std::mem::transmute::<usize, Render>(render))
            .map_err(|_| "settings renderer already installed")?;
        match located.nav {
            NavHook::Function(nav) => {
                let nav = patches.hook(nav, protoncord_hook::detour!(nav_detour, 6))?;
                ORIGINAL_NAV
                    .set(std::mem::transmute::<usize, BuildNav>(nav))
                    .map_err(|_| "settings sidebar already installed")?;
            }
            NavHook::Inlined {
                site,
                original_prefix,
                cfg_fptr,
                return_to,
            } => {
                let stub = place_inlined_nav_stub(
                    original_prefix,
                    inlined_nav_detour as *const () as usize,
                    cfg_fptr,
                    return_to,
                )?;
                let mut jump = [0x90u8; 18];
                jump[..6].copy_from_slice(&[0xff, 0x25, 0, 0, 0, 0]);
                jump[6..14].copy_from_slice(&stub.to_le_bytes());
                patches.apply(site, &jump)?;
            }
        }
    }
    BACKEND
        .set(located.backend)
        .map_err(|_| "settings sidebar backend already installed".to_owned())
}

/// Places a W^X (RW -> RX) stub for the inlined `BuildNav` CFG call site:
/// runs the moved 12-byte prefix, saves Win64 argument registers + `rax`,
/// invokes `inlined_nav_detour(rows)` with `[orig_rsp + 0x20]`, restores the
/// registers, calls `[cfg_fptr]`, and jumps back to `return_to`.
unsafe fn place_inlined_nav_stub(
    original_prefix: [u8; 12],
    detour: usize,
    cfg_fptr: usize,
    return_to: usize,
) -> Result<usize, String> {
    use windows_sys::Win32::System::{
        Diagnostics::Debug::FlushInstructionCache,
        Memory::{
            MEM_COMMIT, MEM_RESERVE, PAGE_EXECUTE_READ, PAGE_PROTECTION_FLAGS, PAGE_READWRITE,
            VirtualAlloc, VirtualProtect,
        },
        Threading::GetCurrentProcess,
    };
    let mut code = Vec::with_capacity(128);
    code.extend_from_slice(&original_prefix);
    // sub rsp, 0x60 (keeps 16-byte stack alignment; [rsp+0x80] == [orig_rsp+0x20] == rows)
    code.extend_from_slice(&[0x48, 0x83, 0xec, 0x60]);
    // save rax, rcx, rdx, r8, r9 above the 32-byte Win64 shadow space
    code.extend_from_slice(&[0x48, 0x89, 0x44, 0x24, 0x20]);
    code.extend_from_slice(&[0x48, 0x89, 0x4c, 0x24, 0x28]);
    code.extend_from_slice(&[0x48, 0x89, 0x54, 0x24, 0x30]);
    code.extend_from_slice(&[0x4c, 0x89, 0x44, 0x24, 0x38]);
    code.extend_from_slice(&[0x4c, 0x89, 0x4c, 0x24, 0x40]);
    // mov rcx, [rsp + 0x80] (rows: *mut NavRows)
    code.extend_from_slice(&[0x48, 0x8b, 0x8c, 0x24, 0x80, 0x00, 0x00, 0x00]);
    // mov r10, detour; call r10
    code.extend_from_slice(&[0x49, 0xba]);
    code.extend_from_slice(&detour.to_le_bytes());
    code.extend_from_slice(&[0x41, 0xff, 0xd2]);
    // restore rax, rcx, rdx, r8, r9
    code.extend_from_slice(&[0x48, 0x8b, 0x44, 0x24, 0x20]);
    code.extend_from_slice(&[0x48, 0x8b, 0x4c, 0x24, 0x28]);
    code.extend_from_slice(&[0x48, 0x8b, 0x54, 0x24, 0x30]);
    code.extend_from_slice(&[0x4c, 0x8b, 0x44, 0x24, 0x38]);
    code.extend_from_slice(&[0x4c, 0x8b, 0x4c, 0x24, 0x40]);
    // add rsp, 0x60
    code.extend_from_slice(&[0x48, 0x83, 0xc4, 0x60]);
    // mov r10, cfg_fptr; call qword ptr [r10]
    code.extend_from_slice(&[0x49, 0xba]);
    code.extend_from_slice(&cfg_fptr.to_le_bytes());
    code.extend_from_slice(&[0x41, 0xff, 0x12]);
    // jmp qword ptr [rip + 0]; return_to
    code.extend_from_slice(&[0xff, 0x25, 0, 0, 0, 0]);
    code.extend_from_slice(&return_to.to_le_bytes());

    // SAFETY: page is allocated RW, populated once before anyone jumps to it,
    // transitioned to RX (W^X), and instruction-cache flushed.
    unsafe {
        let page = VirtualAlloc(std::ptr::null(), 4096, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE);
        if page.is_null() {
            return Err("cannot allocate sidebar trampoline page".into());
        }
        std::ptr::copy_nonoverlapping(code.as_ptr(), page.cast::<u8>(), code.len());
        let mut previous: PAGE_PROTECTION_FLAGS = 0;
        if VirtualProtect(page, 4096, PAGE_EXECUTE_READ, &mut previous) == 0 {
            return Err("cannot protect sidebar trampoline page".into());
        }
        FlushInstructionCache(GetCurrentProcess(), page, code.len());
        Ok(page as usize)
    }
}

unsafe extern "C" fn inlined_nav_detour(rows: *mut NavRows) {
    if PAGE_READY.get().is_some() && !rows.is_null() {
        let _ = std::panic::catch_unwind(|| {
            if let Some(backend) = BACKEND.get() {
                // SAFETY: Phoenix's inlined BuildNav owns and supplies a live
                // NavRows Vec for the duration of this call.
                unsafe { insert_group(rows, backend) };
            }
        });
    }
}

fn old_phoenix_group_count(image: &Image, table: usize, pages: Pages) -> Result<usize, String> {
    let mut found = Vec::new();
    for index in 0..GROUPS {
        let group = table + index * GROUP_SIZE;
        let name = UTILITY_GROUP;
        let label = image
            .read_usize(group + 8)
            .ok_or("invalid sidebar group label")?;
        if image.read_usize(group + 16) != Some(name.len())
            || image.read(label, name.len()) != Some(name)
        {
            continue;
        }
        let listed = image
            .read_usize(group + 48)
            .ok_or("missing Other sidebar pages")?;
        if image.read_usize(group + 56) == Some(2)
            && image.read(listed, 2) == Some(&[pages.developer, pages.protonncord])
        {
            found.push(group + 56);
        }
    }
    unique(found, "original Phoenix sidebar row")
}

fn function_code(image: &Image, address: usize) -> Result<&[u8], String> {
    image
        .function_code(address)
        .ok_or_else(|| "sidebar target is not a mapped function entry".into())
}

fn unique<T>(mut found: Vec<T>, what: &str) -> Result<T, String> {
    if found.len() != 1 {
        return Err(format!("{what} expected one match, found {}", found.len()));
    }
    Ok(found.pop().unwrap())
}

fn relative(image: &Image, displacement: usize) -> Result<usize, String> {
    image
        .rel32(displacement)
        .ok_or_else(|| "missing RIP displacement".into())
}

fn direct_target(image: &Image, call: usize) -> Result<usize, String> {
    if image.read(call, 1) != Some(&[0xe8]) {
        return Err("expected a direct sidebar call".into());
    }
    let target = relative(image, call + 1)?;
    if !image.is_code(target) {
        return Err("sidebar call target is outside executable memory".into());
    }
    Ok(target)
}

pub(super) unsafe fn resolve_page(state: *mut u8) -> (u8, bool) {
    // SAFETY: both render hooks receive a live HostState from Phoenix.
    let slot = unsafe { state.add(PAGE_OFFSET.load(Ordering::Acquire)) };
    let old_page = unsafe { slot.read() };
    let mut page = old_page;
    let protonncord = protonncord_page();
    if let Some(requested) = REQUESTED.take() {
        SELECTED.set(Some(requested));
        page = protonncord;
        unsafe { slot.write(page) };
    } else if page != protonncord {
        if SELECTED.take().is_some() {
            HISTORY.with_borrow_mut(|history| *history = History::default());
        }
    } else if SELECTED.get().is_none() {
        SELECTED.set(Some(Page::Plugins));
    }
    (page, old_page != protonncord && page == protonncord)
}

unsafe extern "C" fn render_detour(
    output: *mut gpui::RawAnyElement,
    state: *mut u8,
    data: *mut c_void,
    vtable: *mut c_void,
    window: *mut c_void,
    cx: *mut c_void,
) -> *mut gpui::RawAnyElement {
    if PAGE_READY.get().is_some() && !state.is_null() {
        // SAFETY: Phoenix supplies its live settings state.
        let switched = std::panic::catch_unwind(|| unsafe { resolve_page(state).1 }).unwrap_or(false);
        if switched {
            // UserSettingsModal reads `state[page]` before SidebarView renders;
            // schedule a follow-up refresh now that `state[page]` is 24 so the
            // content pane switches immediately without needing a second click.
            crate::window::refresh();
        }
    }
    let original = ORIGINAL_RENDER
        .get()
        .expect("settings renderer trampoline installed");
    unsafe { original(output, state, data, vtable, window, cx) }
}

unsafe extern "C" fn nav_detour(
    output: *mut c_void,
    state: *mut c_void,
    content: *mut c_void,
    rows: *mut NavRows,
    window: *mut c_void,
    cx: *mut c_void,
) -> *mut c_void {
    if PAGE_READY.get().is_some() && !rows.is_null() {
        let _ = std::panic::catch_unwind(|| {
            if let Some(backend) = BACKEND.get() {
                // SAFETY: the native builder owns and supplies a live sidebar
                // Vec for the duration of this call.
                unsafe { insert_group(rows, backend) };
            }
        });
    }
    let original = ORIGINAL_NAV
        .get()
        .expect("settings sidebar trampoline installed");
    unsafe { original(output, state, content, rows, window, cx) }
}

/// The Plugins link's icon, a puzzle piece: not Phoenix's own Developer
/// page's, which is right under the group. `None` until the composer's
/// icons are known.
fn plugin_icon() -> Option<u16> {
    static ICON: OnceLock<u16> = OnceLock::new();
    ICON.get().copied().or_else(|| {
        let icon = crate::composer::icon_id("PuzzlePiece")?;
        Some(*ICON.get_or_init(|| icon))
    })
}

unsafe fn insert_group(rows: *mut NavRows, backend: &Backend) {
    // Plugin settings pages open from their plugin's card, not the sidebar.
    let links = [
        Link {
            id: "protonncord-sidebar-plugins",
            title: "Plugins".into(),
            page: Page::Plugins,
            icon: plugin_icon().unwrap_or(backend.plugin_icon),
        },
        Link {
            id: "protonncord-sidebar-themes",
            title: "Themes".into(),
            page: Page::Themes,
            icon: backend.theme_icon,
        },
        Link {
            id: "protonncord-sidebar-developer",
            // Not "Developer": Phoenix has a row of that name under this group.
            title: "Diagnostics".into(),
            page: Page::Developer,
            icon: match DEVELOPER_ICON.load(Ordering::Acquire) {
                0 => backend.plugin_icon,
                wrench => wrench,
            },
        },
    ];
    // Phoenix ends with the Developer / Log Out group. Place ProtonnCord
    // before that group's divider so Log Out stays at the bottom.
    let previous_length = unsafe { (*rows).length };
    let last_group = (0..previous_length)
        .rev()
        .find(|&index| unsafe { (*(*rows).entries.add(index)).tag() } == DIVIDER);
    unsafe {
        backend.insert.push(rows, NavRow::empty(DIVIDER));
        backend.insert.push(rows, NavRow::heading(SIDEBAR_TITLE));
    };
    for link in links {
        // A plugin's page is reached from the Plugins page and is part of it.
        let here = match selected() {
            Some(Page::Extension(_) | Page::Review(_)) => link.page == Page::Plugins,
            // And a theme's editor from the Themes page.
            Some(Page::Theme(_)) => link.page == Page::Themes,
            page => page == Some(link.page),
        };
        unsafe { backend.insert.push(rows, NavRow::action(&link, here)) };
    }
    if let Some(start) = last_group {
        unsafe {
            let rows = &mut *rows;
            let entries = std::slice::from_raw_parts_mut(rows.entries, rows.length);
            entries[start..].rotate_left(previous_length - start);
        }
    }
}

/// Run the same row producer against an empty native list, proving that
/// registration does not depend on a Phoenix label or action being present.
pub(super) fn verify_entries() -> bool {
    let Some(backend) = BACKEND.get() else {
        return false;
    };
    let mut rows = NavRows {
        capacity: 0,
        entries: std::ptr::NonNull::dangling().as_ptr(),
        length: 0,
    };
    // SAFETY: Phoenix's Vec push initializes ownership of the empty list.
    // Its Vec destructor frees every row and the resulting allocation.
    unsafe {
        insert_group(&raw mut rows, backend);
        let entries = slice::from_raw_parts(rows.entries, rows.length);
        let ok = matches!(entries, [divider, heading, plugins, themes, developer, ..]
            if divider.tag() == DIVIDER
                && heading.tag() == HEADING && heading.string_eq(8, SIDEBAR_TITLE)
                && plugins.tag() == 0 && plugins.string_eq(0x20, "Plugins")
                && themes.tag() == 0 && themes.string_eq(0x20, "Themes")
                && developer.tag() == 0 && developer.string_eq(0x20, "Diagnostics"));
        (backend.drop_list)(&raw mut rows);
        ok
    }
}
