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
//! The handler is an `Rc` the host keeps one reference to for good, one per
//! quest, so Phoenix's clones and drops never free it.

use crate::{code, sites::Site, tweaks::Tweak};
use iced_x86::{Code, Instruction, Mnemonic, OpKind, Register};
use protoncord_hook::{Image, Pattern};
use std::{
    collections::HashMap,
    ffi::c_void,
    sync::{LazyLock, Mutex, OnceLock, PoisonError},
};

/// The primary button's element ID, loaded only by its closure.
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

type Primary = unsafe extern "C" fn(*mut c_void, *mut c_void, *const u8) -> *mut c_void;

static LAYOUT: OnceLock<Layout> = OnceLock::new();
static ORIGINAL: OnceLock<Primary> = OnceLock::new();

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
    layout(image, sites[0]).map(|_| ())
}

unsafe fn install(image: &Image, sites: &[usize]) -> Result<(), String> {
    let layout = layout(image, sites[0])?;
    let _ = LAYOUT.set(layout);
    // SAFETY: the layout check read the closure's three arguments; the
    // caller guarantees nothing runs it yet.
    let original = unsafe { protoncord_hook::hook(image, sites[0], protoncord_hook::detour!(primary, 3))? };
    // SAFETY: the trampoline has the closure's signature.
    let _ = ORIGINAL.set(unsafe { std::mem::transmute::<usize, Primary>(original) });
    Ok(())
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
    let properties = body
        .iter()
        .find_map(|instruction| load(instruction, Register::R13, Register::R8))
        .ok_or_else(|| changed("no longer reads the tile's properties"))?;
    let click = body
        .iter()
        .find_map(|instruction| load(instruction, Register::R15, Register::R8))
        .ok_or_else(|| changed("no longer reads its click"))?;
    // The ID's number: a capture kept in the frame, `mov rax, [r8 + id];
    // mov [rbp + slot], rax`, read back through it right before the ID's
    // name is loaded: `mov rax, [rbp + slot]; mov rax, [rax]`.
    let anchor = body
        .iter()
        .position(|instruction| {
            instruction.code() == Code::Lea_r64_m
                && instruction.is_ip_rel_memory_operand()
                && image.read(instruction.ip_rel_memory_address() as usize, ANCHOR.len()) == Some(ANCHOR)
        })
        .ok_or_else(|| changed("ID is not loaded"))?;
    let slot = body[anchor.saturating_sub(6)..anchor]
        .windows(2)
        .find_map(|pair| {
            let slot = load(&pair[0], Register::RAX, Register::RBP)?;
            (load(&pair[1], Register::RAX, Register::RAX) == Some(0)).then_some(slot)
        })
        .ok_or_else(|| changed("ID no longer holds a number"))?;
    let id = body
        .windows(2)
        .find_map(|pair| {
            let offset = load(&pair[0], Register::RAX, Register::R8)?;
            (pair[1].code() == Code::Mov_rm64_r64
                && pair[1].op1_register() == Register::RAX
                && code::displacement(&pair[1], Register::RBP) == Some(slot))
            .then_some(offset)
        })
        .ok_or_else(|| changed("ID's number is no longer a capture"))?;
    // After the ID: the click is cloned (`mov rcx, r15; call`), and the
    // builder is called with the label's holder in r8, which it was given
    // as `lea reg, [r13 + holder]`.
    let calls = code::calls(&body);
    let clone = body[anchor..]
        .windows(2)
        .find(|pair| moves(&pair[0], Register::RCX) == Some(Register::R15) && pair[1].mnemonic() == Mnemonic::Call)
        .map(|pair| pair[1].ip() as usize)
        .ok_or_else(|| changed("click is no longer cloned"))?;
    let builder = calls
        .iter()
        .find(|call| call.at > clone)
        .ok_or_else(|| changed("is no longer built"))?;
    let at = body
        .iter()
        .position(|instruction| instruction.ip() as usize == builder.at)
        .ok_or_else(|| changed("builder call is misread"))?;
    let holder_register = body[anchor..at]
        .iter()
        .rev()
        .find_map(|instruction| moves(instruction, Register::R8))
        .ok_or_else(|| changed("builder is no longer given the label"))?;
    let holder = body[anchor..at]
        .iter()
        .find_map(|instruction| {
            (instruction.code() == Code::Lea_r64_m && instruction.op0_register() == holder_register)
                .then(|| code::displacement(instruction, Register::R13))
                .flatten()
        })
        .ok_or_else(|| changed("label is no longer in the tile's properties"))?;
    // The builder clones the label from inside the holder: `lea rdx, [r8 +
    // offset]` before its first call.
    let inside = code::function(image, builder.target)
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
    // Captures are pointers, eight bytes apart, and the label is inside
    // a frame-sized record.
    let captures = [layout.shown, layout.properties, layout.id, layout.click];
    if captures.iter().any(|offset| offset % 8 != 0 || *offset > 0x100) || layout.label > 0x1000 {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_quest_tile_button_on_every_windows_build() {
        let builds = protoncord_hook::builds::all().into_iter().filter(|(target, _)| target == "win-x64").chain(
            protoncord_hook::location::installed()
                .filter(|path| path.is_file())
                .map(|path| ("installed".to_owned(), path)),
        );
        for (target, path) in builds {
            let image = Image::open(&path, None).unwrap_or_else(|error| panic!("{target}: {error}"));
            let sites: Vec<usize> = find(&image).into_iter().collect::<Result<_, _>>().unwrap_or_else(|error| panic!("{target}: {error}"));
            let layout = layout(&image, sites[0]).unwrap_or_else(|error| panic!("{target}: {error}"));
            eprintln!("{target}: quest tile button {:x} {layout:x?}", sites[0] - image.base());
        }
    }
}
