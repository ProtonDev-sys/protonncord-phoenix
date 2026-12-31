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
/// Eight pushes, then a frame large enough for `__chkstk`. Used by
/// Quest Home's pre-2.0.102034 renderer (0x1618 bytes in 2208, 0x18A8 in
/// 2498).
const PROLOGUE: Pattern = Pattern::new("55 41 57 41 56 41 55 41 54 56 57 53 B8 ?? ?? 00 00 E8");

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

/// Finds the GPUI `Render::render(out, self, window, cx) -> out` method for
/// a quest bar view, starting from the one function that loads `anchor` and
/// walking up callers (at most two hops) when visibility or preparation is
/// split into helpers (from 2.0.102228, where both bars render through
/// Leyline and keep their visibility string in a prepare/animation helper).
pub(crate) fn find(anchors: &settings::Anchors, anchor: &[u8]) -> Site {
    let candidates = anchors.functions_loading(anchor);
    let [loader] = candidates.as_slice() else {
        return Err("quest bar renderer was not found uniquely".into());
    };
    let mut frontier = vec![*loader];
    let mut seen = BTreeSet::from([*loader]);
    for _ in 0..=2 {
        let renderers: Vec<usize> = frontier
            .iter()
            .copied()
            .filter(|&func| is_view_render(anchors.image, func))
            .collect();
        match renderers.as_slice() {
            [site] => return Ok(*site),
            [] => {}
            _ => return Err("quest bar renderer was not found uniquely".into()),
        }
        let next: Vec<usize> = anchors
            .image
            .call_references(&frontier)
            .into_iter()
            .filter_map(|(_, site)| anchors.image.function(site).map(|(start, _)| start))
            .filter(|start| seen.insert(*start))
            .collect();
        if next.is_empty() {
            break;
        }
        frontier = next;
    }
    Err("quest bar renderer was not found uniquely".into())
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
    /// page's unwrapped `Div` to it (from 2.0.102041; in `rax` since a `Div`
    /// is one pointer, in 2.0.102306), so no function returns the page as an
    /// element.
    Wrapped(Wrapped),
}

/// Where Quest Home's view wrapper hands the finished page to
/// `wrap(out, &scope, page)`. `wrap` turns the page into an `AnyElement`
/// in `out` (with the scope that was current while it was drawn). The host
/// lets it, then swaps that element for the plugin's, still within the
/// scope, as the renderer's hook did. The page is the `Div`'s address, or
/// in 2.0.102306 the `Div` itself, one pointer: the host only hands it on.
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
    if !is_view_render(image, site) || !reaches_text(image, site, ANCHOR, 2) {
        return Err("quest bar renderer changed".into());
    }
    if site == bounty || !is_view_render(image, bounty) || !reaches_text(image, bounty, BOUNTY_ANCHOR, 2) {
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

/// Whether `function` loads `text` directly, or calls a function that does
/// within `depth` hops.
fn reaches_text(image: &Image, function: usize, text: &[u8], depth: usize) -> bool {
    let mut frontier = vec![function];
    let mut seen = BTreeSet::from([function]);
    for hop in 0..=depth {
        if frontier.iter().any(|&func| code::loads_text(image, func, text).is_some()) {
            return true;
        }
        if hop == depth {
            break;
        }
        let mut next = Vec::new();
        for func in frontier {
            let Some(targets) = code::call_targets(image, func) else { continue };
            for target in targets {
                if seen.insert(target) {
                    next.push(target);
                }
            }
        }
        if next.is_empty() {
            break;
        }
        frontier = next;
    }
    false
}

/// Whether `function` is a GPUI `Render::render(out, self, window, cx) -> out`
/// implementation that writes an `AnyElement` directly into `out`:
/// it takes at most four arguments, has one or more callers, and every caller
/// is a GPUI view render closure that passes frame slots for `out` and `cx`,
/// moves the 32-byte `AnyElement` out of `out` (either via
/// `<AnyElement as IntoElement>::into_any_element` or inline), drops the
/// previous `Option<AnyElement>`, and stores the 32-byte element into the
/// result slot.
fn is_view_render(image: &Image, function: usize) -> bool {
    if protoncord_hook::arguments::arguments(image, function).is_none_or(|takes| takes > 4) {
        return false;
    }
    let callers: BTreeSet<usize> = image
        .call_references(&[function])
        .into_iter()
        .filter_map(|(_, site)| image.function(site).map(|(start, _)| start))
        .collect();
    !callers.is_empty() && callers.iter().all(|&closure| is_render_closure(image, closure, function))
}

fn is_render_closure(image: &Image, closure: usize, function: usize) -> bool {
    let Some(body) = code::function(image, closure) else {
        return false;
    };
    let calls = code::calls(&body);
    let render_calls: Vec<(usize, &code::Call)> = calls
        .iter()
        .enumerate()
        .filter(|(_, call)| call.target == function)
        .collect();
    let [(call_idx, render_call)] = render_calls[..] else {
        return false;
    };
    let (Value::Frame(base, out_slot), Value::Frame(cx_base, _)) = (render_call.args[0], render_call.args[3]) else {
        return false;
    };
    if base != cx_base {
        return false;
    }
    let Some(call_pos) = body.iter().position(|ins| ins.ip() as usize == render_call.at) else {
        return false;
    };
    // Either GPUI calls `<AnyElement as IntoElement>::into_any_element` on
    // `out` right after `render`, or it inlines the 32-byte XMM copy.
    let dst_slot = match calls.get(call_idx + 1) {
        Some(next)
            if matches!(next.args[0], Value::Frame(dst_base, _) if dst_base == base)
                && next.args[1] == Value::Frame(base, out_slot) =>
        {
            if !copies_element(image, next.target) {
                return false;
            }
            let Value::Frame(_, dst) = next.args[0] else { unreachable!() };
            dst
        }
        _ => out_slot,
    };
    let loaded: BTreeSet<i64> = body[call_pos + 1..]
        .iter()
        .filter(|ins| {
            ins.op0_kind() == OpKind::Register
                && ins.op0_register().is_xmm()
                && ins.op1_kind() == OpKind::Memory
                && ins.memory_base() == base
                && ins.memory_index() == Register::None
                && ins.memory_size().size() == 16
        })
        .map(|ins| ins.memory_displacement64() as i64)
        .collect();
    if !loaded.contains(&dst_slot) || !loaded.contains(&(dst_slot + (ELEMENT / 2) as i64)) {
        return false;
    }
    if element_drop_in(image, &body, call_pos).is_some() {
        return true;
    }
    // Before 2.0.101652, `drop_in_place::<Option<AnyElement>>` is called out
    // of line (`cmp qword ptr [rcx], 0; jne drop; ret`), followed by the
    // two 16-byte XMM stores into the result slot.
    let Some(drop_call) = calls[call_idx + 1..]
        .iter()
        .find(|call| drops_optional_element(image, call.target))
    else {
        return false;
    };
    let Some(drop_pos) = body.iter().position(|ins| ins.ip() as usize == drop_call.at) else {
        return false;
    };
    let mut stored: BTreeSet<(Register, usize)> = BTreeSet::new();
    for ins in body[drop_pos + 1..].iter().take(12) {
        if ins.op0_kind() == OpKind::Memory
            && ins.op1_kind() == OpKind::Register
            && ins.op1_register().is_xmm()
            && ins.memory_size().size() == 16
            && ins.memory_index() == Register::None
            && !matches!(ins.memory_base(), Register::None | Register::RBP | Register::RSP | Register::RIP)
        {
            stored.insert((ins.memory_base(), ins.memory_displacement64() as usize));
        }
    }
    stored
        .iter()
        .any(|&(reg, off)| off == 0 && stored.contains(&(reg, ELEMENT / 2)))
}

/// Whether `function` is an out-of-line `drop_in_place::<Option<AnyElement>>`
/// check (before 2.0.101652): `cmp qword ptr [rcx], 0; jne drop; ret`.
fn drops_optional_element(image: &Image, function: usize) -> bool {
    let Some(bytes) = image.read(function, 24) else {
        return false;
    };
    let insns: Vec<_> = code::instructions(bytes, function).take(4).collect();
    let [test, branch, ret, ..] = insns.as_slice() else {
        return false;
    };
    test.code() == Code::Cmp_rm64_imm8
        && test.op0_kind() == OpKind::Memory
        && test.memory_base() == Register::RCX
        && test.memory_index() == Register::None
        && test.memory_displacement64() == 0
        && test.immediate(1) == 0
        && branch.mnemonic() == Mnemonic::Jne
        && branch.op0_kind() == OpKind::NearBranch64
        && ret.flow_control() == iced_x86::FlowControl::Return
}

/// Whether `function` is `<AnyElement as IntoElement>::into_any_element`:
/// copies 32 bytes from `[rdx]` to `[rcx]` in two 16-byte XMM moves and
/// returns `rcx`, with no calls. It is a leaf function on Win64 (no unwind
/// entry), so it is decoded directly up to `ret`. Proves `render` already
/// wrote an `AnyElement` into `out` rather than an unwrapped `Div` or state
/// enum.
fn copies_element(image: &Image, function: usize) -> bool {
    let Some(bytes) = image.read(function, 64) else {
        return false;
    };
    let mut body = Vec::new();
    for ins in code::instructions(bytes, function) {
        let done = ins.flow_control() == iced_x86::FlowControl::Return;
        body.push(ins);
        if done {
            break;
        }
        if body.len() >= 16 {
            return false;
        }
    }
    if !body
        .last()
        .is_some_and(|ins| ins.flow_control() == iced_x86::FlowControl::Return)
        || body.iter().any(|ins| ins.mnemonic() == Mnemonic::Call)
    {
        return false;
    }
    let mut reads = BTreeSet::new();
    let mut writes = BTreeSet::new();
    let mut returns_rcx = false;
    for ins in body.iter() {
        if ins.op0_kind() == OpKind::Register
            && ins.op0_register().is_xmm()
            && ins.op1_kind() == OpKind::Memory
            && ins.memory_size().size() == 16
            && let Some(disp) = code::displacement(ins, Register::RDX)
        {
            reads.insert(disp);
        }
        if ins.op0_kind() == OpKind::Memory
            && ins.op1_kind() == OpKind::Register
            && ins.op1_register().is_xmm()
            && ins.memory_size().size() == 16
            && let Some(disp) = code::displacement(ins, Register::RCX)
        {
            writes.insert(disp);
        }
        if copies(ins, Register::RCX) && ins.op0_register() == Register::RAX {
            returns_rcx = true;
        }
    }
    let both = BTreeSet::from([0, ELEMENT / 2]);
    returns_rcx && reads == both && writes == both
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
/// heading, and calls the quest list, which loads the heading itself or
/// calls what does (see [`calls_list`]). That is Quest Home's page.
fn find_page(anchors: &settings::Anchors, headed: &[usize]) -> Site {
    let found: Vec<usize> = anchors
        .functions_loading(HOME_TABS)
        .into_iter()
        .filter(|site| !headed.contains(site))
        .filter(|&site| calls_list(anchors.image, site, |target| headed.contains(&target)))
        .collect();
    match found[..] {
        [site] => Ok(site),
        _ => Err("Quest Home renderer is unavailable".into()),
    }
}

/// Whether `page` calls the quest list: a function that is `headed` (it
/// loads the heading), or, since 2.0.102306 draws the list's parts in
/// functions of their own, one that calls such a function.
fn calls_list(image: &Image, page: usize, headed: impl Fn(usize) -> bool) -> bool {
    let Some(targets) = code::call_targets(image, page) else { return false };
    let targets: BTreeSet<usize> = targets.into_iter().collect();
    targets.iter().any(|&target| headed(target))
        || targets
            .iter()
            .filter_map(|&target| code::call_targets(image, target))
            .any(|inner| inner.into_iter().any(&headed))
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
/// load the heading, and calls the quest list, which does (see
/// [`calls_list`]).
fn is_page(image: &Image, function: usize) -> bool {
    code::loads_text(image, function, HOME_TABS).is_some()
        && code::loads_text(image, function, HOME_ANCHOR).is_none()
        && calls_list(image, function, |target| code::loads_text(image, target, HOME_ANCHOR).is_some())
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
    // own, the wrapper calls it once, with that slot for its result, or
    // (2.0.102306) hands over the `Div` it returns.
    let page = if is_page(image, wrapper) {
        None
    } else {
        let pages: Vec<&code::Call> = calls.iter().filter(|call| is_page(image, call.target)).collect();
        let [page] = pages[..] else { return Err(changed()) };
        Some(page)
    };
    let given_page = |call: &code::Call| page.is_some_and(|page| hands_over(&body, page, call));
    let mut wraps: Vec<(usize, usize)> = Vec::new();
    let mut checked = BTreeSet::new();
    for call in &calls {
        if !matches!(call.args[1], Value::Frame(..))
            || !(matches!(call.args[2], Value::Frame(..)) || given_page(call))
            || !checked.insert(call.target)
        {
            continue;
        }
        if let Some(element) = wrap_element(image, call.target) {
            wraps.extend(calls.iter().filter(|other| other.target == call.target).map(|other| (other.at, element)));
        }
    }
    let [(call, element)] = wraps[..] else {
        return Err(format!("Quest Home page is wrapped {} times", wraps.len()));
    };
    if page.is_some() && !calls.iter().any(|other| other.at == call && given_page(other)) {
        return Err("Quest Home's wrap is not given the page".into());
    }
    Ok((call, element))
}

/// Whether `call` is given what `page` drew as its third argument: the frame
/// slot `page` was given for its result, or, where a `Div` is one pointer,
/// what `page` returned (`mov r8, rax`, with `rax` still `page`'s).
fn hands_over(body: &[Instruction], page: &code::Call, call: &code::Call) -> bool {
    if call.at <= page.at {
        return false;
    }
    if matches!(page.args[0], Value::Frame(..)) && call.args[2] == page.args[0] {
        return true;
    }
    let index = |at: usize| body.iter().position(|instruction| instruction.ip() as usize == at);
    let (Some(drawn), Some(handed)) = (index(page.at), index(call.at)) else { return false };
    code::last_write(body, handed, Register::R8).is_some_and(|given| {
        copies(&body[given], Register::RAX) && code::last_write(body, given, Register::RAX) == Some(drawn)
    })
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
    element_drop_in(image, &body, call)
}

fn element_drop_in(image: &Image, body: &[Instruction], call: usize) -> Option<usize> {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plans_the_quest_bars_on_every_windows_build() {
        for exe in crate::windows_builds() {
            let image = Image::open(&exe, None).unwrap();
            let anchors = settings::Anchors::new(
                &image,
                crate::startup::UiFeatures {
                    messaging: false,
                    translation: false,
                    theme: false,
                },
            );
            let bar = find(&anchors, ANCHOR);
            let bounty = find(&anchors, BOUNTY_ANCHOR);
            let home = find_home(&anchors);
            let plan = plan(&image, &bar, &bounty, &home)
                .unwrap_or_else(|why| panic!("{}: {why}", exe.display()));
            eprintln!(
                "{}: quest bar {:#x}, bounty {:#x}, {}",
                exe.display(),
                plan.bar - image.base(),
                plan.bounty - image.base(),
                plan.describe_home(image.base())
            );
        }
    }
}
