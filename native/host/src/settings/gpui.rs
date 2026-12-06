//! Renders the ProtonnCord settings page with Phoenix's own GPUI and Mana
//! builders, found by [`super::locate::gpui`].
//!
//! Values are built in place in fixed buffers and moved into Phoenix by its
//! own functions. Anything Phoenix later frees, such as strings and click
//! handlers, is allocated with Phoenix's allocator.

use super::locate::Gpui;
use super::overlay::{ELEMENT_NAME, ELEMENT_NAME_STRING, Overlay};
use super::sidebar::{self, Page};
use super::{action_error, catalog, set_action_error, set_plugin_enabled};
use crate::plugins::PluginReport;
use protoncord_sandbox::grants::Permission;
use std::{
    collections::{BTreeSet, HashSet},
    ffi::c_void,
    ptr,
    sync::{LazyLock, Mutex, OnceLock, PoisonError},
};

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

static INTERNED: LazyLock<Mutex<HashSet<&'static str>>> =
    LazyLock::new(|| Mutex::new(HashSet::new()));

/// A `'static` copy of `value`, shared by equal strings.
pub(crate) fn intern(value: &str) -> &'static str {
    let mut strings = INTERNED.lock().unwrap_or_else(PoisonError::into_inner);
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

struct Builders {
    found: Gpui,
    div_new: DivNew,
    flex: DivMap,
    flex_col: DivMap,
    child: DivChild,
    child_button: DivChildButton,
    into_any: IntoAny,
    text_block: TextBlock,
    button_new: ButtonNew,
    alloc: Alloc,
    switch_new: SwitchNew,
    switch_row: SwitchRow,
    heading: HeadingNew,
    child_heading: ChildHeading,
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

pub(super) fn install(found: Gpui, overlay: Overlay) -> Result<(), String> {
    let fits = |offset: usize, len: usize, size: usize| {
        offset.checked_add(len).is_some_and(|end| end <= size)
    };
    // Every style field written is checked to lie in the style; the
    // locator checked each field's size.
    let style_end = [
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
    .map(|&(offset, size)| offset + size)
    .max()
    .unwrap_or(0);
    if style_end > MAX_STYLE_SIZE
        || found.div_size > DIV_CAPACITY
        || found.button_size > LARGE_CAPACITY
        || found.switch_size > LARGE_CAPACITY
        || !fits(found.interactivity, 8, found.div_size)
        || !fits(found.button_variant, 1, found.button_size)
        || !fits(found.on_click, 16, found.button_size)
        || !fits(found.on_change, 16, found.switch_size)
    {
        return Err("Phoenix GPUI layouts exceed ProtonnCord's buffers".into());
    }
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
            text_block: function::<usize, TextBlock>(found.text_block),
            button_new: function::<usize, ButtonNew>(found.button_new),
            alloc: function::<usize, Alloc>(found.alloc),
            switch_new: function::<usize, SwitchNew>(found.switch_new),
            switch_row: function::<usize, SwitchRow>(found.switch_row),
            heading: function::<usize, HeadingNew>(found.heading),
            child_heading: function::<usize, ChildHeading>(found.child_heading),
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

    /// `cells` in rows of `columns` equal-width cells, `gap` pixels apart,
    /// each row as tall as its tallest cell. Built from flex rows: GPUI's
    /// grid display stops some switches inside it from taking clicks.
    fn grid(&self, columns: usize, gap: f32, cells: Vec<Div>) -> Div {
        // Taffy's AlignItems::Stretch.
        const STRETCH: u8 = 6;
        let mut grid = self.column(gap);
        let mut cells = cells.into_iter().peekable();
        while cells.peek().is_some() {
            let row = self.row(gap);
            self.set_style(&row, self.found.align_items, STRETCH);
            let row = (0..columns).fold(row, |row, _| {
                // Each cell is a bare column holding its card: a card's own
                // padding would come on top of its share of the row. Past
                // the last card, an empty cell keeps the others' width.
                let cell = self.column(0.0);
                self.fill(&cell);
                let cell = match cells.next() {
                    Some(card) => {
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

    fn text(&self, title: &str, subtitle: &str) -> Div {
        let (mut title, mut subtitle) = (
            SharedString::from_str(title),
            SharedString::from_str(subtitle),
        );
        let mut output = Div::new();
        // SAFETY: TextBlock::new takes ownership of both strings.
        unsafe { (self.text_block)(&raw mut output, &raw mut title, &raw mut subtitle) };
        output
    }

    /// A title with a line under it, or a title alone where there is no
    /// line: Phoenix's text block keeps the room for one even when it is
    /// empty, which leaves a short title sitting high beside a button and
    /// a gap under a heading. The title is held in a box one line tall
    /// and the empty line hangs out below, where it shows nothing. A
    /// title long enough to wrap keeps the block as it is.
    fn words(&self, title: &str, subtitle: &str) -> Div {
        const LINE: f32 = 22.0;
        const FITS: usize = 60;
        if !subtitle.is_empty() || title.chars().count() > FITS {
            return self.text(title, subtitle);
        }
        let holder = self.column(0.0);
        self.size(&holder, None, Some(LINE));
        self.child(holder, self.text(title, ""))
    }

    /// A section title, as Phoenix's own settings pages begin sections.
    fn heading(&self, mut parent: Div, title: &str) -> Div {
        let mut title = SharedString::from_str(title);
        let mut heading = Heading::new();
        let mut output = Div::new();
        // SAFETY: the heading takes the string; the child call moves both.
        unsafe {
            (self.heading)(&raw mut heading, &raw mut title);
            (self.child_heading)(&raw mut output, &raw mut parent, &raw mut heading);
        }
        output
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
        let id = intern(id);
        let mut switch = Switch::new();
        let mut toggle = Div::new();
        // SAFETY: Switch::new builds into the buffer, and the row layout
        // takes the switch.
        unsafe { (self.switch_new)(&raw mut switch, id.as_ptr(), id.len(), checked) };
        switch.write(self.found.on_change, self.handler(action));
        switch.write(self.found.on_change + 8, &raw const SWITCH_VTABLE);
        // SAFETY: as above.
        unsafe { (self.switch_row)(&raw mut toggle, &raw mut switch) };
        // Phoenix's layout is 48 pixels tall with the 24-pixel switch 8
        // from its top, so centred in a row the switch sits 4 above the
        // row's text and buttons. A 40-pixel slot has it in its middle;
        // the empty rest of the layout hangs out below.
        let slot = self.div();
        self.size(&slot, None, Some(40.0));
        self.child(slot, toggle)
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

#[derive(Clone, Copy, PartialEq, Eq)]
enum Folder {
    Plugins,
    Themes,
    Logs,
}

#[derive(Clone, PartialEq, Eq)]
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
    /// The "Discord default" switch: on clears the active theme.
    DefaultTheme,
    /// A theme switch: on makes it the active theme, off clears it.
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
    /// is sent to the plugin when it is left.
    Focus {
        key: &'static str,
        input: bool,
    },
    /// An option of a plugin's choice row: sent to the plugin as its index.
    PluginChoice {
        plugin: &'static str,
        channel: u64,
        item: String,
        index: u8,
    },
    /// One of All, On and Off above the plugins.
    ShowPlugins(Shown),
    /// A tag above the plugins: only those with it are listed, until it is
    /// clicked again.
    Tag(&'static str),
    /// A row on a plugin's settings page or composer menu: sent to the plugin.
    PluginItem {
        plugin: &'static str,
        channel: u64,
        item: String,
    },
}

/// Click handlers hold an index into this list. It stays small: one entry
/// per plugin and state.
static ACTIONS: Mutex<Vec<Action>> = Mutex::new(Vec::new());

fn register(action: Action) -> u64 {
    let mut actions = ACTIONS.lock().unwrap_or_else(PoisonError::into_inner);
    let index = actions
        .iter()
        .position(|entry| *entry == action)
        .unwrap_or_else(|| {
            actions.push(action);
            actions.len() - 1
        });
    index as u64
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

fn run_action(action: *const u64, checked: Option<bool>, app: *mut c_void) {
    // SAFETY: Phoenix passes the boxed value of a Handler.
    let index = unsafe { action.read() } as usize;
    let action = ACTIONS
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get(index)
        .cloned();
    match action {
        Some(Action::Approve { id, shown }) => {
            let result = set_plugin_enabled(&id, true, Some(&shown));
            match &result {
                Ok(()) => crate::log("settings", "INFO", &format!("{id} approved and enabled in settings")),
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
            super::close_composer_menu(plugin, channel);
            crate::window::refresh();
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
                sidebar::open(Page::Extension(intern(&id)));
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
            let cx = (!app.is_null()).then_some(app);
            let result = super::set_theme_enabled(&id, active, cx);
            match &result {
                Ok(()) if active => crate::log("settings", "INFO", &format!("saved theme {id}")),
                Ok(()) => crate::log("settings", "INFO", &format!("theme {id} switched off")),
                Err(error) => crate::log(
                    "settings",
                    "ERROR",
                    &format!("could not change the theme: {error}"),
                ),
            }
            set_action_error(result.err());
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
            sidebar::open(page);
            return;
        }
        Some(Action::Focus { key, input }) => {
            super::field::focus(key, input.then_some(super::commit_input as super::field::Commit));
            return;
        }
        Some(Action::PluginChoice { plugin, channel, item, index }) => {
            if !super::dispatch(plugin, &item, channel, index) {
                set_action_error(Some("The plugin is not responding to its settings.".into()));
            }
        }
        Some(Action::ShowPlugins(shown)) => FILTER.lock().unwrap_or_else(PoisonError::into_inner).shown = shown,
        Some(Action::Tag(tag)) => {
            let mut filter = FILTER.lock().unwrap_or_else(PoisonError::into_inner);
            filter.tag = (filter.tag != Some(tag)).then_some(tag);
        }
        Some(Action::DefaultTheme) => {
            // Switching the default off has nothing to fall back to: the
            // redraw below shows it on again until a theme is chosen.
            if checked == Some(true)
                && let Some(active) = catalog().active_theme
            {
                let cx = (!app.is_null()).then_some(app);
                let result = super::set_theme_enabled(&active, false, cx);
                if result.is_ok() {
                    crate::log("settings", "INFO", "switched back to Discord's colours");
                }
                set_action_error(result.err());
            }
        }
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
        Some(Action::OpenFolder(folder)) => {
            let path = match folder {
                Folder::Plugins => super::plugins_folder(),
                Folder::Themes => super::themes_folder(),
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
    crate::window::refresh();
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

fn plugin_name(plugin: &PluginReport) -> String {
    plugin.name.clone().unwrap_or_else(|| plugin.id.clone())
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

    #[test]
    fn a_plugins_card_is_short_and_what_it_asks_for_is_shown_before_it_is_on() {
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
        assert_eq!(plugin_line(&plugin), "Translates messages.");
        assert!(needs_review(&plugin) && asks(&plugin));
        assert_eq!(plugin_flag(&plugin).map(|(label, _)| label), Some("Needs approval"));
        assert_eq!(plugin_problem(&plugin), None);
        plugin.approved = true;
        assert!(!needs_review(&plugin));
        (plugin.state, plugin.enabled) = ("active", true);
        assert_eq!(plugin_problem(&plugin), None);
        assert_eq!(plugin_flag(&plugin), None);
        // One that asks for nothing is turned on by its switch alone, and
        // says nothing of waiting.
        (plugin.approved, plugin.permissions, plugin.state) = (false, vec![], "needs approval");
        assert!(needs_review(&plugin) && !asks(&plugin));
        assert_eq!(plugin_flag(&plugin), None);
        (plugin.state, plugin.error) = ("failed", Some("It stopped.".into()));
        assert_eq!(plugin_line(&plugin), "It stopped.");
        assert_eq!(plugin_problem(&plugin).map(|(title, line, _)| (title, line)), Some(("Stopped", "It stopped.".to_owned())));
        assert_eq!(plugin_flag(&plugin).map(|(label, _)| label), Some("Stopped"));
    }

    #[test]
    fn a_plugins_rows_are_grouped_under_its_headings() {
        use super::super::PageItem;
        let text = |title: &str| PageItem::Text { title: title.into(), subtitle: String::new() };
        let switch = |id: &str| PageItem::Switch { id: id.into(), title: id.into(), subtitle: String::new(), checked: false };
        let section = |title: &str| PageItem::Section { title: title.into(), subtitle: String::new() };
        // Without headings, controls and information each get a group.
        let items = [switch("a"), switch("b"), text("c")];
        let grouped = groups(&items);
        assert_eq!(grouped.iter().map(|(heading, rows)| (heading.is_some(), rows.len())).collect::<Vec<_>>(), [(false, 2), (false, 1)]);
        // A heading holds everything up to the next one.
        let items = [text("first"), section("One"), switch("a"), text("b"), section("Two"), section("Three"), switch("c")];
        let grouped = groups(&items);
        assert_eq!(
            grouped.iter().map(|(heading, rows)| (heading.map(|(title, _)| title), rows.len())).collect::<Vec<_>>(),
            [(None, 1), (Some("One"), 2), (Some("Two"), 0), (Some("Three"), 1)]
        );
        assert!(groups(&[]).is_empty());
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
        catalog.plugins = vec![
            plugin("Diagnostics", true, "loaded"),
            plugin("Questify", true, "loaded"),
            plugin("Translate", false, "disabled"),
        ];
        assert!(restart_notice(&catalog, true).is_none());
        catalog.plugins.push(plugin("Secure Messaging", true, "restart required"));
        catalog.plugins[2] = plugin("Translate", true, "restart required");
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
        catalog.plugins.clear();
        assert!(restart_notice(&catalog, false).is_none());
        catalog.themes[0].error = Some("Invalid theme".into());
        assert!(restart_notice(&catalog, true).is_none());
    }
}

/// Theme cards in a grid with this many columns.
const COLUMNS: usize = 2;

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
}

/// A theme's colours for its preview, each `0xRRGGBBAA`.
struct Preview {
    /// The server list, the sidebar, the chat and a raised surface.
    rail: u32,
    sidebar: u32,
    chat: u32,
    raised: u32,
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
                .and_then(|theme| theme.colors.get(token).copied())
                .or_else(|| crate::palette::base_color(token))
                .unwrap_or(fallback)
        };
        Self {
            rail: colour("background-base-lowest", 0x1213_17ff),
            sidebar: colour("background-base-lower", 0x1a1b_1eff),
            chat: colour("background-base-low", 0x2021_24ff),
            raised: colour("background-surface-high", 0x2c2d_32ff),
            accent: colour("background-brand", 0x5865_f2ff),
            text: colour("text-default", 0xdfe0_e2ff),
            muted: colour("text-muted", 0x9495_9cff),
        }
    }
}

/// `rgba` with its alpha scaled by `alpha`, as GPUI's `Hsla` bits.
fn faded(rgba: u32, alpha: f32) -> [u32; 4] {
    let [hue, saturation, lightness, own] = rgba_to_hsla(rgba);
    [hue, saturation, lightness, (f32::from_bits(own) * alpha).to_bits()]
}

impl Builders {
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
    /// `secret`.
    fn field(&self, key: &'static str, placeholder: &str, secret: bool, input: bool) -> Div {
        // Taffy's JustifyContent::FlexStart and AlignItems::Center.
        const START: u8 = 2;
        const CENTER: u8 = 4;
        const POSITION_ABSOLUTE: u8 = 1;
        /// The characters shown of a long text: its end, where it is typed.
        const SHOWN: usize = 64;
        let px = |pixels: f32| u64::from(pixels.to_bits()) << 32;
        let focused = super::field::is_focused(key);
        let text = super::field::text(key);
        let holder = self.column(0.0);
        self.set_edges(&holder, self.found.corner_radii, 8.0);
        self.outline(&holder, 1.0, if focused { tone::chosen() } else { hsla(0.0, 0.0, 0.5, 0.0) });
        let mut button = self.button(&format!("protonncord-field-{key}"), " ", Action::Focus { key, input });
        if let Some(offset) = self.full_width {
            button.write(offset, 1u8);
        }
        let holder = self.child_button(holder, button);
        // Over the button and as big as it; it has no hitbox, so the
        // button under it takes the mouse.
        let layer = self.row(0.0);
        self.set_style(&layer, self.found.position, POSITION_ABSOLUTE);
        // Top, right, bottom, left.
        self.set_style(&layer, self.found.inset, [px(0.0), px(14.0), px(0.0), px(14.0)]);
        self.set_style(&layer, self.found.justify_content, START);
        self.align(&layer, CENTER);
        let count = text.chars().count();
        let shown = match (secret, count) {
            (_, 0) => None,
            (true, count) => Some("•".repeat(count.min(32))),
            (false, count) if count > SHOWN => Some(format!("…{}", text.chars().skip(count - SHOWN + 1).collect::<String>())),
            (false, _) => Some(text),
        };
        let layer = match shown {
            Some(shown) => self.child(layer, self.words(&shown, "")),
            None => self.child(layer, self.small(placeholder)),
        };
        let layer = if focused { self.child(layer, self.bar(2.0, 18.0, hsla(0.0, 0.0, 0.95, 1.0))) } else { layer };
        self.child(holder, layer)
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
        const HEIGHT: f32 = 84.0;
        const RADIUS: f32 = 7.0;
        let px = |pixels: f32| u64::from(pixels.to_bits()) << 32;
        let frame = self.map(self.flex, self.div());
        self.size(&frame, None, Some(HEIGHT));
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
        let rail = [colours.accent, colours.raised, colours.raised]
            .into_iter()
            .fold(rail, |rail, colour| self.child(rail, self.bar(14.0, 14.0, faded(colour, 1.0))));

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
            let row = self.child(row, self.bar(18.0, 18.0, faded(colours.raised, 1.0)));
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

/// Whether there is something to put in front of them before it is on.
fn asks(plugin: &PluginReport) -> bool {
    needs_review(plugin) && !plugin.permissions.is_empty()
}

/// The line under a plugin's name: why it is not running if something went
/// wrong, or else what it is.
fn plugin_line(plugin: &PluginReport) -> String {
    match (&plugin.error, plugin.state) {
        (Some(error), "failed" | "faulted") => error.clone(),
        _ => plugin.description.clone(),
    }
}

/// What a plugin's card says of one that is not simply on or off, and the
/// colour it says it in.
fn plugin_flag(plugin: &PluginReport) -> Option<(&'static str, [u32; 4])> {
    match plugin.state {
        "faulted" | "failed" => Some(("Stopped", tone::problem())),
        "restart required" => Some(("Restart Discord", tone::waiting())),
        "needs approval" if !plugin.permissions.is_empty() => Some(("Needs approval", tone::waiting())),
        _ => None,
    }
}

/// What keeps a plugin that is switched on from running, for its page: in
/// a word or two, what went wrong where something did, and the colour it
/// is said in. Nothing of one that is simply on or off: its switch, on the
/// Plugins page, says that.
fn plugin_problem(plugin: &PluginReport) -> Option<(&'static str, String, [u32; 4])> {
    match plugin.state {
        "faulted" | "failed" => Some(("Stopped", plugin.error.clone().unwrap_or_default(), tone::problem())),
        "restart required" => Some(("Restart Discord to turn it on", String::new(), tone::waiting())),
        _ => None,
    }
}

/// The width a card's rows have for tags under their text.
const TAGS_WIDTH: f32 = 600.0;

/// A plugin in the list: its name and a line about it, then a word if it
/// is waiting or stopped, the way to its page and its switch.
fn plugin_row(ui: &Builders, plugin: &PluginReport) -> Div {
    let title = plugin_name(plugin);
    let Some(_) = &plugin.name else {
        let error = plugin.error.as_deref().unwrap_or("unknown error");
        let text = ui.words(&title, &format!("plugin.json: {error}"));
        ui.fill(&text);
        return ui.child(ui.child(ui.row(12.0), text), ui.tag("Broken", soft(tone::problem())));
    };
    let text = ui.words(&title, &plugin_line(plugin));
    ui.fill(&text);
    let row = ui.child(ui.row(12.0), text);
    let row = match plugin_flag(plugin) {
        Some((label, colour)) => ui.child(row, ui.tag(label, soft(colour))),
        None => row,
    };
    let button = ui.button(
        &format!("protonncord-plugin-settings-{}", plugin.id),
        "Settings",
        Action::Show(Page::Extension(intern(&plugin.id))),
    );
    let row = ui.child_button(row, button);
    ui.child(
        row,
        ui.toggle(
            &format!("protonncord-plugin-{}", plugin.id),
            plugin.enabled,
            Action::TogglePlugin {
                id: plugin.id.clone(),
            },
        ),
    )
}

/// `colour` as a background for words.
fn soft(colour: [u32; 4]) -> [u32; 4] {
    [colour[0], colour[1], colour[2], 0.22f32.to_bits()]
}

/// A row of plugin `plugin`'s settings page or composer menu.
/// A row of a plugin's page or menu. Where the plugin is not `running`, a
/// row's button is left out: there is nothing to press it for. Its
/// switches stay, and are kept for the plugin.
fn page_item(ui: &Builders, plugin: &'static str, channel: u64, item: &super::PageItem, running: bool) -> Div {
    use super::PageItem;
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
        PageItem::Text { title, subtitle } | PageItem::Section { title, subtitle } => ui.words(title, subtitle),
        PageItem::Button { title, subtitle, .. } if !running => ui.words(title, subtitle),
        PageItem::Button {
            id,
            title,
            subtitle,
            label,
        } => ui.action_row(
            &format!("{prefix}-{id}"),
            title,
            subtitle,
            label,
            action(id),
        ),
        PageItem::Switch {
            id,
            title,
            subtitle,
            checked,
        } => ui.switch(
            &format!("{prefix}-{id}"),
            title,
            subtitle,
            *checked,
            action(id),
        ),
        // With nobody to send them to, an input and a choice say what they
        // hold.
        PageItem::Input { title, subtitle, value, secret, .. } if !running => {
            ui.words(title, if value.is_empty() || *secret { subtitle } else { value })
        }
        PageItem::Choice { title, options, chosen, .. } if !running => {
            ui.words(title, options.get(*chosen).map_or("", String::as_str))
        }
        PageItem::Input { id, title, subtitle, secret, .. } => {
            let key = intern(&super::input_key(plugin, channel, id));
            let field = ui.field(key, if *secret { "Paste it here" } else { "" }, *secret, true);
            ui.child(ui.child(ui.column(8.0), ui.words(title, subtitle)), field)
        }
        PageItem::Choice { id, title, subtitle, options, chosen } => {
            let chips = options
                .iter()
                .enumerate()
                .map(|(index, option)| {
                    let action = Action::PluginChoice { plugin, channel, item: id.clone(), index: index as u8 };
                    (option.clone(), ui.chip(&format!("{prefix}-{id}-{index}"), option, index == *chosen, action))
                })
                .collect();
            ui.child(ui.child(ui.column(10.0), ui.words(title, subtitle)), ui.chip_lines(chips, TAGS_WIDTH))
        }
    }
}

/// Which plugins the Plugins page lists, by their switch.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Shown {
    #[default]
    All,
    On,
    Off,
}

/// What the Plugins page lists besides what is searched for.
struct Filter {
    shown: Shown,
    /// Only plugins with this tag.
    tag: Option<&'static str>,
}

static FILTER: Mutex<Filter> = Mutex::new(Filter { shown: Shown::All, tag: None });

/// The text fields of the Plugins and Themes pages.
const PLUGIN_SEARCH: &str = "plugins-search";
const THEME_SEARCH: &str = "themes-search";

/// The width of a page's content, for what is laid out in lines by hand.
const PAGE_WIDTH: f32 = 680.0;

/// Whether every word of `query` is in one of `texts`, ignoring case.
fn found_in(texts: &[&str], query: &str) -> bool {
    let texts: Vec<String> = texts.iter().map(|text| text.to_lowercase()).collect();
    query.to_lowercase().split_whitespace().all(|word| texts.iter().any(|text| text.contains(word)))
}

/// Whether the Plugins page lists `plugin`: it is what the filter shows,
/// and what is searched for is in its name, its line, its ID or its tags.
fn listed(plugin: &PluginReport, query: &str, filter: &Filter) -> bool {
    let switch = match filter.shown {
        Shown::All => true,
        Shown::On => plugin.enabled,
        Shown::Off => !plugin.enabled,
    };
    let tagged = filter.tag.is_none_or(|tag| plugin.tags.iter().any(|own| own == tag));
    let mut texts = vec![plugin.name.as_deref().unwrap_or(&plugin.id), plugin.description.as_str(), plugin.id.as_str()];
    texts.extend(plugin.tags.iter().map(String::as_str));
    switch && tagged && found_in(&texts, query)
}

/// The tags the plugins have, in Equicord's order.
fn tags_in_use(plugins: &[PluginReport]) -> Vec<&'static str> {
    crate::plugins::PLUGIN_TAGS
        .iter()
        .copied()
        .filter(|tag| plugins.iter().any(|plugin| plugin.tags.iter().any(|own| own == tag)))
        .collect()
}

fn plugins_page(ui: &Builders, root: Div, mut plugins: Vec<PluginReport>) -> Div {
    let root = ui.heading(root, "Plugins");
    // A stable order, so rows never trade places.
    plugins.sort_by_key(|plugin| plugin_name(plugin).to_lowercase());
    let search = ui.field(PLUGIN_SEARCH, "Search plugins", false, false);
    ui.fill(&search);
    let top = ui.child(ui.row(12.0), search);
    let folder = ui.button("protonncord-plugins-folder", "Open folder", Action::OpenFolder(Folder::Plugins));
    let root = ui.child(root, ui.child_button(top, folder));
    if plugins.is_empty() {
        return ui.child(root, ui.words("None installed", "Plugins dropped in their folder show up here."));
    }

    let (shown, tag) = {
        let filter = FILTER.lock().unwrap_or_else(PoisonError::into_inner);
        (filter.shown, filter.tag)
    };
    let filter = Filter { shown, tag };
    let query = super::field::text(PLUGIN_SEARCH);
    let readable = plugins.iter().filter(|plugin| plugin.name.is_some());
    let on = readable.clone().filter(|plugin| plugin.enabled).count();
    let count = readable.count();
    let switches = [(Shown::All, "All"), (Shown::On, "On"), (Shown::Off, "Off")].into_iter().fold(
        ui.map(ui.flex, ui.div()),
        |line, (choice, label)| {
            ui.gap(&line, 8.0);
            let id = format!("protonncord-plugins-{choice:?}");
            ui.child(line, ui.chip(&id, label, choice == shown, Action::ShowPlugins(choice)))
        },
    );
    let line = ui.child(ui.row(12.0), switches);
    let root = ui.child(root, ui.child(line, ui.words(&format!("{on} of {count} on"), "")));
    let tags = tags_in_use(&plugins)
        .into_iter()
        .map(|name| {
            let chip = ui.chip(&format!("protonncord-tag-{name}"), name, tag == Some(name), Action::Tag(name));
            (name.to_owned(), chip)
        })
        .collect();
    let root = ui.child(root, ui.chip_lines(tags, PAGE_WIDTH));

    let rows: Vec<Div> = plugins.iter().filter(|plugin| listed(plugin, &query, &filter)).map(|plugin| plugin_row(ui, plugin)).collect();
    if rows.is_empty() {
        let line = match (query.trim().is_empty(), tag) {
            (true, None) => "Change the filter above to see them.".to_owned(),
            (true, Some(tag)) => format!("None of them is tagged {tag} here."),
            (false, _) => format!("Nothing matches “{}”.", query.trim()),
        };
        return ui.child(root, ui.words("No plugins", &line));
    }
    ui.child(root, lined(ui, ui.card(), rows))
}

/// What a theme's card shows.
struct ThemeCard<'a> {
    /// The switch's element ID.
    id: &'a str,
    name: &'a str,
    /// The line under the name.
    line: &'a str,
    /// A tag under it: something about the theme worth knowing that does
    /// not stop it.
    note: Option<&'a str>,
    colours: Preview,
    active: bool,
    /// The theme could not be applied.
    broken: bool,
    /// What flipping the switch does.
    action: Action,
}

/// A theme: Phoenix in its colours, then its switch with a line about it.
/// Choosing it only changes the switch and the card's edge.
fn theme_card(ui: &Builders, theme: ThemeCard) -> Div {
    let ThemeCard {
        id,
        name,
        line,
        note,
        colours,
        active,
        broken,
        action,
    } = theme;
    // Taffy's AlignItems::FlexStart: the switch stays level with the name
    // however long the line under it runs.
    const START: u8 = 2;
    let card = ui.card();
    match (broken, active) {
        (true, _) => ui.outline(&card, 1.0, tone::problem()),
        (false, true) => ui.outline(&card, 1.0, tone::chosen()),
        (false, false) => {}
    }
    let card = ui.child(card, ui.preview(&colours));
    let text = ui.text(name, line);
    ui.fill(&text);
    let row = ui.row(12.0);
    ui.align(&row, START);
    let row = ui.child(row, text);
    let card = ui.child(card, ui.child(row, ui.toggle(id, active, action)));
    match note {
        Some(note) => ui.child(card, ui.child(ui.row(8.0), ui.tag(note, soft(tone::waiting())))),
        None => card,
    }
}

fn themes_page(ui: &Builders, root: Div, catalog: &super::Catalog) -> Div {
    let root = ui.heading(root, "Themes");
    let selected = catalog.selected_theme();
    let title = match selected {
        None => "Using Discord's own colours".to_owned(),
        Some(theme) => match crate::startup::palette_status() {
            Ok(()) => format!("Using {}", theme.name),
            Err(reason) => format!("{} selected. {reason}", theme.name),
        },
    };
    let search = ui.field(THEME_SEARCH, "Search themes", false, false);
    ui.fill(&search);
    let top = ui.child(ui.row(12.0), search);
    let folder = ui.button("protonncord-themes-folder", "Open folder", Action::OpenFolder(Folder::Themes));
    let root = ui.child(root, ui.child_button(top, folder));
    let root = ui.child(root, ui.words(&title, ""));
    let query = super::field::text(THEME_SEARCH);
    let mut cards = Vec::new();
    if found_in(&["Discord", "Default"], &query) {
        cards.push(theme_card(
        ui,
        ThemeCard {
            id: "protonncord-theme-default",
            name: "Discord",
            line: "Default",
            note: None,
            colours: Preview::of(None),
            active: selected.is_none(),
            broken: false,
            action: Action::DefaultTheme,
        },
    ));
    }
    let themes = catalog.themes.iter().filter(|theme| found_in(&[&theme.name, &theme.description, &theme.id], &query));
    cards.extend(themes.map(|theme| {
        let active = catalog.active_theme.as_deref() == Some(theme.id.as_str());
        // A theme that says nothing about itself still gets a line, so
        // every card has the same two.
        let about = match (theme.description.is_empty(), theme.colors.len()) {
            (false, _) => theme.description.clone(),
            (true, 1) => "1 colour".to_owned(),
            (true, count) => format!("{count} colours"),
        };
        // The image is only tried once the theme is chosen.
        let background = theme
            .background
            .as_ref()
            .and_then(|background| crate::backdrop::failure(&background.path));
        let line = match (&theme.error, background) {
            (Some(error), _) => format!("Couldn't apply: {error}"),
            (None, Some(error)) => format!("Couldn't show the background: {error}"),
            (None, None) => about,
        };
        let unknown = crate::palette::unknown_tokens(theme.colors.keys());
        let note = match (unknown.len(), theme.missing_fonts.as_slice()) {
            (1, _) => Some(format!("{} is not a Phoenix colour", unknown[0])),
            (0, []) => None,
            (0, [font]) => Some(format!("{font} is not installed")),
            (0, [first, ..]) => Some(format!("{first} and other fonts are not installed")),
            (count, _) => Some(format!("{count} colours Phoenix does not have")),
        };
        theme_card(
            ui,
            ThemeCard {
                id: &format!("protonncord-theme-{}", theme.id),
                name: &theme.name,
                line: &line,
                note: note.as_deref(),
                colours: Preview::of(Some(theme)),
                active,
                broken: theme.error.is_some() || line.starts_with("Couldn't"),
                action: Action::ToggleTheme {
                    id: theme.id.clone(),
                },
            },
        )
    }));
    if cards.is_empty() {
        return ui.child(root, ui.words("No themes", &format!("Nothing matches “{}”.", query.trim())));
    }
    ui.child(root, ui.grid(COLUMNS, 12.0, cards))
}

/// A plugin's rows in groups, each with the heading that starts it. Before
/// the first heading, controls and information each get a group of their
/// own.
type Group<'a> = (Option<(&'a str, &'a str)>, &'a [super::PageItem]);

fn groups(items: &[super::PageItem]) -> Vec<Group<'_>> {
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
                rows.iter().take_while(|item| !is_section(item) && is_text(item) == text).count()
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
    rows.into_iter().enumerate().fold(card, |card, (index, row)| {
        let card = if index > 0 { ui.child(card, ui.divider()) } else { card };
        ui.child(card, row)
    })
}

/// One thing a plugin asks to be allowed, with its switch: what it is, and
/// exactly what it is limited to where the plugin had to name that.
fn permission_row(ui: &Builders, plugin: &PluginReport, permission: &Permission) -> Div {
    let row = ui.switch(
        &format!("protonncord-permission-{}-{}", plugin.id, permission.key),
        permission.title,
        permission.detail,
        permission.allowed,
        Action::Permit {
            id: plugin.id.clone(),
            key: permission.key,
        },
    );
    if permission.items.is_empty() {
        return row;
    }
    ui.child(ui.child(ui.column(8.0), row), ui.tags(&permission.items, TAGS_WIDTH))
}

/// What turns on a plugin that is waiting for the user, above what it
/// asks for: it gets what is left switched on there.
fn review_card(ui: &Builders, plugin: &PluginReport) -> Div {
    let card = ui.card();
    ui.outline(&card, 1.0, tone::waiting());
    let text = ui.words(&format!("Turn on {}?", plugin_name(plugin)), "");
    ui.fill(&text);
    let row = ui.child(ui.row(8.0), text);
    let later = ui.button("protonncord-plugin-not-now", "Not now", Action::Show(Page::Plugins));
    let row = ui.child(row, ui.child_button(ui.map(ui.flex, ui.div()), later));
    let allow = ui.primary(
        "protonncord-plugin-allow",
        "Turn on",
        Action::Approve {
            id: plugin.id.clone(),
            shown: plugin.requested.clone(),
        },
    );
    ui.child(card, ui.child(row, ui.child_button(ui.map(ui.flex, ui.div()), allow)))
}

/// What keeps a plugin from running, in a card outlined in its colour.
fn problem_card(ui: &Builders, (title, line, colour): (&str, String, [u32; 4])) -> Div {
    let card = ui.card();
    ui.outline(&card, 1.0, colour);
    ui.child(card, ui.words(title, &line))
}

/// A plugin's own page: what it is beside the way back, its settings in
/// groups, and its permissions, each with a switch. The settings are the
/// ones it last published, whether or not it is running, so the page is
/// the same either way. Its switch is on the Plugins page; here there is
/// only the way to turn on one that waits for the user, and what stopped
/// one that stopped.
fn extension_page(ui: &Builders, root: Div, id: &'static str) -> Div {
    let (page, running) = match super::shown_page(id) {
        Some((page, running)) => (Some(page), running),
        None => (None, false),
    };
    let catalog = super::catalog();
    let plugin = catalog.plugins.iter().find(|plugin| plugin.id == id && plugin.name.is_some());
    let name = plugin.map(plugin_name).unwrap_or_else(|| id.to_owned());
    let about = plugin.map(|plugin| {
        let mut parts = Vec::new();
        if let Some(version) = &plugin.version {
            parts.push(format!("Version {version}"));
        }
        if !plugin.authors.is_empty() {
            let authors: Vec<&str> = plugin.authors.iter().map(String::as_str).collect();
            parts.push(format!("by {}", join(&authors)));
        }
        parts.join(" · ")
    });
    let (title, description) = match (&page, plugin) {
        (Some(page), _) => (page.title.clone(), page.description.clone()),
        (None, Some(plugin)) => (name, plugin.description.clone()),
        (None, None) => (name, "Not installed".to_owned()),
    };
    // The way back above everything, small, as a crumb.
    let back = ui.chip("protonncord-plugin-settings-back", "Back", false, Action::Show(Page::Plugins));
    let root = ui.child(root, ui.child(ui.map(ui.flex, ui.div()), back));
    // The name beside the plugin's own switch.
    let top = ui.heading(ui.row(16.0), &title);
    let top = match plugin {
        Some(plugin) => ui.child(
            top,
            ui.toggle(
                &format!("protonncord-plugin-page-{}", plugin.id),
                plugin.enabled,
                Action::TogglePlugin { id: plugin.id.clone() },
            ),
        ),
        None => top,
    };
    let root = ui.child(root, top);
    let about = ui.words(&description, &about.unwrap_or_default());
    let mut root = ui.child(root, about);
    let Some(plugin) = plugin else {
        return root;
    };
    if !plugin.tags.is_empty() {
        root = ui.child(root, ui.tags(&plugin.tags, TAGS_WIDTH));
    }
    if asks(plugin) {
        root = ui.child(root, review_card(ui, plugin));
    } else if let Some(problem) = plugin_problem(plugin) {
        root = ui.child(root, problem_card(ui, problem));
    }
    let items = page.map(|page| page.items).unwrap_or_default();
    for (heading, rows) in groups(&items) {
        let rows = rows.iter().map(|item| page_item(ui, id, 0, item, running)).collect();
        root = ui.child(root, section(ui, heading, rows));
    }
    // The keys it has, while it runs: what each does beside its chord.
    let shortcuts = crate::shortcuts::listed(id);
    if !shortcuts.is_empty() {
        let rows = shortcuts
            .iter()
            .map(|(keys, title)| {
                let words = ui.words(title, "");
                ui.fill(&words);
                ui.child(ui.child(ui.row(16.0), words), ui.tag(keys, hsla(0.0, 0.0, 0.5, 0.16)))
            })
            .collect();
        root = ui.child(root, section(ui, Some(("Shortcuts", "Pressed in Phoenix's window")), rows));
    }
    if plugin.permissions.is_empty() {
        return root;
    }
    // Under one heading, a card for each group of them: what it may do with
    // messages, with the account, with this PC.
    root = ui.heading(root, "Permissions");
    let mut groups: Vec<(&str, Vec<Div>)> = Vec::new();
    for permission in &plugin.permissions {
        let row = permission_row(ui, plugin, permission);
        match groups.last_mut() {
            Some((group, rows)) if *group == permission.group => rows.push(row),
            _ => groups.push((permission.group, vec![row])),
        }
    }
    groups.into_iter().fold(root, |root, (group, rows)| ui.child(root, section(ui, Some((group, "")), rows)))
}

/// What "Run checks" last found, until Discord closes.
static CHECKS: Mutex<Option<Vec<crate::plugins::Check>>> = Mutex::new(None);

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

/// The Developer page: this build, what it found in Phoenix, and the
/// host's own checks of what it gives plugins.
fn developer_page(ui: &Builders, root: Div) -> Div {
    use protoncord_phoenix_api::{ABI_MAJOR, ABI_MINOR};
    let root = ui.heading(root, "Developer");
    let hooks = crate::startup::hooks();
    let api = format!("Plugin API {ABI_MAJOR}.{ABI_MINOR}");
    let detail = match &hooks {
        Ok(found) => format!(
            "{api} · Phoenix prepared in {:.1} ms, {}",
            found.elapsed.as_secs_f64() * 1000.0,
            if found.cached { "from the cache" } else { "by a full search" }
        ),
        Err(_) => api,
    };
    let logs = ui.button("protonncord-developer-logs", "Open logs", Action::OpenFolder(Folder::Logs));
    let mut root = ui.child(root, ui.header(&format!("ProtonnCord {}", env!("CARGO_PKG_VERSION")), &detail, logs));

    match hooks {
        Ok(found) => {
            let missing = found.hooks.iter().filter(|(_, state)| matches!(state, Some(Err(_)))).count();
            let summary = match missing {
                0 => "Everything ProtonnCord changes in this Phoenix build was found.".to_owned(),
                count => format!(
                    "{count} of {} could not be found in this Phoenix build. What depends on them is off; the rest runs.",
                    found.hooks.len()
                ),
            };
            let named = |wanted: fn(&Option<Result<(), String>>) -> bool| -> Vec<String> {
                found.hooks.iter().filter(|(_, state)| wanted(state)).map(|(name, _)| (*name).to_owned()).collect()
            };
            // What went wrong first, each with its reason; the rest by name.
            let mut rows: Vec<Div> = found
                .hooks
                .iter()
                .filter_map(|(name, state)| match state {
                    Some(Err(error)) => Some(outcome_row(ui, name, error, "Unavailable", true)),
                    _ => None,
                })
                .collect();
            for (what, names) in [
                ("installed", named(|state| matches!(state, Some(Ok(()))))),
                ("not asked for at startup", named(Option::is_none)),
            ] {
                if !names.is_empty() {
                    rows.push(hooks_row(ui, what, &names));
                }
            }
            root = ui.child(root, section(ui, Some(("Phoenix hooks", &summary)), rows));
        }
        Err(error) => root = ui.child(root, problem_card(ui, ("Phoenix was not prepared", error, tone::problem()))),
    }

    let run = ui.button("protonncord-developer-checks", "Run checks", Action::RunChecks);
    let mut rows = vec![ui.header("Runtime checks", "Plugin storage, Windows encryption and the plugin sandbox", run)];
    let checks = CHECKS.lock().unwrap_or_else(PoisonError::into_inner).clone();
    for check in checks.iter().flatten() {
        rows.push(match &check.result {
            Ok(found) => outcome_row(ui, check.name, found, "Passed", false),
            Err(error) => outcome_row(ui, check.name, error, "Failed", true),
        });
    }
    ui.child(root, section(ui, Some(("Plugin runtime", "What the host gives every plugin, tried here without one.")), rows))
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
    let mut root = ui.column(20.0);

    if let Some(message) = restart_notice(&catalog, crate::startup::palette_deferred()) {
        let banner = ui.card();
        let mut border = [1u32; 5];
        border[1..].copy_from_slice(&hsla(0.11, 0.88, 0.46, 1.0));
        ui.set_style(&banner, ui.found.border_color, border);
        root = ui.child(root, ui.child(banner, ui.text("Restart required", &message)));
    }

    if let Some(version) = crate::update::ready() {
        let banner = ui.card();
        ui.outline(&banner, 1.0, tone::active());
        let restart = ui.primary("protonncord-update-restart", "Restart Discord", Action::Restart);
        let row = ui.header(&format!("ProtonnCord {version} is ready"), "Installs when Discord restarts", restart);
        root = ui.child(root, ui.child(banner, row));
    }

    if let Some(error) = action_error() {
        root = ui.child(root, ui.text("Settings action failed", &error));
    }

    root = match sidebar::selected().unwrap_or(Page::Plugins) {
        Page::Extension(id) => extension_page(ui, root, id),
        Page::Plugins => plugins_page(ui, root, catalog.plugins),
        Page::Themes => themes_page(ui, root, &catalog),
        Page::Developer => developer_page(ui, root),
    };

    ui.finish(root, output);
    true
}


/// How wide a composer menu's dialog is.
const MENU_WIDTH: f32 = 440.0;

/// About how tall `items` come out as a composer menu's dialog: where it
/// cannot scroll, this decides where the dialog goes.
fn menu_height(items: &[super::PageItem]) -> f32 {
    use super::PageItem;
    /// A row, and a second line under it where its words run past one.
    const ROW: f32 = 44.0;
    const WRAPPED: f32 = 18.0;
    const LINE: usize = 56;
    // The dialog's padding and its heading row.
    let mut height = 40.0 + 44.0;
    for (heading, rows) in groups(items) {
        height += 16.0 + if heading.is_some() { 32.0 } else { 0.0 };
        if rows.is_empty() {
            continue;
        }
        // The card's padding, its rows and the lines between them.
        height += 32.0 + 25.0 * (rows.len() - 1) as f32;
        height += rows
            .iter()
            .map(|row| match row {
                PageItem::Text { subtitle, .. }
                | PageItem::Section { subtitle, .. }
                | PageItem::Button { subtitle, .. }
                | PageItem::Switch { subtitle, .. } => {
                    ROW + if subtitle.chars().count() > LINE { WRAPPED } else { 0.0 }
                }
                // A field or a line of buttons under the words.
                PageItem::Input { subtitle, .. } | PageItem::Choice { subtitle, .. } => {
                    ROW + 48.0 + if subtitle.chars().count() > LINE { WRAPPED } else { 0.0 }
                }
            })
            .sum::<f32>();
    }
    height
}

/// Phoenix's composer with `plugin`'s menu for `channel` as a dialog: over
/// the middle of the conversation, the window dimmed behind it and the
/// mouse kept from what is under it. Taller than the window, it scrolls.
/// `false` when there is nothing to draw.
pub(crate) fn wrap_composer_panel(
    plugin: &str,
    channel: u64,
    menu: Option<&super::ExtensionPage>,
    composer: &mut [u8; 32],
    div_child_any: DivChildAny,
    output: *mut RawAnyElement,
) -> bool {
    const POSITION_RELATIVE: u8 = 0;
    const POSITION_ABSOLUTE: u8 = 1;
    // Taffy's AlignItems::Center, and JustifyContent's Center and FlexStart.
    const CENTER: u8 = 4;
    const START: u8 = 2;
    /// Further than any window reaches from its composer.
    const FAR: f32 = 8192.0;
    /// Kept clear above and below the dialog, so that its heading and
    /// Close stay below Phoenix's title bar.
    const MARGIN: f32 = 48.0;
    /// How far down the window Phoenix's title bar reaches.
    const TITLE_BAR: f32 = 32.0;
    /// The least a dialog is given, in a window hardly taller than that.
    const SHORTEST: f32 = 160.0;
    let Some(ui) = BUILDERS.get() else {
        return false;
    };
    let plugin_id = intern(plugin);
    // Nothing to show until the plugin has said what its menu holds.
    let Some(page) = menu else {
        return false;
    };
    let (title, subtitle, items) = (page.title.as_str(), page.description.as_str(), page.items.as_slice());
    // `Some(Definite(Absolute(Pixels)))`: the tags are zero, then the value.
    let px = |pixels: f32| u64::from(pixels.to_bits()) << 32;
    // An `Edges` is top, right, bottom, left.
    let (right, bottom, left) = (ui.found.inset + 8, ui.found.inset + 16, ui.found.inset + 24);

    let height = crate::window::client_height().unwrap_or(720.0);
    let panel = ui.column(16.0);
    ui.size(&panel, Some(MENU_WIDTH), None);
    // The heading and Close stay; the rows under them scroll in what the
    // window leaves the dialog.
    let mut rows = ui.column(16.0);
    let scrolls = ui.scroll(&rows, &format!("protonncord-composer-menu-{plugin}"));
    if scrolls {
        // A `SizeRefinement` is width, then height.
        ui.set_style(&panel, ui.found.max_size + 8, px((height - 2.0 * MARGIN).max(SHORTEST)));
    }
    ui.set_edges(&panel, ui.found.padding, 20.0);
    ui.set_edges(&panel, ui.found.corner_radii, 12.0);
    // Phoenix's raised surface, whole: a theme may have it let the
    // conversation through.
    let surface = super::colour("background-surface-high").unwrap_or(0x2c2d_32ff) | 0xff;
    ui.paint(&panel, rgba_to_hsla(surface));
    ui.outline(&panel, 1.0, hsla(0.0, 0.0, 0.5, 0.3));
    let close = ui.button(
        &format!("protonncord-composer-close-{plugin}"),
        "Close",
        Action::CloseMenu { plugin: plugin_id, channel },
    );
    let panel = ui.child(panel, ui.header(title, subtitle, close));
    for (heading, group) in groups(items) {
        let group = group.iter().map(|item| page_item(ui, plugin_id, channel, item, true)).collect();
        rows = ui.child(rows, section(ui, heading, group));
    }
    let panel = ui.child(panel, rows);

    let shade = ui.div();
    ui.set_style(&shade, ui.found.position, POSITION_ABSOLUTE);
    ui.set_style(&shade, ui.found.inset, [px(-FAR); 4]);
    ui.paint(&shade, hsla(0.0, 0.0, 0.0, 0.6));

    // As tall as the window and standing on the composer's foot, so its
    // middle is the window's; as wide as the composer, so the dialog is
    // over the conversation.
    let holder = ui.column(0.0);
    ui.set_style(&holder, ui.found.position, POSITION_ABSOLUTE);
    ui.set_style(&holder, left, px(0.0));
    ui.set_style(&holder, right, px(0.0));
    ui.set_style(&holder, bottom, px(0.0));
    ui.size(&holder, None, Some(height));
    ui.align(&holder, CENTER);
    if scrolls || menu_height(items) + 2.0 * MARGIN <= height {
        ui.set_style(&holder, ui.found.justify_content, CENTER);
    } else {
        ui.set_style(&holder, ui.found.justify_content, START);
        ui.set_style(&holder, ui.found.padding, [px(MARGIN), px(0.0), px(0.0), px(0.0)]);
    }
    // Under the dialog, the mouse is kept from the window: all of it but
    // Phoenix's title bar, which goes on moving the window.
    let guard = ui.div();
    ui.set_style(&guard, ui.found.position, POSITION_ABSOLUTE);
    ui.set_style(&guard, ui.found.inset, [px(TITLE_BAR), px(-FAR), px(-FAR), px(-FAR)]);
    ui.occlude(&guard);
    let holder = ui.child(ui.child(holder, guard), panel);

    // Both stand on the composer and take no room in it.
    let dialog = ui.div();
    ui.set_style(&dialog, ui.found.position, POSITION_ABSOLUTE);
    ui.set_style(&dialog, ui.found.inset, [px(0.0); 4]);
    let dialog = ui.child(ui.child(dialog, shade), holder);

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
