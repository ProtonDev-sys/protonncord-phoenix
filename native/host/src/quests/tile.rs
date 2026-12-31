//! A plugin's button in place of Discord's own on a quest's tile in Quest
//! Home: "Complete" where Discord says "Watch 14s", "Play Now" or "Accept
//! Quest", with the plugin's action behind it instead of Discord's.
//!
//! Each tile builds its primary button in a closure of its own, the only
//! function that loads the button's ID, `quest-tile-primary`. Its captures
//! hold, in this order of use: whether to build the button at all, the
//! tile's properties (the label at a fixed place in them), a pointer to the
//! number in the button's `ElementId::NamedInteger`, which is the quest's ID,
//! and the button's `on_click`, an `Option<Rc<dyn Fn>>` the closure clones
//! into the button. For a quest a plugin has a button for, the detour puts
//! the plugin's label and a click handler of the host's in those places,
//! calls the closure, and puts Discord's back: the button the closure built
//! holds clones of ours, and the tile's own label and handler are untouched.
//!
//! In 2.0.102306 that closure is inlined into the tile's render, which hands
//! the button's parts to a function that builds it, `fn(out, name, length,
//! quest, label holder, flag, click) -> out`, the click an
//! `Option<Rc<dyn Fn>>` of the function's own. It builds the tile's other
//! button too, so the host takes over the one call that names the button
//! `quest-tile-primary`: it puts the plugin's label in the holder for the
//! length of the call, and hands on its own handler in place of Discord's.
//!
//! The handler is an `Rc` the host keeps one reference to for good, one per
//! quest, so Phoenix's clones and drops never free it.

use crate::{
    code::{self, Value},
    picks,
    sites::Site,
    tweaks::Tweak,
};
use iced_x86::{Code, Instruction, Mnemonic, OpKind, Register};
use protoncord_hook::{Image, Pattern};
use std::{
    collections::HashMap,
    ffi::c_void,
    sync::{LazyLock, Mutex, OnceLock, PoisonError},
};

/// The primary button's element ID, loaded only by what builds the button.
pub(crate) const ANCHOR: &[u8] = b"quest-tile-primary";

pub(crate) const TWEAK: Tweak = Tweak {
    title: "Quest tile buttons",
    sites: &["quest_tile_primary"],
    find,
    check,
    install,
};

/// Eight pushes and a fixed frame: `fn(out, element, captures)`.
const PROLOGUE: Pattern = Pattern::new("55 41 57 41 56 41 55 41 54 56 57 53 48 81 EC ?? ?? 00 00");

/// Where the closure keeps what the detour changes, as found in its code.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Layout {
    /// The capture holding a pointer to the byte that says whether there is
    /// a button: 0 for none.
    shown: usize,
    /// The capture holding the tile's properties.
    properties: usize,
    /// The capture holding a pointer to the button ID's number.
    id: usize,
    /// The capture holding a pointer to the `Option<Rc<dyn Fn>>` click.
    click: usize,
    /// The label's `SharedString` in the properties.
    label: usize,
}

/// The call that builds the button, in the tile's render (2.0.102306).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Made {
    /// The `call`.
    at: usize,
    /// The function called.
    builder: usize,
    /// The label's `SharedString` in the holder it is given.
    label: usize,
}

/// How the tile builds its primary button.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Button {
    /// In a closure of its own: every build until 2.0.102228.
    Closure(Layout),
    /// In its render, by a call.
    Call(Made),
}

type Primary = unsafe extern "C" fn(*mut c_void, *mut c_void, *const u8) -> *mut c_void;
type Build =
    unsafe extern "C" fn(*mut c_void, *const u8, usize, u64, *mut u8, usize, *mut usize, *const c_void) -> *mut c_void;

static LAYOUT: OnceLock<Layout> = OnceLock::new();
static ORIGINAL: OnceLock<Primary> = OnceLock::new();
/// The function the redirected call called, and [`Made::label`].
static BUILD: OnceLock<(Build, usize)> = OnceLock::new();

fn find(image: &Image) -> Vec<Site> {
    let mut found: Vec<usize> = image
        .lea_references(&image.find_data(ANCHOR))
        .into_iter()
        .filter_map(|(_, site)| image.function(site).map(|(start, _)| start))
        .collect();
    found.sort_unstable();
    found.dedup();
    vec![match found[..] {
        [site] => Ok(site),
        _ => Err(format!("{} functions load the quest tile's button ID, not 1", found.len())),
    }]
}

fn check(image: &Image, sites: &[usize]) -> Result<(), String> {
    button(image, sites[0]).map(|_| ())
}

unsafe fn install(image: &Image, sites: &[usize]) -> Result<(), String> {
    match button(image, sites[0])? {
        Button::Closure(layout) => {
            let _ = LAYOUT.set(layout);
            // SAFETY: the layout check read the closure's three arguments;
            // the caller guarantees nothing runs it yet.
            let original = unsafe { protoncord_hook::hook(image, sites[0], protoncord_hook::detour!(primary, 3))? };
            // SAFETY: the trampoline has the closure's signature.
            let _ = ORIGINAL.set(unsafe { std::mem::transmute::<usize, Primary>(original) });
        }
        Button::Call(made) => {
            // SAFETY: the check read the builder's eight arguments.
            let _ = BUILD.set((unsafe { std::mem::transmute::<usize, Build>(made.builder) }, made.label));
            let detour: Build = build;
            // SAFETY: the detour takes and returns what the builder does; the
            // caller guarantees nothing runs the call yet.
            let redirected = unsafe { protoncord_hook::hook::redirect_call(image, made.at, detour as usize)? };
            if redirected != made.builder {
                return Err("the quest tile's button changed while it was hooked".into());
            }
        }
    }
    Ok(())
}

/// How the function at `site` builds the button: as the closure does, if it
/// starts as one and is given the captures, otherwise by a call.
fn button(image: &Image, site: usize) -> Result<Button, String> {
    match made(image, site)? {
        Some(made) => Ok(Button::Call(made)),
        None => layout(image, site).map(Button::Closure),
    }
}

/// The one call in the function at `site` that is handed the button's name
/// and its length, checked: `None` where nothing is, as in the closure, which
/// puts the name in the button's ID itself.
fn made(image: &Image, site: usize) -> Result<Option<Made>, String> {
    let changed = |what: &str| format!("the quest tile's button {what}");
    let body = code::function(image, site).ok_or_else(|| changed("is in unmapped code"))?;
    let named: Vec<code::Call> = code::calls(&body)
        .into_iter()
        .filter(|call| {
            matches!(call.args[1], Value::Static(name) if image.read(name, ANCHOR.len()) == Some(ANCHOR))
                && call.args[2] == Value::Immediate(ANCHOR.len() as u64)
        })
        .collect();
    let call = match named[..] {
        [] => return Ok(None),
        [call] => call,
        _ => return Err(changed("is built more than once")),
    };
    let at = body
        .iter()
        .position(|instruction| instruction.ip() as usize == call.at)
        .ok_or_else(|| changed("is built out of place"))?;
    if protoncord_hook::arguments::arguments(image, call.target) != Some(8) {
        return Err(changed("builder no longer takes eight arguments"));
    }
    // The label's holder and the click come from the tile's properties: `lea
    // r, [properties + holder]`, and `mov r, [properties + click]` with the
    // vtable from the next eight bytes, `inc qword [r]` between the click's
    // load and the call.
    let given = |slot: u64| {
        let store = (0..at).rev().take_while(|&index| body[index].mnemonic() != Mnemonic::Call).find(|&index| {
            body[index].op0_kind() == OpKind::Memory
                && body[index].memory_base() == Register::RSP
                && body[index].memory_index() == Register::None
                && body[index].memory_displacement64() == slot
        })?;
        (body[store].code() == Code::Mov_rm64_r64)
            .then(|| code::last_write(&body, store, body[store].op1_register()).map(|write| (write, store)))
            .flatten()
    };
    let (holder, _) = given(0x20).ok_or_else(|| changed("builder is no longer given the label"))?;
    let properties = body[holder].memory_base();
    if body[holder].code() != Code::Lea_r64_m
        || body[holder].memory_index() != Register::None
        || matches!(properties, Register::RBP | Register::RSP | Register::RIP)
    {
        return Err(changed("label is no longer in the tile's properties"));
    }
    let field = |index: usize| load(&body[index], body[index].op0_register(), properties);
    let clicks = given(0x30).zip(given(0x38)).is_some_and(|((click, stored), (vtable, _))| {
        let rc = body[click].op0_register();
        let counted = body[click..stored].iter().any(|instruction| counts(instruction, rc));
        counted && field(click).zip(field(vtable)).is_some_and(|(click, vtable)| vtable == click + 8)
    });
    if !clicks {
        return Err(changed("builder is no longer given its click"));
    }
    let label = holder_label(image, call.target).ok_or_else(|| changed("builder no longer copies the label"))?;
    if label % 8 != 0 || label > 0x100 {
        return Err(changed("label is out of place"));
    }
    Ok(Some(Made { at: call.at, builder: call.target, label }))
}

/// Where the button's builder at `builder` has the label in the holder it is
/// given fifth: `lea rdx, [holder + label]` beside a test of the
/// `SharedString`'s tag at the same place. The builder must also name the
/// button as the closure did, by an `ElementId::NamedInteger` (5) of its
/// second and third arguments, the text, and its fourth, the quest's ID.
fn holder_label(image: &Image, builder: usize) -> Option<usize> {
    let body = code::function(image, builder)?;
    let fifth = picks::first_stack_argument(&body)?;
    let argument = |index: usize| {
        (body[index].code() == Code::Mov_rm64_r64).then(|| code::argument_in(&body, index, body[index].op1_register())).flatten()
    };
    let stores = |base: Register, offset: usize, given: Register| {
        (0..body.len()).any(|index| code::displacement(&body[index], base) == Some(offset) && argument(index) == Some(given))
    };
    let named = body.iter().any(|instruction| {
        let base = instruction.memory_base();
        instruction.code() == Code::Mov_rm8_imm8
            && instruction.op0_kind() == OpKind::Memory
            && instruction.immediate8() == 5
            && code::displacement(instruction, base) == Some(0)
            && stores(base, 8, Register::R9)
            && stores(base, 0x18, Register::RDX)
            && stores(base, 0x20, Register::R8)
    });
    if !named {
        return None;
    }
    (0..body.len()).find_map(|index| {
        let instruction = &body[index];
        if instruction.code() != Code::Lea_r64_m || instruction.op0_register() != Register::RDX {
            return None;
        }
        let holder = instruction.memory_base();
        let loaded = code::last_write(&body, index, holder)?;
        (load(&body[loaded], holder, Register::RBP)? as u64 == fifth).then_some(())?;
        let label = code::displacement(instruction, holder)?;
        body[index + 1..]
            .iter()
            .take(4)
            .any(|test| {
                test.mnemonic() == Mnemonic::Cmp
                    && test.op1_kind() == OpKind::Immediate8
                    && code::displacement(test, holder) == Some(label)
                    && test.memory_size() == iced_x86::MemorySize::UInt8
            })
            .then_some(label)
    })
}

/// Whether `instruction` is `inc qword [rc]`, one more reference of an `Rc`.
fn counts(instruction: &Instruction, rc: Register) -> bool {
    instruction.mnemonic() == Mnemonic::Inc
        && instruction.op0_kind() == OpKind::Memory
        && code::displacement(instruction, rc) == Some(0)
        && instruction.memory_size() == iced_x86::MemorySize::UInt64
}

/// `mov dst, [base + disp]` with 64-bit registers.
fn load(instruction: &Instruction, dst: Register, base: Register) -> Option<usize> {
    (instruction.code() == Code::Mov_r64_rm64
        && instruction.op0_register() == dst
        && instruction.op1_kind() == OpKind::Memory)
        .then(|| code::displacement(instruction, base))
        .flatten()
}

/// The register `mov dst, src` copies into `dst`, in either encoding.
fn moves(instruction: &Instruction, dst: Register) -> Option<Register> {
    (instruction.mnemonic() == Mnemonic::Mov
        && instruction.op_count() == 2
        && instruction.op0_kind() == OpKind::Register
        && instruction.op1_kind() == OpKind::Register
        && instruction.op0_register() == dst)
        .then(|| instruction.op1_register())
}

/// The capture `register` holds just before `body[at]`: its last write is
/// `mov register, [r8 + capture]` with r8 still the captures, or a read of
/// the frame slot it was kept in, `mov [rbp + slot], reg`, of a register
/// holding one.
fn capture(body: &[Instruction], at: usize, register: Register) -> Option<usize> {
    let written = code::last_write(body, at, register)?;
    let instruction = &body[written];
    let register = register.full_register();
    if let Some(offset) = load(instruction, register, Register::R8) {
        return (code::argument_in(body, written, Register::R8) == Some(Register::R8)).then_some(offset);
    }
    let slot = load(instruction, register, Register::RBP)?;
    let stored = (0..written).rev().find(|&store| {
        body[store].op_count() == 2
            && body[store].op0_kind() == OpKind::Memory
            && code::displacement(&body[store], Register::RBP) == Some(slot)
    })?;
    (body[stored].code() == Code::Mov_rm64_r64)
        .then(|| capture(body, stored, body[stored].op1_register()))
        .flatten()
}

/// Reads the closure's layout from its code, checking every step it relies
/// on: the captures it reads, the ID it names its button, and the label and
/// click it hands to the button's builder.
fn layout(image: &Image, site: usize) -> Result<Layout, String> {
    let changed = |what: &str| format!("the quest tile's button {what}");
    if !image.read(site, PROLOGUE.span()).is_some_and(|bytes| PROLOGUE.matches(bytes)) {
        return Err(changed("closure starts differently"));
    }
    let body = code::function(image, site).ok_or_else(|| changed("closure is unmapped"))?;
    // The captures come in r8. The first is read and tested at once:
    // `mov rax, [r8]; cmp byte [rax], 0`.
    let shown = body
        .windows(2)
        .find_map(|pair| {
            let offset = load(&pair[0], Register::RAX, Register::R8)?;
            (pair[1].mnemonic() == Mnemonic::Cmp
                && pair[1].op0_kind() == OpKind::Memory
                && pair[1].memory_base() == Register::RAX
                && pair[1].memory_displacement64() == 0
                && pair[1].memory_size() == iced_x86::MemorySize::UInt8
                && pair[1].op1_kind() == OpKind::Immediate8
                && pair[1].immediate8() == 0)
                .then_some(offset)
        })
        .ok_or_else(|| changed("is no longer optional"))?;
    // The ID's number: read right before the ID's name is loaded, `mov
    // rax, [id]`, through a capture kept in a register or in the frame.
    let anchor = body
        .iter()
        .position(|instruction| {
            instruction.code() == Code::Lea_r64_m
                && instruction.is_ip_rel_memory_operand()
                && image.read(instruction.ip_rel_memory_address() as usize, ANCHOR.len()) == Some(ANCHOR)
        })
        .ok_or_else(|| changed("ID is not loaded"))?;
    let id = (anchor.saturating_sub(6)..anchor)
        .find_map(|at| {
            let instruction = &body[at];
            (instruction.code() == Code::Mov_r64_rm64
                && instruction.op0_register() == Register::RAX
                && instruction.memory_index() == Register::None
                && instruction.memory_displacement64() == 0)
                .then(|| capture(&body, at, instruction.memory_base()))
                .flatten()
        })
        .ok_or_else(|| changed("ID no longer holds a number"))?;
    // After the ID the click is cloned: `mov rcx, click; call` until
    // 2.0.101321, inlined since 2.0.101652 as `mov rax, [click]`, a test for
    // none and `inc qword [rax]` on the `Rc`'s count.
    let (click, cloned) = (anchor..body.len())
        .find_map(|at| {
            let instruction = &body[at];
            if let Some(source) = moves(instruction, Register::RCX)
                && body.get(at + 1).is_some_and(|next| next.mnemonic() == Mnemonic::Call)
            {
                return capture(&body, at, source).map(|click| (click, at + 1));
            }
            let reads = instruction.code() == Code::Mov_r64_rm64
                && instruction.op0_register() == Register::RAX
                && instruction.memory_index() == Register::None
                && instruction.memory_displacement64() == 0;
            let counted = body[at + 1..].iter().take(8).position(|next| counts(next, Register::RAX));
            match (reads, counted) {
                (true, Some(offset)) => capture(&body, at, instruction.memory_base()).map(|click| (click, at + 1 + offset)),
                _ => None,
            }
        })
        .ok_or_else(|| changed("no longer reads its click"))?;
    // Then the builder is called with the label's holder in r8, `lea r8,
    // [properties + holder]` or a copy of it.
    let at = (cloned + 1..body.len())
        .find(|&at| body[at].mnemonic() == Mnemonic::Call && body[at].op0_kind() == OpKind::NearBranch64)
        .ok_or_else(|| changed("is no longer built"))?;
    let builder = body[at].near_branch64() as usize;
    let written = code::last_write(&body, at, Register::R8).filter(|&written| written > anchor);
    let lea = written
        .and_then(|written| match moves(&body[written], Register::R8) {
            Some(copied) => code::last_write(&body, written, copied).filter(|&lea| lea > anchor),
            None => Some(written),
        })
        .filter(|&lea| body[lea].code() == Code::Lea_r64_m && body[lea].memory_index() == Register::None)
        .ok_or_else(|| changed("builder is no longer given the label"))?;
    let holder = usize::try_from(body[lea].memory_displacement64() as i64)
        .ok()
        .ok_or_else(|| changed("label is no longer in the tile's properties"))?;
    let properties = capture(&body, lea, body[lea].memory_base())
        .ok_or_else(|| changed("no longer reads the tile's properties"))?;
    // The builder clones the label from inside the holder: `lea rdx, [r8 +
    // offset]` before its first call.
    let inside = code::function(image, builder)
        .and_then(|helper| {
            helper.iter().take_while(|instruction| instruction.mnemonic() != Mnemonic::Call).find_map(|instruction| {
                (instruction.code() == Code::Lea_r64_m && instruction.op0_register() == Register::RDX)
                    .then(|| code::displacement(instruction, Register::R8))
                    .flatten()
            })
        })
        .ok_or_else(|| changed("builder no longer copies the label"))?;
    let layout = Layout {
        shown,
        properties,
        id,
        click,
        label: holder + inside,
    };
    // Captures are distinct pointers, eight bytes apart, and the label is
    // inside a frame-sized record.
    let captures = [layout.shown, layout.properties, layout.id, layout.click];
    let distinct = captures.iter().enumerate().all(|(index, offset)| !captures[..index].contains(offset));
    if !distinct || captures.iter().any(|offset| offset % 8 != 0 || *offset > 0x100) || layout.label > 0x1000 {
        return Err(changed("captures are out of place"));
    }
    Ok(layout)
}

/// An `Rc<dyn Fn>`'s vtable: drop, size and alignment, then the three ways
/// to call it, all given a pointer to the value.
#[repr(C)]
struct Vtable {
    drop: unsafe extern "C" fn(*mut u64),
    size: usize,
    align: usize,
    call: [unsafe extern "C" fn(*const u64, *const c_void, *mut c_void, *mut c_void); 3],
}

unsafe extern "C" fn drop_nothing(_: *mut u64) {}

/// The value is the quest's ID; the clicked button names nothing else.
unsafe extern "C" fn clicked(quest: *const u64, _: *const c_void, _: *mut c_void, _: *mut c_void) {
    let _ = std::panic::catch_unwind(|| {
        // SAFETY: Phoenix calls with the value of one of our handlers.
        super::service::tile_clicked(unsafe { *quest });
    });
}

static VTABLE: Vtable = Vtable {
    drop: drop_nothing,
    size: size_of::<u64>(),
    align: align_of::<u64>(),
    call: [clicked; 3],
};

/// Most quests a handler is kept for; more is no Quest Home.
const MOST_HANDLERS: usize = 4096;
/// `RcBox`es of the host's, by quest: strong and weak counts, then the
/// quest's ID. Each is leaked holding one strong reference of its own.
static HANDLERS: LazyLock<Mutex<HashMap<u64, usize>>> = LazyLock::new(|| Mutex::new(HashMap::new()));

fn handler(quest: u64) -> Option<usize> {
    let mut handlers = HANDLERS.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(&rc) = handlers.get(&quest) {
        return Some(rc);
    }
    if handlers.len() >= MOST_HANDLERS {
        return None;
    }
    let rc = Box::leak(Box::new([1usize, 1, quest as usize])) as *mut [usize; 3] as usize;
    handlers.insert(quest, rc);
    Some(rc)
}

/// What the detour put in place of Discord's, to put Discord's back.
struct Swapped {
    label: *mut [u8; 24],
    label_was: [u8; 24],
    click: *mut [usize; 2],
    click_was: [usize; 2],
}

/// Puts the plugin's label and the host's handler where the closure reads
/// them, if a plugin has a button for the tile's quest.
///
/// # Safety
/// `captures` is the closure's, as Phoenix passed it.
unsafe fn swap_in(captures: *const u8) -> Option<Swapped> {
    let layout = LAYOUT.get()?;
    // SAFETY: the layout check found these captures read as pointers.
    unsafe {
        let read = |offset: usize| captures.add(offset).cast::<*mut u8>().read();
        let shown = read(layout.shown);
        if shown.is_null() || shown.read() == 0 {
            return None;
        }
        let id = read(layout.id).cast::<u64>();
        let properties = read(layout.properties);
        let click = read(layout.click).cast::<[usize; 2]>();
        if id.is_null() || properties.is_null() || click.is_null() {
            return None;
        }
        let quest = id.read();
        let label = super::service::tile_label(quest)?;
        let rc = handler(quest)?;
        let label_slot = properties.add(layout.label).cast::<[u8; 24]>();
        let swapped = Swapped {
            label: label_slot,
            label_was: label_slot.read_unaligned(),
            click,
            click_was: click.read_unaligned(),
        };
        label_slot.cast::<crate::settings::SharedString>().write_unaligned(crate::settings::SharedString::from_static(label));
        click.write_unaligned([rc, &raw const VTABLE as usize]);
        Some(swapped)
    }
}

unsafe extern "C" fn primary(out: *mut c_void, element: *mut c_void, captures: *const u8) -> *mut c_void {
    // SAFETY: Phoenix's own arguments.
    let swapped = std::panic::catch_unwind(|| unsafe { swap_in(captures) }).ok().flatten();
    // SAFETY: installed only with the trampoline set.
    let result = unsafe { ORIGINAL.get().expect("quest tile button original")(out, element, captures) };
    if let Some(swapped) = swapped {
        // SAFETY: the places swap_in wrote, still the closure's.
        unsafe {
            swapped.label.write_unaligned(swapped.label_was);
            swapped.click.write_unaligned(swapped.click_was);
        }
    }
    result
}

/// What the button's builder is given, in its order.
#[derive(Clone, Copy)]
struct Parts {
    out: *mut c_void,
    name: *const u8,
    length: usize,
    quest: u64,
    holder: *mut u8,
    flag: usize,
    click: *mut usize,
    vtable: *const c_void,
}

impl Parts {
    /// # Safety
    /// As calling `builder` with these.
    unsafe fn hand_to(self, builder: Build) -> *mut c_void {
        let Self { out, name, length, quest, holder, flag, click, vtable } = self;
        // SAFETY: the caller's.
        unsafe { builder(out, name, length, quest, holder, flag, click, vtable) }
    }
}

/// In the place of [`Made::builder`], for the primary button alone.
#[allow(clippy::too_many_arguments)]
unsafe extern "C" fn build(
    out: *mut c_void,
    name: *const u8,
    length: usize,
    quest: u64,
    holder: *mut u8,
    flag: usize,
    click: *mut usize,
    vtable: *const c_void,
) -> *mut c_void {
    // Set before the call is redirected.
    let &(builder, label) = BUILD.get().expect("quest tile button builder");
    let ours = std::panic::catch_unwind(|| Some((super::service::tile_label(quest)?, handler(quest)?))).ok().flatten();
    let parts = Parts { out, name, length, quest, holder, flag, click, vtable };
    // SAFETY: Phoenix's own call; the check found the label in the holder.
    unsafe {
        match ours {
            Some((text, rc)) if !holder.is_null() => build_ours(builder, label, parts, text, rc as *mut usize),
            _ => parts.hand_to(builder),
        }
    }
}

/// Builds the button with the plugin's `text` and the host's handler `rc`,
/// and puts Discord's label back. The click is the builder's to keep: it is
/// given a reference of its own to the host's handler, and Discord's, a clone
/// the tile made for this call, is given up. The tile still holds its own, so
/// that is never the last.
///
/// # Safety
/// `parts` are Phoenix's for this call, with the label's `SharedString` at
/// `label` in the holder, and `rc` is one of [`handler`]'s.
unsafe fn build_ours(builder: Build, label: usize, parts: Parts, text: &'static str, rc: *mut usize) -> *mut c_void {
    // SAFETY: the tile keeps its properties, and the holder in them, while it
    // builds the button; reference counts of an `Rc` come first in it.
    unsafe {
        let slot = parts.holder.add(label).cast::<[u8; 24]>();
        let was = slot.read_unaligned();
        slot.cast::<crate::settings::SharedString>().write_unaligned(crate::settings::SharedString::from_static(text));
        if !parts.click.is_null() && parts.click.read() > 1 {
            parts.click.write(parts.click.read() - 1);
        }
        rc.write(rc.read() + 1);
        let built = Parts { click: rc, vtable: (&raw const VTABLE).cast(), ..parts }.hand_to(builder);
        slot.write_unaligned(was);
        built
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_quest_tile_button_on_every_windows_build() {
        let builds = protoncord_hook::builds::all()
            .into_iter()
            .filter(|(target, _)| target == "win-x64")
            .chain(
                protoncord_hook::location::installed()
                    .filter(|path| path.is_file())
                    .map(|path| ("installed".to_owned(), path)),
            )
            .chain(
                std::env::var_os("PROTONCORD_PHOENIX")
                    .map(std::path::PathBuf::from)
                    .filter(|path| path.is_file())
                    .map(|path| ("candidate".to_owned(), path)),
            );
        for (target, path) in builds {
            let image = Image::open(&path, None).unwrap_or_else(|error| panic!("{target}: {error}"));
            let sites: Vec<usize> = find(&image).into_iter().collect::<Result<_, _>>().unwrap_or_else(|error| panic!("{target}: {error}"));
            let button = button(&image, sites[0]).unwrap_or_else(|error| panic!("{target}: {error}"));
            eprintln!("{target}: quest tile button {:x} (base {:x}) {button:x?}", sites[0] - image.base(), image.base());
        }
    }

    /// What a builder saw while it ran.
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    struct Seen {
        length: usize,
        quest: u64,
        label: [u8; 24],
        flag: usize,
        click: usize,
        count: usize,
        vtable: usize,
    }

    /// Stands for Phoenix's builder: keeps what it was given in `out`.
    #[allow(clippy::too_many_arguments)]
    unsafe extern "C" fn stand_in(
        out: *mut c_void,
        _: *const u8,
        length: usize,
        quest: u64,
        holder: *mut u8,
        flag: usize,
        click: *mut usize,
        vtable: *const c_void,
    ) -> *mut c_void {
        // SAFETY: the test's own places.
        unsafe {
            let label = holder.add(8).cast::<[u8; 24]>().read_unaligned();
            let count = click.read();
            out.cast::<Seen>().write(Seen { length, quest, label, flag, click: click as usize, count, vtable: vtable as usize });
        }
        out
    }

    #[test]
    fn the_builder_is_given_the_plugins_label_and_a_handler_to_keep() {
        const QUEST: u64 = 987_654_321;
        let mut seen = Seen::default();
        let mut holder = [7u8; 40];
        // The tile's reference and its clone's, then the weak count.
        let mut theirs = [2usize, 1];
        let rc = handler(QUEST).unwrap() as *mut usize;
        let parts = Parts {
            out: (&raw mut seen).cast(),
            name: ANCHOR.as_ptr(),
            length: ANCHOR.len(),
            quest: QUEST,
            holder: (&raw mut holder).cast(),
            flag: 1,
            click: (&raw mut theirs).cast(),
            vtable: std::ptr::null(),
        };
        // SAFETY: the stand-in takes the test's own places.
        let built = unsafe { build_ours(stand_in, 8, parts, "Complete", rc) };
        assert_eq!(built, parts.out);
        // SAFETY: a label is 24 bytes.
        let label = unsafe { std::mem::transmute::<crate::settings::SharedString, [u8; 24]>(crate::settings::SharedString::from_static("Complete")) };
        let vtable = &raw const VTABLE as usize;
        // The host's reference and the builder's.
        assert_eq!(seen, Seen { length: ANCHOR.len(), quest: QUEST, label, flag: 1, click: rc as usize, count: 2, vtable });
        assert_eq!((holder, theirs), ([7; 40], [1, 1]));
        // A button with no click of Discord's.
        // SAFETY: as above.
        unsafe { build_ours(stand_in, 8, Parts { click: std::ptr::null_mut(), ..parts }, "Complete", rc) };
        assert_eq!((seen.count, holder), (3, [7; 40]));
    }
}
