//! The account-panel quest bar can be hidden locally by a plugin.

mod service;
mod tile;
pub(crate) use service::{View, ViewAction, configure, notify, publish, request, revoke, sound_file};
pub(crate) use tile::{ANCHOR as TILE_ANCHOR, TWEAK as TILE_TWEAK};

use crate::code::{self, Value};
use crate::{settings, sites::Site, window};
use iced_x86::{Code, Instruction, Mnemonic, OpKind, Register};
use protoncord_hook::{Image, Pattern};
use std::{
    collections::BTreeSet,
    ffi::c_void,
    sync::{
        Mutex, OnceLock, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
};

pub(crate) const ANCHOR: &[u8] = b"quest-bar-visibility";
pub(crate) const BOUNTY_ANCHOR: &[u8] = b"quest-bar-bounty-visibility";
pub(crate) const HOME_ANCHOR: &[u8] = b"QUESTS_ALL_QUESTS_HEADING";
/// Loaded by Quest Home's renderer and not by the quest list it also
/// draws, which loads the heading too. From 2.0.102034 the page around the
/// list (tabs, search, header) is drawn by its view's wrapper instead.
pub(crate) const HOME_TABS: &[u8] = b"quest-home-tabs";
/// The bytes of a GPUI `AnyElement`.
const ELEMENT: usize = 32;
/// Eight pushes, then a frame large enough for `__chkstk`. Its size changes
/// between builds (Quest Home 0x1618 bytes in 2208, 0x18A8 in 2498; the bar
/// 0x2C68 and 0x2948).
const PROLOGUE: Pattern = Pattern::new("55 41 57 41 56 41 55 41 54 56 57 53 B8 ?? ?? 00 00 E8");
/// Eight pushes and a smaller frame (0x7D8 bytes in 2208, 0x7E8 in 2498).
const BOUNTY_PROLOGUE: Pattern =
    Pattern::new("55 41 57 41 56 41 55 41 54 56 57 53 48 81 EC ?? ?? 00 00");

type Render = unsafe extern "C" fn(
    *mut settings::RawAnyElement,
    *mut c_void,
    *mut c_void,
    *mut c_void,
) -> *mut settings::RawAnyElement;
static ORIGINAL: OnceLock<Render> = OnceLock::new();
static BOUNTY: OnceLock<Render> = OnceLock::new();
static HOME: OnceLock<Render> = OnceLock::new();
static HIDDEN: AtomicBool = AtomicBool::new(false);
static OWNERS: Mutex<BTreeSet<u64>> = Mutex::new(BTreeSet::new());

pub(crate) fn find(anchors: &settings::Anchors, anchor: &[u8]) -> Site {
    let candidates = anchors.functions_loading(anchor);
    match candidates.as_slice() {
        [site] => Ok(*site),
        _ => Err("quest bar renderer was not found uniquely".into()),
    }
}

pub(crate) struct Plan {
    bar: usize,
    bounty: usize,
    home: Home,
}

/// Where Quest Home is drawn, and so where the host puts a plugin's page.
enum Home {
    /// Quest Home's renderer, `fn(out, state, window, cx)`, which its view's
    /// GPUI wrapper calls and wraps: every build until 2.0.102033.
    Renderer(usize),
    /// From 2.0.102034 the page is drawn around the quest list by that
    /// wrapper itself (until 2.0.102036), or by a function that returns the
    /// page's unwrapped `Div` to it (from 2.0.102041), so no function
    /// returns the page as an element.
    Wrapped(Wrapped),
}

/// Where Quest Home's view wrapper hands the finished page to
/// `wrap(out, &scope, page)`. `wrap` turns the page into an `AnyElement`
/// in `out` (with the scope that was current while it was drawn). The host
/// lets it, then swaps that element for the plugin's, still within the
/// scope, as the renderer's hook did.
struct Wrapped {
    /// The `call` of `wrap`.
    call: usize,
    /// Where `wrap` puts the element in `out`.
    element: usize,
    /// `drop_in_place::<AnyElement>`, for Discord's element.
    drop: usize,
}

impl Plan {
    /// Where Quest Home is taken over, as RVAs, for the offline tests.
    #[cfg(test)]
    pub(crate) fn describe_home(&self, base: usize) -> String {
        match &self.home {
            Home::Renderer(site) => format!("Quest Home renderer {:#x}", site - base),
            Home::Wrapped(wrapped) => format!(
                "Quest Home wrap call {:#x}, element +{:#x}, drop {:#x}",
                wrapped.call - base,
                wrapped.element,
                wrapped.drop - base
            ),
        }
    }
}

pub(crate) fn plan(image: &Image, site: &Site, bounty: &Site, home: &Site) -> Result<Plan, String> {
    let site = site.clone()?;
    let bounty = bounty.clone()?;
    let home = home.clone()?;
    if !image
        .read(site, PROLOGUE.span())
        .is_some_and(|bytes| PROLOGUE.matches(bytes))
        || code::loads_text(image, site, ANCHOR).is_none()
        || code::loads_text(image, site, b"quest-bar-visibility").is_none()
    {
        return Err("quest bar renderer changed".into());
    }
    if !image
        .read(bounty, BOUNTY_PROLOGUE.span())
        .is_some_and(|bytes| BOUNTY_PROLOGUE.matches(bytes))
        || code::loads_text(image, bounty, BOUNTY_ANCHOR).is_none()
    {
        return Err("bounty quest bar renderer changed".into());
    }
    let home = if is_home(image, home) {
        Home::Renderer(home)
    } else {
        Home::Wrapped(wrapped_at(image, home)?)
    };
    Ok(Plan {
        bar: site,
        bounty,
        home,
    })
}

fn is_home(image: &Image, site: usize) -> bool {
    image
        .read(site, PROLOGUE.span())
        .is_some_and(|bytes| PROLOGUE.matches(bytes))
        && code::loads_text(image, site, HOME_ANCHOR).is_some()
        && code::loads_text(image, site, HOME_TABS).is_some()
}

pub(crate) fn find_home(anchors: &settings::Anchors) -> Site {
    let headed = anchors.functions_loading(HOME_ANCHOR);
    let found: Vec<usize> = headed
        .iter()
        .copied()
        .filter(|&site| is_home(anchors.image, site))
        .collect();
    match found[..] {
        [site] => Ok(site),
        [] => find_page(anchors, &headed).map(|page| view_wrapper(anchors.image, page)),
        _ => Err("Quest Home renderer is unavailable".into()),
    }
}

/// From 2.0.102034: the one function that loads the tabs, does not load the
/// heading, and calls a function that does. That is Quest Home's page,
/// calling the quest list.
fn find_page(anchors: &settings::Anchors, headed: &[usize]) -> Site {
    let found: Vec<usize> = anchors
        .functions_loading(HOME_TABS)
        .into_iter()
        .filter(|site| !headed.contains(site))
        .filter(|&site| calls_list(anchors.image, site, headed))
        .collect();
    match found[..] {
        [site] => Ok(site),
        _ => Err("Quest Home renderer is unavailable".into()),
    }
}

/// Whether `page` calls one of `headed` directly.
fn calls_list(image: &Image, page: usize, headed: &[usize]) -> bool {
    code::call_targets(image, page).is_some_and(|targets| targets.iter().any(|target| headed.contains(target)))
}

/// The function that wraps Quest Home's page at `page`: the page itself
/// while its view's GPUI wrapper is inlined into it (2.0.102034 to
/// 2.0.102036), otherwise that wrapper, the page's one caller (from
/// 2.0.102041). Run while the call index is built: the plan, which checks
/// what this picked, cannot ask for callers cheaply.
fn view_wrapper(image: &Image, page: usize) -> usize {
    if wraps(image, page).is_ok() {
        return page;
    }
    let callers: BTreeSet<usize> = image
        .call_references(&[page])
        .into_iter()
        .filter_map(|(_, site)| image.function(site).map(|(start, _)| start))
        .collect();
    match callers.into_iter().collect::<Vec<_>>()[..] {
        [wrapper] if wraps(image, wrapper).is_ok() => wrapper,
        // The plan says why the page is not wrapped.
        _ => page,
    }
}

/// Whether `function` is Quest Home's page: it loads the tabs, does not
/// load the heading, and calls a function that does (the quest list).
fn is_page(image: &Image, function: usize) -> bool {
    code::loads_text(image, function, HOME_TABS).is_some()
        && code::loads_text(image, function, HOME_ANCHOR).is_none()
        && code::call_targets(image, function).is_some_and(|targets| {
            targets
                .iter()
                .any(|&target| code::loads_text(image, target, HOME_ANCHOR).is_some())
        })
}

/// Checks Quest Home's view wrapper at `wrapper` and finds where it wraps
/// the page (see [`Wrapped`]).
fn wrapped_at(image: &Image, wrapper: usize) -> Result<Wrapped, String> {
    let (call, element) = wraps(image, wrapper)?;
    let drop = element_drop(image, wrapper).ok_or("Quest Home's element drop was not found")?;
    Ok(Wrapped { call, element, drop })
}

/// The one call in `wrapper` that hands Quest Home's page to `wrap`, and
/// where `wrap` puts the element. `wrapper` is the page itself, with its
/// view's GPUI wrapper inlined into it, or that wrapper, calling the page.
fn wraps(image: &Image, wrapper: usize) -> Result<(usize, usize), String> {
    let changed = || "Quest Home renderer changed".to_owned();
    let body = code::function(image, wrapper).ok_or_else(changed)?;
    let calls = code::calls(&body);
    // The page is built in a slot of the wrapper's frame and handed over by
    // address, with the scope beside it. When the page is a function of its
    // own, the wrapper calls it once, with that slot for its result.
    let page = if is_page(image, wrapper) {
        None
    } else {
        let pages: Vec<&code::Call> = calls.iter().filter(|call| is_page(image, call.target)).collect();
        match pages[..] {
            [page] if matches!(page.args[0], Value::Frame(..)) => Some(page),
            _ => return Err(changed()),
        }
    };
    let mut wraps: Vec<(usize, usize)> = Vec::new();
    let mut checked = BTreeSet::new();
    for call in &calls {
        if !matches!((call.args[1], call.args[2]), (Value::Frame(..), Value::Frame(..))) || !checked.insert(call.target) {
            continue;
        }
        if let Some(element) = wrap_element(image, call.target) {
            wraps.extend(calls.iter().filter(|other| other.target == call.target).map(|other| (other.at, element)));
        }
    }
    let [(call, element)] = wraps[..] else {
        return Err(format!("Quest Home page is wrapped {} times", wraps.len()));
    };
    if let Some(page) = page {
        let given = calls.iter().find(|other| other.at == call).map(|other| other.args[2]);
        if call < page.at || given != Some(page.args[0]) {
            return Err("Quest Home's wrap is not given the page".into());
        }
    }
    Ok((call, element))
}

/// Where `wrap(out, &scope, page)` at `function` puts the page as an
/// `AnyElement` in `out`. It takes three arguments, keeps `out`
/// (`mov o, rcx`), turns the page (its `r8`) into an element in its own
/// frame through one call, copies the element's 32 bytes to `out` in two
/// 16-byte moves while it still holds `out`, and returns `out`.
fn wrap_element(image: &Image, function: usize) -> Option<usize> {
    if protoncord_hook::arguments::arguments(image, function)? > 3 {
        return None;
    }
    let body = code::function(image, function)?;
    if body.len() > 64 {
        return None;
    }
    let (keep, out) = body
        .iter()
        .enumerate()
        .find_map(|(index, instruction)| copies(instruction, Register::RCX).then(|| (index, instruction.op0_register())))?;
    let converts = body.iter().enumerate().filter(|(index, instruction)| {
        instruction.mnemonic() == Mnemonic::Call
            && instruction.op0_kind() == OpKind::NearBranch64
            && code::argument_in(&body, *index, Register::RDX) == Some(Register::R8)
    });
    let [(convert, _)] = converts.collect::<Vec<_>>()[..] else {
        return None;
    };
    let stores: Vec<usize> = body
        .iter()
        .enumerate()
        .skip(convert + 1)
        .filter(|(index, instruction)| {
            instruction.op0_kind() == OpKind::Memory
                && instruction.op1_kind() == OpKind::Register
                && instruction.op1_register().is_xmm()
                && instruction.memory_size().size() == 16
                && code::last_write(&body, *index, out) == Some(keep)
        })
        .filter_map(|(_, instruction)| code::displacement(instruction, out))
        .collect();
    let element = stores.iter().copied().min()?;
    let mut sorted = stores.clone();
    sorted.sort_unstable();
    if sorted != [element, element + ELEMENT / 2] {
        return None;
    }
    // `mov rax, out`, and nothing written to rax before the return.
    let returns = body.iter().enumerate().any(|(index, instruction)| {
        copies(instruction, out)
            && instruction.op0_register() == Register::RAX
            && code::last_write(&body, index, out) == Some(keep)
            && body[index + 1..]
                .iter()
                .find(|next| next.flow_control() != iced_x86::FlowControl::Next || writes_rax(next))
                .is_some_and(|next| next.flow_control() == iced_x86::FlowControl::Return)
    });
    returns.then_some(element)
}

/// Whether `instruction` copies the 64-bit register `from` to another
/// (`mov r64, from`, in either encoding).
fn copies(instruction: &Instruction, from: Register) -> bool {
    instruction.mnemonic() == Mnemonic::Mov
        && instruction.op0_kind() == OpKind::Register
        && instruction.op1_kind() == OpKind::Register
        && instruction.op0_register().is_gpr64()
        && instruction.op1_register() == from
}

fn writes_rax(instruction: &Instruction) -> bool {
    use iced_x86::{InstructionInfoFactory, OpAccess};
    InstructionInfoFactory::new().info(instruction).used_registers().iter().any(|used| {
        used.register().full_register() == Register::RAX
            && matches!(used.access(), OpAccess::Write | OpAccess::ReadWrite | OpAccess::CondWrite | OpAccess::ReadCondWrite)
    })
}

/// Discord's drop of an `AnyElement`, from the render closure that calls
/// the view's wrapper at `wrapper` (its one caller). That closure puts the
/// element it gets into its result, dropping the one already there first:
/// `cmp qword ptr [slot], 0; je over; ...; call drop; over:`, then the 32
/// bytes stored at `[slot]` and `[slot + 16]`. The drop releases the
/// reference count the element holds first.
fn element_drop(image: &Image, wrapper: usize) -> Option<usize> {
    let callers: BTreeSet<usize> = image
        .call_references(&[wrapper])
        .into_iter()
        .filter_map(|(_, site)| image.function(site).map(|(start, _)| start))
        .collect();
    let [closure] = callers.into_iter().collect::<Vec<_>>()[..] else {
        return None;
    };
    let body = code::function(image, closure)?;
    let call = body
        .iter()
        .position(|instruction| instruction.mnemonic() == Mnemonic::Call && instruction.near_branch_target() == wrapper as u64)?;
    let test = (call + 1..body.len().saturating_sub(1)).find(|&index| {
        let instruction = &body[index];
        instruction.code() == Code::Cmp_rm64_imm8
            && instruction.op0_kind() == OpKind::Memory
            && instruction.memory_index() == Register::None
            && instruction.memory_displacement64() == 0
            && instruction.immediate(1) == 0
    })?;
    let jump = &body[test + 1];
    let over = jump.near_branch_target();
    if jump.mnemonic() != Mnemonic::Je || over <= jump.ip() {
        return None;
    }
    let drops: Vec<usize> = body[test + 2..]
        .iter()
        .take_while(|instruction| instruction.ip() < over)
        .filter(|instruction| instruction.mnemonic() == Mnemonic::Call)
        .map(|instruction| (instruction.op0_kind() == OpKind::NearBranch64).then(|| instruction.near_branch64() as usize))
        .collect::<Option<_>>()?;
    let [drop] = drops[..] else { return None };
    let at = body.iter().position(|instruction| instruction.ip() == over)?;
    let stored: BTreeSet<(Register, usize)> = body[at..]
        .iter()
        .take(8)
        .filter(|instruction| {
            instruction.op0_kind() == OpKind::Memory
                && instruction.op1_kind() == OpKind::Register
                && instruction.op1_register().is_xmm()
                && instruction.memory_index() == Register::None
        })
        .map(|instruction| (instruction.memory_base(), instruction.memory_displacement64() as usize))
        .collect();
    // Stored through the register the slot was tested through.
    let slot = body[test].memory_base();
    let whole = stored == BTreeSet::from([(slot, 0), (slot, ELEMENT / 2)]);
    (whole && releases_count(image, drop)).then_some(drop)
}

/// Whether `function` releases a reference count it is given the holder of
/// among its first instructions: `mov r, [rcx]`, then `dec qword ptr [r]`.
fn releases_count(image: &Image, function: usize) -> bool {
    let Some(body) = code::function(image, function) else {
        return false;
    };
    body.iter().enumerate().take(12).any(|(index, instruction)| {
        instruction.code() == Code::Dec_rm64
            && instruction.op0_kind() == OpKind::Memory
            && instruction.memory_index() == Register::None
            && instruction.memory_displacement64() == 0
            && code::last_write(&body, index, instruction.memory_base()).is_some_and(|load| loads_holder(&body, load))
    })
}

/// Whether `body[index]` is `mov r, [rcx]`, with `rcx` still the argument.
fn loads_holder(body: &[Instruction], index: usize) -> bool {
    let load = &body[index];
    load.code() == Code::Mov_r64_rm64
        && load.op1_kind() == OpKind::Memory
        && load.memory_index() == Register::None
        && load.memory_displacement64() == 0
        && code::argument_in(body, index, load.memory_base()) == Some(Register::RCX)
}

pub(crate) unsafe fn install(image: &Image, plan: Plan) -> Result<(), String> {
    // SAFETY: the plan checked the two four-argument quest bar builders.
    unsafe {
        let original = protoncord_hook::hook(image, plan.bar, protoncord_hook::detour!(render, 4))?;
        let _ = ORIGINAL.set(std::mem::transmute::<usize, Render>(original));
        let original =
            protoncord_hook::hook(image, plan.bounty, protoncord_hook::detour!(render_bounty, 4))?;
        let _ = BOUNTY.set(std::mem::transmute::<usize, Render>(original));
        match plan.home {
            Home::Renderer(home) => {
                let original = protoncord_hook::hook(image, home, protoncord_hook::detour!(render_home, 4))?;
                let _ = HOME.set(std::mem::transmute::<usize, Render>(original));
            }
            Home::Wrapped(wrapped) => {
                // The plan checked that the call passes on what `wrap` takes,
                // three arguments, as `wrap_home` does.
                let wrap = image.call_target(wrapped.call).ok_or("Quest Home's wrap is not a direct call")?;
                let _ = WRAP.set(Wrap {
                    function: std::mem::transmute::<usize, WrapFn>(wrap),
                    element: wrapped.element,
                    drop: std::mem::transmute::<usize, DropElement>(wrapped.drop),
                });
                let detour: WrapFn = wrap_home;
                let redirected = protoncord_hook::hook::redirect_call(image, wrapped.call, detour as usize)?;
                if redirected != wrap {
                    return Err("Quest Home's wrap changed while it was redirected".into());
                }
            }
        }
    }
    Ok(())
}

type WrapFn = unsafe extern "C" fn(*mut u8, *mut c_void, *mut c_void) -> *mut u8;
type DropElement = unsafe extern "C" fn(*mut settings::RawAnyElement);

/// See [`Wrapped`].
struct Wrap {
    function: WrapFn,
    element: usize,
    drop: DropElement,
}

static WRAP: OnceLock<Wrap> = OnceLock::new();

/// Room for one `AnyElement`.
#[repr(C, align(16))]
struct Element([u8; ELEMENT]);

unsafe extern "C" fn wrap_home(out: *mut u8, scope: *mut c_void, page: *mut c_void) -> *mut u8 {
    let Some(wrap) = WRAP.get() else {
        return out;
    };
    // SAFETY: the arguments are forwarded to the call it took the place of.
    let out = unsafe { (wrap.function)(out, scope, page) };
    if out.is_null() {
        return out;
    }
    let mut ours = Element([0; ELEMENT]);
    let slot = ours.0.as_mut_ptr().cast::<c_void>();
    if std::panic::catch_unwind(|| service::render_home(slot)).unwrap_or(false) {
        // SAFETY: `wrap` put Discord's page there as an `AnyElement`, which
        // is dropped as Discord drops one; the plugin's takes its place.
        unsafe {
            let element = out.add(wrap.element);
            (wrap.drop)(element.cast());
            std::ptr::copy_nonoverlapping(ours.0.as_ptr(), element, ELEMENT);
        }
    }
    out
}

pub(crate) fn set_hidden(owner: u64, hidden: bool) {
    let mut owners = OWNERS.lock().unwrap_or_else(PoisonError::into_inner);
    if hidden {
        owners.insert(owner);
    } else {
        owners.remove(&owner);
    }
    let hidden = !owners.is_empty();
    let changed = HIDDEN.swap(hidden, Ordering::AcqRel) != hidden;
    drop(owners);
    if changed {
        window::refresh();
    }
}

unsafe extern "C" fn render(
    out: *mut settings::RawAnyElement,
    state: *mut c_void,
    window: *mut c_void,
    context: *mut c_void,
) -> *mut settings::RawAnyElement {
    if hide(out) {
        return out;
    }
    unsafe { ORIGINAL.get().expect("quest bar original")(out, state, window, context) }
}

unsafe extern "C" fn render_bounty(
    out: *mut settings::RawAnyElement,
    state: *mut c_void,
    window: *mut c_void,
    context: *mut c_void,
) -> *mut settings::RawAnyElement {
    if hide(out) {
        return out;
    }
    unsafe { BOUNTY.get().expect("bounty quest bar original")(out, state, window, context) }
}

fn hide(out: *mut settings::RawAnyElement) -> bool {
    HIDDEN.load(Ordering::Acquire)
        && std::panic::catch_unwind(|| settings::empty_element(out)).unwrap_or(false)
}

unsafe extern "C" fn render_home(
    out: *mut settings::RawAnyElement,
    state: *mut c_void,
    window: *mut c_void,
    context: *mut c_void,
) -> *mut settings::RawAnyElement {
    if std::panic::catch_unwind(|| service::render_home(out.cast())).unwrap_or(false) {
        return out;
    }
    unsafe { HOME.get().expect("Quest Home original")(out, state, window, context) }
}
