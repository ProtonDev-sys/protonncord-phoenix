//! Native composer toolbar button injection for plugins (e.g. Secure Messaging's
//! E2EE lock button beside the Gift / GIF / Sticker / Emoji / Apps buttons).
//!
//! Uses Strategy A from `target/review/composer-research.md`:
//! 1. Detours `composer_render` with a thin RAII thread-local capturing the
//!    current `channel_id: u64` directly from register `r8` (zero `ChatComposer`
//!    field-offset coupling).
//! 2. Detours `when_apps` (which is called unconditionally on every composer
//!    render even when the Apps button is hidden) and appends each plugin's
//!    composer button as a 32×32 `mana_gpui::components::clickable::Clickable`
//!    containing a 20×20 coloured `gpui::Svg`, native tooltip, and click handler
//!    calling `settings::dispatch(plugin, COMPOSER_EVENT_ID, channel_id, 1)`.

use crate::{
    code::{self, Value},
    compatibility::task,
    settings::{
        self, Anchors, DivChildAny, DivInfo, RawAnyElement, SharedString, StyleFields, intern,
        phoenix_alloc, rc_setter, style_fields,
    },
    sites::Site,
};
use iced_x86::{Code, Mnemonic, OpKind, Register};
use protoncord_hook::Image;
use protoncord_phoenix_api::{
    COMPOSER_ACTIVE, COMPOSER_DANGER, COMPOSER_EVENT_ID, COMPOSER_HIDDEN, COMPOSER_NEUTRAL,
    COMPOSER_WARNING,
};
use std::{
    cell::Cell,
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    ffi::c_void,
    sync::{
        LazyLock, Mutex, OnceLock, PoisonError,
        atomic::{AtomicU64, Ordering},
    },
};

pub(crate) const GIFT_WRAP: &[u8] = b"gift-button.wrap";
pub(crate) const COMPOSER_FIELD: &[u8] = b"composer-field";
pub(crate) const APPS_BUTTON: &[u8] = b"apps-button";
pub(crate) const OPEN_STICKER: &[u8] = b"Open sticker picker";
pub(crate) const SEND_MESSAGE_LABEL: &[u8] = b"Send Message";
pub(crate) const SEND_MESSAGE_ID: &[u8] = b"SEND_MESSAGE";
/// The ID of the icon on the button that sends a new thread's first
/// message.
pub(crate) const THREAD_SEND: &[u8] = b"create-thread-send-fg";
pub(crate) const REPLY_MENTION_ON: &[u8] = b"REPLY_MENTION_ON_TOOLTIP";
pub(crate) const REPLY_MENTION_OFF: &[u8] = b"REPLY_MENTION_OFF_TOOLTIP";
pub(crate) const ATTACH_A11Y: &[u8] = b"CHAT_ATTACH_PLUS_BUTTON_A11Y_LABEL";
/// The name a `Clickable`'s element gives itself.
const CLICKABLE: &[u8] = b"leyline::hosted::clickable::Clickable";

const ICON_LOCK: &str = "icons/Lock.svg";
const ICON_UNLOCKED: &str = "icons/LockUnlocked.svg";
const ICON_WARNING: &str = "icons/Warning.svg";

const DIV_CAPACITY: usize = 0x800;
const CLICKABLE_CAPACITY: usize = 0x1000;
const SVG_CAPACITY: usize = 0x1000;

#[repr(C, align(16))]
struct Buffer<const N: usize>([u8; N]);

impl<const N: usize> Buffer<N> {
    const fn new() -> Self {
        Self([0; N])
    }

    fn write<T>(&mut self, offset: usize, value: T) {
        assert!(offset.checked_add(size_of::<T>()).is_some_and(|end| end <= N));
        // SAFETY: assertion guarantees bounds; unaligned write is safe.
        unsafe {
            self.0
                .as_mut_ptr()
                .add(offset)
                .cast::<T>()
                .write_unaligned(value);
        }
    }
}

type Div = Buffer<DIV_CAPACITY>;
type Clickable = Buffer<CLICKABLE_CAPACITY>;
type Svg = Buffer<SVG_CAPACITY>;

type ComposerRenderFn = unsafe extern "C" fn(
    *mut c_void,
    *mut c_void,
    u64,
    *const c_void,
    *mut c_void,
    *mut c_void,
) -> *mut c_void;
type WhenAppsFn = unsafe extern "C" fn(*mut Div, *mut Div, bool, *mut c_void) -> *mut Div;
/// The Apps button's registered function: `Option<AnyElement>` out, then
/// what the toolbar gives it (five in 2.0.101321; six are passed on).
type AppsButtonFn = unsafe extern "C" fn(*mut u8, usize, usize, usize, usize, usize) -> *mut u8;
type DivChildClickableFn = unsafe extern "C" fn(*mut Div, *mut Div, *mut Clickable) -> *mut Div;
/// `Clickable::into_any(out, clickable, location)`.
type ClickableIntoAnyFn = unsafe extern "C" fn(*mut u8, *mut Clickable, *const c_void) -> *mut u8;
/// Adds an `Option<AnyElement>` to a `Div`'s children.
type ExtendFn = unsafe extern "C" fn(*mut u8, *mut u8);
type ClickableNewFn =
    unsafe extern "C" fn(*mut Clickable, *const u8, usize, *mut SharedString) -> *mut Clickable;
type ClickableMapFn = unsafe extern "C" fn(*mut Clickable, *mut Clickable) -> *mut Clickable;
type ClickableF32Fn = unsafe extern "C" fn(*mut Clickable, *mut Clickable, f32) -> *mut Clickable;
type ClickableChildSvgFn =
    unsafe extern "C" fn(*mut Clickable, *mut Clickable, *mut Svg) -> *mut Clickable;
type ClickableTooltipFn =
    unsafe extern "C" fn(*mut Clickable, *mut Clickable, *mut SharedString) -> *mut Clickable;
type SvgNewFn = unsafe extern "C" fn(*mut Svg, *const c_void) -> *mut Svg;
type SvgPathFn = unsafe extern "C" fn(*mut Svg, *mut Svg, *const u8, usize) -> *mut Svg;
type SvgSizeFn = unsafe extern "C" fn(*mut Svg, *mut Svg, f32) -> *mut Svg;
type SvgColorFn = unsafe extern "C" fn(*mut Svg, *mut Svg, *const [f32; 4]) -> *mut Svg;
/// `scale(&KEY)`, reading the UI scale from a thread local. A getter that
/// loads the key itself ignores the argument.
type UiScaleFn = unsafe extern "C" fn(usize) -> f32;

/// How a `Clickable` gets into a `Div`.
enum AddClickable {
    Child(DivChildClickableFn),
    /// As an element made of it.
    Element(ClickableIntoAnyFn),
}

struct State {
    render_orig: ComposerRenderFn,
    /// The trampoline to `when_apps` or the Apps button's function, as
    /// the plan's `apps` says.
    apps_orig: usize,
    add_clickable: AddClickable,
    div_child_any: DivChildAny,
    /// Where a `Div`'s children are and what adds an element to them, where
    /// [`extend_div`] stands in for `Div::child::<AnyElement>`.
    div_extend: Option<(usize, ExtendFn)>,
    clickable_new: ClickableNewFn,
    clickable_relative: ClickableMapFn,
    clickable_size: ClickableF32Fn,
    clickable_flex: ClickableMapFn,
    clickable_items_center: ClickableMapFn,
    clickable_justify_center: ClickableMapFn,
    clickable_rounded: ClickableF32Fn,
    clickable_child_svg: ClickableChildSvgFn,
    clickable_tooltip: Option<ClickableTooltipFn>,
    svg_new: SvgNewFn,
    svg_path: SvgPathFn,
    svg_size: SvgSizeFn,
    svg_color: SvgColorFn,
    ui_scale: Option<(UiScaleFn, usize)>,
    svg_location: usize,
    div_size: usize,
    clickable_on_click: usize,
}

// SAFETY: immutable after startup install; holds only Phoenix function pointers and layout offsets.
unsafe impl Send for State {}
unsafe impl Sync for State {}

static STATE: OnceLock<State> = OnceLock::new();
static LAST_CHANNEL: AtomicU64 = AtomicU64::new(0);
/// How many times Phoenix has drawn a conversation's message box.
static RENDERS: AtomicU64 = AtomicU64::new(0);

/// `Div::child::<AnyElement>`, where the composer was found.
pub(crate) fn div_child_any() -> Option<DivChildAny> {
    STATE.get().map(|state| state.div_child_any)
}

/// `Div::child::<Option<AnyElement>>(out, div, element)`, of what the
/// settings found that adds an element to a `Div`'s children.
unsafe extern "C" fn extend_div(out: *mut u8, div: *mut u8, element: *mut u8) -> *mut u8 {
    if let Some(state) = STATE.get()
        && let Some((children, extend)) = state.div_extend
    {
        // SAFETY: the children lie in the `Div` the caller moves in, and
        // the element is moved into them; then the `Div` is moved out.
        unsafe {
            extend(div.add(children), element);
            std::ptr::copy_nonoverlapping(div, out, state.div_size);
        }
    }
    out
}

/// The most recent non-zero channel rendered by Phoenix's chat composer.
pub(crate) fn last_channel() -> u64 {
    LAST_CHANNEL.load(Ordering::Relaxed)
}

/// The most text `type_text` takes, in bytes.
pub(crate) const MAX_TYPED_TEXT: usize = 4000;

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum TypeError {
    /// Empty, too long, or holding a line break or another control
    /// character, which typing cannot give the message box.
    Text,
    /// The message box Phoenix shows last is another conversation's.
    NotOpen,
    /// The key handler is not hooked, there is no window yet, or Phoenix
    /// did not answer the focus press in time.
    Unavailable,
    /// Called on Phoenix's own thread, which would have to answer it.
    PhoenixThread,
}

/// Whether `text` can be typed: one line, without control characters.
pub(crate) fn typable(text: &str) -> bool {
    !text.is_empty() && text.len() <= MAX_TYPED_TEXT && !text.chars().any(char::is_control)
}

/// Waits up to `limit` for `ready` to give a value.
fn wait_for<T>(limit: std::time::Duration, ready: impl Fn() -> Option<T>) -> Option<T> {
    let deadline = std::time::Instant::now() + limit;
    loop {
        if let Some(value) = ready() {
            return Some(value);
        }
        if std::time::Instant::now() > deadline {
            return None;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

/// Types `text` into the message box of `channel`, at its cursor, as typing
/// on the keyboard does. Phoenix must be showing that conversation. Blocks
/// for up to about a second and a half; never call it on Phoenix's thread.
///
/// The keyboard goes to the message box first ([`focus_message_box`]). The
/// message box takes characters once it has been drawn with the focus, so
/// they are posted after that draw, as `WM_CHAR`. If the user is typing in
/// another text field, such as the search box, the text goes there.
pub(crate) fn type_text(channel: u64, text: &str) -> Result<(), TypeError> {
    use windows_sys::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_CHAR};
    static TYPING: Mutex<()> = Mutex::new(());
    if !typable(text) {
        return Err(TypeError::Text);
    }
    if channel == 0 || last_channel() != channel {
        return Err(TypeError::NotOpen);
    }
    let _one_at_a_time = TYPING.lock().unwrap_or_else(PoisonError::into_inner);
    let (window, moved, redrawn) = focus_message_box()?;
    // SAFETY: messages posted to Phoenix's own window, in order.
    unsafe {
        for unit in text.encode_utf16() {
            PostMessageW(window, WM_CHAR, usize::from(unit), 1);
        }
    }
    crate::log(
        "composer",
        "INFO",
        &format!(
            "typed {} characters into the message box ({}, {})",
            text.chars().count(),
            if moved { "the focus moved to it" } else { "it had the focus" },
            if redrawn { "drawn again" } else { "not drawn again" }
        ),
    );
    Ok(())
}

/// Gives the keyboard to the message box of the conversation shown, as a
/// click in it does, unless the user is in another text field. Blocks for
/// up to about a second and a half; never call it on Phoenix's thread.
/// Phoenix's window, whether the focus moved, and whether Phoenix drew
/// again after.
///
/// Clicking a button, such as a composer button, takes the keyboard focus.
/// So a key press is posted, marked for the key handler's hook (see
/// `client::no_f1`). Outside a text field, Phoenix moves the focus to the
/// message box and types the key's letter there, which a Backspace then
/// takes away. In the message box, the hook keeps the key from typing
/// anything.
pub(crate) fn focus_message_box() -> Result<(windows_sys::Win32::Foundation::HWND, bool, bool), TypeError> {
    use std::time::Duration;
    use windows_sys::Win32::{
        System::Threading::GetCurrentThreadId,
        UI::WindowsAndMessaging::{GetWindowThreadProcessId, PostMessageW, WM_KEYDOWN, WM_KEYUP},
    };
    const VK_BACK: usize = 0x08;
    const BACK_DOWN: isize = (0x0E << 16) | 1;
    const BACK_UP: isize = BACK_DOWN | (1 << 30) | (1 << 31);
    static FOCUSING: Mutex<()> = Mutex::new(());
    let window = crate::window::handle();
    if window.is_null() || !crate::client::focus_press_installed() {
        return Err(TypeError::Unavailable);
    }
    // SAFETY: a query about a window handle.
    if unsafe { GetWindowThreadProcessId(window, std::ptr::null_mut()) == GetCurrentThreadId() } {
        return Err(TypeError::PhoenixThread);
    }
    let _one_at_a_time = FOCUSING.lock().unwrap_or_else(PoisonError::into_inner);
    let drawn = RENDERS.load(Ordering::Acquire);
    crate::client::forget_focus_answer();
    // SAFETY: a message posted to Phoenix's own window.
    if unsafe { PostMessageW(window, WM_KEYDOWN, crate::client::FOCUS_KEY, crate::client::FOCUS_PRESS) } == 0 {
        return Err(TypeError::Unavailable);
    }
    let Some(typed_its_letter) = wait_for(Duration::from_secs(1), crate::client::focus_answer) else {
        return Err(TypeError::Unavailable);
    };
    // Without a change of focus nothing is drawn, and the wait runs out.
    let redrawn = wait_for(Duration::from_millis(500), || (RENDERS.load(Ordering::Acquire) != drawn).then_some(())).is_some();
    if typed_its_letter {
        // SAFETY: messages posted to Phoenix's own window, in order.
        unsafe {
            PostMessageW(window, WM_KEYDOWN, VK_BACK, BACK_DOWN);
            PostMessageW(window, WM_KEYUP, VK_BACK, BACK_UP);
        }
    }
    Ok((window, typed_its_letter, redrawn))
}

thread_local! {
    static CURRENT_CHANNEL: Cell<Option<u64>> = const { Cell::new(None) };
}

/// The conversation whose message box is being drawn on this thread.
pub(crate) fn drawing() -> Option<u64> {
    CURRENT_CHANNEL.with(Cell::get)
}

pub(crate) struct FoundSites {
    pub(crate) render: Site,
    pub(crate) when_apps: Site,
    pub(crate) apps_closure: Site,
    /// References used to verify the registered toolbar layout on 2.0.101321+.
    pub(crate) apps_references: Vec<usize>,
    pub(crate) sticker_closure: Site,
    pub(crate) send_closure: Site,
    pub(crate) thread_send: Site,
    pub(crate) reply_mention: Site,
}

fn unique(mut found: Vec<usize>, what: &str) -> Site {
    found.sort_unstable();
    found.dedup();
    match found[..] {
        [one] => Ok(one),
        [] => Err(format!("this Phoenix build has no known {what}")),
        _ => Err(format!("{what}: {} candidates", found.len())),
    }
}

fn registration_references(image: &Image, function: usize) -> Vec<usize> {
    image.lea_references(&[function]).into_iter().map(|(_, site)| site).collect()
}

fn registrars(image: &Image, function: usize) -> Vec<usize> {
    registrars_at(image, function, &registration_references(image, function))
}

/// What `function` is registered with: the functions called just after
/// its address is taken, as Discord registers each of the composer
/// toolbar's buttons (2.0.101321 on).
fn registrars_at(image: &Image, function: usize, references: &[usize]) -> Vec<usize> {
    let mut found: Vec<usize> = references
        .iter()
        .filter_map(|&site| {
            let (start, _) = image.function(site)?;
            let body = code::function(image, start)?;
            // A cached reference is only a hint. Decode the instruction
            // again and check both its destination and the following call.
            let at = body.iter().position(|ins| {
                ins.ip() as usize == site
                    && ins.mnemonic() == Mnemonic::Lea
                    && ins.is_ip_rel_memory_operand()
                    && ins.ip_rel_memory_address() as usize == function
            })?;
            body[at + 1..]
                .iter()
                .take(8)
                .find(|ins| ins.mnemonic() == Mnemonic::Call && ins.op0_kind() == OpKind::NearBranch64)
                .map(|ins| ins.near_branch64() as usize)
        })
        .collect();
    found.sort_unstable();
    found.dedup();
    found
}

fn intersect(a: Vec<usize>, b: Vec<usize>) -> Vec<usize> {
    let set: HashSet<usize> = b.into_iter().collect();
    a.into_iter().filter(|id| set.contains(id)).collect()
}

pub(crate) fn find_sites(anchors: &Anchors) -> FoundSites {
    // The field and the Attach button's label: 2.0.101321 moved the Gift
    // button out of the renderer, into a function Discord registers.
    let render = unique(
        intersect(
            anchors.functions_loading(ATTACH_A11Y),
            anchors.functions_loading(COMPOSER_FIELD),
        ),
        "composer renderer",
    );
    let apps_closure = unique(
        anchors.functions_loading(APPS_BUTTON),
        "composer apps closure",
    );
    let sticker_candidates = anchors.functions_loading(OPEN_STICKER);
    let reply_mention = unique(
        intersect(
            anchors.functions_loading(REPLY_MENTION_ON),
            anchors.functions_loading(REPLY_MENTION_OFF),
        ),
        "composer reply-mention toggle",
    );

    let send_candidates = intersect(
        anchors.functions_loading(SEND_MESSAGE_LABEL),
        anchors.functions_loading(SEND_MESSAGE_ID),
    );

    let render_callees: HashSet<usize> = render
        .as_ref()
        .ok()
        .and_then(|&func| code::call_targets(anchors.image, func))
        .unwrap_or_default()
        .into_iter()
        .collect();

    let mut targets = Vec::new();
    if let Ok(func) = apps_closure {
        targets.push(func);
    }
    targets.extend(&send_candidates);

    let refs = anchors.image.call_references(&targets);
    let callers_of = |target: usize| -> Vec<usize> {
        let mut out: Vec<usize> = refs
            .iter()
            .filter(|&&(t, _)| t == target)
            .filter_map(|&(_, site)| anchors.image.function(site).map(|(start, _)| start))
            .collect();
        out.sort_unstable();
        out.dedup();
        out
    };

    let apps_references = apps_closure.as_ref()
        .map(|&apps| registration_references(anchors.image, apps))
        .unwrap_or_default();
    let toolbar = apps_closure.as_ref()
        .map(|&apps| registrars_at(anchors.image, apps, &apps_references))
        .unwrap_or_default();
    let when_apps = apps_closure.as_ref().map_err(Clone::clone).and_then(|&apps| {
        let matches: Vec<usize> = callers_of(apps)
            .into_iter()
            .filter(|caller| render_callees.contains(caller))
            .collect();
        if matches.is_empty() && !toolbar.is_empty() {
            // 2.0.101321 registers each toolbar button's own function, and
            // the toolbar calls them itself.
            return Ok(apps);
        }
        unique(matches, "composer when_apps wrapper")
    });

    // 2.0.101321 also has a sticker button in another toolbar; the
    // composer's is registered with the toolbar the Apps button is.
    let sticker_closure = if sticker_candidates.len() > 1 && !toolbar.is_empty() {
        let registered: Vec<usize> = sticker_candidates
            .into_iter()
            .filter(|&cand| registrars(anchors.image, cand).iter().any(|registrar| toolbar.contains(registrar)))
            .collect();
        unique(registered, "composer sticker closure")
    } else {
        unique(sticker_candidates, "composer sticker closure")
    };

    let send_closure = {
        let matches: Vec<usize> = send_candidates
            .iter()
            .copied()
            .filter(|&cand| {
                let callers = callers_of(cand);
                callers.len() == 1 && render_callees.contains(&callers[0])
            })
            .collect();
        // 2.0.101321 registers the Send button with the toolbar, as it
        // does the Apps button.
        if matches.is_empty() && !toolbar.is_empty() {
            let registered: Vec<usize> = send_candidates
                .into_iter()
                .filter(|&cand| registrars(anchors.image, cand).iter().any(|registrar| toolbar.contains(registrar)))
                .collect();
            unique(registered, "composer send closure")
        } else {
            unique(matches, "composer send closure")
        }
    };

    FoundSites {
        render,
        when_apps,
        apps_closure,
        apps_references,
        sticker_closure,
        send_closure,
        thread_send: unique(anchors.functions_loading(THREAD_SEND), "send button of a new thread"),
        reply_mention,
    }
}

/// How Phoenix draws the Apps button ProtonnCord puts its buttons after.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Apps {
    /// `when_apps(out, row, shown, env) -> Div`, which the renderer calls
    /// with the toolbar's row (until 2.0.100863).
    Wrapper,
    /// The Apps button's own function, which Discord registers for the
    /// toolbar and which gives an `Option<AnyElement>` (2.0.101321 on).
    Registered,
}

/// What adds the Attach button to its row in Phoenix's composer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AddsClickable {
    /// `Div::child::<Clickable>(out, div, clickable)`.
    Child(usize),
    /// `Clickable::into_any(out, clickable, location)`: since 2.0.102306
    /// the row is an `El` of `leyline`'s, which is given an element.
    Element(usize),
}

/// What adds an `AnyElement` to a `Div` for ProtonnCord.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AddsAny {
    /// `Div::child::<Option<AnyElement>>(out, div, element)`.
    Child(usize),
    /// Where a `Div`'s children are, and `extend(children, element)`.
    Extend(usize, usize),
}

pub(crate) struct Plan {
    render: usize,
    when_apps: usize,
    apps: Apps,
    adds_clickable: AddsClickable,
    adds_any: AddsAny,
    clickable_new: usize,
    clickable_relative: usize,
    clickable_size_fn: usize,
    clickable_flex: usize,
    clickable_items_center: usize,
    clickable_justify_center: usize,
    clickable_rounded: usize,
    clickable_child_svg: usize,
    clickable_tooltip: Option<usize>,
    svg_new: usize,
    svg_path: usize,
    svg_size_fn: usize,
    svg_color: usize,
    /// The UI scale getter and the argument it is called with.
    ui_scale: Option<(usize, usize)>,
    svg_location: usize,
    div_size: usize,
    clickable_size: usize,
    clickable_on_click: usize,
    svg_size: usize,
    /// The names of Phoenix's icons, such as `Lock`, a plugin can give its
    /// button.
    icons: Vec<String>,
}

#[cfg(test)]
impl Plan {
    pub(crate) fn uses_registration(&self) -> bool {
        self.apps == Apps::Registered
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn plan(
    image: &Image,
    render: &Site,
    when_apps: &Site,
    apps_closure: &Site,
    apps_references: &[usize],
    sticker_closure: &Site,
    send_closure: &Site,
    thread_send: &Site,
    reply_mention: &Site,
    style_debug: &Site,
    div: DivInfo,
) -> Result<Plan, String> {
    let render = render.clone()?;
    let when_apps = when_apps.clone()?;
    let apps_closure = apps_closure.clone()?;
    // Only a cross-check now: 2.0.101321 has two.
    let sticker_closure = sticker_closure.clone().ok();
    let senders = (send_closure.clone()?, thread_send.clone().ok());
    let reply_mention = reply_mention.clone()?;
    // The longest of these checks, and it needs none of the others.
    std::thread::scope(|scope| {
        let tooltip = task(scope, || find_clickable_tooltip(image, reply_mention).ok());
        plan_at(image, render, when_apps, apps_closure, apps_references, sticker_closure, senders, style_debug, div, tooltip)
    })
}

#[allow(clippy::too_many_arguments)]
fn plan_at(
    image: &Image,
    render: usize,
    when_apps: usize,
    apps_closure: usize,
    apps_references: &[usize],
    sticker_closure: Option<usize>,
    (send_closure, thread_send): (usize, Option<usize>),
    style_debug: &Site,
    div: DivInfo,
    tooltip: impl FnOnce() -> Option<usize>,
) -> Result<Plan, String> {
    let DivInfo { new: div_new, size: div_size, extend: div_extend } = div;
    let style = style_fields(image, style_debug.clone()?)?;

    if code::loads_text(image, render, COMPOSER_FIELD).is_none() {
        return Err("composer renderer changed".into());
    }
    let attach_site = code::loads_text(image, render, ATTACH_A11Y)
        .ok_or("composer renderer has no attach button")?;

    let render_body = code::function(image, render).ok_or("composer renderer is unmapped")?;
    let render_calls = code::calls(&render_body);
    let apps = if render_calls.iter().any(|call| call.target == when_apps) {
        Apps::Wrapper
    } else if when_apps == apps_closure
        && !registrars_at(image, apps_closure, apps_references).is_empty()
        // The detour passes on six arguments.
        && protoncord_hook::arguments::arguments(image, apps_closure).is_some_and(|count| count <= 6)
    {
        Apps::Registered
    } else {
        return Err("composer renderer no longer calls when_apps".into());
    };

    // 1. `Div::child<Clickable>`, as the renderer adds the Attach button to
    //    its row. Where the Apps and sticker buttons build their own rows
    //    (up to 2.0.100863), it is the one callee of both that moves a `Div`
    //    and that the renderer calls after the Attach button's label.
    //    2.0.101321 registers those buttons, and builds them otherwise: it
    //    is the first call after the label that moves a `Div`. Either way
    //    it is checked below to move a `Clickable` as well.
    //    2.0.102306 makes the button an element in place of that call.
    let after_attach = || render_calls.iter().filter(|call| call.at > attach_site).map(|call| call.target);
    let shared: Vec<usize> = match (
        code::call_targets(image, apps_closure),
        sticker_closure.and_then(|sticker| code::call_targets(image, sticker)),
    ) {
        (Some(apps_callees), Some(sticker_callees)) => intersect(apps_callees, sticker_callees)
            .into_iter()
            .filter(|&target| copies_size(image, target, div_size))
            .filter(|&target| after_attach().any(|called| called == target))
            .collect(),
        _ => Vec::new(),
    };
    let first = after_attach().find_map(|target| {
        if copies_size(image, target, div_size) {
            Some(AddsClickable::Child(target))
        } else {
            code::loads_text(image, target, CLICKABLE).map(|_| AddsClickable::Element(target))
        }
    });
    let adds_clickable = match (first, &shared[..]) {
        (Some(element @ AddsClickable::Element(_)), _) => element,
        (_, &[one]) => AddsClickable::Child(one),
        (Some(child), []) => child,
        (None, []) => return Err("the composer's Attach button is not added to a row".into()),
        _ => return Err("the composer's buttons are added to rows in different ways".into()),
    };
    let (AddsClickable::Child(attached) | AddsClickable::Element(attached)) = adds_clickable;

    // 2. Collect Attach button build calls from `ATTACH_A11Y` to the one that adds it.
    let attach_calls: Vec<code::Call> = render_calls
        .iter()
        .copied()
        .filter(|call| call.at > attach_site)
        .take_while(|call| call.target != attached)
        .collect();
    if attach_calls.len() < 10 {
        return Err("composer attach button chain is incomplete".into());
    }

    // `Icon::path` indexes an 80-byte entry in the RIP-relative icon table.
    let (icon_idx, icon_table) = attach_calls
        .iter()
        .enumerate()
        .find_map(|(i, call)| find_icon_table(image, call.target).map(|table| (i, table)))
        .ok_or("cannot locate Icon::path in attach button")?;
    verify_icons(image, icon_table, &[ICON_LOCK, ICON_UNLOCKED, ICON_WARNING])?;
    let icons = icon_names(image, icon_table);

    if icon_idx == 0 || icon_idx + 1 >= attach_calls.len() {
        return Err("attach button svg sequence has unexpected bounds".into());
    }
    let svg_new_call = attach_calls[icon_idx - 1];
    let svg_new = svg_new_call.target;
    let Value::Static(svg_location) = svg_new_call.args[1] else {
        return Err("svg() call has no static Location".into());
    };
    let svg_path = attach_calls[icon_idx + 1].target;

    // `Clickable::on_click` monomorphization via `rc_setter` gives `clickable_size` & `on_click` offset.
    let (on_click_idx, on_click_info) = attach_calls
        .iter()
        .enumerate()
        .find_map(|(i, call)| {
            rc_setter(image, call.target)
                .filter(|setter| setter.size >= 0x100 && setter.field + 16 <= setter.size)
                .map(|setter| (i, setter))
        })
        .ok_or("attach button has no Clickable::on_click")?;
    let clickable_size = on_click_info.size;
    let clickable_on_click = on_click_info.field;
    // `Div::child<Clickable>` first makes the `Clickable` an element, moving it.
    let into_any = match adds_clickable {
        AddsClickable::Child(child) => code::function(image, child).and_then(|body| code::calls(&body).first().map(|call| call.target)),
        AddsClickable::Element(into_any) => Some(into_any),
    };
    if !into_any.is_some_and(|into_any| copies_size(image, into_any, clickable_size)) {
        return Err("Div::child<Clickable> changed".into());
    }

    let clickable_new = attach_calls[..on_click_idx]
        .iter()
        .find(|call| {
            code::call_targets(image, call.target)
                .is_some_and(|targets| targets.contains(&div_new))
        })
        .or_else(|| {
            // In 2.0.100863 `Clickable::new(out, "attach", 6, &mut aria)` embeds
            // `StyleRefinement` directly instead of calling `Div::new`.
            attach_calls[..on_click_idx].iter().find(|call| {
                matches!(call.args[1], Value::Static(ptr) if image.read(ptr, 6) == Some(b"attach"))
                    && call.args[2] == Value::Immediate(6)
            })
        })
        .map(|call| call.target)
        .ok_or("cannot locate Clickable::new")?;

    // Classify Clickable style setters and Clickable::child<Svg>.
    let mut clickable_relative = None;
    let mut clickable_size_fn = None;
    let mut clickable_flex = None;
    let mut clickable_items_center = None;
    let mut clickable_justify_center = None;
    let mut clickable_rounded = None;
    let mut clickable_child_svg = None;
    let mut svg_size = None;
    let mut clickable_size_call_idx = None;

    for (i, call) in attach_calls.iter().enumerate() {
        let target = call.target;
        if !copies_size(image, target, clickable_size) {
            continue;
        }
        let Some(body) = code::function(image, target) else {
            continue;
        };
        if clickable_relative.is_none() && writes_byte_imm(&body, style.position, 0) {
            clickable_relative = Some(target);
        } else if clickable_flex.is_none() && writes_byte_imm(&body, style.display, 1) {
            clickable_flex = Some(target);
        } else if clickable_items_center.is_none() && writes_byte_imm(&body, style.align_items, 4) {
            clickable_items_center = Some(target);
        } else if clickable_justify_center.is_none()
            && writes_byte_imm(&body, style.justify_content, 4)
        {
            clickable_justify_center = Some(target);
        } else if clickable_rounded.is_none()
            && touches_offset(&body, style.corner_radii)
            && touches_offset(&body, style.corner_radii + 8)
            && touches_offset(&body, style.corner_radii + 16)
        {
            clickable_rounded = Some(target);
        } else if clickable_size_fn.is_none()
            && touches_offset(&body, style.size)
            && touches_offset(&body, style.size + 8)
        {
            clickable_size_fn = Some(target);
            clickable_size_call_idx = Some(i);
        } else if clickable_child_svg.is_none()
            && let Some(first_callee) = code::calls(&body).first().map(|c| c.target)
            && let Some(copied) = copy_size(image, first_callee)
            && copied != clickable_size
            && (0x200..=SVG_CAPACITY).contains(&copied)
        {
            clickable_child_svg = Some(target);
            svg_size = Some(copied);
        }
    }

    let clickable_relative = clickable_relative.ok_or("cannot locate Clickable::relative")?;
    let clickable_size_fn = clickable_size_fn.ok_or("cannot locate Clickable::size")?;
    let clickable_flex = clickable_flex.ok_or("cannot locate Clickable::flex")?;
    let clickable_items_center =
        clickable_items_center.ok_or("cannot locate Clickable::items_center")?;
    let clickable_justify_center =
        clickable_justify_center.ok_or("cannot locate Clickable::justify_center")?;
    let clickable_rounded = clickable_rounded.ok_or("cannot locate Clickable::rounded")?;
    let clickable_child_svg = clickable_child_svg.ok_or("cannot locate Clickable::child<Svg>")?;
    let svg_size = svg_size.ok_or("cannot determine sizeof(Svg)")?;

    let svg_size_fn = attach_calls
        .iter()
        .map(|call| call.target)
        .find(|&target| {
            copies_size(image, target, svg_size)
                && code::function(image, target).is_some_and(|body| {
                    touches_offset(&body, style.size) && touches_offset(&body, style.size + 8)
                })
        })
        .ok_or("cannot locate Svg::size")?;

    // The UI scale is read just before `Clickable::size`. A call of any
    // other shape is not made, and the button has the default scale.
    let ui_scale = clickable_size_call_idx
        .and_then(|idx| idx.checked_sub(1))
        .map(|prev| attach_calls[prev])
        .filter(|call| {
            call.target != clickable_relative
                && call.target != clickable_new
                && !copies_size(image, call.target, clickable_size)
                && !copies_size(image, call.target, svg_size)
        })
        .and_then(|call| scale_getter(image, &call));

    // 3. `Svg::text_color(Hsla)`, on the icon of the Send button. In
    //    2.0.102306 that is an `El` of Discord's own; the button that sends
    //    a new thread's first message still has GPUI's.
    let colours = |sender: usize| {
        let callees = code::call_targets(image, sender).unwrap_or_default().into_iter().collect::<BTreeSet<_>>();
        callees.into_iter().filter(|&target| is_svg_hsla_color(image, target, svg_size, &style)).collect::<Vec<_>>()
    };
    let mut svg_color = colours(send_closure);
    if svg_color.is_empty() {
        svg_color = thread_send.map(colours).unwrap_or_default();
    }
    let svg_color = unique(svg_color, "Svg::text_color(Hsla)")?;

    // 4. Optional `Clickable::tooltip` inside `reply_mention` (2.0.100863 moved
    //    tooltips to a separate `Tooltip` wrapper, leaving `aria_label` on `Clickable`).
    let clickable_tooltip = tooltip();

    // 5. `Div::child<Option<AnyElement>>` inside `composer_render`: copies
    //    `div_size` bytes, addresses `parent.children` via `lea rcx, [rdx+disp]`
    //    and takes the 32-byte element from `r8` (see `div_child_any_form`).
    //    Each crate that uses it has its own copy, compiled one way or the
    //    other. Up to 2.0.102041 the renderer has one that loads the element
    //    itself, and 2.0.101989 also reaches one that hands it on; that one
    //    is taken only where there is none of the first, as in 2.0.102045.
    //    In 2.0.102306 it has neither: its rows are `El`s. What the settings
    //    found then does the same.
    let forms: Vec<(usize, ChildForm)> = render_calls
        .iter()
        .map(|call| call.target)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .filter_map(|target| Some((target, div_child_any_form(image, target, div_size)?)))
        .collect();
    let of_form = |form: ChildForm| -> Vec<usize> {
        forms.iter().filter(|&&(_, found)| found == form).map(|&(target, _)| target).collect()
    };
    let loading = of_form(ChildForm::Loads);
    let adds_any = match div_extend {
        Some((children, extend)) if forms.is_empty() => AddsAny::Extend(children, extend),
        _ => AddsAny::Child(unique(
            if loading.is_empty() { of_form(ChildForm::HandsOn) } else { loading },
            "Div::child<Option<AnyElement>>",
        )?),
    };

    Ok(Plan {
        render,
        when_apps,
        apps,
        adds_clickable,
        adds_any,
        clickable_new,
        clickable_relative,
        clickable_size_fn,
        clickable_flex,
        clickable_items_center,
        clickable_justify_center,
        clickable_rounded,
        clickable_child_svg,
        clickable_tooltip,
        svg_new,
        svg_path,
        svg_size_fn,
        svg_color,
        ui_scale,
        svg_location,
        div_size,
        clickable_size,
        clickable_on_click,
        svg_size,
        icons,
    })
}

/// Whether `function` copies `size` bytes via either `mov ecx, size; rep movsb`
/// or `mov r8d, size; call memcpy`.
fn copies_size(image: &Image, function: usize, size: usize) -> bool {
    // Most functions asked about copy something else, and need no decoding
    // to tell.
    let Ok(number) = u32::try_from(size) else { return false };
    if image.function_code(function).is_none_or(|code| memchr::memmem::find(code, &number.to_le_bytes()).is_none()) {
        return false;
    }
    code::function(image, function).is_some_and(|body| {
        body.iter().any(|ins| {
            ins.code() == Code::Mov_r32_imm32
                && matches!(ins.op0_register(), Register::ECX | Register::R8D)
                && ins.immediate(1) as usize == size
        })
    })
}

fn copy_size(image: &Image, function: usize) -> Option<usize> {
    let body = code::function(image, function)?;
    let mut ecx = None;
    let mut r8d = None;
    for ins in body.iter() {
        if ins.code() == Code::Mov_r32_imm32 {
            match ins.op0_register() {
                Register::ECX => ecx = Some(ins.immediate(1) as usize),
                Register::R8D => r8d = Some(ins.immediate(1) as usize),
                _ => {}
            }
        }
        if ins.code() == Code::Movsb_m8_m8 && ins.has_rep_prefix() && ecx.is_some() {
            return ecx;
        }
        if ins.mnemonic() == Mnemonic::Call && r8d.is_some_and(|n| n >= 0x80) {
            return r8d;
        }
    }
    None
}

fn writes_byte_imm(body: &[iced_x86::Instruction], offset: usize, value: u8) -> bool {
    body.iter().any(|ins| {
        ins.code() == Code::Mov_rm8_imm8
            && ins.op0_kind() == OpKind::Memory
            && ins.memory_index() == Register::None
            && !matches!(ins.memory_base(), Register::RSP | Register::RBP)
            && usize::try_from(ins.memory_displacement64() as i64).ok() == Some(offset)
            && ins.immediate(1) as u8 == value
    })
}

fn touches_offset(body: &[iced_x86::Instruction], offset: usize) -> bool {
    body.iter().any(|ins| {
        ins.op0_kind() == OpKind::Memory
            && ins.memory_index() == Register::None
            && !matches!(ins.memory_base(), Register::RSP | Register::RBP)
            && usize::try_from(ins.memory_displacement64() as i64).ok() == Some(offset)
    })
}

/// The UI scale getter called at `call` and the argument to call it with.
/// Phoenix reads the scale from a thread local, `scale(&KEY)`, and
/// multiplies what it gets. Up to 2.0.101321 the call is to a thunk that
/// loads the key itself; 2.0.101652 loads the key at the call.
fn scale_getter(image: &Image, call: &code::Call) -> Option<(usize, usize)> {
    let next = call.at + 5;
    if !multiplies_result(image.read(next, 16)?, next) {
        return None;
    }
    let takes = |count| protoncord_hook::arguments::arguments(image, call.target) == Some(count);
    match call.args {
        [Value::Unknown, Value::Unknown, Value::Unknown, Value::Unknown] => {
            (loads_its_key(image.read(call.target, 8)?) || takes(0)).then_some((call.target, 0))
        }
        [Value::Static(key), Value::Unknown, Value::Unknown, Value::Unknown] => {
            (image.read(key, 8).is_some() && takes(1)).then_some((call.target, key))
        }
        _ => None,
    }
}

/// Whether `bytes` start `lea rcx, [rip + KEY]; jmp scale`: a getter that
/// takes nothing. It has no unwind entry to count arguments from.
fn loads_its_key(bytes: &[u8]) -> bool {
    bytes.len() >= 8 && bytes[..3] == [0x48, 0x8d, 0x0d] && bytes[7] == 0xe9
}

/// Whether the code after a call multiplies the `f32` it returned.
fn multiplies_result(bytes: &[u8], ip: usize) -> bool {
    code::instructions(bytes, ip)
        .find(|ins| ins.mnemonic() != Mnemonic::Nop)
        .is_some_and(|ins| ins.mnemonic() == Mnemonic::Mulss && ins.op0_register() == Register::XMM0)
}

fn find_icon_table(image: &Image, function: usize) -> Option<usize> {
    icon_table_in(image.read(function, 48)?, function)
}

fn icon_table_in(bytes: &[u8], function: usize) -> Option<usize> {
    let insns: Vec<_> = code::instructions(bytes, function)
        .take_while(|ins| ins.mnemonic() != Mnemonic::Ret)
        .collect();
    let has_stride = insns.iter().any(|ins| {
        ins.mnemonic() == Mnemonic::Imul && ins.op_count() == 3 && ins.immediate(2) == 0x50
    }) || insns.windows(2).any(|pair| {
        // 2.0.101652 computes the same stride as (id + id * 4) << 4.
        let (mul, shift) = (&pair[0], &pair[1]);
        mul.code() == Code::Lea_r64_m
            && mul.memory_index() != Register::None
            && mul.memory_base() == mul.memory_index()
            && mul.memory_index_scale() == 4
            && mul.memory_displacement64() == 0
            && shift.code() == Code::Shl_rm32_imm8
            && shift.op0_kind() == OpKind::Register
            && shift.op0_register().full_register() == mul.op0_register()
            && shift.immediate(1) == 4
    });
    if !has_stride {
        return None;
    }
    insns.iter().find_map(|ins| {
        (ins.code() == Code::Lea_r64_m && ins.is_ip_rel_memory_operand())
            .then(|| ins.ip_rel_memory_address() as usize)
    })
}

fn verify_icons(image: &Image, table: usize, required: &[&str]) -> Result<(), String> {
    let mut remaining: HashSet<&str> = required.iter().copied().collect();
    for path in icon_paths(image, table) {
        remaining.remove(path.as_str());
        if remaining.is_empty() {
            return Ok(());
        }
    }
    Err(format!("Phoenix icon table is missing {:?}", remaining))
}

/// Every icon's name in Phoenix's icon table: `Lock` for `icons/Lock.svg`.
/// In the table's order, which is the icons' IDs': none is left out.
fn icon_names(image: &Image, table: usize) -> Vec<String> {
    icon_paths(image, table)
        .into_iter()
        .map(|path| path.strip_prefix("icons/").and_then(|name| name.strip_suffix(".svg")).unwrap_or(&path).to_owned())
        .collect()
}

/// The paths in Phoenix's icon table, in order, up to the first entry that
/// is not an icon.
fn icon_paths(image: &Image, table: usize) -> Vec<String> {
    let mut paths = Vec::new();
    for i in 0..2048usize {
        let Some(desc) = image.read_usize(table + i * 0x50 + 0x10) else {
            break;
        };
        let (Some(ptr), Some(len)) = (image.read_usize(desc + 0x18), image.read_usize(desc + 0x20))
        else {
            break;
        };
        if !(6..=128).contains(&len) {
            break;
        }
        let Some(bytes) = image.read(ptr, len) else {
            break;
        };
        let Ok(path) = std::str::from_utf8(bytes) else {
            break;
        };
        if !path.starts_with("icons/") {
            break;
        }
        paths.push(path.to_owned());
    }
    paths
}

/// Phoenix's icon paths by name, once the composer button is installed.
static ICONS: OnceLock<BTreeMap<String, &'static str>> = OnceLock::new();

/// The path of Phoenix's icon named `name`, for a plugin's composer button:
/// `None` when Phoenix has no such icon or the button is not installed.
pub(crate) fn icon_path(name: &str) -> Option<&'static str> {
    ICONS.get()?.get(name).copied()
}

/// Phoenix's icons' names by ID: `Icon::path` reads the table by it.
static ICON_ORDER: OnceLock<Vec<String>> = OnceLock::new();

/// The ID of Phoenix's icon named `name`, as a native menu item takes it.
pub(crate) fn icon_id(name: &str) -> Option<u16> {
    ICON_ORDER.get()?.iter().position(|own| own == name).and_then(|id| u16::try_from(id).ok())
}

/// The name of Phoenix's icon with this ID.
pub(crate) fn icon_name(id: u16) -> Option<&'static str> {
    ICON_ORDER.get()?.get(usize::from(id)).map(String::as_str)
}

fn is_svg_hsla_color(
    image: &Image,
    function: usize,
    svg_size: usize,
    _style: &StyleFields,
) -> bool {
    if !copies_size(image, function, svg_size) {
        return false;
    }
    let Some(body) = code::function(image, function) else {
        return false;
    };
    let reads_r8_xmm = body.iter().any(|ins| {
        ins.op1_kind() == OpKind::Memory
            && ins.memory_base() == Register::R8
            && ins.memory_index() == Register::None
            && ins.memory_displacement64() == 0
            && ins.op0_register().is_xmm()
    });
    let writes_some_tag = body.iter().any(|ins| {
        ins.code() == Code::Mov_rm32_imm32
            && ins.op0_kind() == OpKind::Memory
            && ins.immediate(1) == 1
    });
    reads_r8_xmm && writes_some_tag
}

/// Whether `function`, or one it calls within `depth` calls, loads `text`.
/// `tried` holds those that do not, and how many calls deep that was looked
/// into.
fn reaches_text(
    image: &Image,
    function: usize,
    text: &[u8],
    depth: u8,
    tried: &mut HashMap<usize, u8>,
) -> bool {
    if tried.get(&function).is_some_and(|&from| from >= depth) {
        return false;
    }
    // Before looking, so that a function calling itself ends.
    tried.insert(function, depth);
    if reaches_text_in(image, function, text, depth, tried) {
        tried.remove(&function);
        return true;
    }
    false
}

fn reaches_text_in(image: &Image, function: usize, text: &[u8], depth: u8, tried: &mut HashMap<usize, u8>) -> bool {
    if code::loads_text(image, function, text).is_some() {
        return true;
    }
    if depth == 0 {
        return false;
    }
    // Some tiny tail-jump thunks (like `Clickable::tooltip`) have no `.pdata`
    // entry of their own; decode up to 32 bytes until `ret` or an unconditional `jmp`.
    let body = match code::function(image, function) {
        Some(body) => body,
        None => {
            let Some(bytes) = image.read(function, 32) else {
                return false;
            };
            let mut insns = Vec::new();
            for ins in code::instructions(bytes, function) {
                let stop = matches!(ins.mnemonic(), Mnemonic::Ret | Mnemonic::Jmp);
                insns.push(ins);
                if stop {
                    break;
                }
            }
            insns.into()
        }
    };
    for ins in body.iter() {
        if matches!(ins.mnemonic(), Mnemonic::Call | Mnemonic::Jmp)
            && ins.op0_kind() == OpKind::NearBranch64
        {
            let target = ins.near_branch64() as usize;
            if reaches_text(image, target, text, depth - 1, tried) {
                return true;
            }
        }
    }
    false
}

fn find_clickable_tooltip(image: &Image, reply_mention: usize) -> Result<usize, String> {
    let site = code::loads_text(image, reply_mention, REPLY_MENTION_ON)
        .ok_or("reply-mention toggle changed")?;
    let body = code::function(image, reply_mention).ok_or("reply-mention toggle is unmapped")?;
    let mut tried = HashMap::new();
    let matches: Vec<usize> = code::calls(&body)
        .into_iter()
        .filter(|call| call.at > site)
        .map(|call| call.target)
        .filter(|&target| reaches_text(image, target, b"mana-tooltip-hover", 4, &mut tried))
        .collect();
    unique(matches, "Clickable::tooltip")
}

/// How a `Div::child<Option<AnyElement>>` gets its element.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ChildForm {
    /// It loads the element from `[r8]` and `[r8 + 0x10]` itself.
    Loads,
    /// It hands `r8` on, as it came, to the extend it calls first, which
    /// loads exactly the 32 bytes from `[rdx]` and `[rdx + 0x10]`.
    HandsOn,
}

/// Whether `function` is `Div::child<Option<AnyElement>>(out, div, element)`,
/// and in which form: it copies `div_size` bytes (the `Div`, moved out),
/// addresses the `Div`'s children with `lea rcx, [rdx + disp]`, and extends
/// them with the 32-byte element at `r8`.
fn div_child_any_form(image: &Image, function: usize, div_size: usize) -> Option<ChildForm> {
    if !copies_size(image, function, div_size) {
        return None;
    }
    let body = code::function(image, function)?;
    let takes_children_vec = body.iter().any(|ins| {
        ins.code() == Code::Lea_r64_m
            && ins.op0_register() == Register::RCX
            && ins.memory_base() == Register::RDX
            && ins.memory_index() == Register::None
            && ins.memory_displacement64() > 0
            && ins.memory_displacement64() < div_size as u64
    });
    if !takes_children_vec {
        None
    } else if loads_element(&body, Register::R8) {
        Some(ChildForm::Loads)
    } else {
        passes_element_on(&body)
            .and_then(|extend| code::function(image, extend))
            .is_some_and(|extend| starts_loading_element(&extend))
            .then_some(ChildForm::HandsOn)
    }
}

/// The function `body` calls first, if it gives it `body`'s third argument
/// (`r8`) as its second (`rdx`), as it came.
fn passes_element_on(body: &[iced_x86::Instruction]) -> Option<usize> {
    let first = code::calls(body).into_iter().next()?;
    let index = body.iter().position(|ins| ins.ip() as usize == first.at)?;
    (code::argument_in(body, index, Register::RDX) == Some(Register::R8)).then_some(first.target)
}

/// Whether `body` loads 16 bytes from `[base]` into an xmm register and
/// another 16 from `[base + 0x10]`: an `AnyElement`, 32 bytes, read where
/// `base` points.
fn loads_element(body: &[iced_x86::Instruction], base: Register) -> bool {
    let loads = |displacement: u64| {
        body.iter().any(|ins| {
            ins.op1_kind() == OpKind::Memory
                && ins.memory_base() == base
                && ins.memory_index() == Register::None
                && ins.memory_displacement64() == displacement
                && ins.op0_register().is_xmm()
        })
    };
    loads(0) && loads(16)
}

/// Whether `body` starts by loading a 32-byte element from where its second
/// argument points, still the incoming `rdx`, before it calls anything: the
/// children's extend a `Div::child` hands its element to. It reads the two
/// halves into xmm registers and nothing else there, as an extend with a
/// larger item does.
pub(crate) fn starts_loading_element(body: &[iced_x86::Instruction]) -> bool {
    let before_calls = body.iter().position(|ins| ins.mnemonic() == Mnemonic::Call).unwrap_or(body.len());
    let mut reads: Vec<(u64, bool)> = body[..before_calls]
        .iter()
        .enumerate()
        .filter(|&(index, ins)| {
            ins.op1_kind() == OpKind::Memory
                && ins.memory_base() == Register::RDX
                && ins.memory_index() == Register::None
                && code::argument_in(body, index, Register::RDX) == Some(Register::RDX)
        })
        .map(|(_, ins)| (ins.memory_displacement64(), ins.op0_register().is_xmm()))
        .collect();
    reads.sort_unstable();
    reads == [(0, true), (16, true)]
}

/// Hooks `composer_render` and `when_apps`.
///
/// # Safety
/// Must be called before Phoenix's entry point while no thread runs these functions.
pub(crate) unsafe fn install(image: &Image, plan: Plan) -> Result<(), String> {
    if plan.div_size > DIV_CAPACITY
        || plan.clickable_size > CLICKABLE_CAPACITY
        || plan.svg_size > SVG_CAPACITY
        || plan.clickable_on_click + 16 > plan.clickable_size
    {
        return Err("Phoenix composer layouts exceed ProtonnCord's buffers".into());
    }
    // SAFETY: forwarded from caller; both targets were validated and detours match Win64 ABIs.
    let (render_tramp, when_apps_tramp) = unsafe {
        let render = protoncord_hook::hook(
            image,
            plan.render,
            protoncord_hook::detour!(composer_render_detour, 6),
        )?;
        let when_apps = match plan.apps {
            Apps::Wrapper => protoncord_hook::hook(
                image,
                plan.when_apps,
                protoncord_hook::detour!(when_apps_detour, 4),
            )?,
            Apps::Registered => protoncord_hook::hook(
                image,
                plan.when_apps,
                protoncord_hook::detour!(apps_button_detour, 6),
            )?,
        };
        (render, when_apps)
    };
    let state = unsafe {
        use std::mem::transmute as f;
        State {
            render_orig: f::<usize, ComposerRenderFn>(render_tramp),
            apps_orig: when_apps_tramp,
            add_clickable: match plan.adds_clickable {
                AddsClickable::Child(child) => AddClickable::Child(f::<usize, DivChildClickableFn>(child)),
                AddsClickable::Element(into_any) => AddClickable::Element(f::<usize, ClickableIntoAnyFn>(into_any)),
            },
            div_child_any: match plan.adds_any {
                AddsAny::Child(child) => f::<usize, DivChildAny>(child),
                AddsAny::Extend(..) => extend_div,
            },
            div_extend: match plan.adds_any {
                AddsAny::Child(_) => None,
                AddsAny::Extend(children, extend) => Some((children, f::<usize, ExtendFn>(extend))),
            },
            clickable_new: f::<usize, ClickableNewFn>(plan.clickable_new),
            clickable_relative: f::<usize, ClickableMapFn>(plan.clickable_relative),
            clickable_size: f::<usize, ClickableF32Fn>(plan.clickable_size_fn),
            clickable_flex: f::<usize, ClickableMapFn>(plan.clickable_flex),
            clickable_items_center: f::<usize, ClickableMapFn>(plan.clickable_items_center),
            clickable_justify_center: f::<usize, ClickableMapFn>(plan.clickable_justify_center),
            clickable_rounded: f::<usize, ClickableF32Fn>(plan.clickable_rounded),
            clickable_child_svg: f::<usize, ClickableChildSvgFn>(plan.clickable_child_svg),
            clickable_tooltip: plan
                .clickable_tooltip
                .map(|addr| f::<usize, ClickableTooltipFn>(addr)),
            svg_new: f::<usize, SvgNewFn>(plan.svg_new),
            svg_path: f::<usize, SvgPathFn>(plan.svg_path),
            svg_size: f::<usize, SvgSizeFn>(plan.svg_size_fn),
            svg_color: f::<usize, SvgColorFn>(plan.svg_color),
            ui_scale: plan.ui_scale.map(|(scale, key)| (f::<usize, UiScaleFn>(scale), key)),
            svg_location: plan.svg_location,
            div_size: plan.div_size,
            clickable_on_click: plan.clickable_on_click,
        }
    };
    let _ = ICON_ORDER.set(plan.icons.clone());
    // Phoenix keeps the path an icon is drawn from, so it must live forever.
    let _ = ICONS.set(
        plan.icons
            .into_iter()
            // One that is not `icons/<name>.svg` keeps its place in the
            // order above, and is no icon a plugin can name.
            .filter(|name| !name.contains('/'))
            .map(|name| {
                let path = intern(&format!("icons/{name}.svg"));
                (name, path)
            })
            .collect(),
    );
    STATE
        .set(state)
        .map_err(|_| "composer hook was installed twice".to_owned())
}

// ---------------------------------------------------------------------------
// Click handler (`Rc<dyn Fn(&ClickEvent, &mut Window, &mut App)>`).

#[derive(Clone, PartialEq, Eq, Hash)]
struct ClickAction {
    plugin: String,
    channel: u64,
}

#[derive(Default)]
struct ClickRegistry {
    list: Vec<ClickAction>,
    index: std::collections::HashMap<ClickAction, u64>,
}

static CLICKS: LazyLock<Mutex<ClickRegistry>> = LazyLock::new(|| Mutex::new(ClickRegistry::default()));

fn register_click(plugin: &str, channel: u64) -> u64 {
    let action = ClickAction {
        plugin: plugin.to_owned(),
        channel,
    };
    let mut reg = CLICKS.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(&idx) = reg.index.get(&action) {
        return idx;
    }
    if reg.list.len() >= 1024 {
        // Keep bounded; reuse slot 0 rather than growing unboundedly.
        let evicted = std::mem::replace(&mut reg.list[0], action.clone());
        reg.index.remove(&evicted);
        reg.index.insert(action, 0);
        return 0;
    }
    let idx = reg.list.len() as u64;
    reg.list.push(action.clone());
    reg.index.insert(action, idx);
    idx
}

#[repr(C)]
struct RcHandler {
    strong: usize,
    weak: usize,
    index: u64,
}

#[repr(C)]
struct HandlerVtable {
    drop: unsafe extern "C" fn(*mut u64),
    size: usize,
    align: usize,
    call: [unsafe extern "C" fn(*const u64, *const c_void, *mut c_void, *mut c_void); 3],
}

unsafe extern "C" fn drop_nothing(_: *mut u64) {}

unsafe extern "C" fn on_composer_click(
    index_ptr: *const u64,
    _event: *const c_void,
    _window: *mut c_void,
    app: *mut c_void,
) {
    let _ = std::panic::catch_unwind(|| {
        // SAFETY: Phoenix passes the `u64` inside our `RcHandler`.
        let index = unsafe { index_ptr.read() } as usize;
        let action = CLICKS
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .list
            .get(index)
            .cloned();
        if let Some(action) = action {
            let opened = settings::toggle_composer_menu(&action.plugin, action.channel);
            if opened {
                settings::dispatch(&action.plugin, COMPOSER_EVENT_ID, action.channel, 1);
            }
            crate::palette::refresh_windows(app);
            crate::window::refresh();
        }
    });
}

static CLICK_VTABLE: HandlerVtable = HandlerVtable {
    drop: drop_nothing,
    size: size_of::<u64>(),
    align: align_of::<u64>(),
    call: [on_composer_click; 3],
};

fn visual_for(state: u32) -> (&'static str, [f32; 4]) {
    match state {
        COMPOSER_ACTIVE => (ICON_LOCK, [0.39, 0.62, 0.48, 1.0]),
        COMPOSER_WARNING => (ICON_WARNING, [0.11, 0.90, 0.56, 1.0]),
        COMPOSER_DANGER => (ICON_LOCK, [0.99, 0.85, 0.60, 1.0]),
        COMPOSER_NEUTRAL | _ => (ICON_UNLOCKED, [0.0, 0.0, 0.72, 1.0]),
    }
}

/// How large Phoenix draws its interface: 1 at its usual size.
fn ui_scale(state: &State) -> f32 {
    let Some((scale, key)) = state.ui_scale else { return 1.0 };
    // SAFETY: the plan checked this is the call Phoenix makes here.
    let scale = unsafe { scale(key) };
    if scale.is_finite() && (0.5..=3.0).contains(&scale) { scale } else { 1.0 }
}

/// A square button `side` pixels wide holding one of Phoenix's icons,
/// `size` pixels wide, called `name` to a screen reader. What a click on it
/// does is still to be written at `state.clickable_on_click`.
///
/// # Safety
/// To be called where Phoenix draws, and `icon` one of its paths.
unsafe fn icon_button(state: &State, id: &'static str, name: &str, icon: &'static str, (side, size): (f32, f32), hsla: [f32; 4]) -> Clickable {
    let scale = ui_scale(state);
    let mut name = SharedString::from_str(name);
    // SAFETY: all buffers are validated to fit Phoenix's located sizes and every
    // builder moves its input value into its `out` buffer.
    unsafe {
        let mut svg0 = Svg::new();
        (state.svg_new)(&raw mut svg0, state.svg_location as *const c_void);
        let mut svg1 = Svg::new();
        (state.svg_path)(&raw mut svg1, &raw mut svg0, icon.as_ptr(), icon.len());
        let mut svg2 = Svg::new();
        (state.svg_size)(&raw mut svg2, &raw mut svg1, size * scale);
        let mut svg3 = Svg::new();
        (state.svg_color)(&raw mut svg3, &raw mut svg2, &hsla);

        let mut c0 = Clickable::new();
        (state.clickable_new)(&raw mut c0, id.as_ptr(), id.len(), &raw mut name);
        let mut c1 = Clickable::new();
        (state.clickable_relative)(&raw mut c1, &raw mut c0);
        let mut c2 = Clickable::new();
        (state.clickable_size)(&raw mut c2, &raw mut c1, side * scale);
        let mut c3 = Clickable::new();
        (state.clickable_flex)(&raw mut c3, &raw mut c2);
        let mut c4 = Clickable::new();
        (state.clickable_items_center)(&raw mut c4, &raw mut c3);
        let mut c5 = Clickable::new();
        (state.clickable_justify_center)(&raw mut c5, &raw mut c4);
        let mut c6 = Clickable::new();
        (state.clickable_rounded)(&raw mut c6, &raw mut c5, 8.0 * scale);
        let mut c7 = Clickable::new();
        (state.clickable_child_svg)(&raw mut c7, &raw mut c6, &raw mut svg3);
        c7
    }
}

/// One of Phoenix's icons as a button to add to a `Div` of the settings'.
pub(crate) struct IconButton<'a> {
    /// The button's element ID.
    pub(crate) id: &'static str,
    /// What it is called to a screen reader.
    pub(crate) name: &'a str,
    /// Phoenix's name for the icon.
    pub(crate) icon: &'a str,
    /// How wide the button is, and the icon in it.
    pub(crate) side: f32,
    pub(crate) size: f32,
    pub(crate) hsla: [f32; 4],
}

/// Whether [`add_icon`] can add the icon named `icon`: the composer's
/// builders were found, and Phoenix has such an icon.
pub(crate) fn has_icon(icon: &str) -> bool {
    STATE.get().is_some() && icon_path(icon).is_some()
}

/// Whether [`add_area`] can add one.
pub(crate) fn has_areas() -> bool {
    STATE.get().is_some()
}

/// Adds `button` to the `Div` at `row`: an arrow of a settings row, say.
/// `on_click` is the `Rc<dyn Fn>` a click on it calls. Nothing is added
/// without [`has_icon`].
///
/// # Safety
/// `row` holds one of Phoenix's `Div`s, in a buffer of the settings', and
/// this is called where Phoenix draws. `on_click` is the box and vtable of
/// an `Rc<dyn Fn(&ClickEvent, &mut Window, &mut App)>`, moved into it.
pub(crate) unsafe fn add_icon(row: *mut u8, button: &IconButton<'_>, on_click: impl FnOnce() -> (*mut c_void, *const c_void)) {
    let (Some(state), Some(path)) = (STATE.get(), icon_path(button.icon)) else { return };
    // SAFETY: as the caller promises.
    unsafe {
        let made = icon_button(state, button.id, button.name, path, (button.side, button.size), button.hsla);
        add_clickable(state, row, made, on_click);
    }
}

/// Adds a button with nothing drawn on it to the `Div` at `row`, `side`
/// pixels each way where the row has the room: what takes the click for a
/// card drawn over it. `name` is what a screen reader calls it, and the
/// rest is as for [`add_icon`]. Nothing is added without [`has_areas`].
///
/// # Safety
/// As for [`add_icon`].
pub(crate) unsafe fn add_area(row: *mut u8, (id, name): (&'static str, &str), side: f32, on_click: impl FnOnce() -> (*mut c_void, *const c_void)) {
    let Some(state) = STATE.get() else { return };
    let scale = ui_scale(state);
    let mut name = SharedString::from_str(name);
    // SAFETY: as the caller promises; each builder moves its input into
    // its `out` buffer.
    unsafe {
        let mut made = Clickable::new();
        (state.clickable_new)(&raw mut made, id.as_ptr(), id.len(), &raw mut name);
        let mut sized = Clickable::new();
        (state.clickable_size)(&raw mut sized, &raw mut made, side * scale);
        let mut rounded = Clickable::new();
        (state.clickable_rounded)(&raw mut rounded, &raw mut sized, 10.0 * scale);
        add_clickable(state, row, rounded, on_click);
    }
}

/// Has `on_click` called for a click on `button`, and moves it into the
/// `Div` at `row`.
///
/// # Safety
/// As for [`add_icon`].
unsafe fn add_clickable(state: &State, row: *mut u8, mut button: Clickable, on_click: impl FnOnce() -> (*mut c_void, *const c_void)) {
    let (handler, vtable) = on_click();
    button.write(state.clickable_on_click, handler);
    button.write(state.clickable_on_click + 8, vtable);
    // SAFETY: as the caller promises.
    unsafe { move_into(state, row, button) };
}

/// Moves `button` into the `Div` at `row`.
///
/// # Safety
/// `row` holds a `Div` of `state.div_size` bytes, in a buffer at least that
/// big, and this is called where Phoenix draws.
unsafe fn move_into(state: &State, row: *mut u8, mut button: Clickable) {
    let mut next = Div::new();
    // SAFETY: the row and the button, or the element made of it, are moved
    // into `next`, which then goes back where the row was.
    unsafe {
        match state.add_clickable {
            AddClickable::Child(child) => {
                child(&raw mut next, row.cast::<Div>(), &raw mut button);
            }
            AddClickable::Element(into_any) => {
                let mut element = Buffer::<32>::new();
                into_any(element.0.as_mut_ptr(), &raw mut button, state.svg_location as *const c_void);
                (state.div_child_any)(next.0.as_mut_ptr(), row, element.0.as_mut_ptr());
            }
        }
        std::ptr::copy_nonoverlapping(next.0.as_ptr(), row, state.div_size);
    }
}

fn build_button(
    state: &State,
    plugin: &str,
    channel: u64,
    button_state: u32,
    tooltip: &str,
) -> Option<Clickable> {
    let handler_mem = phoenix_alloc(size_of::<RcHandler>())?.cast::<RcHandler>();
    let (icon_path, hsla) = visual_for(button_state);
    let icon_path = settings::composer_icon(plugin).unwrap_or(icon_path);
    let id = intern(&format!("protonncord-composer-{plugin}"));
    let aria = if tooltip.is_empty() {
        plugin
    } else {
        tooltip
    };
    // SAFETY: called as Phoenix draws the composer; each builder moves its
    // input value into its `out` buffer.
    unsafe {
        let mut c7 = icon_button(state, id, aria, icon_path, (32.0, 20.0), hsla);
        let mut final_btn = if !tooltip.is_empty()
            && let Some(set_tooltip) = state.clickable_tooltip
        {
            let mut tip_ss = SharedString::from_str(tooltip);
            let mut c8 = Clickable::new();
            set_tooltip(&raw mut c8, &raw mut c7, &raw mut tip_ss);
            c8
        } else {
            c7
        };

        handler_mem.write(RcHandler {
            strong: 1,
            weak: 1,
            index: register_click(plugin, channel),
        });
        final_btn.write(state.clickable_on_click, handler_mem);
        final_btn.write(state.clickable_on_click + 8, &raw const CLICK_VTABLE);
        Some(final_btn)
    }
}

unsafe extern "C" fn composer_render_detour(
    out: *mut c_void,
    this: *mut c_void,
    channel_id: u64,
    props: *const c_void,
    window: *mut c_void,
    cx: *mut c_void,
) -> *mut c_void {
    let Some(state) = STATE.get() else {
        return out;
    };
    struct ChannelGuard(Option<u64>);
    impl Drop for ChannelGuard {
        fn drop(&mut self) {
            CURRENT_CHANNEL.with(|slot| slot.set(self.0));
        }
    }
    if channel_id != 0 {
        LAST_CHANNEL.store(channel_id, Ordering::Relaxed);
        RENDERS.fetch_add(1, Ordering::Release);
    }
    let previous = CURRENT_CHANNEL.with(|slot| slot.replace((channel_id != 0).then_some(channel_id)));
    let _guard = ChannelGuard(previous);
    if channel_id != 0 {
        settings::leave_composer_menu(channel_id);
    }
    if channel_id != 0
        && !out.is_null()
        && let Some((plugin, menu)) = settings::open_composer_menu(channel_id)
    {
        #[repr(C, align(16))]
        struct AnySlot([u8; 32]);
        let mut elem = AnySlot([0u8; 32]);
        // SAFETY: `composer_render` writes a 32-byte `AnyElement` into `sret`.
        unsafe {
            (state.render_orig)(
                (&raw mut elem.0).cast::<c_void>(),
                this,
                channel_id,
                props,
                window,
                cx,
            );
        }
        let _frame = settings::native::frame(window, cx);
        let wrapped = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            settings::wrap_composer_panel(
                &plugin,
                channel_id,
                menu.as_ref(),
                &mut elem.0,
                state.div_child_any,
                out.cast::<RawAnyElement>(),
            )
        }))
        .unwrap_or(false);
        if wrapped {
            return out;
        }
        // Fallback if builders weren't ready: hand Phoenix the original `AnyElement`.
        unsafe {
            std::ptr::copy_nonoverlapping(elem.0.as_ptr(), out.cast::<u8>(), 32);
        }
        return out;
    }
    // SAFETY: forwards exact Win64 ABI arguments to Phoenix's `composer_render`.
    unsafe { (state.render_orig)(out, this, channel_id, props, window, cx) }
}

/// The plugins' buttons to show in the conversation's composer being
/// drawn, if any. `anywhere` takes the conversation last drawn when none is
/// being drawn now, for a button Phoenix draws on its own.
fn visible_buttons(anywhere: bool) -> Option<(u64, Vec<(String, settings::ComposerState)>)> {
    let channel = CURRENT_CHANNEL
        .with(Cell::get)
        .or_else(|| anywhere.then(|| LAST_CHANNEL.load(Ordering::Relaxed)).filter(|&channel| channel != 0))?;
    let buttons: Vec<_> = settings::composer_buttons(channel)
        .into_iter()
        .filter(|(_, button)| button.state != COMPOSER_HIDDEN)
        .collect();
    (!buttons.is_empty()).then_some((channel, buttons))
}

/// Adds each plugin's button to the row `Div` at `row`, as Phoenix adds
/// its Attach button to its own.
///
/// # Safety
/// `row` holds a `Div` of `state.div_size` bytes, in a buffer at least that
/// big.
unsafe fn add_buttons(state: &State, row: *mut u8, channel: u64, buttons: Vec<(String, settings::ComposerState)>) {
    for (plugin, button) in buttons {
        let built = std::panic::catch_unwind(|| build_button(state, &plugin, channel, button.state, &button.tooltip))
            .ok()
            .flatten();
        if let Some(clickable) = built {
            // SAFETY: as the caller promises.
            unsafe { move_into(state, row, clickable) };
        }
    }
}

unsafe extern "C" fn when_apps_detour(
    out: *mut Div,
    parent: *mut Div,
    cond: bool,
    env: *mut c_void,
) -> *mut Div {
    let Some(state) = STATE.get() else {
        return out;
    };
    // SAFETY: in this mode the trampoline is `when_apps`'.
    let original = unsafe { std::mem::transmute::<usize, WhenAppsFn>(state.apps_orig) };
    let Some((channel, buttons)) = visible_buttons(false) else {
        // SAFETY: fast path — zero overhead when no plugin has a visible button.
        return unsafe { original(out, parent, cond, env) };
    };
    // SAFETY: calls original `when_apps` into a properly aligned temporary `Div`,
    // appends each plugin's `Clickable` via `Div::child<Clickable>`, then moves
    // the final `Div` bytes into `out`.
    unsafe {
        let mut current = Div::new();
        original(&raw mut current, parent, cond, env);
        add_buttons(state, current.0.as_mut_ptr(), channel, buttons);
        std::ptr::copy_nonoverlapping(current.0.as_ptr(), out.cast::<u8>(), state.div_size);
        out
    }
}

/// The Apps button's registered function (2.0.101321 on): what it gives
/// (or nothing, while Apps is hidden), then the plugins' buttons, in a row.
unsafe extern "C" fn apps_button_detour(
    out: *mut u8,
    a: usize,
    b: usize,
    c: usize,
    d: usize,
    e: usize,
) -> *mut u8 {
    #[repr(C, align(16))]
    struct AnySlot([u8; 32]);
    let Some(state) = STATE.get() else {
        return out;
    };
    // SAFETY: in this mode the trampoline is the Apps button's function.
    let original = unsafe { std::mem::transmute::<usize, AppsButtonFn>(state.apps_orig) };
    let Some((channel, buttons)) = visible_buttons(true) else {
        // SAFETY: forwards Phoenix's own arguments.
        return unsafe { original(out, a, b, c, d, e) };
    };
    let mut apps = AnySlot([0; 32]);
    // SAFETY: an `Option<AnyElement>` is 32 bytes, `None` a null first word.
    unsafe { original(apps.0.as_mut_ptr(), a, b, c, d, e) };
    let shown = apps.0[..8] != [0; 8];
    let mut added = false;
    let built = settings::composer_row(
        state.div_child_any,
        shown.then_some(&mut apps.0),
        |row| {
            added = true;
            // SAFETY: the builders' `Div` buffer holds a `Div`.
            unsafe { add_buttons(state, row, channel, buttons) }
        },
        out.cast::<RawAnyElement>(),
    );
    if !built {
        // SAFETY: hands Phoenix what the Apps button gave, untouched.
        unsafe { std::ptr::copy_nonoverlapping(apps.0.as_ptr(), out, 32) };
    }
    debug_assert!(added || !built);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognizes_how_the_ui_scale_is_read() {
        // lea rcx, [rip + KEY]; jmp scale
        assert!(loads_its_key(&[0x48, 0x8d, 0x0d, 0x19, 0x52, 0x57, 0x0d, 0xe9, 0x20, 0x3a, 0x2f, 0x05]));
        // sub rsp, 0x28; mov rax, [rcx]; xor ecx, ecx
        assert!(!loads_its_key(&[0x48, 0x83, 0xec, 0x28, 0x48, 0x8b, 0x01, 0x31, 0xc9]));
        assert!(!loads_its_key(&[0x48, 0x8d, 0x0d]));
        // nop; mulss xmm0, [rip + 0x0be0a373]
        assert!(multiplies_result(&[0x90, 0xf3, 0x0f, 0x59, 0x05, 0x73, 0xa3, 0xe0, 0x0b], 0x1000));
        assert!(multiplies_result(&[0xf3, 0x0f, 0x59, 0x05, 0x73, 0xa3, 0xe0, 0x0b], 0x1000));
        // mulss xmm1, [rip + ...]: another value
        assert!(!multiplies_result(&[0x90, 0xf3, 0x0f, 0x59, 0x0d, 0x73, 0xa3, 0xe0, 0x0b], 0x1000));
        // mov byte ptr [rbp + 0x29a3], 0: the result is not used as a scale
        assert!(!multiplies_result(&[0x90, 0xc6, 0x85, 0xa3, 0x29, 0x00, 0x00, 0x00], 0x1000));
    }

    #[test]
    fn recognizes_both_icon_table_strides() {
        let table = |stride: &[u8]| {
            // lea rcx, [rip + 0x20]
            let bytes = [stride, &[0x48, 0x8d, 0x0d, 0x20, 0, 0, 0, 0xc3]].concat();
            icon_table_in(&bytes, 0x1000)
        };
        assert_eq!(table(&[0x48, 0x6b, 0xc0, 0x50]), Some(0x102b)); // imul rax, rax, 80
        let mut stride = [0x48, 0x8d, 0x04, 0x80, 0xc1, 0xe0, 4]; // lea rax, [rax + rax*4]; shl eax, 4
        assert_eq!(table(&stride), Some(0x102e));
        stride[5] = 0xe1; // shl ecx, 4
        assert_eq!(table(&stride), None);
        stride[5] = 0xe0;
        stride[6] = 3; // shl eax, 3
        assert_eq!(table(&stride), None);
    }

    #[test]
    fn follows_the_element_div_child_adds() {
        let decode = |bytes: &[u8]| code::instructions(bytes, 0x10_0000).collect::<Vec<_>>();
        // 2.0.102041: movups xmm0, [r8]; movups xmm1, [r8 + 0x10]; ...;
        // lea rcx, [rdx + 0x40]; lea rdx, [rbp - 0x30]; call extend
        let loads_it = decode(&[
            0x55, 0x56, 0x48, 0x83, 0xec, 0x58, 0x48, 0x8d, 0x6c, 0x24, 0x50, 0x48, 0xc7, 0x45, 0x00, 0xfe, 0xff,
            0xff, 0xff, 0x48, 0x89, 0xce, 0x41, 0x0f, 0x10, 0x00, 0x41, 0x0f, 0x10, 0x48, 0x10, 0x0f, 0x29, 0x4d,
            0xe0, 0x0f, 0x29, 0x45, 0xd0, 0x48, 0x89, 0x55, 0xf8, 0x48, 0x8d, 0x4a, 0x40, 0x48, 0x8d, 0x55, 0xd0,
            0xe8, 0x78, 0x3d, 0x45, 0x00,
        ]);
        assert!(loads_element(&loads_it, Register::R8));
        assert_eq!(passes_element_on(&loads_it), None);
        // 2.0.102045: lea rcx, [rdx + 0x40]; mov rdx, r8; call extend
        let passes_it = decode(&[
            0x55, 0x56, 0x48, 0x83, 0xec, 0x38, 0x48, 0x8d, 0x6c, 0x24, 0x30, 0x48, 0xc7, 0x45, 0x00, 0xfe, 0xff,
            0xff, 0xff, 0x48, 0x89, 0xce, 0x48, 0x89, 0x55, 0xf8, 0x48, 0x8d, 0x4a, 0x40, 0x4c, 0x89, 0xc2, 0xe8,
            0x0a, 0x53, 0xff, 0xff,
        ]);
        assert!(!loads_element(&passes_it, Register::R8));
        assert_eq!(passes_element_on(&passes_it), Some(0x10_0000 + 38 - 0xacf6));
        // Its extend: movups xmm0, [rdx]; movups xmm1, [rdx + 0x10], then
        // the size hint of an `Option`.
        let extend = decode(&[
            0x55, 0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x56, 0x57, 0x53, 0x48, 0x81, 0xec, 0xe8, 0x00,
            0x00, 0x00, 0x48, 0x8d, 0xac, 0x24, 0x80, 0x00, 0x00, 0x00, 0x48, 0xc7, 0x45, 0x60, 0xfe, 0xff, 0xff,
            0xff, 0x48, 0x89, 0xce, 0x0f, 0x10, 0x02, 0x0f, 0x10, 0x4a, 0x10, 0x0f, 0x29, 0x45, 0x20, 0x0f, 0x29,
            0x4d, 0x30, 0x31, 0xd2, 0x48, 0x83, 0x7d, 0x20, 0x00, 0x0f, 0x95, 0xc2, 0xc6, 0x45, 0x5f, 0x01, 0xe8,
            0x08, 0x31, 0x4b, 0x00,
        ]);
        assert!(starts_loading_element(&extend));
        // The same `Div`'s extend with a 0x90-byte iterator copies it whole.
        let other = decode(&[
            0x55, 0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x56, 0x57, 0x53, 0x48, 0x81, 0xec, 0x28, 0x02,
            0x00, 0x00, 0x48, 0x8d, 0xac, 0x24, 0x80, 0x00, 0x00, 0x00, 0x48, 0xc7, 0x85, 0xa0, 0x01, 0x00, 0x00,
            0xfe, 0xff, 0xff, 0xff, 0x48, 0x89, 0xce, 0x48, 0x8d, 0x8d, 0xb8, 0x00, 0x00, 0x00, 0x41, 0xb8, 0x90,
            0x00, 0x00, 0x00, 0xe8, 0xe5, 0x56, 0x31, 0x08,
        ]);
        assert!(!starts_loading_element(&other));
        // 2.0.101989's extend with a 0x38-byte item reads past the 32 bytes:
        // movups xmm2, [rdx + 0x20]; mov rax, [rdx + 0x30]
        let larger = decode(&[
            0x55, 0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x56, 0x57, 0x53, 0x48, 0x81, 0xec, 0x38, 0x01,
            0x00, 0x00, 0x48, 0x8d, 0xac, 0x24, 0x80, 0x00, 0x00, 0x00, 0x48, 0xc7, 0x85, 0xb0, 0x00, 0x00, 0x00,
            0xfe, 0xff, 0xff, 0xff, 0x48, 0x89, 0xce, 0x0f, 0x10, 0x02, 0x0f, 0x10, 0x4a, 0x10, 0x0f, 0x10, 0x52,
            0x20, 0x0f, 0x29, 0x45, 0x60, 0x48, 0x8b, 0x42, 0x30, 0x48, 0x89, 0x85, 0x90, 0x00, 0x00, 0x00, 0x0f,
            0x29, 0x95, 0x80, 0x00, 0x00, 0x00, 0x0f, 0x29, 0x4d, 0x70, 0x31, 0xd2, 0x83, 0x7d, 0x60, 0x00, 0x0f,
            0x95, 0xc2, 0xc6, 0x85, 0xaf, 0x00, 0x00, 0x00, 0x00, 0xe8, 0x9f, 0x0e, 0x6a, 0x04,
        ]);
        assert!(!starts_loading_element(&larger));
        // Loads made after `rdx` was overwritten are not of the argument:
        // mov rdx, [rcx]; movups xmm0, [rdx]; movups xmm1, [rdx + 0x10]
        let elsewhere = decode(&[0x48, 0x8b, 0x11, 0x0f, 0x10, 0x02, 0x0f, 0x10, 0x4a, 0x10, 0xc3]);
        assert!(!starts_loading_element(&elsewhere));
    }

    #[test]
    fn checks_secure_message_display_and_lock_icons() {
        let Some(path) = std::env::var_os("PROTONCORD_PHOENIX")
            .map(std::path::PathBuf::from)
            .or_else(protoncord_hook::builds::installed)
        else {
            return;
        };
        let image = Image::open(&path, None).unwrap();
        let ui = crate::startup::UiFeatures { messaging: true, translation: false, theme: false };
        let sites = crate::sites::Sites::find(&image, ui);
        // Check the same fresh and cached startup plans as the full compatibility
        // matrix, independently of unrelated features in a new Discord release.
        let checks = crate::startup::plan_results(&image, &sites, ui, "messaging");
        for feature in ["composer", "projection", "media viewer", "reveal"] {
            let (_, result) = checks.iter().find(|(name, _)| *name == feature)
                .unwrap_or_else(|| panic!("missing {feature} check"));
            result.as_ref().unwrap_or_else(|why| panic!("{feature} failed: {why}"));
        }
        let div = settings::plan(&image, &sites).unwrap().div_info();
        let plan = plan(
            &image,
            &sites.composer_render,
            &sites.composer_when_apps,
            &sites.composer_apps_closure,
            &sites.composer_references,
            &sites.composer_sticker_closure,
            &sites.composer_send_closure,
            &sites.composer_thread_send,
            &sites.composer_reply_mention,
            &sites.style_debug,
            div,
        )
        .unwrap();
        for name in ["Lock", "LockUnlocked", "Warning"] {
            assert_eq!(
                plan.icons.iter().filter(|icon| icon.as_str() == name).count(),
                1,
                "{name}"
            );
        }
        // The lock is sized by the UI scale, as the buttons beside it are.
        let (scale, key) = plan.ui_scale.expect("the UI scale getter");
        let takes = protoncord_hook::arguments::arguments(&image, scale);
        assert!(if key == 0 { takes.is_none_or(|count| count == 0) } else { takes == Some(1) }, "{takes:?}");
    }

    #[test]
    fn only_one_line_of_text_up_to_the_limit_is_typed() {
        assert!(typable("<t:1800000000:R>"));
        assert!(typable("é 😀"));
        assert!(typable(&"a".repeat(MAX_TYPED_TEXT)));
        assert!(!typable(""));
        assert!(!typable(&"a".repeat(MAX_TYPED_TEXT + 1)));
        assert!(!typable("two\nlines"));
        assert!(!typable("a\ttab"));
        assert!(!typable("\u{7f}"));
    }

    #[test]
    fn waiting_gives_the_value_or_runs_out() {
        assert_eq!(wait_for(std::time::Duration::ZERO, || Some(3)), Some(3));
        assert_eq!(wait_for(std::time::Duration::from_millis(20), || None::<u8>), None);
    }
}
