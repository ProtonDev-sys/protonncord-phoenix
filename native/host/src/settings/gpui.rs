//! Renders the ProtonnCord settings page with Phoenix's own GPUI and Mana
//! builders, found by [`super::locate::gpui_at`].
//!
//! Values are built in place in fixed buffers and moved into Phoenix by its
//! own functions. Anything Phoenix later frees, such as strings and click
//! handlers, is allocated with Phoenix's allocator.

use super::locate::{Form, Gpui};
use super::overlay::{ELEMENT_NAME, ELEMENT_NAME_STRING, Overlay};
use super::placed::What;
use super::sidebar::{self, Page};
use super::{action_error, catalog, set_action_error, set_plugin_enabled};
use crate::plugins::PluginReport;
use protoncord_sandbox::grants::Permission;
use std::{
    cmp::Ordering,
    collections::{BTreeSet, HashMap, HashSet},
    ffi::c_void,
    ptr,
    sync::{
        LazyLock, Mutex, OnceLock, PoisonError, RwLock,
        atomic::{AtomicBool, AtomicUsize, Ordering as AtomicOrdering},
    },
};

mod editor;
mod lit;
mod shaped;

/// `gpui::SharedString`: a tagged `&'static str` or `Arc<str>`.
#[repr(C)]
pub(crate) struct SharedString {
    tag: u8,
    padding: [u8; 7],
    pointer: *const u8,
    length: usize,
}

const STATIC_STR: u8 = 0x18;
pub(super) const ARC_STR: u8 = 0x19;

impl SharedString {
    pub(crate) const fn from_static(value: &'static str) -> Self {
        Self {
            tag: STATIC_STR,
            padding: [0; 7],
            pointer: value.as_ptr(),
            length: value.len(),
        }
    }

    /// An `Arc<str>` copy of `value` that Phoenix frees when done with it.
    /// Before the builders are located, falls back to an interned string.
    pub(crate) fn from_str(value: &str) -> Self {
        // ArcInner<str>: strong and weak counts, then the bytes, padded to 8.
        let size = (16 + value.len()).next_multiple_of(8);
        let Some(inner) = BUILDERS.get().map(|builders| builders.alloc(size)) else {
            return Self::from_static(intern(value));
        };
        // SAFETY: the allocation holds both counts and every byte.
        unsafe {
            inner.cast::<[usize; 2]>().write([1, 1]);
            ptr::copy_nonoverlapping(value.as_ptr(), inner.add(16), value.len());
        }
        Self {
            tag: ARC_STR,
            padding: [0; 7],
            pointer: inner.cast_const(),
            length: value.len(),
        }
    }
}

static INTERNED: LazyLock<RwLock<HashSet<&'static str>>> =
    LazyLock::new(|| RwLock::new(HashSet::new()));

/// A `'static` copy of `value`, shared by equal strings.
pub(crate) fn intern(value: &str) -> &'static str {
    if let Some(&existing) = INTERNED
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .get(value)
    {
        return existing;
    }
    let mut strings = INTERNED.write().unwrap_or_else(PoisonError::into_inner);
    if let Some(&existing) = strings.get(value) {
        return existing;
    }
    let leaked: &'static str = Box::leak(value.into());
    strings.insert(leaked);
    leaked
}

/// Room for a value whose size is only known at run time. The located
/// sizes are checked against these capacities on install.
#[repr(C, align(16))]
struct Buffer<const N: usize>([u8; N]);

impl<const N: usize> Buffer<N> {
    const fn new() -> Self {
        Self([0; N])
    }

    fn as_mut_ptr(&mut self) -> *mut u8 {
        self.0.as_mut_ptr()
    }

    fn write<T>(&mut self, offset: usize, value: T) {
        assert!(
            offset
                .checked_add(size_of::<T>())
                .is_some_and(|end| end <= N)
        );
        // SAFETY: the assertion keeps the unaligned write in bounds.
        unsafe {
            self.as_mut_ptr()
                .add(offset)
                .cast::<T>()
                .write_unaligned(value)
        };
    }
}

const DIV_CAPACITY: usize = 0x100;
/// An upper bound on `StyleRefinement`'s size, which is not located; its
/// last located field ends near 0x280.
const MAX_STYLE_SIZE: usize = 0x400;
const LARGE_CAPACITY: usize = 0x800;
type Div = Buffer<DIV_CAPACITY>;
type Button = Buffer<LARGE_CAPACITY>;
type Switch = Buffer<LARGE_CAPACITY>;
/// A heading element. Its size is not located, so it gets a buffer far
/// larger than any text element.
type Heading = Buffer<LARGE_CAPACITY>;

/// Phoenix's `AnyElement`, only ever handled through a pointer.
#[repr(C)]
pub(crate) struct RawAnyElement {
    _opaque: [u8; 0],
}

type DivNew = unsafe extern "C" fn(*mut Div, *const c_void) -> *mut Div;
type DivMap = unsafe extern "C" fn(*mut Div, *mut Div) -> *mut Div;
type DivChild = unsafe extern "C" fn(*mut Div, *mut Div, *mut Div) -> *mut Div;
type DivChildButton = unsafe extern "C" fn(*mut Div, *mut Div, *mut Button) -> *mut Div;
pub(crate) type DivChildAny = unsafe extern "C" fn(*mut u8, *mut u8, *mut u8) -> *mut u8;
type IntoAny = unsafe extern "C" fn(*mut RawAnyElement, *mut Div) -> *mut RawAnyElement;
type TextBlock = unsafe extern "C" fn(*mut Div, *mut SharedString, *mut SharedString) -> *mut Div;
/// `leyline`'s `El`, a pointer that its builders take and return.
type El = *mut c_void;
type ElNew = unsafe extern "C" fn() -> El;
type ElIntoAny = unsafe extern "C" fn(*mut RawAnyElement, El) -> *mut RawAnyElement;
type ElTextBlock = unsafe extern "C" fn(*mut SharedString, *mut SharedString) -> El;
type ElChildHeading = unsafe extern "C" fn(El, *mut Heading) -> El;
/// Adds an `AnyElement` to a `Div`'s children.
type Extend = unsafe extern "C" fn(*mut u8, *mut AnySlot);
/// `into_any(out, switch, location)`.
type SwitchIntoAny = unsafe extern "C" fn(*mut RawAnyElement, *mut Switch, *const c_void) -> *mut RawAnyElement;
type ButtonNew =
    unsafe extern "C" fn(*mut Button, *const u8, usize, *mut SharedString) -> *mut Button;
type Alloc = unsafe extern "C" fn(usize, usize) -> *mut u8;
type SwitchNew = unsafe extern "C" fn(*mut Switch, *const u8, usize, bool) -> *mut Switch;
type SwitchRow = unsafe extern "C" fn(*mut Div, *mut Switch) -> *mut Div;
type HeadingNew = unsafe extern "C" fn(*mut Heading, *mut SharedString) -> *mut Heading;
type ChildHeading = unsafe extern "C" fn(*mut Div, *mut Div, *mut Heading) -> *mut Div;
type DeferredAny = unsafe extern "C" fn(*mut RawAnyElement, *mut Deferred) -> *mut RawAnyElement;

/// Room for one of Phoenix's `AnyElement`s.
#[repr(C, align(16))]
struct AnySlot([u8; 32]);

/// GPUI's `Deferred`: its child, an `AnyElement`, then its place among
/// the deferred.
#[repr(C, align(16))]
struct Deferred {
    child: AnySlot,
    priority: usize,
}

/// What Phoenix's pages have in place of a `Div` with a text block, a
/// heading or a switch in it, since 2.0.102306.
struct Leyline {
    el_new: ElNew,
    el_into_any: ElIntoAny,
    /// Where a `Div`'s children are, and what adds one to them.
    children: usize,
    extend: Extend,
}

/// A builder that makes a `Div`, or its counterpart in `leyline`.
enum Either<D, L> {
    Div(D),
    Leyline(L),
}

struct Builders {
    found: Gpui,
    div_new: DivNew,
    flex: DivMap,
    flex_col: DivMap,
    child: DivChild,
    child_button: DivChildButton,
    into_any: IntoAny,
    text_block: Either<TextBlock, ElTextBlock>,
    button_new: ButtonNew,
    alloc: Alloc,
    switch_new: SwitchNew,
    switch_row: Either<SwitchRow, SwitchIntoAny>,
    heading: HeadingNew,
    child_heading: Either<ChildHeading, ElChildHeading>,
    /// There if any of the above is `leyline`'s.
    leyline: Option<Leyline>,
    /// What a dialog over the window is made with, each where Phoenix's
    /// was found: `AnyElement::new::<Deferred>`, the offset of
    /// `Interactivity::hitbox_behavior`, and the offsets of
    /// `Interactivity::element_id` and `StyleRefinement::overflow`.
    deferred: Option<DeferredAny>,
    hitbox_behavior: Option<usize>,
    scroll: Option<(usize, usize)>,
    /// Mana `Button`'s `full_width` byte, for text fields.
    full_width: Option<usize>,
    /// Mana `Button`'s size byte, for small buttons.
    size: Option<usize>,
}

// SAFETY: immutable after install; only function pointers and offsets.
unsafe impl Send for Builders {}
unsafe impl Sync for Builders {}

static BUILDERS: OnceLock<Builders> = OnceLock::new();

fn fits(offset: usize, len: usize, size: usize) -> bool {
    offset.checked_add(len).is_some_and(|end| end <= size)
}

/// Validate before any dependent settings or composer plan is accepted.
pub(super) fn validate_layout(found: &Gpui) -> Result<(), String> {
    // Every style field written is checked to lie in the style; the
    // locator checked each field's size.
    let style_fits = [
        (found.position, 1),
        (found.inset, 0x20),
        (found.size, 0x10),
        (found.max_size, 0x10),
        (found.flex_basis, 8),
        (found.padding, 0x20),
        (found.border_widths, 0x20),
        (found.corner_radii, 0x20),
        (found.background, 0x48),
        (found.border_color, 0x14),
    ]
    .iter()
    .all(|&(offset, size)| fits(offset, size, MAX_STYLE_SIZE));
    if !style_fits
        || found.div_size > DIV_CAPACITY
        || found.button_size > LARGE_CAPACITY
        || found.switch_size > LARGE_CAPACITY
        || !fits(found.interactivity, 8, found.div_size)
        || !fits(found.button_variant, 1, found.button_size)
        || !fits(found.on_click, 16, found.button_size)
        || !fits(found.on_change, 16, found.switch_size)
        || found.leyline.is_some_and(|leyline| !fits(leyline.children, 8, found.div_size))
    {
        return Err("Phoenix GPUI layouts exceed ProtonnCord's buffers".into());
    }
    Ok(())
}

pub(super) fn dialog_support() -> bool {
    BUILDERS.get().is_some_and(|ui| {
        ui.deferred.is_some() && ui.hitbox_behavior.is_some() && ui.scroll.is_some()
            && ui.full_width.is_some() && ui.size.is_some()
    })
}

pub(super) fn install(found: Gpui, overlay: Overlay) -> Result<(), String> {
    let missing = |what: &str, error: &String| {
        crate::log("settings", "WARN", &format!("dialogs are drawn without {what}: {error}"));
    };
    let deferred = overlay.deferred.inspect_err(|error| missing("covering the window", error)).ok();
    let hitbox_behavior = overlay.hitbox_behavior.inspect_err(|error| missing("taking the mouse", error)).ok();
    let full_width = overlay
        .full_width
        .inspect_err(|error| crate::log("settings", "WARN", &format!("text fields are drawn narrow: {error}")))
        .ok()
        .filter(|&offset| fits(offset, 1, found.button_size));
    let size = overlay
        .button_size
        .inspect_err(|error| crate::log("settings", "WARN", &format!("small buttons are drawn at the usual size: {error}")))
        .ok()
        .filter(|&offset| fits(offset, 1, found.button_size));
    let scroll = match (overlay.element_id, found.overflow) {
        (Ok(element_id), Some(overflow)) if fits(overflow, 2, MAX_STYLE_SIZE) => Some((element_id, overflow)),
        (Err(error), _) => {
            missing("scrolling", &error);
            None
        }
        _ => {
            missing("scrolling", &"StyleRefinement has no overflow".to_owned());
            None
        }
    };
    // SAFETY: the locator checked each function's role and argument order.
    let builders = unsafe {
        use std::mem::transmute as function;
        Builders {
            deferred: deferred.map(|address| function::<usize, DeferredAny>(address)),
            hitbox_behavior,
            scroll,
            full_width,
            size,
            div_new: function::<usize, DivNew>(found.div_new),
            flex: function::<usize, DivMap>(found.flex),
            flex_col: function::<usize, DivMap>(found.flex_col),
            child: function::<usize, DivChild>(found.child),
            child_button: function::<usize, DivChildButton>(found.child_button),
            into_any: function::<usize, IntoAny>(found.into_any),
            text_block: match found.text_block {
                Form::Div(address) => Either::Div(function::<usize, TextBlock>(address)),
                Form::Leyline(address) => Either::Leyline(function::<usize, ElTextBlock>(address)),
            },
            button_new: function::<usize, ButtonNew>(found.button_new),
            alloc: function::<usize, Alloc>(found.alloc),
            switch_new: function::<usize, SwitchNew>(found.switch_new),
            switch_row: match found.switch_row {
                Form::Div(address) => Either::Div(function::<usize, SwitchRow>(address)),
                Form::Leyline(address) => Either::Leyline(function::<usize, SwitchIntoAny>(address)),
            },
            heading: function::<usize, HeadingNew>(found.heading),
            child_heading: match found.child_heading {
                Form::Div(address) => Either::Div(function::<usize, ChildHeading>(address)),
                Form::Leyline(address) => Either::Leyline(function::<usize, ElChildHeading>(address)),
            },
            leyline: found.leyline.map(|leyline| Leyline {
                el_new: function::<usize, ElNew>(leyline.el_new),
                el_into_any: function::<usize, ElIntoAny>(leyline.el_into_any),
                children: leyline.children,
                extend: function::<usize, Extend>(leyline.extend),
            }),
            found,
        }
    };
    BUILDERS
        .set(builders)
        .map_err(|_| "GPUI builders were installed twice".to_owned())
}

impl Builders {
    /// `size` bytes, 8-byte aligned, on Phoenix's heap.
    fn alloc(&self, size: usize) -> *mut u8 {
        // SAFETY: Phoenix's `__rust_alloc(size, align)`.
        let block = unsafe { (self.alloc)(size, 8) };
        if block.is_null() {
            // What Phoenix's own allocation helper does when out of memory.
            std::process::abort();
        }
        block
    }

    fn div(&self) -> Div {
        let mut div = Div::new();
        // SAFETY: the buffer holds a Div and the location is a static.
        unsafe { (self.div_new)(&raw mut div, self.found.location as *const c_void) };
        div
    }

    fn map(&self, function: DivMap, mut div: Div) -> Div {
        let mut output = Div::new();
        // SAFETY: the setter moves the Div from one buffer to the other.
        unsafe { function(&raw mut output, &raw mut div) };
        output
    }

    /// The `Interactivity` of a new `Div`, if it has one.
    fn interactivity(&self, div: &Div) -> Option<*mut u8> {
        // SAFETY: install checked the interactivity pointer lies in the Div.
        let interactivity = unsafe {
            div.0
                .as_ptr()
                .add(self.found.interactivity)
                .cast::<*mut u8>()
                .read_unaligned()
        };
        (!interactivity.is_null()).then_some(interactivity)
    }

    /// The `StyleRefinement` a new `Div` styles itself with, if it has one.
    fn style(&self, div: &Div) -> Option<*mut u8> {
        let interactivity = self.interactivity(div)?;
        // SAFETY: a new Div's interactivity and style are live boxes when
        // non-null.
        let style = unsafe {
            interactivity
                .add(self.found.base_style)
                .cast::<*mut u8>()
                .read_unaligned()
        };
        (!style.is_null()).then_some(style)
    }

    /// Has `div` take the mouse from everything drawn before it, clicks,
    /// hovering and the wheel: GPUI's `occlude()`. `false` where Phoenix's
    /// was not found.
    fn occlude(&self, div: &Div) -> bool {
        // HitboxBehavior::BlockMouse.
        const BLOCK_MOUSE: u8 = 1;
        let (Some(offset), Some(interactivity)) = (self.hitbox_behavior, self.interactivity(div)) else {
            return false;
        };
        // SAFETY: the locator checked the byte lies in the Interactivity.
        unsafe { interactivity.add(offset).write(BLOCK_MOUSE) };
        true
    }

    /// Has Phoenix say where it lays `div` out, as `what` (see
    /// [`super::placed`]). The `Div` gets a hitbox, which takes nothing
    /// from what is under it; it cannot also [`Builders::occlude`].
    /// `false` where Phoenix cannot be asked.
    fn place(&self, div: &Div, what: What<'static>) -> bool {
        let (Some(offset), Some(interactivity)) = (self.hitbox_behavior, self.interactivity(div)) else {
            return false;
        };
        let Some(tag) = super::placed::tag(what) else { return false };
        // SAFETY: the locator checked the byte lies in the Interactivity;
        // the hook on `insert_hitbox` takes the tag out again.
        unsafe { interactivity.add(offset).write(tag) };
        true
    }

    /// Whether [`Builders::place`] places anything.
    fn places(&self) -> bool {
        self.hitbox_behavior.is_some() && super::placed::available()
    }

    /// Lets `div` scroll what does not fit in it, keeping its place from
    /// frame to frame under `id`: GPUI's `id(id).overflow_scroll()`.
    /// `false` where Phoenix's was not found.
    fn scroll(&self, div: &Div, id: &str) -> bool {
        // Some(Overflow::Scroll), for each axis.
        const SCROLL: u8 = 3;
        let (Some((element_id, overflow)), Some(interactivity)) = (self.scroll, self.interactivity(div)) else {
            return false;
        };
        // SAFETY: the locator checked the field lies in the Interactivity
        // and holds an Option<ElementId>, which is None in a new Div, so
        // nothing is overwritten that had to be dropped.
        unsafe {
            let slot = interactivity.add(element_id);
            slot.add(ELEMENT_NAME_STRING)
                .cast::<SharedString>()
                .write_unaligned(SharedString::from_static(intern(id)));
            slot.write(ELEMENT_NAME);
        }
        self.set_style(div, overflow, [SCROLL; 2]);
        true
    }

    /// Has all of `card`, about `width` pixels wide, take a click as one
    /// thing, called `name` to a screen reader. To be done before anything
    /// is put in the card; what in it is pressed for itself is to be kept
    /// [`Builders::apart`]. `false`, with the card as it was, where Phoenix
    /// has nothing to do it with.
    fn pressable(&self, card: Div, width: f32, id: &str, name: &str, action: Action) -> (Div, bool) {
        let (Some((_, overflow)), Some(_), true) = (self.scroll, self.hitbox_behavior, crate::composer::has_areas()) else {
            return (card, false);
        };
        let mut layer = self.column(0.0);
        self.over(&layer);
        // What of it the card has no room for is not to be pressed.
        self.set_style(&layer, overflow, [HIDDEN; 2]);
        let clicked = || (self.handler(action).cast::<c_void>(), (&raw const HANDLER_VTABLE).cast::<c_void>());
        // SAFETY: the builders' buffer holds a `Div` of Phoenix's, this
        // runs as it draws, and a clickable takes the handler a button does.
        unsafe { crate::composer::add_area(layer.as_mut_ptr().cast(), (intern(id), name), width, clicked) };
        (self.child(card, layer), true)
    }

    /// Keeps a press on what is in `controls` from being one on the
    /// [`Builders::pressable`] card they are on. The wheel still turns the
    /// page there.
    fn apart(&self, controls: &Div) {
        // HitboxBehavior::BlockMouseExceptScroll.
        const BLOCK_ALL_BUT_SCROLL: u8 = 2;
        if let (Some(offset), Some(interactivity)) = (self.hitbox_behavior, self.interactivity(controls)) {
            // SAFETY: the locator checked the byte lies in the Interactivity.
            unsafe { interactivity.add(offset).write(BLOCK_ALL_BUT_SCROLL) };
        }
    }

    /// One of Phoenix's icons as a button. `name` is what a screen reader
    /// calls it; where the icon cannot be drawn it is what the button reads.
    fn icon(&self, id: &str, icon: &str, name: &str, action: Action) -> Div {
        let id = intern(id);
        self.icon_in(id, icon, name, tone::muted(), action, |slot| {
            self.set_edges(slot, self.found.corner_radii, 8.0);
            self.place(slot, What::Icon(id));
            if lit::icon(id) {
                self.paint(slot, hsla(0.0, 0.0, 0.5, 0.2));
            }
        })
    }

    /// The same drawn in `colour`, in a slot that `dress` makes look like
    /// something: by itself it does not light under the mouse.
    fn icon_in(&self, id: &'static str, icon: &str, name: &str, colour: [u32; 4], action: Action, dress: impl FnOnce(&Div)) -> Div {
        if !crate::composer::has_icon(icon) {
            return self.chip(id, name, false, action);
        }
        let mut slot = self.map(self.flex, self.div());
        dress(&slot);
        let button = crate::composer::IconButton { id, name, icon, side: 32.0, size: 20.0, hsla: colour.map(f32::from_bits) };
        let clicked = || (self.handler(action).cast::<c_void>(), (&raw const HANDLER_VTABLE).cast::<c_void>());
        // SAFETY: as in `pressable`.
        unsafe { crate::composer::add_icon(slot.as_mut_ptr().cast(), &button, clicked) };
        slot
    }

    /// The least height of a column's child.
    fn at_least(&self, div: &Div, height: f32) {
        // A `SizeRefinement`: width, then height.
        self.set_style(div, self.found.min_size + 8, u64::from(height.to_bits()) << 32);
    }

    /// A line or more of Phoenix's small, faint text by itself. Unlike
    /// [`Builders::small`] it wraps where there is no room for it.
    fn note(&self, text: &str) -> Div {
        let note = self.text("", text);
        if let Some(margin) = self.found.margin {
            // Up over the text block's own empty title line.
            self.set_style(&note, margin, u64::from((-22.0f32).to_bits()) << 32);
        }
        note
    }

    /// `div` as an element drawn after everything else in the window,
    /// outside what its parents clip to and over everything's hitboxes:
    /// GPUI's `deferred(div)`, with Phoenix's `deferred_any`.
    fn defer(&self, deferred_any: DeferredAny, mut div: Div) -> AnySlot {
        let mut deferred = Deferred { child: AnySlot([0; 32]), priority: 0 };
        let mut element = AnySlot([0; 32]);
        // SAFETY: the Div is moved into the Deferred's child and the
        // Deferred into the element.
        unsafe {
            (self.into_any)(deferred.child.0.as_mut_ptr().cast(), &raw mut div);
            deferred_any(element.0.as_mut_ptr().cast(), &raw mut deferred);
        }
        element
    }

    /// Sets the gap between children to `gap` pixels in both directions.
    fn gap(&self, div: &Div, gap: f32) {
        let Some(style) = self.style(div) else { return };
        // Some(Absolute(Pixels(gap))) for both width and height.
        let length = u64::from(gap.to_bits()) << 32;
        // SAFETY: the located gap field is a pair of 8-byte lengths.
        unsafe {
            style
                .add(self.found.gap)
                .cast::<u64>()
                .write_unaligned(length);
            style
                .add(self.found.gap + 8)
                .cast::<u64>()
                .write_unaligned(length);
        }
    }

    /// Writes `value` into `div`'s style at `offset`, a located field whose
    /// size install or the locator checked against `T`.
    fn set_style<T>(&self, div: &Div, offset: usize, value: T) {
        let Some(style) = self.style(div) else { return };
        // SAFETY: see above; the write is unaligned and in bounds.
        unsafe { style.add(offset).cast::<T>().write_unaligned(value) };
    }

    /// Sets all four 8-byte lengths of an `EdgesRefinement` or
    /// `CornersRefinement` to `Some(Pixels(pixels))`.
    fn set_edges(&self, div: &Div, offset: usize, pixels: f32) {
        let length = u64::from(pixels.to_bits()) << 32;
        self.set_style(div, offset, [length; 4]);
    }

    /// `cards` in rows of `columns` equally wide, `gap` pixels apart, each
    /// row as tall as its tallest card. `draw` makes a card, which may be
    /// the one the mouse is on. Built from flex rows: GPUI's grid display
    /// stops some switches inside it from taking clicks.
    fn grid<T>(&self, columns: usize, gap: f32, cards: impl IntoIterator<Item = T>, draw: impl Fn(T, bool) -> Div) -> Div {
        // Taffy's AlignItems::Stretch.
        const STRETCH: u8 = 6;
        let mut grid = self.column(gap);
        let mut cards = cards.into_iter().peekable();
        while cards.peek().is_some() {
            let row = self.row(gap);
            self.set_style(&row, self.found.align_items, STRETCH);
            let (place, lit) = lit::row(columns, gap);
            if let Some(place) = place {
                self.place(&row, place);
            }
            let row = (0..columns).fold(row, |row, column| {
                // Each cell is a bare column holding its card: a card's own
                // padding would come on top of its share of the row. Past
                // the last card, an empty cell keeps the others' width.
                let cell = self.column(0.0);
                self.fill(&cell);
                let cell = match cards.next() {
                    Some(card) => {
                        let card = draw(card, lit == Some(column));
                        self.grow(&card);
                        self.child(cell, card)
                    }
                    None => cell,
                };
                self.child(row, cell)
            });
            grid = self.child(grid, row);
        }
        grid
    }

    /// A padded column with a faint fill, a border and rounded corners.
    /// Neutral grey at low opacity reads on both light and dark themes.
    fn card(&self) -> Div {
        let div = self.column(12.0);
        self.set_edges(&div, self.found.padding, 16.0);
        self.set_edges(&div, self.found.corner_radii, 8.0);
        self.paint(&div, hsla(0.0, 0.0, 0.5, 0.07));
        self.outline(&div, 1.0, hsla(0.0, 0.0, 0.5, 0.16));
        div
    }

    /// A vertical flex column with `gap` pixels between children.
    fn column(&self, gap: f32) -> Div {
        let div = self.map(self.flex, self.div());
        let div = self.map(self.flex_col, div);
        self.gap(&div, gap);
        div
    }

    /// Lets a row's child take an equal share of the space beside its
    /// siblings and wrap within it: GPUI's `flex_1()` (grow, shrink, zero
    /// basis) and `min_w_0()`.
    fn fill(&self, div: &Div) {
        // Some(1.0) as Option<f32>: the tag, then the value's bits.
        const ONE: u64 = (0x3f80_0000 << 32) | 1;
        let Some(style) = self.style(div) else { return };
        // SAFETY: the located fields are 8-byte Option<f32>s and the first
        // 8-byte length of a SizeRefinement.
        unsafe {
            style
                .add(self.found.flex_grow)
                .cast::<u64>()
                .write_unaligned(ONE);
            style
                .add(self.found.flex_shrink)
                .cast::<u64>()
                .write_unaligned(ONE);
            // Some(Definite(Absolute(Pixels(0)))) for the basis and the
            // minimum width.
            style
                .add(self.found.flex_basis)
                .cast::<u64>()
                .write_unaligned(0);
            style
                .add(self.found.min_size)
                .cast::<u64>()
                .write_unaligned(0);
        }
    }

    /// Lets a column's child take the height its siblings leave: GPUI's
    /// `flex_grow()`.
    fn grow(&self, div: &Div) {
        // Some(1.0) as Option<f32>: the tag, then the value's bits.
        self.set_style(div, self.found.flex_grow, (0x3f80_0000u64 << 32) | 1);
    }

    /// Sets how a row places its children across it: Taffy's `AlignItems`.
    fn align(&self, div: &Div, align: u8) {
        self.set_style(div, self.found.align_items, align);
    }

    /// A solid background.
    fn paint(&self, div: &Div, colour: [u32; 4]) {
        // Some(Fill::Color(Background)): GPUI's repr(C) Background, tag
        // Solid (0) and colour space sRGB (0), then the solid Hsla; the
        // gradient fields stay zero.
        let mut background = [0u32; 18];
        background[2..6].copy_from_slice(&colour);
        self.set_style(div, self.found.background, background);
    }

    /// A border of `width` pixels in `colour`.
    fn outline(&self, div: &Div, width: f32, colour: [u32; 4]) {
        self.set_edges(div, self.found.border_widths, width);
        // Some(Hsla) as Option<Hsla>: the tag, then the colour.
        let mut border = [1u32; 5];
        border[1..].copy_from_slice(&colour);
        self.set_style(div, self.found.border_color, border);
    }

    /// A fixed width and height in pixels, each if given.
    fn size(&self, div: &Div, width: Option<f32>, height: Option<f32>) {
        let px = |pixels: f32| u64::from(pixels.to_bits()) << 32;
        // SizeRefinement: width, then height.
        if let Some(width) = width {
            self.set_style(div, self.found.size, px(width));
        }
        if let Some(height) = height {
            self.set_style(div, self.found.size + 8, px(height));
        }
    }

    /// A block of one colour, `width` by `height` with round ends.
    fn bar(&self, width: f32, height: f32, colour: [u32; 4]) -> Div {
        let bar = self.div();
        self.size(&bar, Some(width), Some(height));
        self.set_edges(&bar, self.found.corner_radii, height / 2.0);
        self.paint(&bar, colour);
        // It keeps its size in a row or column that is short of room.
        self.set_style(&bar, self.found.flex_shrink, 1u64);
        bar
    }

    /// A horizontal flex row: children centered vertically, the first at the
    /// start and the last at the end.
    fn row(&self, gap: f32) -> Div {
        // Taffy's AlignItems::Center and JustifyContent::SpaceBetween.
        const CENTER: u8 = 4;
        const SPACE_BETWEEN: u8 = 6;
        let div = self.map(self.flex, self.div());
        self.gap(&div, gap);
        if let Some(style) = self.style(&div) {
            // SAFETY: both located fields are one-byte Option<enum>s.
            unsafe {
                style.add(self.found.align_items).write(CENTER);
                style.add(self.found.justify_content).write(SPACE_BETWEEN);
            }
        }
        div
    }

    fn child(&self, mut parent: Div, mut child: Div) -> Div {
        let mut output = Div::new();
        // SAFETY: both Divs are moved into the output.
        unsafe { (self.child)(&raw mut output, &raw mut parent, &raw mut child) };
        output
    }

    fn child_button(&self, mut parent: Div, mut button: Button) -> Div {
        let mut output = Div::new();
        // SAFETY: both the Div and Button are moved into the output.
        unsafe { (self.child_button)(&raw mut output, &raw mut parent, &raw mut button) };
        output
    }

    fn child_any(&self, div_child_any: DivChildAny, mut parent: Div, elem: &mut [u8; 32]) -> Div {
        let mut output = Div::new();
        // SAFETY: `div_child_any` moves both `parent` and the 32-byte `AnyElement` into `output`.
        unsafe { div_child_any(output.as_mut_ptr(), parent.as_mut_ptr(), elem.as_mut_ptr()) };
        output
    }

    /// What `leyline`'s elements are put in a `Div` with. The locator takes
    /// none of them without.
    fn leyline(&self) -> &Leyline {
        self.leyline.as_ref().expect("leyline's elements are located together")
    }

    /// `parent` with `element` after its other children.
    fn child_element(&self, mut parent: Div, mut element: AnySlot) -> Div {
        let leyline = self.leyline();
        // SAFETY: install checked the children lie in the Div; the element
        // is moved into them.
        unsafe { (leyline.extend)(parent.as_mut_ptr().add(leyline.children), &raw mut element) };
        parent
    }

    /// `parent` with `el` after its other children.
    fn child_el(&self, parent: Div, el: El) -> Div {
        let mut element = AnySlot([0; 32]);
        // SAFETY: the element takes the El, and the slot has room for it.
        unsafe { (self.leyline().el_into_any)(element.0.as_mut_ptr().cast(), el) };
        self.child_element(parent, element)
    }

    fn text(&self, title: &str, subtitle: &str) -> Div {
        let (mut title, mut subtitle) = (
            SharedString::from_str(title),
            SharedString::from_str(subtitle),
        );
        match self.text_block {
            Either::Div(text_block) => {
                let mut output = Div::new();
                // SAFETY: TextBlock::new takes ownership of both strings.
                unsafe { text_block(&raw mut output, &raw mut title, &raw mut subtitle) };
                output
            }
            // In a column of its own, which callers give a size and margins.
            Either::Leyline(text_block) => {
                // SAFETY: as above.
                let block = unsafe { text_block(&raw mut title, &raw mut subtitle) };
                self.child_el(self.column(0.0), block)
            }
        }
    }

    /// A title with a line under it, or a title alone where there is no
    /// line: Phoenix's text block keeps the room for one even when it is
    /// empty, which leaves a short title sitting high beside a button and
    /// a gap under a heading. The title is held in a box one line tall
    /// and the empty line hangs out below, where it shows nothing. A
    /// title long enough to wrap gives the empty line's room back instead.
    fn words(&self, title: &str, subtitle: &str) -> Div {
        const LINE: f32 = 22.0;
        const EMPTY: f32 = 20.0;
        const FITS: usize = 60;
        if !subtitle.is_empty() {
            return self.text(title, subtitle);
        }
        if title.chars().count() > FITS {
            let text = self.text(title, "");
            if let Some(margin) = self.found.margin {
                // An `Edges` is top, right, bottom, left.
                self.set_style(&text, margin + 16, u64::from((-EMPTY).to_bits()) << 32);
            }
            return text;
        }
        let holder = self.column(0.0);
        self.size(&holder, None, Some(LINE));
        self.child(holder, self.text(title, ""))
    }

    /// A section title, as Phoenix's own settings pages begin sections.
    fn heading(&self, mut parent: Div, title: &str) -> Div {
        let mut title = SharedString::from_str(title);
        let mut heading = Heading::new();
        // SAFETY: the heading takes the string.
        unsafe { (self.heading)(&raw mut heading, &raw mut title) };
        match self.child_heading {
            Either::Div(child_heading) => {
                let mut output = Div::new();
                // SAFETY: the child call moves the Div and the heading.
                unsafe { child_heading(&raw mut output, &raw mut parent, &raw mut heading) };
                output
            }
            Either::Leyline(child_heading) => {
                // SAFETY: the new El takes the heading.
                let el = unsafe { child_heading((self.leyline().el_new)(), &raw mut heading) };
                self.child_el(parent, el)
            }
        }
    }

    /// A page's title, level with what stands beside it: Phoenix's heading
    /// keeps room under itself for a section, which hangs out below here.
    fn title(&self, title: &str) -> Div {
        const LINE: f32 = 32.0;
        let holder = self.heading(self.column(0.0), title);
        self.size(&holder, None, Some(LINE));
        holder
    }

    /// A page's first row, its title and what stands beside it: as tall on
    /// every page, so the title stays where it is from one to the next.
    fn top_row(&self, gap: f32) -> Div {
        let row = self.row(gap);
        self.size(&row, None, Some(40.0));
        row
    }

    /// What a card ends with, at its foot however short what is over it:
    /// cards side by side then end alike.
    fn foot(&self, what: Div) -> Div {
        // Taffy's JustifyContent::FlexEnd.
        const END: u8 = 3;
        let foot = self.column(0.0);
        self.grow(&foot);
        self.set_style(&foot, self.found.justify_content, END);
        self.child(foot, what)
    }

    /// A settings row: a title and description beside a switch. Phoenix
    /// passes the new state to `action` when the switch is flipped.
    ///
    /// The switch's own label setter is not used: its hosted text stops the
    /// settings sidebar from receiving clicks once rendered in this page.
    fn switch(
        &self,
        id: &str,
        title: &str,
        description: &str,
        checked: bool,
        action: Action,
    ) -> Div {
        let text = self.words(title, description);
        self.fill(&text);
        let row = self.child(self.row(16.0), text);
        self.child(row, self.toggle(id, checked, action))
    }

    /// A switch by itself. Phoenix passes the new state to `action` when
    /// it is flipped.
    fn toggle(&self, id: &str, checked: bool, action: Action) -> Div {
        /// As tall as a row's buttons, with the switch in its middle.
        const SLOT: f32 = 40.0;
        let id = intern(id);
        let mut switch = Switch::new();
        // SAFETY: Switch::new builds into the buffer.
        unsafe { (self.switch_new)(&raw mut switch, id.as_ptr(), id.len(), checked) };
        switch.write(self.found.on_change, self.handler(action));
        switch.write(self.found.on_change + 8, &raw const SWITCH_VTABLE);
        match self.switch_row {
            Either::Div(switch_row) => {
                let mut toggle = Div::new();
                // SAFETY: the row layout takes the switch.
                unsafe { switch_row(&raw mut toggle, &raw mut switch) };
                // Phoenix's layout is 48 pixels tall with the 24-pixel
                // switch 8 from its top, so centred in a row the switch
                // sits 4 above the row's text and buttons. The slot has it
                // in its middle; the empty rest of the layout hangs out
                // below.
                let slot = self.div();
                self.size(&slot, None, Some(SLOT));
                self.child(slot, toggle)
            }
            Either::Leyline(into_any) => {
                let mut element = AnySlot([0; 32]);
                // SAFETY: the element takes the switch, and the slot has
                // room for it.
                unsafe { into_any(element.0.as_mut_ptr().cast(), &raw mut switch, self.found.location as *const c_void) };
                let slot = self.row(0.0);
                self.size(&slot, None, Some(SLOT));
                self.child_element(slot, element)
            }
        }
    }

    fn button(&self, id: &str, label: &str, action: Action) -> Button {
        let id = intern(id);
        let mut label = SharedString::from_str(label);
        let mut button = Button::new();
        // SAFETY: Button::new builds into the buffer and owns the label.
        unsafe { (self.button_new)(&raw mut button, id.as_ptr(), id.len(), &raw mut label) };
        button.write(self.found.button_variant, self.found.secondary_variant);
        button.write(self.found.on_click, self.handler(action));
        button.write(self.found.on_click + 8, &raw const HANDLER_VTABLE);
        button
    }

    /// An `Rc<dyn Fn>` box holding the action's ID.
    fn handler(&self, action: Action) -> *mut Handler {
        let handler = self.alloc(size_of::<Handler>()).cast::<Handler>();
        // SAFETY: the allocation has Handler's size and 8-byte alignment.
        unsafe {
            handler.write(Handler {
                strong: 1,
                weak: 1,
                action: register(action),
            })
        };
        handler
    }

    /// A title and subtitle beside a button. Phoenix's own `ActionRow`
    /// pads itself, which leaves it taller than a switch's row in the
    /// same card.
    fn action_row(
        &self,
        id: &str,
        title: &str,
        subtitle: &str,
        label: &str,
        action: Action,
    ) -> Div {
        self.header(title, subtitle, self.button(id, label, action))
    }

    fn finish(&self, mut div: Div, output: *mut RawAnyElement) {
        // SAFETY: output is Phoenix's AnyElement return slot.
        unsafe { (self.into_any)(output, &raw mut div) };
    }
}

/// A Box for the sidebar's per-row data, on Phoenix's heap so the row's own
/// destructor frees it.
/// `size` bytes from Phoenix's allocator, once the settings integration has
/// located it.
pub(crate) fn phoenix_alloc(size: usize) -> Option<*mut u8> {
    BUILDERS.get().map(|builders| builders.alloc(size))
}

/// `row`, the element a message row drew, in a box tinted `tint` with a
/// 2-pixel bar of `bar` down its left side (both `0xRRGGBBAA`), as the
/// element in `output`. False, with `row` not taken, until the builders and
/// `Div::child::<AnyElement>` are located.
pub(crate) fn banded(row: &mut [u8; 32], tint: u32, bar: u32, output: *mut RawAnyElement) -> bool {
    /// How wide the bar is.
    const BAR: f32 = 2.0;
    let Some(ui) = BUILDERS.get() else {
        return false;
    };
    let Some(child_any) = crate::composer::div_child_any().or_else(|| super::native::controls()?.child_any()) else {
        return false;
    };
    let band = ui.column(0.0);
    ui.paint(&band, rgba_to_hsla(tint));
    // The left of an `EdgesRefinement` (top, right, bottom, left) alone:
    // `Some(Pixels(BAR))`.
    ui.set_style(&band, ui.found.border_widths + 24, u64::from(BAR.to_bits()) << 32);
    // Some(Hsla) as Option<Hsla>: the tag, then the colour.
    let mut border = [1u32; 5];
    border[1..].copy_from_slice(&rgba_to_hsla(bar));
    ui.set_style(&band, ui.found.border_color, border);
    let band = ui.child_any(child_any, band, row);
    ui.finish(band, output);
    true
}

pub(crate) fn empty_element(output: *mut RawAnyElement) -> bool {
    let Some(builders) = BUILDERS.get() else {
        return false;
    };
    builders.finish(builders.div(), output);
    true
}

pub(super) fn allocate<T>() -> *mut T {
    const { assert!(align_of::<T>() <= 8) };
    BUILDERS
        .get()
        .expect("GPUI builders are installed before the sidebar")
        .alloc(size_of::<T>())
        .cast()
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Folder {
    Plugins,
    Themes,
    /// One theme's own folder.
    Theme(&'static str),
    Logs,
}

/// What the theme editor has asked before doing it: the answer is given in
/// the row that asked.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum Asked {
    /// Whether to make the theme being edited from three colours.
    Remake,
}

static ASKED: Mutex<Option<Asked>> = Mutex::new(None);

fn asked() -> Option<Asked> {
    ASKED.lock().unwrap_or_else(PoisonError::into_inner).clone()
}

fn ask(question: Option<Asked>) {
    *ASKED.lock().unwrap_or_else(PoisonError::into_inner) = question;
}

#[derive(Clone, PartialEq, Eq, Hash)]
enum Action {
    /// A plugin switch; enabled or disabled as the switch says.
    TogglePlugin {
        id: String,
    },
    /// "Turn on" above what a plugin asks for: `shown` is what was listed
    /// there, and all that is allowed.
    Approve {
        id: String,
        shown: BTreeSet<String>,
    },
    /// A switch beside one of a plugin's permissions.
    Permit {
        id: String,
        key: &'static str,
    },
    OpenFolder(Folder),
    /// "Run checks" on the Developer page.
    RunChecks,
    CheckUpdates,
    PermissionDetails(&'static str, &'static str),
    /// A row of a plugin's page or menu that others fold away under: it
    /// opens or closes them.
    Unfold(OpenRow),
    /// A theme's card: Phoenix is drawn in it, or in Discord's own colours
    /// for `None`.
    UseTheme(Option<String>),
    /// The switch on a theme's page: on makes it the active theme, off
    /// clears it.
    ToggleTheme {
        id: String,
    },
    /// Shows a ProtonnCord page, such as a plugin's settings.
    Show(Page),
    /// "Restart Discord" beside an update that is ready.
    Restart,
    /// "Close" on a plugin's composer menu.
    CloseMenu {
        plugin: &'static str,
        channel: u64,
    },
    QuestAction {
        plugin: &'static str,
        account: u64,
        item: String,
    },
    /// A text field, clicked: it takes the keyboard. A plugin's input row
    /// is sent to the plugin when it is left; a `secret` is never copied.
    Focus {
        key: &'static str,
        input: bool,
        secret: bool,
        /// Discord's search bar, where it can be made; else a line of text.
        search: bool,
    },
    /// An option of a plugin's choice row: sent to the plugin as its index.
    PluginChoice {
        plugin: &'static str,
        channel: u64,
        item: String,
        index: u8,
    },
    /// The Plugins page's layout: in how many columns.
    PluginColumns(usize),
    /// A dropdown, clicked: its list opens, or closes when it was open.
    /// It takes the keyboard as it opens: the arrow keys move through the
    /// list, Enter takes an option, Escape closes it.
    ToggleSelect {
        key: &'static str,
        /// About how tall its list is, which decides whether it opens
        /// under the dropdown or over it.
        height: u16,
    },
    /// Expands or collapses the full Phoenix hooks list on the Developer page.
    ToggleHooks,
    /// The category picked above the plugins: only those tagged with it
    /// are listed, or all of them for `None`.
    Category(Option<&'static str>),
    /// A row on a plugin's settings page or composer menu: sent to the plugin.
    PluginItem {
        plugin: &'static str,
        channel: u64,
        item: String,
    },
    /// "New theme": one is made from the colours on screen, chosen, and
    /// opened in the editor.
    NewTheme,
    /// "Import": asks for a theme's `.zip` or `theme.json`.
    ImportTheme,
    DuplicateTheme {
        id: String,
    },
    /// "Export": the theme as a `.zip` in Downloads.
    ExportTheme {
        id: String,
    },
    /// Asks before something that takes things away is done.
    Ask(Asked),
    /// "Keep": the answer that it is not to be done.
    Keep,
    /// "Move to Recycle Bin", which is where it can be had back from.
    RemoveTheme {
        id: String,
    },
    /// "Replace", once asked: the theme being edited is made from three
    /// colours.
    RemakeTheme,
    /// One of the theme editor's parts.
    ThemeTab(u8),
    /// A field of the theme editor, clicked: what is typed is the theme's
    /// when the field is left.
    ThemeField {
        key: &'static str,
    },
    /// A slider's own button, clicked: the value is where it was let go.
    Slide {
        key: &'static str,
    },
    /// Opens the picker of a plugin's colour field, or closes it.
    PickField {
        key: &'static str,
    },
    /// Puts `id` on the list a plugin's field holds, or takes it off.
    List {
        key: &'static str,
        id: u64,
        on: bool,
    },
    /// Has a plugin's field name another font, or none.
    TakeFont {
        key: &'static str,
        name: String,
    },
    /// Takes a row out of the table a plugin's field holds.
    DropRow {
        key: &'static str,
        row: usize,
    },
    /// Shows another page of a long table.
    TurnTable {
        key: &'static str,
        page: usize,
    },
    /// A colour's swatch: its sliders open under it, or close.
    PickColour {
        path: &'static str,
    },
    /// Sets the value at `path` of the theme being edited, given as JSON,
    /// or takes it out: an option of a dropdown, and Reset.
    ThemeSet {
        path: &'static str,
        value: Option<String>,
    },
    /// "Choose image" for the background of the theme being edited.
    ChooseImage,
    /// Which colours the editor lists.
    TokenGroup(u8),
    /// Show the next batch without replacing rows already shown.
    MoreTokens,
    /// Collapse the list to its initial batch.
    FewerTokens,
}

/// Click handlers hold an index into this registry. O(1) lookup avoids scanning
/// hundreds of actions on every settings redraw.
#[derive(Default)]
struct ActionRegistry {
    list: Vec<Action>,
    index: HashMap<Action, u64>,
}

static ACTIONS: LazyLock<Mutex<ActionRegistry>> =
    LazyLock::new(|| Mutex::new(ActionRegistry::default()));

fn register(action: Action) -> u64 {
    let mut registry = ACTIONS.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(&index) = registry.index.get(&action) {
        return index;
    }
    let index = registry.list.len() as u64;
    registry.list.push(action.clone());
    registry.index.insert(action, index);
    index
}

/// `RcBox<u64>`: what an `Rc<dyn Fn(&ClickEvent, &mut Window, &mut App)>`
/// points to.
#[repr(C)]
struct Handler {
    strong: usize,
    weak: usize,
    action: u64,
}

/// The `dyn Fn` vtable: drop, size, alignment, then call_once, call_mut and
/// call, which all receive a pointer to the boxed value.
#[repr(C)]
struct HandlerVtable {
    drop: unsafe extern "C" fn(*mut u64),
    size: usize,
    align: usize,
    call: [unsafe extern "C" fn(*const u64, *const c_void, *mut c_void, *mut c_void); 3],
}

unsafe extern "C" fn drop_nothing(_: *mut u64) {}

/// An `Hsla`'s four `f32`s as raw bits.
fn hsla(hue: f32, saturation: f32, lightness: f32, alpha: f32) -> [u32; 4] {
    [hue, saturation, lightness, alpha].map(f32::to_bits)
}

/// The `dyn Fn(bool, &mut Window, &mut App)` vtable for switches.
#[repr(C)]
struct SwitchVtable {
    drop: unsafe extern "C" fn(*mut u64),
    size: usize,
    align: usize,
    call: [unsafe extern "C" fn(*const u64, bool, *mut c_void, *mut c_void); 3],
}

static SWITCH_VTABLE: SwitchVtable = SwitchVtable {
    drop: drop_nothing,
    size: size_of::<u64>(),
    align: align_of::<u64>(),
    call: [on_switch; 3],
};

/// Has Phoenix drawn in the theme `id`, or no longer in it.
fn use_theme(id: &str, active: bool, app: *mut c_void) {
    let result = super::set_theme_enabled(id, active, (!app.is_null()).then_some(app));
    match &result {
        Ok(()) if active => crate::log("settings", "INFO", &format!("saved theme {id}")),
        Ok(()) => crate::log("settings", "INFO", &format!("theme {id} switched off")),
        Err(error) => crate::log("settings", "ERROR", &format!("could not change the theme: {error}")),
    }
    set_action_error(result.err());
}

fn run_action(action: *const u64, checked: Option<bool>, app: *mut c_void) {
    // SAFETY: Phoenix passes the boxed value of a Handler.
    let index = unsafe { action.read() } as usize;
    let action = ACTIONS
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .list
        .get(index)
        .cloned();
    match action {
        Some(Action::Approve { id, shown }) => {
            let result = set_plugin_enabled(&id, true, Some(&shown));
            match &result {
                Ok(()) => {
                    crate::log("settings", "INFO", &format!("{id} approved and enabled in settings"));
                    // There is nothing left to ask: its own page, in place
                    // of the question.
                    sidebar::replace(Page::Extension(intern(&id)), app);
                    return;
                }
                Err(error) => crate::log("settings", "ERROR", &format!("could not approve {id}: {error}")),
            }
            set_action_error(result.err());
        }
        Some(Action::Restart) => {
            let result = crate::update::restart();
            if let Err(error) = &result {
                crate::log("update", "ERROR", &format!("could not restart Discord: {error}"));
            }
            set_action_error(result.err());
        }
        Some(Action::CloseMenu { plugin, channel }) => {
            close_select();
            super::close_composer_menu(plugin, channel);
            crate::palette::refresh_windows(app);
            crate::window::refresh();
            return;
        }
        Some(Action::Permit { id, key }) => {
            let Some(allow) = checked else { return };
            let result = super::set_plugin_permission(&id, key, allow);
            let state = if allow { "on" } else { "off" };
            match &result {
                Ok(()) => crate::log("settings", "INFO", &format!("{id}: {key} switched {state} in settings")),
                Err(error) => crate::log("settings", "ERROR", &format!("could not change {key} for {id}: {error}")),
            }
            set_action_error(result.err());
        }
        Some(Action::TogglePlugin { id }) => {
            let Some(enabled) = checked else { return };
            // Nothing is allowed by a switch: what the plugin asks for is
            // put in front of the user first.
            if enabled && catalog().plugins.iter().any(|plugin| plugin.id == id && asks(plugin)) {
                sidebar::open(Page::Review(intern(&id)), app);
                return;
            }
            let result = set_plugin_enabled(&id, enabled, None);
            let state = if enabled { "enabled" } else { "disabled" };
            match &result {
                Ok(()) => crate::log("settings", "INFO", &format!("{id} {state} in settings")),
                Err(error) => crate::log(
                    "settings",
                    "ERROR",
                    &format!("could not change {id}: {error}"),
                ),
            }
            set_action_error(result.err());
        }
        Some(Action::ToggleTheme { id }) => {
            let Some(active) = checked else { return };
            use_theme(&id, active, app);
        }
        Some(Action::UseTheme(theme)) => {
            // Discord's own colours are what is left once the theme that
            // is on is off.
            if let Some(id) = theme.clone().or_else(|| catalog().active_theme) {
                use_theme(&id, theme.is_some(), app);
            }
        }
        Some(Action::PluginItem {
            plugin,
            channel,
            item,
        }) => {
            let value = checked.map_or(0, u8::from);
            // A switch of a plugin that is not running is kept for when it
            // next is.
            if !super::dispatch(plugin, &item, channel, value)
                && channel == 0
                && !checked.is_some_and(|checked| super::switch_later(plugin, &item, checked))
            {
                set_action_error(Some("The plugin is not responding to its settings.".into()));
            }
        }
        Some(Action::QuestAction {
            plugin,
            account,
            item,
        }) => {
            if crate::send::account() == Some(account) {
                super::dispatch(plugin, &item, 0, 0);
            }
        }
        Some(Action::Show(page)) => {
            super::field::blur();
            close_select();
            ask(None);
            sidebar::open(page, app);
            return;
        }
        Some(Action::ToggleSelect { key, height }) => {
            let opening = !select_open(key);
            // A list starts unfiltered each time it opens.
            super::field::blur();
            close_select();
            if opening {
                open_select(key, f32::from(height));
            }
        }
        Some(Action::Focus { key, input, secret, .. }) => {
            // A dropdown's search field moves through its list as well.
            let list = open_select_search().is_some_and(|search| search == key);
            if list {
                CLICKED_SELECT.store(true, AtomicOrdering::Release);
            }
            let kind = super::field::Kind {
                commit: input.then_some(super::commit_input as super::field::Commit),
                secret,
                list: list.then_some(select_key as super::field::List),
            };
            super::field::clicked(key, kind);
            crate::palette::refresh_windows(app);
            return;
        }
        Some(Action::PluginChoice { plugin, channel, item, index }) => {
            close_select();
            // A choice of a plugin that is not running is kept for when it
            // next is, as a switch is.
            if !super::dispatch(plugin, &item, channel, index) && !(channel == 0 && super::choose_later(plugin, &item, index)) {
                set_action_error(Some("The plugin is not responding to its settings.".into()));
            }
        }
        Some(Action::PluginColumns(columns)) => {
            close_select();
            let columns = columns.clamp(1, 3);
            match layout_path().and_then(|path| std::fs::write(path, columns.to_string())) {
                Ok(()) => {
                    PLUGIN_COLUMNS.store(columns, AtomicOrdering::Relaxed);
                    set_action_error(None);
                }
                Err(error) => set_action_error(Some(format!("Could not save the grid layout: {error}"))),
            }
        }
        Some(Action::ToggleHooks) => {
            let prev = SHOW_HOOKS.load(AtomicOrdering::Relaxed);
            SHOW_HOOKS.store(!prev, AtomicOrdering::Relaxed);
        }
        Some(Action::Category(tag)) => {
            close_select();
            *CATEGORY.lock().unwrap_or_else(PoisonError::into_inner) = tag;
        }
        Some(Action::PermissionDetails(id, key)) => {
            let mut open = PERMISSION_DETAILS.lock().unwrap_or_else(PoisonError::into_inner);
            if !open.insert((id, key)) {
                open.remove(&(id, key));
            }
        }
        Some(Action::Unfold(row)) => {
            close_select();
            let mut open = OPEN_ROWS.lock().unwrap_or_else(PoisonError::into_inner);
            if !open.insert(row.clone()) {
                open.remove(&row);
            }
        }
        Some(Action::CheckUpdates) => crate::update::check_now(),
        Some(Action::RunChecks) => {
            let found = crate::home_directory()
                .map(|home| crate::plugins::run_checks(&home))
                .map_err(|error| format!("ProtonnCord's folder cannot be found: {error}"));
            if let Ok(checks) = &found {
                for check in checks {
                    match &check.result {
                        Ok(found) => crate::log("developer", "INFO", &format!("{}: {found}", check.name)),
                        Err(error) => crate::log("developer", "ERROR", &format!("{}: {error}", check.name)),
                    }
                }
            }
            match found {
                Ok(checks) => {
                    *CHECKS.lock().unwrap_or_else(PoisonError::into_inner) = Some(checks);
                    set_action_error(None);
                }
                Err(error) => set_action_error(Some(error)),
            }
        }
        Some(Action::NewTheme) => match super::theme_editor::create() {
            Ok(id) => {
                set_action_error(None);
                super::field::blur();
                sidebar::open(Page::Theme(intern(&id)), app);
                return;
            }
            Err(error) => {
                crate::log("theme", "ERROR", &format!("could not make a theme: {error}"));
                set_action_error(Some(error));
            }
        },
        Some(Action::ImportTheme) => super::theme_editor::import(),
        // The copy is the one to go on with.
        Some(Action::DuplicateTheme { id }) => match super::theme_editor::duplicate(&id) {
            Ok(copy) => {
                super::field::blur();
                sidebar::open(Page::Theme(intern(&copy)), app);
                return;
            }
            Err(error) => {
                crate::log("theme", "ERROR", &format!("could not copy the theme {id}: {error}"));
                set_action_error(Some(error));
            }
        },
        Some(Action::ExportTheme { id }) => super::theme_editor::export(id),
        Some(Action::Ask(question)) => {
            super::field::blur();
            close_select();
            ask(Some(question));
        }
        Some(Action::Keep) => ask(None),
        Some(Action::RemoveTheme { id }) => {
            super::theme_editor::remove(id);
            if matches!(sidebar::selected(), Some(Page::Theme(_))) {
                sidebar::open(Page::Themes, app);
                return;
            }
        }
        Some(Action::RemakeTheme) => {
            ask(None);
            if let Some((background, accent, text)) = editor::main_colours() {
                super::theme_editor::remake(background, accent, text);
            }
        }
        Some(Action::ThemeTab(tab)) => {
            super::field::blur();
            close_select();
            ask(None);
            editor::reset_token_browse();
            super::theme_editor::with(|editing| {
                editing.tab = usize::from(tab);
                editing.picker = None;
            });
        }
        Some(Action::ThemeField { key }) => {
            close_select();
            let kind = super::field::Kind { commit: Some(super::theme_editor::commit as super::field::Commit), secret: false, list: None };
            super::field::clicked(key, kind);
            crate::palette::refresh_windows(app);
            return;
        }
        Some(Action::Slide { key }) => {
            // The field being typed in is left, and so is saved, first.
            super::field::blur();
            if let Some((x, _)) = super::field::released_at() {
                super::slider::clicked(key, x);
            }
        }
        Some(Action::PickField { key }) => {
            super::field::blur();
            close_select();
            super::shaped::pick(key);
            super::native::redraw_once_made();
        }
        Some(Action::List { key, id, on }) => {
            super::field::blur();
            close_select();
            super::shaped::list(key, id, on);
        }
        Some(Action::TakeFont { key, name }) => {
            super::field::blur();
            close_select();
            super::shaped::take_font(key, &name);
        }
        Some(Action::DropRow { key, row }) => {
            super::field::blur();
            close_select();
            super::shaped::drop_row(key, row);
        }
        Some(Action::TurnTable { key, page }) => {
            super::field::blur();
            super::shaped::turn(key, page);
        }
        Some(Action::PickColour { path }) => {
            super::field::blur();
            close_select();
            let colour = editor::shown_colour(path).unwrap_or(0x8080_80ff);
            super::theme_editor::with(|editing| {
                editing.picker = match editing.picker {
                    Some(picker) if picker.path == path => None,
                    _ => Some(super::theme_editor::Picker::of(path, colour)),
                };
            });
            super::native::redraw_once_made();
        }
        Some(Action::ThemeSet { path, value }) => {
            super::field::blur();
            close_select();
            super::theme_editor::set(path, value.as_deref());
        }
        Some(Action::ChooseImage) => super::theme_editor::choose_image(),
        Some(Action::TokenGroup(group)) => {
            close_select();
            super::theme_editor::with(|editing| editing.picker = None);
            editor::set_group(usize::from(group));
        }
        Some(Action::MoreTokens) => editor::show_more_tokens(),
        Some(Action::FewerTokens) => {
            super::field::blur();
            super::theme_editor::with(|editing| editing.picker = None);
            editor::reset_token_browse();
        }
        Some(Action::OpenFolder(folder)) => {
            let path = match folder {
                Folder::Plugins => super::plugins_folder(),
                Folder::Themes => super::themes_folder(),
                // What was dropped in the folder by itself is in no other.
                Folder::Theme(id) => super::themes_folder().map(|themes| Some(themes.join(id)).filter(|theme| theme.is_dir()).unwrap_or(themes)),
                Folder::Logs => crate::home_directory().ok().map(|home| home.join("logs")),
            };
            if let Some(path) = path {
                let _ = std::fs::create_dir_all(&path);
                // Explorer opens the folder in its own process, so the click
                // returns at once.
                if let Err(error) = std::process::Command::new("explorer.exe")
                    .arg(&path)
                    .spawn()
                {
                    set_action_error(Some(format!("Could not open {}: {error}", path.display())));
                }
            }
            return;
        }
        None => return,
    }
    // The clicked control's own view is not invalidated by these changes.
    // An option taken with the keyboard comes without Phoenix's `App`.
    if app.is_null() {
        crate::palette::refresh_windows_ui();
    } else {
        crate::palette::refresh_windows(app);
    }
    crate::window::refresh();
}

/// Does the registered action `id`, as a control Phoenix drew asks: one
/// of its dropdowns, whose option was taken.
pub(super) fn run_registered(id: u64, app: *mut c_void) {
    run_action(&raw const id, None, app);
}

unsafe extern "C" fn on_switch(
    action: *const u64,
    checked: bool,
    _window: *mut c_void,
    app: *mut c_void,
) {
    let _ = std::panic::catch_unwind(|| run_action(action, Some(checked), app));
}

static HANDLER_VTABLE: HandlerVtable = HandlerVtable {
    drop: drop_nothing,
    size: size_of::<u64>(),
    align: align_of::<u64>(),
    call: [on_click; 3],
};

unsafe extern "C" fn on_click(
    action: *const u64,
    _event: *const c_void,
    _window: *mut c_void,
    app: *mut c_void,
) {
    let _ = std::panic::catch_unwind(|| run_action(action, None, app));
}

/// "A", "A and B", or "A, B and C".
fn join(names: &[&str]) -> String {
    match names {
        [] => String::new(),
        [only] => (*only).to_owned(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    }
}

fn plugin_name_str(plugin: &PluginReport) -> &str {
    plugin.name.as_deref().unwrap_or(plugin.id.as_str())
}

fn plugin_name(plugin: &PluginReport) -> String {
    plugin_name_str(plugin).to_owned()
}

fn cmp_ascii_ci(a: &str, b: &str) -> Ordering {
    a.bytes()
        .map(|byte| byte.to_ascii_lowercase())
        .cmp(b.bytes().map(|byte| byte.to_ascii_lowercase()))
        .then_with(|| a.cmp(b))
}

fn restart_notice(catalog: &super::Catalog, palette_deferred: bool) -> Option<String> {
    let mut pending: Vec<String> = catalog
        .plugins
        .iter()
        .filter(|plugin| plugin.enabled && plugin.state == "restart required")
        .map(plugin_name)
        .collect();
    if palette_deferred
        && let Some(theme) = catalog.selected_theme()
    {
        pending.push(format!("the {} theme", theme.name));
    }
    if pending.is_empty() {
        return None;
    }
    let names: Vec<_> = pending.iter().map(String::as_str).collect();
    Some(format!("Restart Discord to apply {}.", join(&names)))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The vtables of `div`'s children: a `SmallVec` of two elements, whose
    /// length, or room once they are elsewhere, is past them.
    fn children(ui: &Builders, div: &Div) -> Vec<usize> {
        const ROOM: usize = 2;
        let word = |at: usize| usize::from_ne_bytes(div.0[at..at + 8].try_into().unwrap());
        let at = ui.found.div_size - 8 - ROOM * 32;
        let (first, count) = match word(ui.found.div_size - 8) {
            count if count <= ROOM => (div.0[at..].as_ptr() as usize, count),
            _ => (word(at), word(at + 8)),
        };
        // SAFETY: that many elements of 32 bytes, each with its vtable third.
        (0..count).map(|index| unsafe { ((first + index * 32 + 16) as *const usize).read_unaligned() }).collect()
    }

    /// Phoenix's own builders, run from its image: what a settings page is
    /// made of, as the pages here put it together.
    #[test]
    #[ignore = "changes the mapped Phoenix other tests read; run it alone with --ignored"]
    fn phoenix_builds_what_a_page_is_made_of() {
        let named = std::env::var_os("PROTONCORD_PHOENIX").map(std::path::PathBuf::from);
        let newest = || crate::windows_builds().into_iter().max_by_key(|path| crate::message_limit::tests::version(path));
        let Some(path) = named.or_else(newest) else { return eprintln!("no Phoenix to run here") };
        let image = crate::mapped::map(&path);
        let ui = crate::startup::UiFeatures { messaging: true, translation: false, theme: false };
        let sites = crate::sites::Sites::find(image, ui);
        let plan = crate::settings::plan(image, &sites).unwrap();
        let composer = crate::composer::plan(
            image,
            &sites.composer_render,
            &sites.composer_when_apps,
            &sites.composer_apps_closure,
            &sites.composer_references,
            &sites.composer_sticker_closure,
            &sites.composer_send_closure,
            &sites.composer_thread_send,
            &sites.composer_reply_mention,
            &sites.style_debug,
            plan.div_info(),
        )
        .unwrap();
        // SAFETY: nothing runs in the mapped image but the builders called
        // here, as the pages call them.
        unsafe {
            crate::settings::install(image, plan).unwrap();
            crate::composer::install(image, composer).unwrap();
            crate::mapped::run(image, || builds(image));
        }
    }

    fn builds(image: &protoncord_hook::Image) {
        let ui = BUILDERS.get().unwrap();
        let elements = |what: &str, div: &Div, count: usize| {
            let children = children(ui, div);
            assert_eq!(children.len(), count, "{what}");
            // An element's vtable starts with what drops it, its size and
            // its alignment, then its methods.
            for &vtable in &children {
                let word = |index: usize| image.read_usize(vtable + index * 8).unwrap_or_else(|| panic!("{what}: {vtable:#x}"));
                assert!(word(0) == 0 || image.is_code(word(0)), "{what}");
                assert!(word(1) % word(2) == 0 && word(2).is_power_of_two(), "{what}");
                assert!((3..8).all(|index| image.is_code(word(index))), "{what}");
            }
            eprintln!("{what}: {:x?}", children.iter().map(|vtable| vtable - image.base()).collect::<Vec<_>>());
            children
        };
        let action = || Action::TogglePlugin { id: "a-plugin".to_owned() };
        elements("a column", &ui.column(12.0), 0);
        let long = "a line of text that is far too long to be kept inside a string, and has to be on the heap";
        elements("a text in a column", &ui.child(ui.column(0.0), ui.text("A title", long)), 1);
        let heading = elements("a heading", &ui.heading(ui.column(0.0), "A section"), 1);
        assert_eq!(elements("two headings", &ui.heading(ui.heading(ui.column(0.0), "A section"), long), 2), [heading[0]; 2]);
        elements("a switch", &ui.toggle("a-switch", true, action()), 1);
        elements("a switch's row", &ui.switch("a-switch", "A title", long, false, action()), 2);
        elements("a button", &ui.child_button(ui.row(8.0), ui.button("a-button", "A label", action())), 1);
        elements("an icon", &ui.icon("an-icon", "Lock", "A name", action()), 1);
        let (card, pressable) = ui.pressable(ui.card(), 300.0, "a-card", "A card", action());
        assert!(pressable);
        elements("a pressable card", &card, 1);
        // Past the two a `Div` has room for.
        let page = (0..5).fold(ui.column(12.0), |page, _| ui.child(ui.heading(page, "A section"), ui.words("A title", "")));
        elements("a page", &page, 10);
        let mut page = page;
        let mut element = AnySlot([0; 32]);
        // SAFETY: the page is moved into the element.
        unsafe { (ui.into_any)(element.0.as_mut_ptr().cast(), &raw mut page) };
        assert!(element.0.iter().any(|&byte| byte != 0));
    }

    #[test]
    fn a_name_is_cut_only_where_it_is_wider_than_its_room() {
        // Ten pixels a letter, and a mark that takes fourteen.
        let edges: Vec<f32> = (0..=6).map(|at| at as f32 * 10.0).collect();
        assert_eq!(cut_to("abcdef", &edges, 60.0), "abcdef");
        assert_eq!(cut_to("abcdef", &edges, 59.0), "abcd…");
        assert_eq!(cut_to("abcdef", &edges, 10.0), "…");
        assert_eq!(cut_to("", &[], 10.0), "");
    }

    #[test]
    fn tile_summaries_keep_whole_words_and_unicode() {
        assert_eq!(summary("One sentence. More details.", 20), "One sentence.");
        assert_eq!(summary("Café chat messages", 10), "Café chat…");
        assert_eq!(summary("日本語", 2), "日本…");
    }

    #[test]
    fn a_plugins_row_is_short_and_what_it_asks_for_is_shown_before_it_is_on() {
        let asks_for = |key, title| Permission {
            key,
            group: "",
            title,
            detail: "",
            items: vec![],
            entries: vec![key.to_owned()],
            allowed: true,
        };
        let mut plugin = PluginReport {
            directory: Default::default(),
            enabled: false,
            id: "translate".into(),
            name: Some("Translate".into()),
            version: None,
            description: "Translates messages.".into(),
            authors: vec![],
            tags: vec![],
            state: "needs approval",
            error: None,
            permissions: vec![asks_for("messages:read_selected", "Read picked messages"), asks_for("net", "Internet")],
            requested: Default::default(),
            approved: false,
            settings: None,
        };
        plugin.tags = vec!["Utilities".into(), "Café".into()];
        assert_eq!(found(&plugin, "trans"), Some(0));
        assert_eq!(found(&plugin, "late"), Some(1));
        assert_eq!(found(&plugin, "café messages util"), Some(2));
        assert_eq!(found(&plugin, "unrelated"), None);
        assert_eq!(plugin_line(&plugin), "Translates messages.");
        assert!(needs_review(&plugin) && asks(&plugin));
        assert_eq!(plugin_flag(&plugin).map(|(label, _)| label), Some("Needs approval"));
        assert_eq!(plugin_problem(&plugin), None);
        plugin.approved = true;
        assert!(!needs_review(&plugin));
        (plugin.state, plugin.enabled) = ("active", true);
        assert_eq!(plugin_problem(&plugin), None);
        assert_eq!(plugin_flag(&plugin), None);
        // One that runs without something this build lacks says so: a tag
        // on its row, what it is on its page.
        plugin.id = "test.gpui.limited".into();
        for feature in ["settings page", "menus", "events"] {
            crate::plugins::note_missing(&plugin.id, feature);
        }
        assert_eq!(plugin_flag(&plugin).map(|(label, _)| label), Some("Limited"));
        assert_eq!(
            plugin_problem(&plugin).map(|(title, line, _)| (title, line)),
            Some((
                "Running without some features",
                "Not available on this Discord build: settings page, menus and events. The rest of the plugin works.".to_owned()
            ))
        );
        crate::plugins::forget_missing(&plugin.id);
        assert_eq!(plugin_flag(&plugin), None);
        plugin.id = "translate".into();
        // One that asks for nothing is turned on by its switch alone, and
        // says nothing of waiting.
        (plugin.approved, plugin.permissions, plugin.state) = (false, vec![], "needs approval");
        assert!(needs_review(&plugin) && !asks(&plugin));
        assert_eq!(plugin_flag(&plugin), None);
        (plugin.state, plugin.error) = ("failed", Some("It stopped.".into()));
        assert_eq!(plugin_line(&plugin), "It stopped.");
        assert_eq!(plugin_problem(&plugin).map(|(title, line, _)| (title, line)), Some(("Stopped", "It stopped.".to_owned())));
        assert_eq!(plugin_flag(&plugin).map(|(label, _)| label), Some("Stopped"));
        plugin.error = Some("Not available on this Discord build: Expand roles".into());
        assert_eq!(plugin_flag(&plugin).map(|(label, _)| label), Some("Needs an update"));
        assert_eq!(plugin_line(&plugin), plugin.description);
        assert!(plugin_problem(&plugin).is_some_and(|(_, line, _)| line.contains(": Expand roles.")));
    }

    #[test]
    fn what_went_wrong_reads_as_a_sentence_and_names_stay_as_written() {
        assert_eq!(sentence("background image sky.png is missing"), "Background image sky.png is missing");
        for kept in ["theme.json ends too early", "chat-background is not a colour", "It stopped.", "", "%APPDATA% is not set"] {
            assert_eq!(sentence(kept), kept);
        }
    }

    #[test]
    fn plugins_that_are_on_come_first_and_a_search_lists_the_best_match_first() {
        let plugin = |name: &str, state, description: &str, tag: &str| PluginReport {
            directory: Default::default(),
            enabled: state != "disabled",
            id: name.to_ascii_lowercase(),
            name: Some(name.into()),
            version: None,
            description: description.into(),
            authors: vec![],
            tags: vec![tag.into()],
            state,
            error: None,
            permissions: vec![],
            requested: Default::default(),
            approved: true,
            settings: None,
        };
        let mut plugins = [
            plugin("Agents", "disabled", "Answers.", "Chat"),
            plugin("ClearURLs", "active", "Copies no tracking.", "Privacy"),
            plugin("CopyUserURLs", "disabled", "", "Chat"),
            plugin("NoCopy", "disabled", "", "Chat"),
            plugin("Translate", "failed", "", "Chat"),
        ];
        let first = at_the_top(&plugins);
        let names = |(listed, first): (Vec<&PluginReport>, usize)| (listed.iter().map(|plugin| plugin.id.clone()).collect::<Vec<_>>().join(" "), first);
        // The ones that are on, first of them the one with something wrong.
        assert_eq!(names(arranged(&plugins, &first, "", None)), ("translate clearurls agents copyuserurls nocopy".into(), 2));
        assert_eq!(names(arranged(&plugins, &first, " ", Some("Chat"))), ("translate agents copyuserurls nocopy".into(), 1));
        // Its name starts with it, holds it, or it is said of the plugin.
        assert_eq!(names(arranged(&plugins, &first, "Cop", None)), ("copyuserurls nocopy clearurls".into(), 0));
        assert!(arranged(&plugins, &first, "copy", Some("Voice")).0.is_empty());
        // Flipping a switch moves nothing: `first` is from when the page
        // was opened.
        (plugins[4].state, plugins[4].enabled) = ("disabled", false);
        (plugins[0].state, plugins[0].enabled) = ("failed", true);
        assert_eq!(names(arranged(&plugins, &first, "", None)), ("translate clearurls agents copyuserurls nocopy".into(), 2));
        // One an update keeps off until it is approved is not lost among
        // those that are off, and is reviewed where it is opened.
        let more = Permission { key: "net", group: "", title: "Internet", detail: "", items: vec![], entries: vec!["net".to_owned()], allowed: true };
        (plugins[3].state, plugins[3].enabled, plugins[3].approved, plugins[3].permissions) = ("needs approval", false, false, vec![more]);
        assert!(waits(&plugins[3]) && !waits(&plugins[2]));
        assert_eq!(at_the_top(&plugins), ["agents", "nocopy", "clearurls"]);
    }

    #[test]
    fn a_menu_stays_where_it_opened_while_it_fits_there() {
        let opened = menu_top(None, 200.0, 1000.0, 48.0);
        assert_eq!(opened, 400.0);
        // Rows that come in are added below.
        assert_eq!(menu_top(Some((opened, 1000.0)), 500.0, 1000.0, 48.0), 400.0);
        // Too many for that, or a window made larger: in the middle again.
        assert_eq!(menu_top(Some((opened, 1000.0)), 700.0, 1000.0, 48.0), 150.0);
        assert_eq!(menu_top(Some((opened, 1000.0)), 200.0, 1400.0, 48.0), 600.0);
        assert_eq!(menu_top(None, 2000.0, 1000.0, 48.0), 48.0);
    }

    #[test]
    fn a_plugins_rows_are_grouped_under_its_headings() {
        use super::super::{Look, PageItem};
        let text = |title: &str| PageItem::Text { title: title.into(), subtitle: String::new(), look: Look::default() };
        let switch = |id: &str| PageItem::Switch { id: id.into(), title: id.into(), subtitle: String::new(), checked: false, look: Look::default() };
        let section = |title: &str| PageItem::Section { title: title.into(), subtitle: String::new() };
        // Without headings, controls and information each get a group.
        let items = [switch("a"), switch("b"), text("c")];
        let grouped = groups(&items, true);
        assert_eq!(grouped.iter().map(|(heading, rows)| (heading.is_some(), rows.len())).collect::<Vec<_>>(), [(false, 2), (false, 1)]);
        // A menu keeps them together.
        assert_eq!(groups(&items, false).len(), 1);
        // A heading holds everything up to the next one.
        let items = [text("first"), section("One"), switch("a"), text("b"), section("Two"), section("Three"), switch("c")];
        let grouped = groups(&items, true);
        assert_eq!(
            grouped.iter().map(|(heading, rows)| (heading.map(|(title, _)| title), rows.len())).collect::<Vec<_>>(),
            [(None, 1), (Some("One"), 2), (Some("Two"), 0), (Some("Three"), 1)]
        );
        assert!(groups(&[], true).is_empty());
        // What folds away stays with the row it is under, in its group and
        // out of sight until it is opened.
        let under = |title: &str| PageItem::Text { title: title.into(), subtitle: String::new(), look: Look { under: true, ..Look::default() } };
        let items = [switch("fold-a"), under("one"), under("two"), switch("b"), text("c"), under("three")];
        assert_eq!(groups(&items, true).iter().map(|(_, rows)| rows.len()).collect::<Vec<_>>(), [4, 2]);
        assert_eq!(folds(&items[..4]).iter().map(|(_, under)| under.len()).collect::<Vec<_>>(), [2, 0]);
        // With nothing above it, it is a row like any other.
        assert_eq!(folds(&items[1..3]).iter().map(|(_, under)| under.len()).collect::<Vec<_>>(), [1]);
        let closed = menu_height("example.folds", 7, &items);
        OPEN_ROWS.lock().unwrap().insert(open_row("example.folds", 7, &items[0]));
        assert!(menu_height("example.folds", 7, &items) > closed);
        assert_eq!(menu_height("example.folds", 8, &items), closed);
    }

    #[test]
    fn a_dropdown_lists_what_was_typed_with_the_chosen_option_in_view() {
        let options: Vec<String> = ["Bengali", "English", "French", "Greenlandic", "Spanish"].map(String::from).into();
        // A short list keeps its order; a searched one starts with the
        // chosen option.
        assert_eq!(select_matches(&options, Some(2), "", false), [0, 1, 2, 3, 4]);
        assert_eq!(select_matches(&options, Some(2), " ", true), [2, 0, 1, 3, 4]);
        assert_eq!(select_matches(&options, None, "", true), [0, 1, 2, 3, 4]);
        assert_eq!(select_matches(&options, Some(9), "", true), [0, 1, 2, 3, 4]);
        // What starts with the text comes before what only holds it.
        assert_eq!(select_matches(&options, Some(0), "EN", true), [1, 0, 2, 3]);
        assert_eq!(select_matches(&options, None, "span", true), [4]);
        assert!(select_matches(&options, None, "klingon", true).is_empty());
        assert_eq!(shortened("Google Translate", 16), "Google Translate");
        assert_eq!(shortened("Google Cloud Translation", 16), "Google Cloud Tr…");
    }

    #[test]
    fn the_keyboard_moves_through_a_dropdown_and_the_list_follows() {
        use crate::settings::field::ListKey;
        assert_eq!(moved(0, 20, ListKey::Down), 1);
        assert_eq!(moved(0, 20, ListKey::Up), 0);
        assert_eq!(moved(19, 20, ListKey::Down), 19);
        assert_eq!(moved(3, 20, ListKey::PageDown), 3 + OPTIONS_SHOWN - 1);
        assert_eq!(moved(18, 20, ListKey::PageDown), 19);
        assert_eq!(moved(3, 20, ListKey::PageUp), 0);
        assert_eq!(moved(5, 0, ListKey::Down), 0);
        // The list stays where it is while the mark is among what it shows.
        assert_eq!(first_shown(0, OPTIONS_SHOWN - 1), 0);
        assert_eq!(first_shown(0, OPTIONS_SHOWN), 1);
        assert_eq!(first_shown(4, OPTIONS_SHOWN), 4);
        assert_eq!(first_shown(4, 3), 3);
        assert_eq!(first_shown(4, 0), 0);
    }

    #[test]
    fn the_option_under_the_mouse_is_counted_from_the_first_drawn() {
        // The fourth option is the first drawn, at 200 down; each is 32
        // tall with a pixel under it.
        assert_eq!(option_at(200.0, 32.0, 3, 20, 200.0), Some(3));
        assert_eq!(option_at(200.0, 32.0, 3, 20, 232.9), Some(3));
        assert_eq!(option_at(200.0, 32.0, 3, 20, 233.0), Some(4));
        // Scrolled by the wheel, the first drawn is above what is seen.
        assert_eq!(option_at(101.0, 32.0, 3, 20, 200.0), Some(6));
        // Above the list, and past its last option.
        assert_eq!(option_at(200.0, 32.0, 3, 20, 199.0), None);
        assert_eq!(option_at(200.0, 32.0, 3, 5, 270.0), None);
        assert_eq!(option_at(200.0, 0.0, 3, 20, 210.0), None);
    }

    #[test]
    fn a_colour_laid_on_another_is_solid_and_between_the_two() {
        assert_eq!(laid(0x0000_00ff, 0xffff_ffff, 0.0), 0x0000_00ff);
        assert_eq!(laid(0x0000_00ff, 0xffff_ffff, 1.0), 0xffff_ffff);
        assert_eq!(laid(0x2020_2000, 0x6040_2080, 0.5), 0x4030_20ff);
    }

    #[test]
    fn a_few_short_options_are_buttons_and_the_rest_a_dropdown() {
        let options = |names: &[&str]| names.iter().map(|name| (*name).to_owned()).collect::<Vec<_>>();
        assert!(few_options(&options(&["Light", "Dark"])));
        assert!(few_options(&options(&["Small", "Medium", "Large"])));
        assert!(!few_options(&options(&["One", "Two", "Three", "Four"])));
        assert!(!few_options(&options(&["Google Translate", "Google Cloud Translation"])));
    }

    #[test]
    fn tags_break_onto_lines_that_fit() {
        let labels: Vec<String> = ["api.openai.com", "api.deepl.com", "translate.googleapis.com"].map(String::from).into();
        assert_eq!(tag_lines(&labels, 1000.0), [3]);
        assert_eq!(tag_lines(&labels, 260.0), [2, 1]);
        // One that is wider than the line still gets a line.
        assert_eq!(tag_lines(&labels, 10.0), [1, 1, 1]);
        assert!(tag_lines(&[], 100.0).is_empty());
    }

    #[test]
    fn restart_notice_tracks_only_pending_selections() {
        let plugin = |name: &str, enabled, state| PluginReport {
            directory: Default::default(),
            enabled,
            id: name.into(),
            name: Some(name.into()),
            version: None,
            description: String::new(),
            authors: vec![],
            tags: vec![],
            state,
            error: None,
            permissions: vec![],
            requested: Default::default(),
            approved: true,
            settings: None,
        };
        let mut catalog = super::super::Catalog::default();
        catalog.plugins = std::sync::Arc::new(vec![
            plugin("Diagnostics", true, "loaded"),
            plugin("Questify", true, "loaded"),
            plugin("Translate", false, "disabled"),
        ]);
        assert!(restart_notice(&catalog, true).is_none());
        let snapshot = catalog.clone();
        let plugins = std::sync::Arc::make_mut(&mut catalog.plugins);
        plugins.push(plugin("Secure Messaging", true, "restart required"));
        plugins[2] = plugin("Translate", true, "restart required");
        assert!(restart_notice(&snapshot, false).is_none());
        catalog.themes.push(crate::theme::ThemeEntry {
            id: "orchid".into(),
            name: "Orchid".into(),
            ..Default::default()
        });
        catalog.active_theme = Some("orchid".into());
        assert_eq!(
            restart_notice(&catalog, true).as_deref(),
            Some("Restart Discord to apply Translate, Secure Messaging and the Orchid theme.")
        );
        catalog.plugins = Default::default();
        assert!(restart_notice(&catalog, false).is_none());
        catalog.themes[0].error = Some("Invalid theme".into());
        assert!(restart_notice(&catalog, true).is_none());
    }
}

/// Theme cards in a grid with this many columns.
const COLUMNS: usize = 2;
/// How tall Phoenix in small is.
const PREVIEW_HEIGHT: f32 = 84.0;

/// The space inside a tag beside its words, between two tags, and a tag's
/// height: a line of Phoenix's small text with a little above and below.
const TAG_PADDING: f32 = 8.0;
const TAG_GAP: f32 = 6.0;
const TAG_HEIGHT: f32 = 24.0;

/// How many tags go on each line for them to fit `width` pixels. The words
/// are measured by their length: Phoenix's text is not there to ask.
fn tag_lines_of<'a>(labels: impl Iterator<Item = &'a str>, width: f32) -> Vec<usize> {
    // A little over the average letter of Phoenix's small text.
    const LETTER: f32 = 7.0;
    let mut lines = Vec::new();
    let mut used = 0.0;
    for label in labels {
        let wide = label.chars().count() as f32 * LETTER + 2.0 * TAG_PADDING;
        match lines.last_mut() {
            Some(count) if used + TAG_GAP + wide <= width => {
                *count += 1;
                used += TAG_GAP + wide;
            }
            _ => {
                lines.push(1);
                used = wide;
            }
        }
    }
    lines
}

#[cfg(test)]
fn tag_lines(labels: &[String], width: f32) -> Vec<usize> {
    tag_lines_of(labels.iter().map(String::as_str), width)
}

/// Colours for a card's edge and the pages' accents: Phoenix's own, so a
/// theme recolours them too, and Discord's dark theme's until Phoenix has
/// resolved its palette.
mod tone {
    use super::rgba_to_hsla;

    fn token(name: &str, fallback: u32) -> [u32; 4] {
        // Solid, whatever alpha the theme gives the token.
        rgba_to_hsla(crate::settings::colour(name).unwrap_or(fallback) | 0xff)
    }

    /// Running.
    pub(super) fn active() -> [u32; 4] {
        token("status-positive", 0x23a5_59ff)
    }
    /// Needs a restart.
    pub(super) fn waiting() -> [u32; 4] {
        token("status-warning", 0xf0b2_32ff)
    }
    /// Failed or faulted.
    pub(super) fn problem() -> [u32; 4] {
        token("status-danger", 0xda37_3cff)
    }
    /// The chosen theme's edge: the accent.
    pub(super) fn chosen() -> [u32; 4] {
        token("background-brand", 0x5865_f2ff)
    }
    /// What a slider is filled with up to its knob: the colour of
    /// Phoenix's own primary buttons.
    pub(super) fn control() -> [u32; 4] {
        token("control-primary-background-default", 0x5865_f2ff)
    }
    /// What is said more quietly, as an arrow.
    pub(super) fn muted() -> [u32; 4] {
        token("text-muted", 0x9495_9cff)
    }
    /// A field's caret: the colour of its text.
    pub(super) fn caret() -> [u32; 4] {
        token("text-default", 0xdfe0_e2ff)
    }
    /// Behind selected text: the accent, seen through.
    pub(super) fn selection() -> [u32; 4] {
        let [hue, saturation, lightness, _] = chosen();
        [hue, saturation, lightness, 0.45f32.to_bits()]
    }
    /// A menu floating over the page.
    pub(super) fn floating() -> [u32; 4] {
        token("background-surface-high", 0x2c2d_32ff)
    }
    /// What a page's rows are on.
    pub(super) fn panel() -> [u32; 4] {
        rgba_to_hsla(panel_rgba())
    }
    fn panel_rgba() -> u32 {
        let solid = |name: &str, fallback: u32| crate::settings::colour(name).unwrap_or(fallback) | 0xff;
        super::laid(solid("background-surface-high", 0x2c2d_32ff), solid("text-default", 0xdfe0_e2ff), 0.025)
    }
    /// A text field in a panel, and its edge, as Discord's own look there.
    pub(super) fn field() -> [u32; 4] {
        rgba_to_hsla(on_panel("input-background-default", 0x0000_001f))
    }
    pub(super) fn field_edge() -> [u32; 4] {
        rgba_to_hsla(on_panel("input-border-default", 0xffff_ff0d))
    }
    /// The token `over` as it is seen on a panel: one solid colour.
    fn on_panel(over: &str, fallback: u32) -> u32 {
        let over = crate::settings::colour(over).unwrap_or(fallback);
        super::laid(panel_rgba(), over, (over & 0xff) as f32 / 255.0)
    }
    /// `colour`, `alpha` of it seen: what is under it shows through.
    pub(super) fn seen_through(colour: [u32; 4], alpha: f32) -> [u32; 4] {
        let [hue, saturation, lightness, _] = colour;
        [hue, saturation, lightness, alpha.to_bits()]
    }
    /// The token `over` laid on the menu's own colour, `share` of it
    /// seen: one solid colour.
    fn on_floating(over: &str, fallback: u32, share: f32) -> [u32; 4] {
        let solid = |name: &str, fallback: u32| crate::settings::colour(name).unwrap_or(fallback) | 0xff;
        rgba_to_hsla(super::laid(solid("background-surface-high", 0x2c2d_32ff), solid(over, fallback), share))
    }
    /// A card under the mouse.
    pub(super) fn raised() -> [u32; 4] {
        on_floating("text-default", 0xdfe0_e2ff, 0.06)
    }
    /// A menu's option under the mouse, or the one the keyboard is on.
    pub(super) fn lit() -> [u32; 4] {
        on_floating("text-default", 0xdfe0_e2ff, 0.1)
    }
    /// The option that is chosen, and the same under the mouse.
    pub(super) fn picked() -> [u32; 4] {
        on_floating("background-brand", 0x5865_f2ff, 0.3)
    }
    pub(super) fn picked_lit() -> [u32; 4] {
        on_floating("background-brand", 0x5865_f2ff, 0.44)
    }
}

/// A theme's colours for its preview, each `0xRRGGBBAA`.
struct Preview {
    /// The server list, the sidebar and the chat.
    rail: u32,
    sidebar: u32,
    chat: u32,
    accent: u32,
    text: u32,
    muted: u32,
}

impl Preview {
    /// The colours `theme` gives Phoenix: its own where it sets them, and
    /// otherwise the ones Phoenix has without a theme.
    fn of(theme: Option<&super::ThemeEntry>) -> Self {
        // Discord's dark theme, until Phoenix has resolved its own.
        let colour = |token: &str, fallback: u32| {
            theme
                .and_then(|theme| theme.colour(token))
                .or_else(|| crate::palette::base_color(token))
                .unwrap_or(fallback)
        };
        // The accent is the colour of the theme's own controls: a theme
        // may keep `background-brand` for what light text sits on.
        let own = |token: &str| theme.and_then(|theme| theme.colour(token));
        let accent = own("control-primary-background-default")
            .or_else(|| own("background-brand"))
            .unwrap_or_else(|| colour("background-brand", 0x5865_f2ff));
        // Phoenix has its server list and its sidebar on the lowest
        // surface, and the chat on the one above.
        Self {
            rail: colour("background-base-lowest", 0x1213_17ff),
            sidebar: colour("background-base-lowest", 0x1213_17ff),
            chat: colour("background-base-lower", 0x1a1b_1eff),
            accent,
            text: colour("text-default", 0xdfe0_e2ff),
            muted: colour("text-muted", 0x9495_9cff),
        }
    }
}

/// The colour `over` laid on `under`, `share` of it seen, each
/// `0xRRGGBBAA`: solid.
fn laid(under: u32, over: u32, share: f32) -> u32 {
    let mixed = |shift: u32| {
        let (under, over) = (((under >> shift) & 0xff) as f32, ((over >> shift) & 0xff) as f32);
        ((under + (over - under) * share).round() as u32).min(0xff) << shift
    };
    mixed(24) | mixed(16) | mixed(8) | 0xff
}

/// `rgba` with its alpha scaled by `alpha`, as GPUI's `Hsla` bits.
fn faded(rgba: u32, alpha: f32) -> [u32; 4] {
    let [hue, saturation, lightness, own] = rgba_to_hsla(rgba);
    [hue, saturation, lightness, (f32::from_bits(own) * alpha).to_bits()]
}

/// The dropdown whose list is open: one at a time.
struct OpenSelect {
    key: &'static str,
    /// What was typed when the marked option was last placed: typing
    /// more starts again from the first option.
    query: String,
    /// The option the keyboard has marked, counted down the list as it is
    /// shown; `None` until a key moves it, when it is the chosen option.
    marked: Option<usize>,
    /// Where the chosen option is in the list as it is shown, which is
    /// where the first key moves the mark from.
    resting: usize,
    /// The first option drawn: the list follows the marked one down.
    first: usize,
    /// The option the mouse is on, counted as `marked` is, until a key
    /// moves the mark: it is the one lit, and the one Enter takes.
    hovered: Option<usize>,
    /// Where the mouse last was, in the pixels pages are laid out in.
    pointer: Option<(f32, f32)>,
    /// The wheel has moved the list since a key last did.
    wheeled: bool,
    /// How often the list was put back where the keys have it: each time
    /// it scrolls afresh, from its top.
    scrolls: u8,
    /// What each option listed does, as its registered action.
    actions: Vec<u64>,
    /// Whether the list is over its dropdown, not under it: the click
    /// that opened it was too near the window's bottom edge.
    up: bool,
}

/// How much room a list wants under it besides its own height: Phoenix's
/// settings end above the window's edge.
const ROOM_UNDER: f32 = 72.0;

static OPEN_SELECT: Mutex<Option<OpenSelect>> = Mutex::new(None);
/// Whether the click being dealt with was on the open dropdown: any other
/// closes it.
static CLICKED_SELECT: AtomicBool = AtomicBool::new(false);

/// How many options a dropdown shows before its list scrolls.
const OPTIONS_SHOWN: usize = 8;

fn open_select_lock() -> std::sync::MutexGuard<'static, Option<OpenSelect>> {
    OPEN_SELECT.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Closes the open dropdown, if one is, and forgets what was typed in it.
pub(super) fn close_select() {
    let open = open_select_lock().take();
    if let Some(open) = open {
        let search = select_search(open.key);
        if super::field::is_focused(search) {
            super::field::blur();
        }
        super::field::clear(search);
    }
}

fn select_open(key: &str) -> bool {
    open_select_lock().as_ref().is_some_and(|open| open.key == key)
}

/// Whether any dropdown's list is open.
pub(super) fn select_is_open() -> bool {
    open_select_lock().is_some()
}

/// The search field of the dropdown that is open.
fn open_select_search() -> Option<&'static str> {
    open_select_lock().as_ref().map(|open| select_search(open.key))
}

/// Whether the open dropdown's list is over it.
fn select_opens_up() -> bool {
    open_select_lock().as_ref().is_some_and(|open| open.up)
}

/// Opens `key`'s list, `height` tall, and gives it the keyboard: its
/// search field, drawn or not, takes what is typed and hands on the keys
/// that move in a list.
fn open_select(key: &'static str, height: f32) {
    let up = super::field::room_below_click().is_some_and(|room| room < height + ROOM_UNDER);
    *open_select_lock() = Some(OpenSelect {
        key,
        query: String::new(),
        marked: None,
        resting: 0,
        first: 0,
        hovered: None,
        pointer: None,
        wheeled: false,
        scrolls: 0,
        actions: Vec::new(),
        up,
    });
    CLICKED_SELECT.store(true, AtomicOrdering::Release);
    super::field::watch_clicks(select_click);
    super::field::watch_mouse(select_mouse);
    super::placed::watch(select_moved);
    let search = select_search(key);
    super::field::clear(search);
    super::field::focus(search, super::field::Kind { commit: None, secret: false, list: Some(select_key) });
}

/// A mouse button in Phoenix's window, pressed or (`released`) the left
/// one let go: a click that was not on the open dropdown closes it.
fn select_click(released: bool) {
    if !released {
        CLICKED_SELECT.store(false, AtomicOrdering::Release);
        return;
    }
    if !CLICKED_SELECT.swap(true, AtomicOrdering::AcqRel) && open_select_lock().is_some() {
        close_select();
        crate::palette::refresh_windows_ui();
        crate::window::refresh();
    }
}

/// The option of the open list `open` that the point is on, counted down
/// the list as it is shown. The options are one height and scroll
/// together, so where the first one drawn is says where each is.
fn option_under(open: &OpenSelect, x: f32, y: f32) -> Option<usize> {
    super::placed::place(What::Options(open.key)).filter(|shown| shown.holds(x, y))?;
    let top = super::placed::place(What::FirstOption(open.key))?;
    option_at(top.top, top.height, open.first, open.actions.len(), y)
}

/// Which of `count` options a point `y` down the window is on, when the
/// one numbered `first` has its top at `top` and each is `height` tall
/// with [`OPTION_GAP`] under it.
fn option_at(top: f32, height: f32, first: usize, count: usize, y: f32) -> Option<usize> {
    let down = y - top;
    if down < 0.0 || height <= 0.0 {
        return None;
    }
    let under = first + (down / (height + OPTION_GAP)) as usize;
    (under < count).then_some(under)
}

/// Lights the option under the mouse. Whether the list is to be drawn
/// again.
fn hover(open: &mut OpenSelect) -> bool {
    let Some(under) = open.pointer.and_then(|(x, y)| option_under(open, x, y)) else {
        return false;
    };
    let lit = open.hovered.or(open.marked).unwrap_or(open.resting);
    open.hovered = Some(under);
    under != lit
}

/// The mouse in Phoenix's window while a list is open.
fn select_mouse(did: super::field::Mouse) {
    use super::field::Mouse;
    let changed = {
        let mut guard = open_select_lock();
        let Some(open) = guard.as_mut() else { return };
        match did {
            Mouse::Wheeled => {
                open.wheeled = true;
                false
            }
            Mouse::Left => {
                open.pointer = None;
                false
            }
            // Windows also says the mouse moved when it has not.
            Mouse::Moved(x, y) if open.pointer == Some((x, y)) => false,
            Mouse::Moved(x, y) => {
                open.pointer = Some((x, y));
                hover(open)
            }
        }
    };
    if changed {
        crate::palette::refresh_windows_ui();
        crate::window::refresh();
    }
}

/// Phoenix laid something out somewhere new: when that is the open list's
/// options, moved by the wheel, another one is under the mouse. This runs
/// while Phoenix draws, so the redraw is only asked for.
fn select_moved(what: What<'static>) {
    let changed = {
        let mut guard = open_select_lock();
        let Some(open) = guard.as_mut() else { return };
        open.wheeled && what == What::FirstOption(open.key) && hover(open)
    };
    if changed {
        crate::window::refresh();
    }
}

/// Where `key` moves the mark from `marked` in a list of `count`.
fn moved(marked: usize, count: usize, key: super::field::ListKey) -> usize {
    use super::field::ListKey;
    let last = count.saturating_sub(1);
    match key {
        ListKey::Up => marked.saturating_sub(1),
        ListKey::Down => (marked + 1).min(last),
        ListKey::PageUp => marked.saturating_sub(OPTIONS_SHOWN - 1),
        ListKey::PageDown => (marked + OPTIONS_SHOWN - 1).min(last),
        ListKey::Take | ListKey::Close => marked,
    }
}

/// The first option to draw so that the marked one is among the
/// `OPTIONS_SHOWN` drawn from it, having drawn from `first` before.
fn first_shown(first: usize, marked: usize) -> usize {
    first.min(marked).max((marked + 1).saturating_sub(OPTIONS_SHOWN))
}

/// A key for the open dropdown's list, from its search field.
fn select_key(key: super::field::ListKey) {
    use super::field::ListKey;
    let take = {
        let mut guard = open_select_lock();
        let Some(open) = guard.as_mut() else { return };
        // From the option that is lit: the mouse's, while it is on one.
        let marked = open.hovered.take().or(open.marked).unwrap_or(open.resting);
        match key {
            ListKey::Take => open.actions.get(marked).copied().map(Some),
            ListKey::Close => Some(None),
            key => {
                let marked = moved(marked, open.actions.len(), key);
                open.marked = Some(marked);
                open.first = first_shown(open.first, marked);
                // Where the wheel left the list, the marked option may be
                // out of view: the list starts again from `first`.
                if std::mem::take(&mut open.wheeled) {
                    open.scrolls = open.scrolls.wrapping_add(1);
                }
                None
            }
        }
    };
    match take {
        // The option's own click, without the mouse.
        Some(Some(action)) => run_action(&raw const action, None, std::ptr::null_mut()),
        Some(None) => {
            close_select();
            crate::palette::refresh_windows_ui();
            crate::window::refresh();
        }
        None => {
            crate::palette::refresh_windows_ui();
            crate::window::refresh();
        }
    }
}

/// The text field a dropdown's list is searched with.
fn select_search(key: &str) -> &'static str {
    intern(&format!("select-search:{key}"))
}

/// A dropdown: its options, the one chosen and how wide it is.
struct Select<'a> {
    /// Its name among the page's dropdowns, text fields and element IDs.
    key: &'static str,
    options: &'a [String],
    chosen: Option<usize>,
    width: f32,
    /// Whether its list floats over the page. In a dialog, which scrolls
    /// and would cut it off, the list is laid under its button.
    floats: bool,
}

impl Select<'_> {
    /// Whether the list is long enough to be searched by typing.
    fn searched(&self) -> bool {
        self.options.len() >= SEARCHED_FROM
    }

    /// About how tall the open list is.
    fn list_height(&self) -> f32 {
        let rows = self.options.len().clamp(1, OPTIONS_SHOWN) as f32;
        let search = if self.searched() { SELECT_HEIGHT + LIST_EDGE } else { 0.0 };
        2.0 * LIST_EDGE + search + rows * (OPTION_HEIGHT + OPTION_GAP) - OPTION_GAP
    }
}

/// A column's rows, top to bottom, gathered before the column is made:
/// [`Builders::stack`] decides the order they are drawn in.
struct Rows(Vec<Div>);

impl Rows {
    fn with(mut self, row: Div) -> Self {
        self.0.push(row);
        self
    }
}

/// Whether a column can be told to lay its rows out last to first.
static REVERSIBLE: OnceLock<bool> = OnceLock::new();

/// A list this long gets a search field.
const SEARCHED_FROM: usize = 8;
/// How tall a dropdown's button is, and one of its options.
const SELECT_HEIGHT: f32 = 42.0;
/// The room around a dropdown's list, and between its search and options.
const LIST_EDGE: f32 = 5.0;
/// The room between two options of a list.
const OPTION_GAP: f32 = 1.0;

/// The options a dropdown lists for what was typed, by their numbers. A
/// searched list starts with the chosen option, so it is in view as the
/// list opens; typing lists the options that start with it before those
/// that only contain it.
fn select_matches(options: &[String], chosen: Option<usize>, query: &str, searched: bool) -> Vec<usize> {
    let query = query.trim().to_lowercase();
    let all = 0..options.len();
    if query.is_empty() {
        let first = chosen.filter(|&chosen| searched && chosen < options.len());
        return first.into_iter().chain(all.filter(|&index| Some(index) != first)).collect();
    }
    let lower: Vec<String> = options.iter().map(|option| option.to_lowercase()).collect();
    let starts = all.clone().filter(|&index| lower[index].starts_with(&query));
    let holds = all.filter(|&index| !lower[index].starts_with(&query) && found_in(&[lower[index].as_str()], &query));
    starts.chain(holds).collect()
}

/// `text` in at most `room` characters, the last a mark that it was cut.
fn shortened(text: &str, room: usize) -> String {
    if text.chars().count() <= room {
        return text.to_owned();
    }
    let kept: String = text.chars().take(room.saturating_sub(1)).collect();
    format!("{}…", kept.trim_end())
}

impl Builders {
    /// Keeps `div` `width` pixels wide, in a row short of room too.
    fn fixed(&self, div: &Div, width: f32) {
        self.size(div, Some(width), None);
        // Some(0.0): it does not shrink.
        self.set_style(div, self.found.flex_shrink, 1u64);
    }

    /// A dropdown's button: the chosen option and a mark that it opens, on
    /// a button as wide as the dropdown. `None` where Phoenix's buttons
    /// cannot be made that wide; the options are then laid out as buttons.
    fn select_button(&self, select: &Select) -> Option<Div> {
        let full_width = self.full_width?;
        let px = |pixels: f32| u64::from(pixels.to_bits()) << 32;
        let open = select_open(select.key);
        let holder = self.column(0.0);
        self.fixed(&holder, select.width);
        self.set_edges(&holder, self.found.corner_radii, 8.0);
        self.outline(
            &holder,
            if open { 1.5 } else { 1.0 },
            if open { tone::chosen() } else { hsla(0.0, 0.0, 0.5, 0.28) },
        );
        let action = Action::ToggleSelect { key: select.key, height: select.list_height() as u16 };
        let mut button = self.button(&format!("protonncord-select-{}", select.key), " ", action);
        button.write(full_width, 1u8);
        let holder = self.child_button(holder, button);
        // Over the button, with no hitbox of its own, as a field's text is.
        let layer = self.row(8.0);
        self.set_style(&layer, self.found.position, POSITION_ABSOLUTE);
        // Top, right, bottom, left.
        self.set_style(&layer, self.found.inset, [px(0.0), px(12.0), px(0.0), px(14.0)]);
        // About how many of Phoenix's letters fit beside the mark.
        let room = ((select.width - 52.0) / 7.6) as usize;
        let layer = match select.chosen.and_then(|chosen| select.options.get(chosen)) {
            Some(label) => self.child(layer, self.words(&shortened(label, room), "")),
            None => self.child(layer, self.small("Choose")),
        };
        Some(self.child(holder, self.child(layer, self.words(if open { "▴" } else { "▾" }, ""))))
    }

    /// Whether a column's rows can be drawn last to first, which is what
    /// lets a dropdown's list float over the rows under it.
    fn layered(&self) -> bool {
        // Taffy's FlexDirection::Column, as `flex_col` leaves it.
        const COLUMN: u8 = 1;
        *REVERSIBLE.get_or_init(|| {
            let probe = self.column(0.0);
            // SAFETY: the located field is a one-byte Option<enum>.
            self.style(&probe).is_some_and(|style| unsafe { style.add(self.found.flex_direction).read() } == COLUMN)
        })
    }

    /// `rows` in `column`, top to bottom. Phoenix draws a column's rows in
    /// the order they were added and later ones over earlier ones, so the
    /// rows are added last to first and the column laid out in reverse:
    /// each row is then drawn over the rows under it, and an open
    /// dropdown's list, which hangs out of its row, over those too. While
    /// a list is open over its dropdown instead, the rows are added first
    /// to last, and it is drawn over the rows above.
    fn stack(&self, column: Div, rows: Vec<Div>) -> Div {
        // Taffy's FlexDirection::ColumnReverse.
        const COLUMN_REVERSE: u8 = 3;
        if !self.layered() || select_opens_up() {
            return rows.into_iter().fold(column, |column, row| self.child(column, row));
        }
        self.set_style(&column, self.found.flex_direction, COLUMN_REVERSE);
        rows.into_iter().rev().fold(column, |column, row| self.child(column, row))
    }

    /// Discord's own dropdown, `select.width` wide: Phoenix opens its
    /// list over the page, searches it, moves through it with the keyboard
    /// and closes it. `None` where it was not found in this Phoenix.
    fn discord_select(&self, select: &Select, action: &impl Fn(usize) -> Action) -> Option<Div> {
        let controls = super::native::controls()?;
        let child_any = controls.child_any()?;
        let actions = (0..select.options.len()).map(|index| register(action(index))).collect();
        let id = intern(&format!("protonncord-select-{}", select.key));
        let mut dropdown = controls.select(id, select.options, select.chosen, actions)?;
        let holder = self.column(0.0);
        self.fixed(&holder, select.width);
        // Where one with a search is, so the mouse is known to be on it.
        if controls.searches(select.options.len()) {
            self.place(&holder, What::Dropdown(id));
        }
        Some(self.child_any(child_any, holder, &mut dropdown))
    }

    /// Discord's own text field for `key`, as wide as what it is put in.
    /// `None` where it was not found in this Phoenix, or cannot be made
    /// where this is drawn.
    fn discord_field(&self, key: &'static str, placeholder: &str, action: &Action) -> Option<Div> {
        let controls = super::native::controls()?;
        let child_any = controls.child_any()?;
        // What the host's own field does with its text when it is left.
        let commit = match action {
            Action::Focus { input: true, .. } => Some(super::commit_input as super::field::Commit),
            Action::ThemeField { .. } => Some(super::theme_editor::commit as super::field::Commit),
            _ => None,
        };
        let search = matches!(action, Action::Focus { search: true, .. });
        let mut field = controls.field(key, placeholder, commit, search)?;
        let holder = self.column(0.0);
        // Where it is, so a press in it is known from one that leaves it.
        self.place(&holder, What::Field(key));
        Some(self.child_any(child_any, holder, &mut field))
    }

    /// A dropdown: its button, and while it is open its list. The list
    /// floats under the button (or over it, near the window's bottom
    /// edge), over the page and taking no room in it; where it cannot (in
    /// a dialog, or where rows cannot be drawn in the order that needs)
    /// it is returned to be laid under the button. `action` is what each
    /// option does. `None` where there are no dropdowns.
    fn select(&self, select: &Select, action: impl Fn(usize) -> Action) -> Option<(Div, Option<Div>)> {
        if let Some(dropdown) = self.discord_select(select, &action) {
            return Some((dropdown, None));
        }
        let px = |pixels: f32| u64::from(pixels.to_bits()) << 32;
        let button = self.select_button(select)?;
        let Some(list) = self.select_list(select, action) else {
            return Some((button, None));
        };
        if !select.floats || !self.layered() {
            return Some((button, Some(list)));
        }
        // It takes the mouse from the page under it.
        self.occlude(&list);
        let float = self.div();
        self.set_style(&float, self.found.position, POSITION_ABSOLUTE);
        // An `Edges` is top, right, bottom, left: clear of the button,
        // from its left edge.
        let side = if select_opens_up() { 16 } else { 0 };
        self.set_style(&float, self.found.inset + side, px(SELECT_HEIGHT + 6.0));
        self.set_style(&float, self.found.inset + 24, px(0.0));
        // The last thing in the button's holder, so over the button too.
        Some((self.child(button, self.child(float, list)), None))
    }

    /// `toggle` level with a line of text `line` pixels tall: its
    /// 40-pixel slot hangs out of a holder as tall as the line, as far
    /// above it as below, and takes only the line's room in its row.
    fn level(&self, toggle: Div, line: f32) -> Div {
        const SLOT: f32 = 40.0;
        let px = |pixels: f32| u64::from(pixels.to_bits()) << 32;
        let holder = self.div();
        self.size(&holder, None, Some(line));
        self.set_style(&toggle, self.found.position, 0u8);
        self.set_style(&toggle, self.found.inset, px((line - SLOT) / 2.0));
        self.child(holder, toggle)
    }

    /// A dropdown's list, while it is open: a search field over a long
    /// one, then its options, the chosen one in the accent and the one
    /// the keyboard is on outlined. `action` is what clicking each option
    /// does. It shows a few options and scrolls to the rest.
    fn select_list(&self, select: &Select, action: impl Fn(usize) -> Action) -> Option<Div> {
        if self.full_width.is_none() || !select_open(select.key) {
            return None;
        }
        let px = |pixels: f32| u64::from(pixels.to_bits()) << 32;
        let list = self.column(LIST_EDGE);
        self.fixed(&list, select.width.max(220.0));
        self.set_edges(&list, self.found.padding, LIST_EDGE);
        self.set_edges(&list, self.found.corner_radii, 10.0);
        self.paint(&list, tone::floating());
        self.outline(&list, 1.0, hsla(0.0, 0.0, 0.5, 0.32));
        let (list, query) = if select.searched() {
            let field = select_search(select.key);
            let search = self.field(field, "Search", false, false, select.width.max(220.0) - 2.0 * LIST_EDGE);
            (self.child(list, search), super::field::text(field))
        } else {
            (list, String::new())
        };
        let matches = select_matches(select.options, select.chosen, &query, select.searched());
        // The option that is lit, from where the list is drawn, and which
        // of its scrolls this is.
        let (lit, first, scrolls) = {
            let mut guard = open_select_lock();
            let Some(open) = guard.as_mut().filter(|open| open.key == select.key) else { return None };
            if open.query != query {
                open.query = query.clone();
                open.marked = None;
                open.hovered = None;
                open.first = 0;
                open.wheeled = false;
                open.scrolls = open.scrolls.wrapping_add(1);
            }
            open.actions = matches.iter().map(|&index| register(action(index))).collect();
            // Until a key moves it, the mark is on the chosen option.
            open.resting = matches.iter().position(|&index| select.chosen == Some(index)).unwrap_or(0);
            let last = matches.len().saturating_sub(1);
            let marked = open.marked.unwrap_or(open.resting).min(last);
            if open.marked.is_some() {
                open.first = first_shown(open.first, marked);
            }
            // The mouse's option while it is on one, else the keyboard's.
            let lit = open.hovered.filter(|&hovered| hovered <= last).unwrap_or(marked);
            (lit, open.first.min(last), open.scrolls % 8)
        };
        if matches.is_empty() {
            return Some(self.child(list, self.small("Nothing matches")));
        }
        let rows = self.column(OPTION_GAP);
        // A list put back where the keys have it scrolls under another
        // name, from its top; a few names, used in turn.
        if self.scroll(&rows, &format!("protonncord-select-list-{}-{scrolls}", select.key)) {
            // A `SizeRefinement` is width, then height.
            let height = OPTIONS_SHOWN as f32 * (OPTION_HEIGHT + OPTION_GAP) - OPTION_GAP;
            self.set_style(&rows, self.found.max_size + 8, px(height));
        }
        // Where the options are says which one the mouse is on.
        self.place(&rows, What::Options(select.key));
        let rows = matches.iter().enumerate().skip(first).fold(rows, |rows, (place, &index)| {
            let id = format!("protonncord-option-{}-{index}", select.key);
            let row = self.option_row(&id, &select.options[index], select.chosen == Some(index), place == lit, action(index));
            if place == first {
                self.place(&row, What::FirstOption(select.key));
            }
            self.child(rows, row)
        });
        Some(self.child(list, rows))
    }

    /// An option in a dropdown's list: a row of the list with the option's
    /// name at its start and a tick at its end when it is the chosen one.
    /// A row rests flat in the list, and is `lit` under the mouse or when
    /// the keyboard is on it.
    ///
    /// Phoenix has no button without a face, so the click is taken by one
    /// of its quiet buttons under a cover that hides it: the list's own
    /// colour, or the colour of a lit or chosen row. Where Phoenix cannot
    /// say which option the mouse is on, the cover is seen through instead,
    /// enough for the button's own lightening under the mouse to show, and
    /// the keyboard's option is outlined.
    fn option_row(&self, id: &str, label: &str, chosen: bool, lit: bool, action: Action) -> Div {
        // Mana's ButtonSize::Small.
        const SMALL: u8 = 1;
        let px = |pixels: f32| u64::from(pixels.to_bits()) << 32;
        let mut button = self.button(id, " ", action);
        if let Some(offset) = self.full_width {
            button.write(offset, 1u8);
        }
        if let Some(offset) = self.size {
            button.write(offset, SMALL);
        }
        let placed = self.places();
        let holder = self.column(0.0);
        self.set_edges(&holder, self.found.corner_radii, 8.0);
        if lit && !placed {
            self.outline(&holder, 1.0, tone::chosen());
        }
        let holder = self.child_button(holder, button);
        // The cover: over the button, with no hitbox of its own. Its
        // corners are tighter than the button's, so none of it shows.
        let cover = self.div();
        self.set_style(&cover, self.found.position, POSITION_ABSOLUTE);
        self.set_style(&cover, self.found.inset, [px(0.0); 4]);
        self.set_edges(&cover, self.found.corner_radii, if placed { 6.0 } else { 8.0 });
        self.paint(
            &cover,
            match (placed, chosen, lit) {
                (true, false, false) => tone::floating(),
                (true, false, true) => tone::lit(),
                (true, true, false) => tone::picked(),
                (true, true, true) => tone::picked_lit(),
                (false, true, _) => tone::seen_through(tone::chosen(), 0.22),
                (false, false, _) => tone::seen_through(tone::floating(), 0.6),
            },
        );
        let holder = self.child(holder, cover);
        let layer = self.row(8.0);
        self.set_style(&layer, self.found.position, POSITION_ABSOLUTE);
        // Top, right, bottom, left.
        self.set_style(&layer, self.found.inset, [px(0.0), px(10.0), px(0.0), px(10.0)]);
        let name = self.words(&shortened(label, 40), "");
        self.fill(&name);
        let layer = self.child(layer, name);
        let layer = if chosen { self.child(layer, self.words("✓", "")) } else { layer };
        self.child(holder, layer)
    }

    /// A line or two beside a button: a page's first row under its heading,
    /// saying what the page holds, or a row of a card.
    fn header(&self, title: &str, detail: &str, button: Button) -> Div {
        let text = self.words(title, detail);
        self.fill(&text);
        let row = self.child(self.row(16.0), text);
        self.child(row, self.child_button(self.map(self.flex, self.div()), button))
    }

    /// A button in Phoenix's own accent: the one a page is there for.
    fn primary(&self, id: &str, label: &str, action: Action) -> Button {
        let id = intern(id);
        let mut label = SharedString::from_str(label);
        let mut button = Button::new();
        // SAFETY: Button::new builds into the buffer and owns the label. It
        // starts out as Phoenix's primary variant, which is left as it is.
        unsafe { (self.button_new)(&raw mut button, id.as_ptr(), id.len(), &raw mut label) };
        button.write(self.found.on_click, self.handler(action));
        button.write(self.found.on_click + 8, &raw const HANDLER_VTABLE);
        button
    }

    /// A text field, `key` in [`super::field`]: a full-width button, so
    /// all of it takes the click that focuses it, with the text over it.
    /// The text shows `placeholder` while there is none, and dots for a
    /// `secret`. `width` is about how wide the field is drawn, which
    /// decides how much of a long text is shown around the caret.
    fn field(&self, key: &'static str, placeholder: &str, secret: bool, input: bool, width: f32) -> Div {
        // A field that only narrows a list is a search; one whose text is
        // kept is a line of text.
        self.field_with(key, placeholder, secret, width, Action::Focus { key, input, secret, search: !input })
    }

    /// A text field whose click does `action`, which is to focus it.
    fn field_with(&self, key: &'static str, placeholder: &str, secret: bool, width: f32, action: Action) -> Div {
        // Taffy's JustifyContent::FlexStart and AlignItems::Center.
        const START: u8 = 2;
        const CENTER: u8 = 4;
        // Some(Overflow::Hidden), for each axis.
        const HIDDEN: u8 = 2;
        /// What the field keeps clear at each side of its text.
        const INSET: f32 = 14.0;
        // Discord's own field, wherever it can be made. It shows what is
        // typed, so a secret keeps the host's, which shows dots.
        if !secret && let Some(field) = self.discord_field(key, placeholder, &action) {
            return field;
        }
        let px = |pixels: f32| u64::from(pixels.to_bits()) << 32;
        let view = super::field::view(key, width - 2.0 * INSET - 6.0, secret);
        let holder = self.column(0.0);
        // Where the field and its text are says where in the text a click
        // is.
        self.place(&holder, What::Field(key));
        self.set_edges(&holder, self.found.corner_radii, 8.0);
        self.outline(
            &holder,
            if view.focused { 1.5 } else { 1.0 },
            if view.focused { tone::chosen() } else { tone::field_edge() },
        );
        let mut button = self.button(&format!("protonncord-field-{key}"), " ", action);
        if let Some(offset) = self.full_width {
            button.write(offset, 1u8);
        }
        let holder = self.child_button(holder, button);
        // Discord's own fields are darker than what they are in, where its
        // buttons are lighter.
        let ground = self.div();
        self.over(&ground);
        self.set_edges(&ground, self.found.corner_radii, 7.0);
        self.paint(&ground, tone::field());
        let holder = self.child(holder, ground);
        // Over the button and as big as it; it has no hitbox, so the
        // button under it takes the mouse. What does not fit is cut off
        // at the field's edge.
        let layer = self.row(0.0);
        self.set_style(&layer, self.found.position, POSITION_ABSOLUTE);
        // Top, right, bottom, left.
        self.set_style(&layer, self.found.inset, [px(0.0), px(INSET), px(0.0), px(INSET)]);
        self.set_style(&layer, self.found.justify_content, START);
        self.align(&layer, CENTER);
        if let Some((_, overflow)) = self.scroll {
            self.set_style(&layer, overflow, [HIDDEN; 2]);
        }
        let caret = || self.bar(super::field::BAR, 20.0, tone::caret());
        let layer = if view.empty {
            // The caret stands where the first character will.
            let layer = if view.focused { self.child(layer, caret()) } else { layer };
            self.child(layer, self.small(placeholder))
        } else {
            // The text by itself, as wide as it is drawn.
            let text = self.row(0.0);
            self.set_style(&text, self.found.justify_content, START);
            // Some(0.0): it does not shrink.
            self.set_style(&text, self.found.flex_shrink, 1u64);
            self.place(&text, What::Text(key));
            let text = if view.before.is_empty() { text } else { self.child(text, self.piece(&view.before)) };
            let text = if !view.selected.is_empty() {
                let selected = self.column(0.0);
                self.set_edges(&selected, self.found.corner_radii, 3.0);
                self.paint(&selected, tone::selection());
                self.set_style(&selected, self.found.flex_shrink, 1u64);
                self.child(text, self.child(selected, self.piece(&view.selected)))
            } else if view.focused {
                self.child(text, caret())
            } else {
                text
            };
            let text = if view.after.is_empty() { text } else { self.child(text, self.piece(&view.after)) };
            self.child(layer, text)
        };
        self.child(holder, layer)
    }

    /// Part of a field's text on one line, as wide as its words: it is
    /// neither wrapped nor squeezed where the field is short of room.
    fn piece(&self, text: &str) -> Div {
        const LINE: f32 = 22.0;
        let holder = self.column(0.0);
        self.size(&holder, None, Some(LINE));
        // Some(0.0): it does not shrink.
        self.set_style(&holder, self.found.flex_shrink, 1u64);
        // A space at a piece's edge would be dropped, and one inside it a
        // place to wrap: no-break spaces are neither.
        self.child(holder, self.text(&text.replace(' ', "\u{a0}"), ""))
    }

    /// One line of Phoenix's small, faint text by itself, as tall as it.
    fn small(&self, text: &str) -> Div {
        // Taffy's JustifyContent::FlexEnd: the text block's empty title
        // line hangs out above, as in `tag`.
        const END: u8 = 3;
        let holder = self.column(0.0);
        self.set_style(&holder, self.found.justify_content, END);
        self.size(&holder, None, Some(20.0));
        self.child(holder, self.text("", text))
    }

    /// A small button that is one of a set, such as a filter: in the
    /// accent when it is the one chosen.
    fn chip(&self, id: &str, label: &str, chosen: bool, action: Action) -> Div {
        // Mana's ButtonSize::Small.
        const SMALL: u8 = 1;
        let mut button = if chosen { self.primary(id, label, action) } else { self.button(id, label, action) };
        if let Some(offset) = self.size {
            button.write(offset, SMALL);
        }
        self.child_button(self.map(self.flex, self.div()), button)
    }

    /// `chips`, each with its label, on as many lines as it takes to fit
    /// `width` pixels.
    fn chip_lines(&self, chips: Vec<(String, Div)>, width: f32) -> Div {
        // A small button's letters, its padding and its least width; at
        // the usual size where small buttons are not to be had.
        let (letter, padding, least) = if self.size.is_some() { (7.0, 24.0, 60.0) } else { (8.0, 32.0, 100.0) };
        const GAP: f32 = 8.0;
        let mut lines: Vec<(f32, Div)> = Vec::new();
        for (label, chip) in chips {
            let wide = (label.chars().count() as f32 * letter + padding).max(least);
            match lines.last_mut() {
                Some((used, line)) if *used + GAP + wide <= width => {
                    *used += GAP + wide;
                    let taken = std::mem::replace(line, Div::new());
                    *line = self.child(taken, chip);
                }
                _ => {
                    let line = self.map(self.flex, self.div());
                    self.gap(&line, GAP);
                    lines.push((wide, self.child(line, chip)));
                }
            }
        }
        lines.into_iter().fold(self.column(GAP), |column, (_, line)| self.child(column, line))
    }

    /// A few words in a faint rounded box: one thing among several.
    fn tag(&self, label: &str, colour: [u32; 4]) -> Div {
        // Taffy's JustifyContent::FlexEnd.
        const END: u8 = 3;
        let px = |pixels: f32| u64::from(pixels.to_bits()) << 32;
        // Phoenix's text block keeps a line for its title above the small
        // text, even an empty one. The tag is as tall as the small text
        // alone and holds the block by its foot, so the empty line hangs
        // out above, where it shows nothing.
        let tag = self.column(0.0);
        self.set_style(&tag, self.found.justify_content, END);
        self.size(&tag, None, Some(TAG_HEIGHT));
        // Top, right, bottom, left.
        self.set_style(&tag, self.found.padding, [px(0.0), px(TAG_PADDING), px(3.0), px(TAG_PADDING)]);
        self.set_edges(&tag, self.found.corner_radii, 6.0);
        self.paint(&tag, colour);
        // It keeps its width in a line that is short of room.
        self.set_style(&tag, self.found.flex_shrink, 1u64);
        self.child(tag, self.text("", label))
    }

    /// `labels` as tags, on as many lines as it takes to fit `width`
    /// pixels: a row here does not wrap by itself.
    fn tags(&self, labels: &[String], width: f32) -> Div {
        let mut labels = labels.iter();
        tag_lines_of(labels.clone().map(String::as_str), width).into_iter().fold(self.column(TAG_GAP), |lines, count| {
            let line = self.map(self.flex, self.div());
            self.gap(&line, TAG_GAP);
            let line = labels
                .by_ref()
                .take(count)
                .fold(line, |line, label| self.child(line, self.tag(label, hsla(0.0, 0.0, 0.5, 0.16))));
            self.child(lines, line)
        })
    }

    /// A row's words, with a few more in a tag at its end.
    fn tagged(&self, title: &str, subtitle: &str, tag: &str) -> Div {
        let words = self.words(title, subtitle);
        if tag.is_empty() {
            return words;
        }
        self.fill(&words);
        self.child(self.child(self.row(12.0), words), self.tag(tag, hsla(0.0, 0.0, 0.5, 0.16)))
    }

    /// A faint full-width line between rows.
    fn divider(&self) -> Div {
        let line = self.map(self.flex, self.div());
        // Only the height: the width stretches across the card.
        self.size(&line, None, Some(1.0));
        self.paint(&line, hsla(0.0, 0.0, 0.5, 0.12));
        line
    }

    /// Phoenix in small, in a theme's colours: the server list, the sidebar
    /// with its channels, and a chat with a message and a button.
    fn preview(&self, colours: &Preview) -> Div {
        const RADIUS: f32 = 7.0;
        let px = |pixels: f32| u64::from(pixels.to_bits()) << 32;
        let frame = self.map(self.flex, self.div());
        self.size(&frame, None, Some(PREVIEW_HEIGHT));
        self.set_edges(&frame, self.found.corner_radii, RADIUS);
        self.paint(&frame, faded(colours.chat, 1.0));
        self.outline(&frame, 1.0, hsla(0.0, 0.0, 0.5, 0.22));

        // GPUI does not clip children to round corners, so the panels on
        // the left carry the corners themselves: top left, top right,
        // bottom right, bottom left.
        let rail = self.column(6.0);
        self.set_edges(&rail, self.found.padding, 8.0);
        self.paint(&rail, faded(colours.rail, 1.0));
        self.set_style(&rail, self.found.corner_radii, [px(RADIUS - 1.0), px(0.0), px(0.0), px(RADIUS - 1.0)]);
        // A raised surface does not show on every theme's lowest one: the
        // quiet shapes are the muted text's colour, seen through.
        let quiet = faded(colours.muted, 0.32);
        let rail = [faded(colours.accent, 1.0), quiet, quiet]
            .into_iter()
            .fold(rail, |rail, colour| self.child(rail, self.bar(14.0, 14.0, colour)));

        let sidebar = self.column(8.0);
        self.set_edges(&sidebar, self.found.padding, 10.0);
        self.size(&sidebar, Some(92.0), None);
        self.paint(&sidebar, faded(colours.sidebar, 1.0));
        let sidebar = [(40.0, 0.5), (62.0, 0.9), (50.0, 0.5), (56.0, 0.5)]
            .into_iter()
            .fold(sidebar, |sidebar, (width, alpha)| {
                self.child(sidebar, self.bar(width, 6.0, faded(colours.muted, alpha)))
            });

        let message = |name: f32, line: f32| {
            let row = self.map(self.flex, self.div());
            self.gap(&row, 8.0);
            let row = self.child(row, self.bar(18.0, 18.0, quiet));
            let text = self.column(5.0);
            let text = self.child(text, self.bar(name, 6.0, faded(colours.text, 0.95)));
            self.child(row, self.child(text, self.bar(line, 6.0, faded(colours.muted, 0.7))))
        };
        let chat = self.column(9.0);
        self.set_edges(&chat, self.found.padding, 10.0);
        self.fill(&chat);
        let chat = self.child(chat, message(44.0, 96.0));
        let chat = self.child(chat, message(58.0, 70.0));
        let button = self.map(self.flex, self.div());
        let button = self.child(button, self.bar(48.0, 12.0, faded(colours.accent, 1.0)));

        let frame = self.child(frame, rail);
        let frame = self.child(frame, sidebar);
        self.child(frame, self.child(chat, button))
    }
}

/// An `0xRRGGBBAA` colour as GPUI's `Hsla` bits.
fn rgba_to_hsla(rgba: u32) -> [u32; 4] {
    let [red, green, blue, alpha] = rgba.to_be_bytes();
    let [r, g, b, a] = [red, green, blue, alpha].map(|v| f32::from(v) / 255.0);
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let delta = max - min;
    let lightness = (max + min) / 2.0;
    let (hue, saturation) = if delta == 0.0 {
        (0.0, 0.0)
    } else {
        let sector = if max == r {
            ((g - b) / delta).rem_euclid(6.0)
        } else if max == g {
            (b - r) / delta + 2.0
        } else {
            (r - g) / delta + 4.0
        };
        (sector / 6.0, delta / (1.0 - (2.0 * lightness - 1.0).abs()))
    };
    hsla(hue, saturation, lightness, a)
}

/// Whether the plugin waits for the user to turn it on: they never have, or
/// it asks for more than it did when they last did.
fn needs_review(plugin: &PluginReport) -> bool {
    plugin.name.is_some() && !plugin.approved
}

/// Whether it was on and is kept off until what it asks for is seen, as
/// after an update that asks for more.
fn waits(plugin: &PluginReport) -> bool {
    plugin.state == "needs approval" && asks(plugin)
}

/// Whether there is something to put in front of them before it is on.
fn asks(plugin: &PluginReport) -> bool {
    needs_review(plugin) && !plugin.permissions.is_empty()
}

/// The line under a plugin's name: why it is not running if something went
/// wrong, or else what it is.
fn plugin_line(plugin: &PluginReport) -> String {
    match (&plugin.error, plugin.state) {
        (Some(error), "failed" | "faulted") if crate::plugins::not_here(error).is_none() => sentence(error),
        _ => plugin.description.clone(),
    }
}

/// What a plugin that is not running needs and this Discord build lacks.
fn lacks(plugin: &PluginReport) -> Option<&str> {
    plugin.error.as_deref().and_then(crate::plugins::not_here)
}

/// What a plugin's row says of one that is not simply on or off, and the
/// colour it says it in.
fn plugin_flag(plugin: &PluginReport) -> Option<(&'static str, [u32; 4])> {
    match plugin.state {
        "failed" if lacks(plugin).is_some() => Some(("Needs an update", tone::waiting())),
        "faulted" | "failed" => Some(("Stopped", tone::problem())),
        "restart required" => Some(("Restart Discord", tone::waiting())),
        "needs approval" if !plugin.permissions.is_empty() => Some(("Needs approval", tone::waiting())),
        "active" if !crate::plugins::runs_without(&plugin.id).is_empty() => Some(("Limited", tone::waiting())),
        _ => None,
    }
}

/// What keeps a plugin that is switched on from running, or from doing all
/// it does, for its page: in a word or two, what went wrong where something
/// did, and the colour it is said in. Nothing of one that is simply on or
/// off: its switch, on the Plugins page, says that.
fn plugin_problem(plugin: &PluginReport) -> Option<(&'static str, String, [u32; 4])> {
    if plugin.state == "failed"
        && let Some(what) = lacks(plugin)
    {
        let line = format!("Discord changed what it works with: {what}. An update of ProtonnCord brings it back.");
        return Some(("Needs an update", line, tone::waiting()));
    }
    match plugin.state {
        "faulted" | "failed" => Some(("Stopped", plugin.error.clone().unwrap_or_default(), tone::problem())),
        "restart required" => Some(("Restart Discord to turn it on", String::new(), tone::waiting())),
        "active" => {
            let missing = crate::plugins::runs_without(&plugin.id);
            (!missing.is_empty()).then(|| ("Running without some features", without(&missing), tone::waiting()))
        }
        _ => None,
    }
}

/// What a plugin runs without, as its page says it. The log has why.
fn without(features: &[&str]) -> String {
    let listed = match features {
        [] => String::new(),
        [one] => (*one).to_owned(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    };
    format!("Not available on this Discord build: {listed}. The rest of the plugin works.")
}

/// The width a card's rows have for tags under their text.
const TAGS_WIDTH: f32 = 600.0;

/// Keep the first complete sentence when it fits. Never cut a word in
/// half when the rest of the explanation belongs on the detail page.
fn summary(line: &str, limit: usize) -> String {
    let first = line.split_once(". ").map_or(line, |(first, _)| &line[..first.len() + 1]);
    let Some((end, _)) = first.char_indices().nth(limit) else { return first.to_owned() };
    let prefix = &first[..end];
    let words = prefix.rsplit_once(char::is_whitespace).map_or(prefix, |(words, _)| words);
    format!("{}…", words.trim_end_matches([',', ':', ';', ' ']))
}

fn layout_path() -> std::io::Result<std::path::PathBuf> {
    Ok(crate::home_directory()?.join("data").join(".plugin-columns"))
}

static PLUGIN_COLUMNS: LazyLock<AtomicUsize> = LazyLock::new(|| {
    let saved = layout_path().and_then(std::fs::read_to_string).ok()
        .and_then(|text| text.trim().parse::<usize>().ok())
        .filter(|n| (1..=3).contains(n));
    AtomicUsize::new(saved.unwrap_or(2))
});

/// How wide a settings page is, and what is between two plugins on it.
const PAGE_WIDTH: f32 = 696.0;
const TILE_GAP: f32 = 10.0;

/// `text` on one line `room` pixels wide, ending in a mark where it had to
/// be cut. A name is measured once in each font it is drawn in.
fn fitted(text: &str, room: f32) -> String {
    /// More than every plugin at each number of columns.
    const MOST: usize = 2048;
    type Known = HashMap<(Option<&'static str>, u32, String), String>;
    static KNOWN: LazyLock<Mutex<Known>> = LazyLock::new(|| Mutex::new(HashMap::new()));
    let key = (crate::fonts::chosen_text(), room.to_bits(), text.to_owned());
    let mut known = KNOWN.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(fitted) = known.get(&key) {
        return fitted.clone();
    }
    let cut = match crate::overlay::text_edges(text) {
        Some(edges) => cut_to(text, &edges, room),
        None => shortened(text, (room / 8.0) as usize),
    };
    if known.len() >= MOST {
        known.clear();
    }
    known.insert(key, cut.clone());
    cut
}

/// `text`, whose characters start at `edges`, cut to `room` pixels.
fn cut_to(text: &str, edges: &[f32], room: f32) -> String {
    /// About how wide the mark is.
    const MARK: f32 = 14.0;
    if edges.last().is_none_or(|&end| end <= room) {
        return text.to_owned();
    }
    let kept = edges.iter().skip(1).take_while(|&&end| end + MARK <= room).count();
    shortened(text, kept + 1)
}

/// The label and what a click on it does share one native button. Keep the
/// adjacent switch outside this hit target so inspecting access never
/// changes it.
fn disclosure(ui: &Builders, id: &str, title: &str, expanded: bool, action: Action) -> Div {
    title_button(ui, id, title, 0.0, action.clone(), |layer| with_arrow(ui, layer, id, expanded, action))
}

/// `row` with the arrow that says whether what is under it shows, which
/// does `action` when it is clicked: the arrow Phoenix's dropdowns have,
/// else as near as text comes, which is not clicked itself.
fn with_arrow(ui: &Builders, mut row: Div, id: &str, expanded: bool, action: Action) -> Div {
    let (icon, name, text) = if expanded { ("ChevronSmallDown", "Hide", "⌄") } else { ("ChevronSmallRight", "Show", "›") };
    if !crate::composer::has_icon(icon) {
        return ui.child(row, ui.words(text, ""));
    }
    let id = intern(&format!("{id}-arrow"));
    let arrow = crate::composer::IconButton { id, name, icon, side: 20.0, size: 20.0, hsla: tone::muted().map(f32::from_bits) };
    let clicked = || (ui.handler(action).cast::<c_void>(), (&raw const HANDLER_VTABLE).cast::<c_void>());
    // SAFETY: the builders' buffer holds a `Div` of Phoenix's, this runs as
    // it draws, and a clickable takes the handler a button does.
    unsafe { crate::composer::add_icon(row.as_mut_ptr().cast(), &arrow, clicked) };
    row
}

/// A row's title as a button as wide as there is room, with what `more`
/// adds at its end. They are drawn `lower` than the button's middle, so
/// that its outline, which the keyboard gives it, clears what is under them.
fn title_button(ui: &Builders, id: &str, title: &str, lower: f32, action: Action, more: impl FnOnce(Div) -> Div) -> Div {
    let Some(full) = ui.full_width else {
        return more(ui.chip(id, title, false, action));
    };
    let mut button = ui.button(id, title, action);
    button.write(full, 1u8);
    if let Some(size) = ui.size { button.write(size, 1u8); }
    let holder = ui.child_button(ui.column(0.0), button);
    let layer = ui.row(4.0);
    ui.over(&layer);
    ui.set_style(&layer, ui.found.padding, u64::from((2.0 * lower).to_bits()) << 32);
    ui.paint(&layer, tone::panel());
    // A title longer than the row is cut off at its end, not drawn on
    // under what is beside the row.
    let words = ui.words(title, "");
    ui.fill(&words);
    if let Some((_, overflow)) = ui.scroll {
        ui.set_style(&words, overflow, [HIDDEN; 2]);
        ui.set_style(&layer, overflow, [HIDDEN; 2]);
    }
    ui.child(holder, more(ui.child(layer, words)))
}

/// The words of a row that opens others: its title, which is what is
/// clicked, over `subtitle`.
fn fold_head(ui: &Builders, id: &str, title: &str, subtitle: &str, action: Action) -> Div {
    if subtitle.is_empty() {
        return title_button(ui, id, title, 0.0, action, |title| title);
    }
    const LOWER: f32 = 4.0;
    let title = title_button(ui, id, title, LOWER, action, |title| title);
    let line = ui.text("", subtitle);
    let head = ui.column(0.0);
    if let Some(margin) = ui.found.margin {
        let pixels = |pixels: f32| u64::from(pixels.to_bits()) << 32;
        // Up over its own empty title, and as near the title as in any row.
        ui.set_style(&line, margin, pixels(LOWER - 27.0));
        // The title's button is taller than its line: over the top and the
        // bottom (the third of four edges), as near them as in any row.
        ui.set_style(&head, margin, pixels(-4.0 - LOWER));
        ui.set_style(&head, margin + 0x10, pixels(-2.0));
    }
    ui.child(ui.child(head, title), line)
}

/// A plugin: its name and switch over what it does. All of it opens its
/// page, but for the switch; one that is on and has something to set says
/// so with a gear.
fn plugin_tile(ui: &Builders, plugin: &PluginReport, columns: usize, lit: bool) -> Div {
    const PADDING: f32 = 10.0;
    /// A tile's height with a line about the plugin, and with two. Side by
    /// side, all have room for two.
    const HEIGHTS: [f32; 2] = [80.0, 98.0];
    let name = plugin_name_str(plugin);
    let tile = ui.column(6.0);
    ui.set_edges(&tile, ui.found.padding, PADDING);
    ui.set_edges(&tile, ui.found.corner_radii, 10.0);
    ui.at_least(&tile, HEIGHTS[usize::from(columns > 1)]);
    // One whose plugin.json cannot be read has no page to open.
    ui.paint(&tile, if lit && plugin.name.is_some() { tone::raised() } else { tone::floating() });
    let flag = plugin_flag(plugin);
    let edge = if plugin.name.is_none() {
        soft(tone::problem())
    } else if let Some((_, colour)) = flag {
        soft(colour)
    } else if plugin.enabled {
        tone::seen_through(tone::chosen(), 0.55)
    } else {
        hsla(0.0, 0.0, 0.5, 0.15)
    };
    ui.outline(&tile, 1.0, edge);
    if plugin.name.is_none() {
        let error = plugin.error.as_deref().unwrap_or("unknown error");
        return ui.child(tile, ui.text(name, &format!("Broken plugin.json · {error}")));
    }
    // What the tile's padding and edge, its switch and its button leave of
    // its share of the page.
    let tile_width = (PAGE_WIDTH - TILE_GAP * (columns - 1) as f32) / columns as f32;
    let id = intern(&plugin.id);
    let page = Action::Show(if waits(plugin) { Page::Review(id) } else { Page::Extension(id) });
    let (tile, pressed) = ui.pressable(tile, tile_width, &format!("protonncord-plugin-open-{}", plugin.id), name, page.clone());
    // Where a tile cannot be pressed, the gear is the way to the page. It
    // does what the tile does, which lights as a whole, so it does not
    // light by itself.
    let settings = (!pressed || plugin.enabled && has_settings(plugin)).then(|| {
        let gear = intern(&format!("protonncord-plugin-settings-{}", plugin.id));
        ui.icon_in(gear, "Settings", "Settings", tone::muted(), page, |_| {})
    });
    // Three columns leave a name no room beside the gear, so there it goes
    // under the description.
    let below = columns == 3;
    let title = fitted(name, tile_width - 22.0 - 62.0 - if below || settings.is_none() { 0.0 } else { 38.0 });
    // One line: a name that would still wrap is cut off, not drawn over
    // the description.
    let heading = ui.words(&title, "");
    ui.fill(&heading);
    if let Some((_, overflow)) = ui.scroll {
        ui.set_style(&heading, overflow, [HIDDEN; 2]);
    }
    let toggle = ui.toggle(
        &format!("protonncord-plugin-{}", plugin.id),
        plugin.enabled,
        Action::TogglePlugin { id: plugin.id.clone() },
    );
    // Phoenix includes a 24 px lead on switches, most of which a tile
    // doesn't need.
    let switch = ui.level(toggle, 32.0);
    ui.apart(&switch);
    if let Some(margin) = ui.found.margin {
        let left = u64::from((-18.0f32).to_bits()) << 32;
        ui.set_style(&switch, margin, [0u64, 0, 0, left]);
    }
    let top = ui.child(ui.row(6.0), heading);
    let (top, settings) = match settings {
        Some(button) if !below => (ui.child(top, button), None),
        settings => (top, settings),
    };
    let mut tile = ui.child(tile, ui.child(top, switch));
    let line = plugin_line(plugin);
    if !line.is_empty() {
        let line = match columns {
            3 => summary(&line, 52),
            2 => summary(&line, 86),
            _ => line,
        };
        tile = ui.child(tile, ui.note(&line));
    }
    let tag = flag.map(|(label, colour)| ui.tag(label, soft(colour)));
    match (tag, settings) {
        (Some(tag), None) => tile = ui.child(tile, ui.child(ui.row(0.0), tag)),
        // The tag at the start, the gear under the switch.
        (tag, Some(button)) => {
            let start = tag.unwrap_or_else(|| ui.div());
            tile = ui.child(tile, ui.foot(ui.child(ui.child(ui.row(8.0), start), button)));
        }
        (None, None) => {}
    }
    tile
}

/// Whether there is anything to set on the plugin's page: a heading with
/// nothing under it is no setting.
fn has_settings(plugin: &PluginReport) -> bool {
    super::shown_page(&plugin.id).is_some_and(|(page, _)| sets_something(&page)) || !crate::shortcuts::listed(&plugin.id).is_empty()
}

fn sets_something(page: &super::ExtensionPage) -> bool {
    !page.items.iter().all(|item| matches!(item, super::PageItem::Section { .. }))
}

/// `colour` as a background for words.
fn soft(colour: [u32; 4]) -> [u32; 4] {
    [colour[0], colour[1], colour[2], 0.22f32.to_bits()]
}

/// A row of a plugin's page or menu.
fn page_item(ui: &Builders, plugin: &'static str, channel: u64, item: &super::PageItem) -> Div {
    use super::PageItem;
    let named = item.with_names();
    let item: &PageItem = &named;
    let action = |id: &str| Action::PluginItem {
        plugin,
        channel,
        item: id.to_owned(),
    };
    let prefix = if channel == 0 {
        format!("protonncord-item-{plugin}")
    } else {
        format!("protonncord-citem-{plugin}-{channel}")
    };
    match item {
        PageItem::Section { title, subtitle } => ui.words(title, subtitle),
        PageItem::Text { title, subtitle, look } => ui.tagged(title, subtitle, &look.tag),
        PageItem::Button { id, title, subtitle, label, .. } => {
            ui.action_row(&format!("{prefix}-{id}"), title, subtitle, label, action(id))
        }
        PageItem::Switch { id, title, subtitle, checked, look } => {
            let words = ui.tagged(title, subtitle, &look.tag);
            ui.fill(&words);
            ui.child(ui.child(ui.row(16.0), words), ui.toggle(&format!("{prefix}-{id}"), *checked, action(id)))
        }
        // A field and a dropdown stand beside their words, as a switch does;
        // a field with none is as wide as the page.
        PageItem::Input { id, title, subtitle, secret, look, .. } => {
            let key = intern(&super::input_key(plugin, channel, id));
            if let Some(row) = shaped::row(ui, key, channel, title, subtitle, look) {
                return row;
            }
            let hint = match look.hint.as_str() {
                "" if look.search => "Search",
                "" if *secret => "Paste it here",
                "" => "Type here",
                hint => hint,
            };
            let alone = title.is_empty() && subtitle.is_empty();
            let width = if alone { page_width(channel) } else { control_width(channel) };
            let field = ui.field_with(key, hint, *secret, width, Action::Focus { key, input: true, secret: *secret, search: look.search });
            if alone {
                return field;
            }
            ui.fixed(&field, width);
            let words = ui.words(title, subtitle);
            ui.fill(&words);
            ui.child(ui.child(ui.row(16.0), words), field)
        }
        PageItem::Choice { id, title, subtitle, options, chosen, .. } => {
            // Taffy's JustifyContent::FlexEnd.
            const END: u8 = 3;
            let choose = |index: usize| Action::PluginChoice { plugin, channel, item: id.clone(), index: index as u8 };
            let select = Select {
                key: intern(&format!("{prefix}-{id}")),
                options,
                chosen: Some(*chosen),
                width: control_width(channel),
                floats: channel == 0,
            };
            let dropdown = if few_options(options) { None } else { ui.select(&select, &choose) };
            let words = ui.words(title, subtitle);
            let Some((button, list)) = dropdown else {
                // Two or three short options, each a button; and every
                // choice where there are no dropdowns.
                let chips = options
                    .iter()
                    .enumerate()
                    .map(|(index, option)| {
                        (option.clone(), ui.chip(&format!("{prefix}-{id}-{index}"), option, index == *chosen, choose(index)))
                    })
                    .collect::<Vec<_>>();
                if few_options(options) {
                    ui.fill(&words);
                    let line = ui.map(ui.flex, ui.div());
                    ui.gap(&line, 8.0);
                    let line = chips.into_iter().fold(line, |line, (_, chip)| ui.child(line, chip));
                    return ui.child(ui.child(ui.row(16.0), words), line);
                }
                return ui.child(ui.child(ui.column(10.0), words), ui.chip_lines(chips, page_width(channel)));
            };
            ui.fill(&words);
            let row = ui.child(ui.child(ui.row(16.0), words), button);
            match list {
                // Where it cannot float: under its button, at the row's end.
                Some(list) => {
                    let line = ui.map(ui.flex, ui.div());
                    ui.set_style(&line, ui.found.justify_content, END);
                    ui.child(ui.child(ui.column(8.0), row), ui.child(line, list))
                }
                None => row,
            }
        }
    }
}

/// How wide a row of a plugin's page or, for a composer menu's `channel`,
/// of its dialog is.
fn page_width(channel: u64) -> f32 {
    if channel == 0 { TAGS_WIDTH } else { MENU_WIDTH - 76.0 }
}

/// A row others fold away under: its plugin, the composer menu's channel
/// (0 on the plugin's page), and its ID, or its title if it has none.
type OpenRow = (&'static str, u64, String);

/// The rows whose folded rows show, until Discord closes.
static OPEN_ROWS: LazyLock<Mutex<HashSet<OpenRow>>> = LazyLock::new(|| Mutex::new(HashSet::new()));

fn open_row(plugin: &'static str, channel: u64, item: &super::PageItem) -> OpenRow {
    use super::PageItem;
    let name = match item {
        PageItem::Text { title, .. } | PageItem::Section { title, .. } => title,
        PageItem::Button { id, .. } | PageItem::Switch { id, .. } | PageItem::Input { id, .. } | PageItem::Choice { id, .. } => id,
    };
    (plugin, channel, name.clone())
}

fn is_unfolded(row: &OpenRow) -> bool {
    OPEN_ROWS.lock().unwrap_or_else(PoisonError::into_inner).contains(row)
}

/// `items` each with the rows folded away under it. One with nothing above
/// it to fold under is a row like any other.
fn folds(items: &[super::PageItem]) -> Vec<(&super::PageItem, &[super::PageItem])> {
    let mut rows = Vec::new();
    let mut rest = items;
    while let Some((item, after)) = rest.split_first() {
        let (under, after) = after.split_at(after.iter().take_while(|item| item.is_under()).count());
        rows.push((item, under));
        rest = after;
    }
    rows
}

/// The rows of a card of a plugin's page or menu: each of `items`, those
/// folded under another only while it is open.
fn page_rows(ui: &Builders, plugin: &'static str, channel: u64, items: &[super::PageItem]) -> Vec<Div> {
    folds(items)
        .into_iter()
        .map(|(item, under)| {
            if under.is_empty() { page_item(ui, plugin, channel, item) } else { folding_row(ui, plugin, channel, item, under) }
        })
        .collect()
}

/// A row that `under` folds away beneath: its title is a button that opens
/// and closes them, beside its own control. Open, they stand in a panel of
/// their own under it.
fn folding_row(ui: &Builders, plugin: &'static str, channel: u64, item: &super::PageItem, under: &[super::PageItem]) -> Div {
    use super::PageItem;
    let row = open_row(plugin, channel, item);
    let named = item.with_names();
    let item: &PageItem = &named;
    let open = is_unfolded(&row);
    let id = format!("protonncord-fold-{plugin}-{channel}-{}", row.2);
    let (title, subtitle, tag) = match item {
        PageItem::Text { title, subtitle, look } | PageItem::Switch { title, subtitle, look, .. } => (title, subtitle, look.tag.as_str()),
        PageItem::Section { title, subtitle }
        | PageItem::Button { title, subtitle, .. }
        | PageItem::Input { title, subtitle, .. }
        | PageItem::Choice { title, subtitle, .. } => (title, subtitle, ""),
    };
    let head = fold_head(ui, &id, title, subtitle, Action::Unfold(row.clone()));
    ui.fill(&head);
    let line = ui.child(ui.row(16.0), head);
    let end = ui.row(8.0);
    let end = if tag.is_empty() { end } else { ui.child(end, ui.tag(tag, hsla(0.0, 0.0, 0.5, 0.16))) };
    let line = ui.child(line, with_arrow(ui, end, &id, open, Action::Unfold(row)));
    let send = |id: &str| Action::PluginItem { plugin, channel, item: id.to_owned() };
    let line = match item {
        PageItem::Switch { id: own, checked, .. } => ui.child(line, ui.toggle(&format!("{id}-switch"), *checked, send(own))),
        PageItem::Button { id: own, label, .. } => {
            let button = ui.button(&format!("{id}-button"), label, send(own));
            ui.child(line, ui.child_button(ui.map(ui.flex, ui.div()), button))
        }
        _ => line,
    };
    if !open {
        return line;
    }
    let panel = ui.column(8.0);
    ui.set_edges(&panel, ui.found.corner_radii, 8.0);
    ui.set_edges(&panel, ui.found.padding, 12.0);
    ui.paint(&panel, hsla(0.0, 0.0, 0.5, 0.075));
    let rows = under.iter().map(|item| page_item(ui, plugin, channel, item)).collect();
    ui.child(ui.child(ui.column(10.0), line), lined(ui, panel, rows))
}

/// How tall an option in a dropdown's list is: a small button.
const OPTION_HEIGHT: f32 = 32.0;

/// How wide a field or a dropdown is beside its words: on a plugin's page
/// (`channel` 0), and in the narrower dialog of a composer menu.
fn control_width(channel: u64) -> f32 {
    if channel == 0 { 280.0 } else { 210.0 }
}

/// Whether a choice's options are few and short enough to be buttons
/// beside its words; more of them go in a dropdown.
fn few_options(options: &[String]) -> bool {
    options.len() <= 3 && options.iter().map(|option| option.chars().count()).sum::<usize>() <= 24
}

/// The category the Plugins page lists, or every plugin for `None`.
static CATEGORY: Mutex<Option<&'static str>> = Mutex::new(None);

/// The category dropdown's first option, which lists every plugin.
const ALL_CATEGORIES: &str = "All categories";

/// The plugins the Plugins page lists first: those that were on when it
/// was last opened from the sidebar. A switch flipped on the page then
/// moves nothing under the mouse, nor does coming back from a plugin's
/// page. `None` until the page is next drawn.
static FIRST: Mutex<Option<Vec<String>>> = Mutex::new(None);

/// The Plugins page is opened anew: the plugins that are on come first.
pub(super) fn put_plugins_in_order() {
    *FIRST.lock().unwrap_or_else(PoisonError::into_inner) = None;
}

/// About how wide a search field is that has its row to itself.
const SEARCH_WIDTH: f32 = 660.0;
const PLUGIN_SEARCH: &str = "plugins-search";
const THEME_SEARCH: &str = "themes-search";

/// Whether every word of `query` is in one of `texts`, ignoring case.
fn found_in(texts: &[&str], query: &str) -> bool {
    let query = query.trim();
    if query.is_empty() {
        return true;
    }
    let query_lower = query.to_lowercase();
    let texts: Vec<String> = texts.iter().map(|text| text.to_lowercase()).collect();
    query_lower
        .split_whitespace()
        .all(|word| texts.iter().any(|text| text.contains(word)))
}

/// How well `plugin` answers `query`, which is in small letters: 0 where
/// its name starts with it, 1 where its name holds it, 2 where each of its
/// words is in the plugin's name, line, ID or tags. `None` where it is
/// not what is searched for.
fn found(plugin: &PluginReport, query: &str) -> Option<u8> {
    let name = plugin_name_str(plugin).to_lowercase();
    if name.starts_with(query) {
        return Some(0);
    }
    if name.contains(query) {
        return Some(1);
    }
    // Spaces keep a match from crossing fields, while different words can
    // still match different tags.
    let mut text = format!("{name} {} {}", plugin.description, plugin.id);
    for tag in &plugin.tags {
        text.push(' ');
        text.push_str(tag);
    }
    let text = text.to_lowercase();
    query.split_whitespace().all(|word| text.contains(word)).then_some(2)
}

/// What the Plugins page has at its top: the plugins that are on or meant
/// to be, and of them first the ones something is wrong with.
fn at_the_top(plugins: &[PluginReport]) -> Vec<String> {
    let mut top: Vec<_> = plugins.iter().filter(|plugin| plugin.enabled || plugin.name.is_none() || waits(plugin)).collect();
    // Stable: they stay in order of name otherwise.
    top.sort_by_key(|plugin| plugin.name.is_some() && plugin_flag(plugin).is_none());
    top.into_iter().map(|plugin| plugin.id.clone()).collect()
}

/// The plugins of category `tag` as the Plugins page lists them, and how
/// many of them stand apart at its top. What is searched for is listed by
/// how well it is found; otherwise those in `first` come first, in the
/// order they have there.
fn arranged<'a>(plugins: &'a [PluginReport], first: &[String], query: &str, tag: Option<&str>) -> (Vec<&'a PluginReport>, usize) {
    let query = query.trim().to_lowercase();
    let of_tag = plugins.iter().filter(|plugin| tag.is_none_or(|tag| plugin.tags.iter().any(|own| own == tag)));
    if !query.is_empty() {
        let mut matches: Vec<_> = of_tag.filter_map(|plugin| Some((found(plugin, &query)?, plugin))).collect();
        // Stable: those found equally well stay in order of name.
        matches.sort_by_key(|(how, _)| *how);
        return (matches.into_iter().map(|(_, plugin)| plugin).collect(), 0);
    }
    let (mut listed, rest): (Vec<_>, Vec<_>) = of_tag.partition(|plugin| first.contains(&plugin.id));
    listed.sort_by_key(|plugin| first.iter().position(|id| *id == plugin.id));
    let count = listed.len();
    listed.extend(rest);
    (listed, count)
}

/// The tags the plugins have, in Equicord's order.
fn tags_in_use(plugins: &[PluginReport]) -> Vec<&'static str> {
    crate::plugins::PLUGIN_TAGS
        .iter()
        .copied()
        .filter(|tag| plugins.iter().any(|plugin| plugin.tags.iter().any(|own| own == tag)))
        .collect()
}

pub(super) fn sort_plugins(plugins: &mut [PluginReport]) {
    // A stable order, so cards never trade places.
    plugins.sort_by(|a, b| cmp_ascii_ci(plugin_name_str(a), plugin_name_str(b)));
}

/// Every plugin, those that are on first.
fn plugins_page(ui: &Builders, root: Rows, plugins: &[PluginReport]) -> Rows {
    let title = ui.title("Plugins");
    ui.fill(&title);
    let mut top = ui.child(ui.top_row(4.0), title);
    let columns = PLUGIN_COLUMNS.load(AtomicOrdering::Relaxed);
    if !plugins.is_empty() {
        // Each press is the next layout, which is seen at once.
        let (icon, name) = match columns {
            1 => ("ListView", "1 column"),
            2 => ("GridSquare", "2 columns"),
            _ => ("GridHorizontal", "3 columns"),
        };
        top = ui.child(top, ui.icon("protonncord-plugins-columns", icon, name, Action::PluginColumns(columns % 3 + 1)));
    }
    let folder = ui.icon("protonncord-plugins-folder", "Folder", "Open folder", Action::OpenFolder(Folder::Plugins));
    let mut root = root.with(ui.child(top, folder));
    if plugins.is_empty() {
        return root.with(ui.words("None installed", ""));
    }

    let tag = *CATEGORY.lock().unwrap_or_else(PoisonError::into_inner);
    let query = super::field::text(PLUGIN_SEARCH);
    let search = ui.field(PLUGIN_SEARCH, "Search plugins", false, false, 460.0);
    ui.fill(&search);
    let mut controls = ui.map(ui.flex, ui.div());
    ui.gap(&controls, 8.0);
    // Taffy's AlignItems::FlexStart: beside an open list that does not
    // float, the search stays where it was.
    const START: u8 = 2;
    ui.align(&controls, START);
    controls = ui.child(controls, search);
    let tags = tags_in_use(plugins);
    let pick = |index: usize| Action::Category(index.checked_sub(1).and_then(|at| tags.get(at).copied()));
    let categories: Vec<String> = std::iter::once(ALL_CATEGORIES).chain(tags.iter().copied()).map(str::to_owned).collect();
    let category = Select {
        key: "plugins-category",
        options: &categories,
        chosen: Some(tag.and_then(|tag| tags.iter().position(|own| *own == tag)).map_or(0, |at| at + 1)),
        width: 200.0,
        floats: true,
    };
    let dropdown = if tags.is_empty() { None } else { ui.select(&category, pick) };
    let chips = dropdown.is_none() && !tags.is_empty();
    if let Some((button, list)) = dropdown {
        let mut stack = ui.child(ui.column(8.0), button);
        if let Some(list) = list {
            stack = ui.child(stack, list);
        }
        controls = ui.child(controls, stack);
    }
    root = root.with(controls);
    if chips {
        // Without dropdowns, buttons. The chosen category's clears it.
        let chips = tags
            .iter()
            .map(|&name| {
                let action = Action::Category((tag != Some(name)).then_some(name));
                (name.to_owned(), ui.chip(&format!("protonncord-tag-{name}"), name, tag == Some(name), action))
            })
            .collect();
        root = root.with(ui.chip_lines(chips, TAGS_WIDTH));
    }

    let (listed, count) = {
        let mut first = FIRST.lock().unwrap_or_else(PoisonError::into_inner);
        let first = first.get_or_insert_with(|| at_the_top(plugins));
        arranged(plugins, first, &query, tag)
    };
    if listed.is_empty() {
        return root.with(match tag {
            // It may be in another category.
            Some(_) => ui.header("Nothing found", "", ui.button("protonncord-plugins-everywhere", ALL_CATEGORIES, Action::Category(None))),
            None => ui.words("Nothing found", ""),
        });
    }
    // A lone search result has the page's width for what it says.
    let columns = columns.min(listed.len());
    let (first, rest) = listed.split_at(count);
    let tiles = |plugins: &[&PluginReport]| ui.grid(columns, TILE_GAP, plugins, |plugin, lit| plugin_tile(ui, plugin, columns, lit));
    if !first.is_empty() {
        root = root.with(tiles(first));
    }
    if !first.is_empty() && !rest.is_empty() {
        root = root.with(ui.divider());
    }
    if !rest.is_empty() {
        root = root.with(tiles(rest));
    }
    root
}

/// How many themes the Themes page lists before it has a search.
const FEW_THEMES: usize = 8;

/// How wide a theme's card is, and what is inside it around the preview.
const CARD_WIDTH: f32 = (PAGE_WIDTH - CARD_GAP) / COLUMNS as f32;
const CARD_GAP: f32 = 12.0;
const CARD_PADDING: f32 = 10.0;

/// A theme, or Discord's own colours for `None`: Phoenix in it, in small.
/// A press on the card puts Phoenix in it; the pencil opens its editor.
fn theme_card(ui: &Builders, theme: Option<&crate::theme::ThemeEntry>, active: bool, lit: bool) -> Div {
    let (id, name) = theme.map_or(("default", "Discord"), |theme| (theme.id.as_str(), theme.name.as_str()));
    let error = theme.and_then(|theme| theme.error.as_deref());
    let card = ui.column(8.0);
    ui.set_edges(&card, ui.found.padding, CARD_PADDING);
    ui.set_edges(&card, ui.found.corner_radii, 10.0);
    ui.paint(&card, if lit { tone::raised() } else { tone::floating() });
    match (error, active) {
        (Some(_), _) => ui.outline(&card, 1.0, soft(tone::problem())),
        (None, true) => ui.outline(&card, 2.0, tone::chosen()),
        (None, false) => ui.outline(&card, 1.0, hsla(0.0, 0.0, 0.5, 0.15)),
    }
    // One that cannot be used has its page to say more, and to be removed
    // from.
    let edit = theme.map(|theme| Action::Show(Page::Theme(intern(&theme.id))));
    let press = match (&edit, error) {
        (Some(edit), Some(_)) => edit.clone(),
        _ => Action::UseTheme(theme.map(|theme| theme.id.clone())),
    };
    let (card, pressed) = ui.pressable(card, CARD_WIDTH, &format!("protonncord-theme-use-{id}"), name, press.clone());
    let card = match error {
        // It has no colours to show.
        Some(error) => {
            let why = ui.column(0.0);
            ui.size(&why, None, Some(PREVIEW_HEIGHT));
            ui.child(card, ui.child(why, ui.note(&sentence(error))))
        }
        None => ui.child(card, ui.preview(&Preview::of(theme))),
    };
    let words = ui.words(&fitted(name, CARD_WIDTH - 2.0 * CARD_PADDING - 80.0), "");
    ui.fill(&words);
    let line = ui.row(4.0);
    ui.size(&line, None, Some(32.0));
    let mut line = ui.child(line, words);
    if active && error.is_none() {
        let mark = intern(&format!("protonncord-theme-on-{id}"));
        line = ui.child(line, ui.icon_in(mark, "CircleCheck", "In use", tone::chosen(), press, |_| {}));
    } else if !pressed && error.is_none() {
        line = ui.child(line, ui.chip(&format!("protonncord-theme-chip-{id}"), "Use", false, press));
    }
    if let Some(edit) = edit {
        // Around the icon, whose own slot is where it is known to be.
        let pencil = ui.child(ui.map(ui.flex, ui.div()), ui.icon(&format!("protonncord-theme-edit-{id}"), "Pencil", "Edit", edit));
        ui.apart(&pencil);
        line = ui.child(line, pencil);
    }
    let card = ui.child(card, line);
    match theme.and_then(|theme| theme_note(theme, active)) {
        Some(note) => ui.child(card, ui.child(ui.row(8.0), ui.tag(&note, soft(tone::waiting())))),
        None => card,
    }
}

/// What a theme that can be used is drawn without.
fn theme_note(theme: &crate::theme::ThemeEntry, active: bool) -> Option<String> {
    if theme.error.is_some() {
        return None;
    }
    // An image is only tried once the theme is chosen.
    let image = theme.background.as_ref().filter(|_| active).and_then(|background| crate::backdrop::failure(&background.path));
    if let Some(error) = image {
        return Some(format!("No background: {error}"));
    }
    match theme.missing_fonts.as_slice() {
        [] => None,
        [font] => Some(format!("{font} is not installed")),
        [first, rest @ ..] => Some(format!("{first} and {} more fonts are not installed", rest.len())),
    }
}

/// Every theme, each as Phoenix looks in it.
fn themes_page(ui: &Builders, mut root: Rows, catalog: &super::Catalog) -> Rows {
    let title = ui.title("Themes");
    ui.fill(&title);
    let top = ui.child(ui.top_row(8.0), title);
    let top = ui.child(top, ui.icon("protonncord-themes-folder", "Folder", "Open folder", Action::OpenFolder(Folder::Themes)));
    let top = ui.child_button(top, ui.button("protonncord-themes-import", "Import", Action::ImportTheme));
    root = root.with(ui.child_button(top, ui.primary("protonncord-themes-new", "New theme", Action::NewTheme)));
    let selected = catalog.selected_theme().map(|theme| theme.id.as_str());
    // One that waits for a restart is in the notice above the page.
    if let (Some(_), false, Err(error)) = (selected, crate::startup::palette_deferred(), crate::startup::palette_status()) {
        root = root.with(problem_card(ui, ("Themes cannot be shown", error.to_owned(), tone::problem())));
    }
    let query = super::field::text(THEME_SEARCH);
    if catalog.themes.len() > FEW_THEMES || !query.is_empty() {
        root = root.with(ui.field(THEME_SEARCH, "Search themes", false, false, SEARCH_WIDTH));
    }
    let own = found_in(&["Discord"], &query).then_some(None);
    let themes = catalog.themes.iter().filter(|theme| found_in(&[&theme.name, &theme.description, &theme.id], &query));
    let cards: Vec<_> = own.into_iter().chain(themes.map(Some)).collect();
    if cards.is_empty() {
        return root.with(ui.words("Nothing found", ""));
    }
    root.with(ui.grid(COLUMNS, CARD_GAP, cards, |theme, lit| theme_card(ui, theme, selected == theme.map(|theme| theme.id.as_str()), lit)))
}

/// A plugin's rows in groups, each with the heading that starts it. Before
/// the first heading, controls and information each get a group of their
/// own on a page (`apart`); a menu's few rows stay together.
type Group<'a> = (Option<(&'a str, &'a str)>, &'a [super::PageItem]);

fn groups(items: &[super::PageItem], apart: bool) -> Vec<Group<'_>> {
    use super::PageItem;
    let is_section = |item: &PageItem| matches!(item, PageItem::Section { .. });
    let is_text = |item: &PageItem| matches!(item, PageItem::Text { .. });
    let mut groups = Vec::new();
    let mut rest = items;
    while let Some(first) = rest.first() {
        let (heading, rows) = match first {
            PageItem::Section { title, subtitle } => (Some((title.as_str(), subtitle.as_str())), &rest[1..]),
            _ => (None, rest),
        };
        let length = match heading {
            Some(_) => rows.iter().take_while(|item| !is_section(item)).count(),
            None => {
                let text = is_text(first);
                rows.iter().take_while(|item| !is_section(item) && (item.is_under() || !apart || is_text(item) == text)).count()
            }
        };
        let (group, after) = rows.split_at(length);
        rest = after;
        groups.push((heading, group));
    }
    groups
}

/// A heading with a line under it, then `rows` in a card with a line
/// between each two.
fn section(ui: &Builders, heading: Option<(&str, &str)>, rows: Vec<Div>) -> Div {
    let mut block = ui.column(10.0);
    if let Some((title, subtitle)) = heading {
        block = ui.child(block, ui.words(title, subtitle));
    }
    if rows.is_empty() {
        return block;
    }
    ui.child(block, lined(ui, ui.card(), rows))
}

/// `rows` added to `card` with a line between each two.
fn lined(ui: &Builders, card: Div, rows: Vec<Div>) -> Div {
    let mut lined = Vec::with_capacity(rows.len() * 2);
    for row in rows {
        if !lined.is_empty() {
            lined.push(ui.divider());
        }
        lined.push(row);
    }
    ui.stack(card, lined)
}

/// Taffy's `Overflow::Hidden`, for one axis.
const HIDDEN: u8 = 2;

type PermissionKey = (&'static str, &'static str);
static PERMISSION_DETAILS: LazyLock<Mutex<HashSet<PermissionKey>>> =
    LazyLock::new(|| Mutex::new(HashSet::new()));

/// A single action per switch. Named resources are always listed before
/// approval, and can be expanded independently after approval.
fn permission_label(permission: &Permission) -> String {
    let count = permission.items.len();
    let (verb, noun) = match permission.key {
        "net" => ("Connect to", "site"),
        "read" => ("Read", "file"),
        "environment" => ("Read", "environment variable"),
        "security_key" => ("Use your security key on", "site"),
        "usb" => ("Use", "USB device"),
        "messages:read_selected" => return "Read messages you select".into(),
        "run" => return format!("Run {count} program{} outside the sandbox", if count == 1 { "" } else { "s" }),
        _ => return permission.detail.into(),
    };
    let plural = if count == 1 { "" } else { "s" };
    format!("{verb} {count} {noun}{plural}")
}

/// What the plugin asks for, each with its switch. In a `review`, before
/// it is first on, all of it is spelled out: it gets what is left on.
/// After that the list folds away behind its title, which says when
/// something in it is off.
fn permissions(ui: &Builders, plugin: &PluginReport, review: bool, alone: bool) -> Div {
    let id = intern(&plugin.id);
    let rows = |rows: Vec<Div>| lined(ui, panel(ui), rows);
    let list = || plugin.permissions.iter().map(|permission| permission_row(ui, plugin, permission, review));
    if review {
        return rows(list().collect());
    }
    // On a page with nothing else on it the list is what is there to see.
    let row = (id, PERMISSIONS, String::new());
    let open = is_unfolded(&row) != alone;
    let button = format!("protonncord-permissions-{id}");
    let head = title_button(ui, &button, "Permissions", 0.0, Action::Unfold(row.clone()), |title| title);
    ui.fill(&head);
    let end = ui.row(8.0);
    let allowed = plugin.permissions.iter().filter(|permission| permission.allowed).count();
    let end = if allowed == plugin.permissions.len() {
        end
    } else {
        ui.child(end, ui.tag(&format!("{allowed} of {}", plugin.permissions.len()), soft(tone::waiting())))
    };
    let head = ui.child(ui.child(ui.row(16.0), head), with_arrow(ui, end, &button, open, Action::Unfold(row)));
    let shown = std::iter::once(head);
    if open { rows(shown.chain(list()).collect()) } else { rows(shown.collect()) }
}

/// The "channel" of the row a plugin's permissions fold away under, which
/// no row of the plugin's own has.
const PERMISSIONS: u64 = u64::MAX;

fn permission_row(ui: &Builders, plugin: &PluginReport, permission: &Permission, review: bool) -> Div {
    let id = intern(&plugin.id);
    let key = permission.key;
    let title = permission_label(permission);
    let switch_id = format!("protonncord-permission-{id}-{key}");
    let permit = Action::Permit { id: plugin.id.clone(), key };
    if review || permission.items.is_empty() {
        return ui.switch(&switch_id, &title, &permission.items.join("  ·  "), permission.allowed, permit);
    }
    let expanded = PERMISSION_DETAILS.lock().unwrap_or_else(PoisonError::into_inner).contains(&(id, key));
    let show = disclosure(ui, &format!("{switch_id}-details"), &title, expanded, Action::PermissionDetails(id, key));
    ui.fill(&show);
    let toggle = ui.toggle(&switch_id, permission.allowed, permit);
    let row = ui.child(ui.child(ui.row(8.0), show), toggle);
    if !expanded {
        return row;
    }
    ui.child(ui.child(ui.column(4.0), row), ui.note(&permission.items.join("  ·  ")))
}

/// The first row of a page opened from the page `from`: the way back there,
/// then its title.
fn page_top(ui: &Builders, id: &str, from: Page, title: &str) -> Div {
    let back = ui.icon(id, "ArrowLargeLeft", "Back", Action::Show(from));
    let title = ui.title(title);
    ui.fill(&title);
    ui.child(ui.child(ui.top_row(8.0), back), title)
}

/// What a plugin's rows are on.
fn panel(ui: &Builders) -> Div {
    let panel = ui.column(8.0);
    ui.set_edges(&panel, ui.found.corner_radii, 10.0);
    ui.set_edges(&panel, ui.found.padding, 12.0);
    ui.paint(&panel, tone::panel());
    panel
}

/// What keeps a plugin from running, in a card outlined in its colour.
fn problem_card(ui: &Builders, (title, line, colour): (&str, String, [u32; 4])) -> Div {
    let card = ui.card();
    ui.outline(&card, 1.0, colour);
    let line = sentence(&line);
    ui.child(card, if title.is_empty() { ui.note(&line) } else { ui.words(title, &line) })
}

/// What went wrong, starting as a sentence does. One that starts with a
/// file's or a colour's name keeps it as it is written.
fn sentence(text: &str) -> String {
    let first = text.split_whitespace().next().unwrap_or_default();
    let mut letters = text.chars();
    match letters.next() {
        Some(letter) if first.chars().all(|letter| letter.is_lowercase()) => letter.to_uppercase().chain(letters).collect(),
        _ => text.to_owned(),
    }
}

/// Plugin controls stay in the same place whether the plugin is running
/// or disabled. Permissions and metadata follow the settings.
fn plugin_section(ui: &Builders, heading: Option<(&str, &str)>, rows: Vec<Div>) -> Div {
    let mut block = ui.column(10.0);
    if let Some((title, detail)) = heading {
        block = ui.child(block, ui.words(title, detail));
    }
    if rows.is_empty() {
        return block;
    }
    ui.child(block, lined(ui, panel(ui), rows))
}

/// A plugin's page, all of it on one: what it is, what is set for it, and
/// what it is allowed. One that has still to be allowed anything shows that
/// alone, with the button that turns it on where its switch will be.
fn extension_page(ui: &Builders, root: Rows, id: &'static str, catalog: &super::Catalog, selected: Page) -> Rows {
    let page = super::shown_page(id).map(|(page, running)| {
        if !running {
            super::fill_inputs(id, &page.items);
        }
        page
    });
    let plugin = catalog.plugins.iter().find(|plugin| plugin.id == id && plugin.name.is_some());
    let title = page.as_ref().map(|page| page.title.clone()).or_else(|| plugin.map(plugin_name)).unwrap_or_else(|| id.to_owned());
    let top = page_top(ui, "protonncord-plugin-settings-back", Page::Plugins, &title);
    let Some(plugin) = plugin else {
        return root.with(top).with(ui.words("Not installed", ""));
    };
    let review = matches!(selected, Page::Review(_)) && asks(plugin);
    let top = if review {
        let allow = ui.primary(
            "protonncord-plugin-allow",
            "Turn on",
            Action::Approve {
                id: plugin.id.clone(),
                shown: plugin.requested.clone(),
            },
        );
        ui.child(top, ui.child_button(ui.map(ui.flex, ui.div()), allow))
    } else {
        let toggle = ui.toggle(
            &format!("protonncord-plugin-page-{}", plugin.id),
            plugin.enabled,
            Action::TogglePlugin { id: plugin.id.clone() },
        );
        ui.child(top, toggle)
    };
    // What the page says of itself is how the plugin is used, where that
    // is more than what it is.
    let about = page.as_ref().map(|page| page.description.as_str()).filter(|about| !about.is_empty()).unwrap_or(&plugin.description);
    let mut root = root.with(if about.is_empty() { top } else { ui.child(ui.child(ui.column(8.0), top), ui.note(about)) });
    if let Some(problem) = plugin_problem(plugin) {
        root = root.with(problem_card(ui, problem));
    }
    let settings = page.filter(|page| !review && sets_something(page));
    let shortcuts = if review { Vec::new() } else { crate::shortcuts::listed(id) };
    let alone = settings.is_none() && shortcuts.is_empty();
    for (heading, rows) in settings.iter().flat_map(|page| groups(&page.items, true)) {
        root = root.with(plugin_section(ui, heading, page_rows(ui, id, 0, rows)));
    }
    // The keys it has, while it runs: what each does beside its chord.
    if !shortcuts.is_empty() {
        let rows = shortcuts
            .iter()
            .map(|(keys, title)| {
                let words = ui.words(title, "");
                ui.fill(&words);
                ui.child(ui.child(ui.row(16.0), words), ui.tag(keys, hsla(0.0, 0.0, 0.5, 0.16)))
            })
            .collect();
        root = root.with(plugin_section(ui, Some(("Shortcuts", "")), rows));
    }
    if !plugin.permissions.is_empty() {
        root = root.with(permissions(ui, plugin, review, alone));
    }
    match credits(plugin) {
        credits if credits.is_empty() => root,
        credits => root.with(ui.note(&credits)),
    }
}

/// The plugin's version and who made it.
fn credits(plugin: &PluginReport) -> String {
    let authors: Vec<&str> = plugin.authors.iter().map(String::as_str).collect();
    let version = plugin.version.as_ref().map(|version| format!("Version {version}"));
    let authors = (!authors.is_empty()).then(|| join(&authors));
    [version, authors].into_iter().flatten().collect::<Vec<_>>().join(" · ")
}

/// What "Run checks" last found, until Discord closes.
static CHECKS: Mutex<Option<Vec<crate::plugins::Check>>> = Mutex::new(None);
/// Whether the Developer page expands the full list of installed Phoenix hooks.
static SHOW_HOOKS: AtomicBool = AtomicBool::new(false);

/// A row of the Developer page: what was tried over what was found, beside
/// how it went in a word. A word for something wrong is in a tag.
fn outcome_row(ui: &Builders, name: &str, line: &str, word: &str, wrong: bool) -> Div {
    let words = ui.words(name, line);
    ui.fill(&words);
    let colour = if wrong { soft(tone::problem()) } else { hsla(0.0, 0.0, 0.0, 0.0) };
    ui.child(ui.child(ui.row(16.0), words), ui.tag(word, colour))
}

/// Some of the things ProtonnCord changes in Phoenix that all went one
/// way: how many, and each by name.
fn hooks_row(ui: &Builders, what: &str, names: &[String]) -> Div {
    let row = ui.child(ui.column(8.0), ui.words(&format!("{} {what}", names.len()), ""));
    ui.child(row, ui.tags(names, TAGS_WIDTH))
}

/// Keep the common actions visible and build the technical inventory only
/// when requested. Problems are always visible.
fn developer_page(ui: &Builders, root: Rows) -> Rows {
    use crate::update::{self, Status};
    use protoncord_phoenix_api::{ABI_MAJOR, ABI_MINOR};

    let logs = ui.chip("protonncord-developer-logs", "Open logs", false, Action::OpenFolder(Folder::Logs));
    let mut root = root.with(ui.child(ui.child(ui.top_row(12.0), ui.title("Diagnostics")), logs));
    let version = format!("ProtonnCord {}", env!("CARGO_PKG_VERSION"));
    let status = update::status();
    let detail = match status {
        Status::Portable => "This copy does not update itself",
        Status::Idle => "",
        Status::Checking => "Checking for updates…",
        Status::Current => "You’re up to date.",
        Status::InstallFailed => "The last update did not install",
        Status::Failed => "Couldn’t check for updates",
    };
    let update = if let Some(ready) = update::ready() {
        ui.words(&version, &format!("Version {ready} is ready to install."))
    } else if matches!(status, Status::Checking | Status::Portable) {
        ui.words(&version, detail)
    } else {
        let label = if status == Status::InstallFailed { "Retry update" } else { "Check for updates" };
        let check = ui.primary("protonncord-update-check", label, Action::CheckUpdates);
        ui.header(&version, detail, check)
    };
    let checks = CHECKS.lock().unwrap_or_else(PoisonError::into_inner).clone();
    let run = ui.button("protonncord-developer-checks", "Run checks", Action::RunChecks);
    let mut rows = vec![update, ui.header("Health check", "", run)];
    for check in checks.iter().flatten() {
        rows.push(match &check.result {
            Ok(_) => outcome_row(ui, check.name, "", "Passed", false),
            Err(error) => outcome_row(ui, check.name, error, "Failed", true),
        });
    }
    root = root.with(plugin_section(ui, None, rows));
    let found = match crate::startup::hooks() {
        Ok(found) => found,
        Err(error) => return root.with(problem_card(ui, ("Phoenix was not prepared", error, tone::problem()))),
    };
    let show = SHOW_HOOKS.load(AtomicOrdering::Relaxed);
    let issues = found.hooks.iter().filter_map(|(name, state)| match state {
        Some(Err(error)) => Some(outcome_row(ui, name, error, "Unavailable", true)),
        _ => None,
    });
    let summary = format!("{} · {}", crate::startup::build_label(), found.summary());
    let toggle = ui.button("protonncord-developer-toggle-hooks", if show { "Hide details" } else { "Show details" }, Action::ToggleHooks);
    let rows = std::iter::once(ui.header("Phoenix compatibility", &summary, toggle)).chain(issues).collect();
    root = root.with(plugin_section(ui, None, rows));
    if show {
        let detail = format!("Plugin API {ABI_MAJOR}.{ABI_MINOR} · Startup {:.1} ms · {}",
            found.elapsed.as_secs_f64() * 1000.0, found.cache);
        let mut rows = Vec::new();
        for (label, installed) in [("installed", true), ("not requested", false)] {
            let names: Vec<_> = found.hooks.iter()
                .filter(|(_, state)| if installed { matches!(state, Some(Ok(()))) } else { state.is_none() })
                .map(|(name, _)| (*name).to_owned()).collect();
            if !names.is_empty() { rows.push(hooks_row(ui, label, &names)); }
        }
        root = root.with(plugin_section(ui, Some(("Phoenix hooks", &detail)), rows));
    }
    root
}

pub(crate) fn quest_home(output: *mut c_void, plugin: &str, view: &crate::quests::View) -> bool {
    let Some(ui) = BUILDERS.get() else {
        return false;
    };
    if output.is_null() {
        return false;
    }
    let plugin = intern(plugin);
    let actions = |mut parent: Div, scope: &str, items: &[crate::quests::ViewAction]| {
        for item in items {
            let button = ui.button(
                &format!("protonncord-quests-{plugin}-{scope}-{}", item.id),
                &item.label,
                Action::QuestAction {
                    plugin,
                    account: view.account,
                    item: item.id.clone(),
                },
            );
            parent = ui.child_button(parent, button);
        }
        parent
    };
    let mut root = ui.heading(ui.column(16.0), &view.title);
    if !view.description.is_empty() {
        root = ui.child(root, ui.text(&view.description, ""));
    }
    root = actions(root, "home", &view.actions);
    for card in &view.cards {
        let mut panel = ui.card();
        if let Some(rgb) = card.color {
            let [_, red, green, blue] = rgb.to_be_bytes();
            let [r, g, b] = [red, green, blue].map(|v| f32::from(v) / 255.0);
            let max = r.max(g).max(b);
            let min = r.min(g).min(b);
            let delta = max - min;
            let lightness = (max + min) / 2.0;
            let (hue, saturation) = if delta == 0.0 {
                (0.0, 0.0)
            } else {
                let sector = if max == r {
                    ((g - b) / delta).rem_euclid(6.0)
                } else if max == g {
                    (b - r) / delta + 2.0
                } else {
                    (r - g) / delta + 4.0
                };
                (sector / 6.0, delta / (1.0 - (2.0 * lightness - 1.0).abs()))
            };
            let mut border = [1u32; 5];
            border[1..].copy_from_slice(&hsla(hue, saturation, lightness, 1.0));
            ui.set_style(&panel, ui.found.border_color, border);
        }
        panel = ui.child(panel, ui.text(&card.title, &card.description));
        if !card.progress.is_empty() {
            panel = ui.child(panel, ui.text(&card.progress, ""));
        }
        root = ui.child(
            root,
            actions(panel, &format!("card-{}", card.id), &card.actions),
        );
    }
    ui.finish(root, output.cast());
    true
}

pub(crate) fn render(output: *mut RawAnyElement) -> bool {
    let Some(ui) = BUILDERS.get() else {
        return false;
    };
    let catalog = catalog();
    // Before the first click on the page, so that click is seen.
    super::field::ready();
    lit::page();
    let mut root = Rows(Vec::new());

    if let Some(message) = restart_notice(&catalog, crate::startup::palette_deferred()) {
        let banner = ui.card();
        let mut border = [1u32; 5];
        border[1..].copy_from_slice(&hsla(0.11, 0.88, 0.46, 1.0));
        ui.set_style(&banner, ui.found.border_color, border);
        root = root.with(ui.child(banner, ui.text("Restart required", &message)));
    }

    if let Some(version) = crate::update::ready() {
        let banner = ui.card();
        ui.outline(&banner, 1.0, tone::active());
        let restart = ui.primary("protonncord-update-restart", "Restart Discord", Action::Restart);
        let row = ui.header(&format!("ProtonnCord {version} is ready"), "Installs when Discord restarts", restart);
        root = root.with(ui.child(banner, row));
    }

    if let Some(error) = action_error() {
        root = root.with(problem_card(ui, ("", error, tone::problem())));
    }

    let page = sidebar::selected().unwrap_or(Page::Plugins);
    if !matches!(page, Page::Plugins | Page::Extension(_) | Page::Review(_)) {
        put_plugins_in_order();
    }
    // The editor is open while its page is.
    if !matches!(page, Page::Theme(_)) && super::theme_editor::editing().is_some() {
        super::theme_editor::close();
    }
    root = match page {
        Page::Extension(id) | Page::Review(id) => extension_page(ui, root, id, &catalog, page),
        Page::Plugins => plugins_page(ui, root, &catalog.plugins),
        Page::Themes => themes_page(ui, root, &catalog),
        Page::Theme(id) => editor::page(ui, root, id, &catalog),
        Page::Developer => developer_page(ui, root),
    };

    ui.finish(ui.stack(ui.column(20.0), root.0), output);
    true
}

/// How wide a composer menu's dialog is.
const MENU_WIDTH: f32 = 480.0;

/// About how tall `items` come out as `plugin`'s composer menu's dialog in
/// `channel`: where it cannot scroll, this decides where the dialog goes.
fn menu_height(plugin: &'static str, channel: u64, items: &[super::PageItem]) -> f32 {
    use super::PageItem;
    /// A row, one that is a title alone, and a second line under either
    /// where its words run past one.
    const ROW: f32 = 44.0;
    const TITLE: f32 = 22.0;
    const WRAPPED: f32 = 18.0;
    const LINE: usize = 56;
    // The dialog's padding and its heading row.
    let mut height = 40.0 + 44.0;
    for (heading, rows) in groups(items, false) {
        height += 16.0 + if heading.is_some() { 32.0 } else { 0.0 };
        let rows: Vec<&PageItem> = folds(rows)
            .into_iter()
            .flat_map(|(item, under)| {
                let under = if is_unfolded(&open_row(plugin, channel, item)) { under } else { &[] };
                std::iter::once(item).chain(under)
            })
            .collect();
        if rows.is_empty() {
            continue;
        }
        // The card's padding, its rows and the lines between them.
        height += 32.0 + 25.0 * (rows.len() - 1) as f32;
        height += rows
            .iter()
            .map(|row| match row {
                PageItem::Text { title, subtitle, .. } if subtitle.is_empty() => {
                    TITLE + if title.chars().count() > LINE { TITLE } else { 0.0 }
                }
                PageItem::Text { subtitle, .. }
                | PageItem::Section { subtitle, .. }
                | PageItem::Button { subtitle, .. }
                | PageItem::Switch { subtitle, .. } => {
                    ROW + if subtitle.chars().count() > LINE { WRAPPED } else { 0.0 }
                }
                // A field or a dropdown beside the words, shorter than a
                // switch's.
                PageItem::Input { subtitle, .. } | PageItem::Choice { subtitle, .. } => {
                    ROW + if subtitle.chars().count() > LINE / 2 { WRAPPED } else { 0.0 }
                }
            })
            .sum::<f32>();
    }
    height
}

/// Where a dialog `tall` pixels tall starts in a window of `height`, `margin`
/// kept clear above and below: where it was, `held` in a window as tall as
/// that, while it fits there, and else in the middle.
fn menu_top(held: Option<(f32, f32)>, tall: f32, height: f32, margin: f32) -> f32 {
    held.filter(|&(top, was)| was == height && top + tall + margin <= height)
        .map_or_else(|| ((height - tall) / 2.0).max(margin), |(top, _)| top)
}

/// What goes in the composer's toolbar where Phoenix drew `first` (an
/// element, if it drew one): a row of it and what `fill` adds to the row
/// (given the row's `Div`), as an element in `output`. False, with nothing
/// taken, until the builders are located.
pub(crate) fn composer_row(
    div_child_any: DivChildAny,
    first: Option<&mut [u8; 32]>,
    fill: impl FnOnce(*mut u8),
    output: *mut RawAnyElement,
) -> bool {
    // Taffy's AlignItems::Center.
    const CENTER: u8 = 4;
    let Some(ui) = BUILDERS.get() else {
        return false;
    };
    let mut row = ui.map(ui.flex, ui.div());
    ui.align(&row, CENTER);
    if let Some(first) = first {
        row = ui.child_any(div_child_any, row, first);
    }
    fill(row.as_mut_ptr());
    ui.finish(row, output);
    true
}

/// How far down the window Phoenix's title bar reaches: a composer
/// menu's dialog leaves it to move the window with.
const TITLE_BAR: f32 = 32.0;

/// Whether the left button went down outside the open composer menu's
/// dialog: let go outside it too, the click closes the dialog.
static PRESSED_OUTSIDE_MENU: AtomicBool = AtomicBool::new(false);

/// The composer a menu's dialog stands on, laid out somewhere new. The
/// dialog is placed from where the composer was, so it is drawn again.
fn composer_moved(what: What<'static>) {
    if let What::Composer(plugin) = what
        && super::opened_composer_menu().is_some_and(|(open, _)| open == plugin)
    {
        crate::window::refresh();
    }
}

/// Whether the dialog waits for Phoenix to say where the composer is.
static MENU_WAITS: AtomicBool = AtomicBool::new(false);
/// How far down the window the open dialog starts, and how tall the window
/// was then.
static MENU_TOP: Mutex<Option<(f32, f32)>> = Mutex::new(None);

/// `plugin`'s composer menu opens. Where its composer was when one last did
/// says nothing of where it is now: the window or the draft may have grown.
pub(super) fn menu_opens(plugin: &str) {
    MENU_WAITS.store(false, AtomicOrdering::Release);
    *MENU_TOP.lock().unwrap_or_else(PoisonError::into_inner) = None;
    super::placed::forget(What::Composer(plugin));
}

/// The open composer menu, if `(x, y)` is beside its dialog: on what is
/// dimmed around it, below Phoenix's title bar, with no dropdown of the
/// dialog open (a click outside a list closes only the list).
fn beside_menu(x: f32, y: f32) -> Option<(String, u64)> {
    if y < TITLE_BAR || select_is_open() {
        return None;
    }
    let (plugin, channel) = super::opened_composer_menu()?;
    let dialog = super::placed::place(What::Menu(&plugin))?;
    let within = |from: f32, length: f32, at: f32| at >= from && at < from + length;
    let on = within(dialog.left, dialog.width, x) && within(dialog.top, dialog.height, y);
    (!on).then_some((plugin, channel))
}

/// The left button went down at `(x, y)` in Phoenix's window.
pub(super) fn menu_pressed(x: f32, y: f32) {
    PRESSED_OUTSIDE_MENU.store(beside_menu(x, y).is_some(), AtomicOrdering::Release);
}

/// The left button was let go at `(x, y)`, after Phoenix dealt with it: a
/// click beside the open composer menu's dialog closes it, as the dialog's
/// Close does.
pub(super) fn menu_released(x: f32, y: f32) {
    if !PRESSED_OUTSIDE_MENU.swap(false, AtomicOrdering::AcqRel) {
        return;
    }
    let Some((plugin, channel)) = beside_menu(x, y) else { return };
    super::close_composer_menu(&plugin, channel);
    crate::palette::refresh_windows_ui();
    crate::window::refresh();
}

/// Phoenix's composer with `plugin`'s menu for `channel` as a dialog: in
/// the middle of the window, dimmed behind it, and the mouse kept from what
/// is under it. Taller than the window, it scrolls. `false` when there is
/// nothing to draw.
pub(crate) fn wrap_composer_panel(
    plugin: &str,
    channel: u64,
    menu: Option<&super::ExtensionPage>,
    composer: &mut [u8; 32],
    div_child_any: DivChildAny,
    output: *mut RawAnyElement,
) -> bool {
    const POSITION_RELATIVE: u8 = 0;
    let Some(ui) = BUILDERS.get() else {
        return false;
    };
    let plugin_id = intern(plugin);
    // Nothing to show until the plugin has said what its menu holds.
    let Some(page) = menu else {
        return false;
    };
    let window = crate::window::client_size();
    // Where Phoenix last laid the composer out, which the dialog is placed
    // from. Until Phoenix has said, the dialog waits a frame instead of
    // jumping from there to its place.
    let composer_at = ui.deferred.and_then(|_| super::placed::place(What::Composer(plugin_id)));
    let waits = ui.deferred.is_some()
        && ui.places()
        && window.is_some()
        && composer_at.is_none()
        && !MENU_WAITS.swap(true, AtomicOrdering::AcqRel);

    // It stands on the composer and takes no room in it. Phoenix says
    // where this is, the composer's place, for the dialog to start from.
    let mut dialog = ui.div();
    ui.set_style(&dialog, ui.found.position, POSITION_ABSOLUTE);
    ui.set_style(&dialog, ui.found.inset, [length(0.0); 4]);
    if ui.place(&dialog, What::Composer(plugin_id)) {
        super::placed::watch(composer_moved);
    }
    if !waits {
        let (shade, holder) = composer_dialog(ui, plugin_id, channel, page, window, composer_at);
        dialog = ui.child(ui.child(dialog, shade), holder);
    }

    // The wrapper keeps Phoenix's composer where it was. The dialog is
    // drawn after the rest of the window; where Phoenix cannot be asked
    // for that, after the composer, clipped to the conversation.
    let wrapper = ui.column(0.0);
    ui.set_style(&wrapper, ui.found.position, POSITION_RELATIVE);
    let wrapper = ui.child_any(div_child_any, wrapper, composer);
    let wrapper = match ui.deferred {
        Some(deferred_any) => ui.child_any(div_child_any, wrapper, &mut ui.defer(deferred_any, dialog).0),
        None => ui.child(wrapper, dialog),
    };
    ui.finish(wrapper, output);
    true
}

/// GPUI's `Position::Absolute`.
const POSITION_ABSOLUTE: u8 = 1;

/// `Some(Definite(Absolute(Pixels)))`: the tags are zero, then the value.
fn length(pixels: f32) -> u64 {
    u64::from(pixels.to_bits()) << 32
}

/// The dimmed window and the dialog in its middle, for a `window` this
/// large whose composer is at `composer_at`. Where that is not known, the
/// dialog is over the conversation: as tall as the window, standing on the
/// composer's foot, and as wide as the composer. So is one that cannot be
/// drawn after the rest of the window, and is cut to the conversation.
fn composer_dialog(
    ui: &'static Builders,
    plugin_id: &'static str,
    channel: u64,
    page: &super::ExtensionPage,
    window: Option<(f32, f32)>,
    composer_at: Option<super::placed::Place>,
) -> (Div, Div) {
    // Taffy's AlignItems::Center, and JustifyContent's FlexStart.
    const CENTER: u8 = 4;
    const START: u8 = 2;
    /// Further than any window reaches from its composer.
    const FAR: f32 = 8192.0;
    /// Kept clear above and below the dialog, so that its heading and
    /// Close stay below Phoenix's title bar.
    const MARGIN: f32 = 48.0;
    /// The least a dialog is given, in a window hardly taller than that.
    const SHORTEST: f32 = 160.0;
    let (title, subtitle, items) = (page.title.as_str(), page.description.as_str(), page.items.as_slice());
    let px = length;
    // An `Edges` is top, right, bottom, left.
    let (right, bottom, left) = (ui.found.inset + 8, ui.found.inset + 16, ui.found.inset + 24);
    let height = window.map_or(720.0, |(_, height)| height);
    // Where the dialog starts: with the rows it opens with, it is in the
    // window's middle. An open dropdown's list, and rows that come in later,
    // make it longer downwards while there is room, so what is under the
    // mouse stays there.
    let top = {
        let mut held = MENU_TOP.lock().unwrap_or_else(PoisonError::into_inner);
        let top = menu_top(*held, menu_height(plugin_id, channel, items), height, MARGIN);
        *held = Some((top, height));
        top
    };
    let panel = ui.column(16.0);
    ui.size(&panel, Some(MENU_WIDTH), None);
    // The heading and Close stay; the rows under them scroll in what the
    // window leaves the dialog.
    let mut rows = ui.column(16.0);
    let scrolls = ui.scroll(&rows, &format!("protonncord-composer-menu-{plugin_id}"));
    if scrolls {
        // A `SizeRefinement` is width, then height.
        ui.set_style(&panel, ui.found.max_size + 8, px((height - top - MARGIN).max(SHORTEST)));
    }
    ui.set_edges(&panel, ui.found.padding, 20.0);
    ui.set_edges(&panel, ui.found.corner_radii, 12.0);
    // Phoenix's raised surface, whole: a theme may have it let the
    // conversation through.
    let surface = super::colour("background-surface-high").unwrap_or(0x2c2d_32ff) | 0xff;
    ui.paint(&panel, rgba_to_hsla(surface));
    ui.outline(&panel, 1.0, hsla(0.0, 0.0, 0.5, 0.3));
    let close = ui.button(
        &format!("protonncord-composer-close-{plugin_id}"),
        "Close",
        Action::CloseMenu { plugin: plugin_id, channel },
    );
    let panel = ui.child(panel, ui.header(title, subtitle, close));
    for (heading, group) in groups(items, false) {
        let group = page_rows(ui, plugin_id, channel, group);
        rows = ui.child(rows, section(ui, heading, group));
    }
    let panel = ui.child(panel, rows);
    // A click that lands outside it closes it: see `menu_pressed`.
    if ui.place(&panel, What::Menu(plugin_id)) {
        super::field::ready();
    }

    let shade = ui.div();
    ui.set_style(&shade, ui.found.position, POSITION_ABSOLUTE);
    ui.set_style(&shade, ui.found.inset, [px(-FAR); 4]);
    ui.paint(&shade, hsla(0.0, 0.0, 0.0, 0.6));

    let holder = ui.column(0.0);
    ui.set_style(&holder, ui.found.position, POSITION_ABSOLUTE);
    match (composer_at, window) {
        (Some(composer), Some((width, _))) => {
            ui.set_style(&holder, ui.found.inset, px(-composer.top));
            ui.set_style(&holder, left, px(-composer.left));
            ui.size(&holder, Some(width), Some(height));
        }
        _ => {
            ui.set_style(&holder, left, px(0.0));
            ui.set_style(&holder, right, px(0.0));
            ui.set_style(&holder, bottom, px(0.0));
            ui.size(&holder, None, Some(height));
        }
    }
    ui.align(&holder, CENTER);
    ui.set_style(&holder, ui.found.justify_content, START);
    ui.set_style(&holder, ui.found.padding, [px(top), px(0.0), px(0.0), px(0.0)]);
    // Under the dialog, the mouse is kept from the window: all of it but
    // Phoenix's title bar, which goes on moving the window.
    let guard = ui.div();
    ui.set_style(&guard, ui.found.position, POSITION_ABSOLUTE);
    ui.set_style(&guard, ui.found.inset, [px(TITLE_BAR), px(-FAR), px(-FAR), px(-FAR)]);
    ui.occlude(&guard);
    (shade, ui.child(ui.child(holder, guard), panel))
}
