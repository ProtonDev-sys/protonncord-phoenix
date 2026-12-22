//! Where the things a page draws are in Phoenix's window.
//!
//! A page is made of elements Phoenix lays out, and nothing tells the host
//! where one ended up. But an element that takes the mouse is given a
//! hitbox as it is laid out, `Window::insert_hitbox(bounds, behavior)`, and
//! the behaviour is a byte of the element the host can write. So an element
//! the host wants placed carries a tag there, a value no behaviour has: the
//! hook on `insert_hitbox` notes the bounds that come with a tag and gives
//! Phoenix the usual behaviour in its place. The element's hitbox takes
//! nothing from what is under it.
//!
//! A place is where the thing was when Phoenix last laid it out. A page
//! that is no longer drawn leaves its places behind, so a place is only
//! asked about for a thing known to be on screen: a field that has the
//! keyboard, or one Phoenix has just said was clicked. Each time a thing is
//! laid out is counted as well, so a thing can be told to be on screen now:
//! Phoenix lays its window out again when a mouse button goes down on one
//! of its buttons, and what is laid out after the press is there.

use std::sync::{Mutex, OnceLock, PoisonError};

/// What a place is of.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum What<'a> {
    /// A text field, all of it.
    Field(&'a str),
    /// The text drawn in a field: from where its first character shown
    /// starts, as wide as what is shown of it.
    Text(&'a str),
    /// The options of a dropdown's open list: what of them is in view.
    Options(&'a str),
    /// The first option drawn of that list, which scrolls with it.
    FirstOption(&'a str),
    /// A slider's track, all of it.
    Slider(&'a str),
    /// One of Discord's dropdowns with a search, all of it.
    Dropdown(&'a str),
    /// The composer a plugin's menu stands on, all of it.
    Composer(&'a str),
    /// A plugin's composer menu, the dialog itself.
    Menu(&'a str),
    /// A row of cards that light under the mouse, by its number down the
    /// page.
    Cards(u16),
    /// An icon that does.
    Icon(&'a str),
}

/// Where a thing is in the window, in the pixels pages are laid out in.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Place {
    pub left: f32,
    pub top: f32,
    pub width: f32,
    pub height: f32,
    /// What its parents leave to be seen of the window there: left, top,
    /// width and height.
    pub seen: [f32; 4],
}

impl Place {
    /// Whether the point is on the thing, where it is not cut off.
    pub(crate) fn holds(&self, x: f32, y: f32) -> bool {
        let within = |from: f32, length: f32, at: f32| at >= from && at < from + length;
        within(self.left, self.width, x)
            && within(self.top, self.height, y)
            && within(self.seen[0], self.seen[2], x)
            && within(self.seen[1], self.seen[3], y)
    }
}

/// `HitboxBehavior::Normal`.
const NORMAL: u8 = 0;
/// The first value that is a tag; the behaviours are 0, 1 and 2.
const FIRST_TAG: u8 = 0x10;
const TAGS: usize = 0x100 - FIRST_TAG as usize;

/// What each tag is on, and where that was last laid out.
struct Tagged {
    slots: [Option<(What<'static>, Option<Place>)>; TAGS],
    /// When each was last laid out, by [`clock`].
    laid: [u64; TAGS],
    /// The slot given out next when a new thing is tagged.
    next: usize,
}

static TAGGED: Mutex<Tagged> = Mutex::new(Tagged { slots: [None; TAGS], laid: [0; TAGS], next: 0 });
/// How many times a tagged thing has been laid out.
static CLOCK: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// `Window::insert_hitbox(out, window, &bounds, behavior) -> out`.
type InsertHitbox = unsafe extern "C" fn(*mut u8, *mut u8, *const [f32; 4], u8) -> *mut u8;

static ORIGINAL: OnceLock<InsertHitbox> = OnceLock::new();
/// Told of a thing laid out somewhere it was not before.
static MOVED: Mutex<Vec<fn(What<'static>)>> = Mutex::new(Vec::new());

/// Where a `Hitbox` keeps what its parents leave to be seen, after its ID
/// and its bounds; the locator checked the layout.
const HITBOX_SEEN: usize = 0x18;

fn tagged() -> std::sync::MutexGuard<'static, Tagged> {
    TAGGED.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Whether things can be placed at all.
pub(crate) fn available() -> bool {
    ORIGINAL.get().is_some()
}

/// The tag for `what`, to be written where its element keeps its hitbox
/// behaviour. A thing keeps its tag while it is drawn; when every tag is
/// taken, the one given out longest ago is taken back.
pub(crate) fn tag(what: What<'static>) -> Option<u8> {
    if !available() {
        return None;
    }
    let mut tagged = tagged();
    let slot = match tagged.slots.iter().position(|slot| slot.is_some_and(|(held, _)| held == what)) {
        Some(slot) => slot,
        None => {
            let slot = tagged.next;
            tagged.next = (slot + 1) % TAGS;
            tagged.slots[slot] = Some((what, None));
            tagged.laid[slot] = 0;
            slot
        }
    };
    Some(FIRST_TAG + slot as u8)
}

/// Where `what` was last laid out.
pub(crate) fn place(what: What<'_>) -> Option<Place> {
    tagged().slots.iter().flatten().find(|(held, _)| *held == what).and_then(|(_, place)| *place)
}

/// Forgets where `what` was, until it is laid out again.
pub(crate) fn forget(what: What<'_>) {
    if let Some((_, place)) = tagged().slots.iter_mut().flatten().find(|(held, _)| *held == what) {
        *place = None;
    }
}

/// The count of things laid out so far: what [`laid_since`] is asked with.
pub(crate) fn clock() -> u64 {
    CLOCK.load(std::sync::atomic::Ordering::Acquire)
}

/// Whether `what` has been laid out since `clock` read `since`.
pub(crate) fn laid_since(what: What<'_>, since: u64) -> bool {
    let tagged = tagged();
    tagged.slots.iter().zip(tagged.laid).any(|(slot, laid)| slot.is_some_and(|(held, place)| held == what && place.is_some()) && laid > since)
}

/// Everything laid out since `clock` read `since` that holds the point.
pub(crate) fn laid_at(x: f32, y: f32, since: u64) -> Vec<(What<'static>, Place)> {
    let tagged = tagged();
    let laid = tagged.slots.iter().zip(tagged.laid).filter(|(_, laid)| *laid > since).filter_map(|(slot, _)| *slot);
    laid.filter_map(|(what, place)| place.filter(|place| place.holds(x, y)).map(|place| (what, place))).collect()
}

/// The slider whose track, where it was last laid out, holds the point.
pub(crate) fn slider_at(x: f32, y: f32) -> Option<&'static str> {
    tagged().slots.iter().flatten().find_map(|&(what, place)| match what {
        What::Slider(key) if place.is_some_and(|place| place.holds(x, y)) => Some(key),
        _ => None,
    })
}

/// The dropdown with a search that, where it was last laid out, holds the
/// point.
pub(crate) fn dropdown_at(x: f32, y: f32) -> Option<&'static str> {
    tagged().slots.iter().flatten().find_map(|&(what, place)| match what {
        What::Dropdown(key) if place.is_some_and(|place| place.holds(x, y)) => Some(key),
        _ => None,
    })
}

/// The text field that, where it was last laid out, holds the point.
pub(crate) fn field_at(x: f32, y: f32) -> Option<&'static str> {
    tagged().slots.iter().flatten().find_map(|&(what, place)| match what {
        What::Field(key) if place.is_some_and(|place| place.holds(x, y)) => Some(key),
        _ => None,
    })
}

/// Has `told` hear of every tagged thing laid out somewhere new, with
/// whoever else was asked to. It runs on Phoenix's UI thread, while
/// Phoenix lays a frame out.
pub(crate) fn watch(told: fn(What<'static>)) {
    let mut watching = MOVED.lock().unwrap_or_else(PoisonError::into_inner);
    if !watching.iter().any(|&known| std::ptr::fn_addr_eq(known, told)) {
        watching.push(told);
    }
}

/// Notes where the thing with `tag` is.
fn note(tag: u8, place: Place) {
    let moved = {
        let mut tagged = tagged();
        let slot = usize::from(tag - FIRST_TAG);
        tagged.laid[slot] = CLOCK.fetch_add(1, std::sync::atomic::Ordering::AcqRel) + 1;
        let Some((what, held)) = tagged.slots[slot].as_mut() else { return };
        let moved = *held != Some(place);
        *held = Some(place);
        moved.then_some(*what)
    };
    if let Some(what) = moved {
        let watching = MOVED.lock().unwrap_or_else(PoisonError::into_inner).clone();
        for told in watching {
            told(what);
        }
    }
}

unsafe extern "C" fn insert_hitbox(out: *mut u8, window: *mut u8, bounds: *const [f32; 4], behavior: u8) -> *mut u8 {
    // SAFETY: the hook is installed only once ORIGINAL is set.
    let original = unsafe { *ORIGINAL.get().unwrap_unchecked() };
    if behavior < FIRST_TAG {
        // SAFETY: Phoenix's own arguments, passed on.
        return unsafe { original(out, window, bounds, behavior) };
    }
    // SAFETY: Phoenix's own arguments, with the behaviour a tagged element
    // is to have.
    let hitbox = unsafe { original(out, window, bounds, NORMAL) };
    if !bounds.is_null() && !hitbox.is_null() {
        // SAFETY: the bounds Phoenix passed, and the hitbox it just made.
        let ([left, top, width, height], seen) =
            unsafe { (bounds.read_unaligned(), hitbox.add(HITBOX_SEEN).cast::<[f32; 4]>().read_unaligned()) };
        let _ = std::panic::catch_unwind(|| note(behavior, Place { left, top, width, height, seen }));
    }
    hitbox
}

/// Hooks `Window::insert_hitbox` at `function`.
///
/// # Safety
/// As for [`protoncord_hook::hook`]; the locator checked the function's
/// arguments and the hitbox it makes.
pub(super) unsafe fn install(patches: &mut super::Patches<'_>, function: usize) -> Result<(), String> {
    // SAFETY: forwarded from the caller.
    let trampoline = unsafe { patches.hook(function, protoncord_hook::detour!(insert_hitbox, 4))? };
    // SAFETY: the trampoline continues the function, with its signature.
    let original = unsafe { std::mem::transmute::<usize, InsertHitbox>(trampoline) };
    ORIGINAL.set(original).map_err(|_| "the hitbox hook was installed twice".to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_place_holds_what_is_on_it_and_in_view() {
        let place = Place { left: 100.0, top: 50.0, width: 200.0, height: 30.0, seen: [0.0, 60.0, 250.0, 400.0] };
        assert!(place.holds(120.0, 70.0));
        // Beside it, under it, and where its parents cut it off.
        assert!(!place.holds(99.0, 70.0));
        assert!(!place.holds(120.0, 80.0));
        assert!(!place.holds(120.0, 55.0));
        assert!(!place.holds(260.0, 70.0));
    }

    #[test]
    fn what_is_laid_out_after_a_moment_is_told_from_what_was_before() {
        // A slot of this test's own, as a tag given out would be.
        let what = What::Slider("placed-test-slider");
        let slot = TAGS - 1;
        tagged().slots[slot] = Some((what, None));
        let before = clock();
        assert!(!laid_since(what, before) && slider_at(20.0, 20.0) != Some("placed-test-slider"));
        note(FIRST_TAG + slot as u8, Place { left: 10.0, top: 10.0, width: 100.0, height: 20.0, seen: [0.0, 0.0, 500.0, 500.0] });
        assert!(laid_since(what, before) && !laid_since(what, clock()));
        assert_eq!(slider_at(20.0, 20.0), Some("placed-test-slider"));
        assert_eq!(slider_at(200.0, 20.0), None);
        forget(what);
        assert_eq!(place(what), None);
        tagged().slots[slot] = None;
    }
}
