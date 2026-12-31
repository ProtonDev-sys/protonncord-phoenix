//! Discord's own text field and dropdown on ProtonnCord's pages.
//!
//! Phoenix has a text field (`Field`, drawn over a `FieldState` entity that
//! holds the text, the caret, the selection and the keyboard) and a
//! dropdown (`Select`, which opens, searches, scrolls and closes its own
//! list). ProtonnCord's pages are made of them wherever this module finds
//! what builds them; where it does not, the pages fall back to the field
//! and the dropdown the host draws itself.
//!
//! A dropdown is a value like a button: it is built, given its options and
//! what it has chosen, and handed to Phoenix. A field needs its state made
//! first, which only Phoenix can do: one of its own `App::new` calls for a
//! `FieldState` is called with the window and the `App` of the page being
//! drawn. The state is kept for as long as Discord runs, under the field's
//! key, and its text is read back each time a page is drawn.
//!
//! The pages keep each field's text in [`super::field`], as they did when
//! the host drew the fields. What is typed is copied there as a page is
//! drawn; text the page puts there itself (a plugin's published value, a
//! search that was cleared) is given to Phoenix's field by making its
//! state anew with that text in it.

use super::field::Commit;
use super::gpui::{DivChildAny, SharedString, intern};
use super::locate::{Anchors, unique};
use crate::code::{self, Call, Value};
use iced_x86::{Code, Instruction, Mnemonic, OpKind, Register};
use protoncord_hook::{Image, Pattern};
use std::{
    cell::Cell,
    collections::HashMap,
    ffi::c_void,
    sync::{
        Mutex, OnceLock, PoisonError,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

/// The ID of the search field on Phoenix's analytics panel, the smallest
/// function that builds a `Field` from start to finish.
pub(crate) const FIELD_ANCHOR: &[u8] = b"devtools-analytics-search";
/// How a page holds its dropdown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Held {
    /// In a settings row, which makes an element of it.
    Row,
    /// As an element the page makes of it.
    Alone,
}

/// The IDs of dropdowns built in one run of calls (a label, a description,
/// options from a table, what is chosen and what choosing does), tried in
/// order, each with how it is held: the premium type of the developer
/// options up to 2.0.102075, which 2.0.102109 made an entry of a list the
/// page draws; and the forced state of the controls beside a story of
/// Phoenix's component playground.
pub(crate) const SELECT_ANCHORS: [(&[u8], Held); 2] = [(b"premium-type-override", Held::Row), (b"playground-pseudo", Held::Alone)];
/// What Phoenix calls that dropdown.
const SELECT_NAME: &[u8] = b"leyline::hosted::select::Select";
/// The ID of the dropdown of kinds on Phoenix's panel that tries toasts
/// out: a dropdown with a search in it, over a list of plain names.
pub(crate) const LONG_SELECT_ANCHOR: &[u8] = b"devtools-toasts-type";
/// What Phoenix calls that dropdown.
const LONG_SELECT_NAME: &[u8] = b"leyline::hosted::searchable_select::SearchableSelect";
/// `FieldState`'s type name, which Phoenix stores after the type's ID.
pub(crate) const STATE_NAME: &[u8] = b"mana_gpui::field_state::FieldState";
/// The source file of `FieldState`'s methods, as their panic locations
/// name it.
pub(crate) const STATE_SOURCE: &[u8] = b"mana-gpui/src\\field_state.rs";
/// `inc qword [rdx + depth]`: how `App::new` starts, counting the update
/// it makes the entity in.
pub(crate) const NEW_ENTITY: Pattern = Pattern::new("48 FF 82 ?? ?? 00 00");

/// Where a plain text input is made, and made an element, by its text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Side {
    /// Both before it.
    Before,
    /// Both after it.
    After,
    /// Made before it and made an element after it: the text is the
    /// input's label.
    Around,
}

/// Texts beside plain lines of text over a field's state, tried in order,
/// each with where the input is made by it:
///
/// - the ID of the field of Phoenix's test-mode dialog, up to 2.0.101652,
///   which made it an element and then gave it the ID;
/// - the ID of the developer options' change log override, from 2.0.101989
///   (which rebuilt that dialog on a form field of its own) to 2.0.102075:
///   it keys the state the input is then made over;
/// - the label of a clip's title in the clip editor, and of the postal
///   code asked for where a gift card is redeemed, for 2.0.102109, whose
///   developer options no longer have the override;
/// - the labels of the account of a PayPal payment and of a server
///   product's name, for 2.0.102306, where all of those above are made of
///   Discord's own kit for pages, `leyline`.
pub(crate) const TEXT_ANCHORS: [(&[u8], Side); 6] = [
    (b"test-mode-modal-id", Side::Before),
    (b"change-log-override", Side::After),
    (b"CLIPS_EDIT_TITLE", Side::Around),
    (b"GiftCard.GIFT_CARD_REDEMPTION_MODAL_POSTAL_CODE_INPUT_LABEL", Side::Around),
    (b"PAYMENT_SOURCE_PAYPAL_ACCOUNT", Side::Around),
    (b"GUILD_PRODUCT_EDIT_MODAL_NAME_LABEL", Side::Around),
];

/// Where a text input is handed what it shows while it is empty.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Hinted {
    /// Right after the text, which is that line.
    Next,
    /// As the other string the input is handed after the text, which is
    /// its label.
    Other,
}

/// Texts beside a text input that is handed a line to show while it is
/// empty, tried in order: that line itself in an answer of a new poll, up
/// to 2.0.102220, and the label of the account of a PayPal payment.
pub(crate) const HINT_ANCHORS: [(&[u8], Hinted); 2] =
    [(b"CREATE_POLL_ANSWER_PLACEHOLDER", Hinted::Next), (b"PAYMENT_SOURCE_PAYPAL_ACCOUNT", Hinted::Other)];
/// What an overlay bug report's dropdown of games shows with none chosen,
/// in Phoenix's table of translations: the report hands it to the dropdown
/// with a search twice, as what it shows and as what it is called.
pub(crate) const LONG_HINT_ANCHOR: &[u8] = b"OVERLAY_BUG_REPORT_GAME_PLACEHOLDER";
/// The IDs of colour pickers made of their ID and their state, and nothing
/// else: an official message's in a server's settings, and before
/// 2.0.101652 a server folder's, which became Phoenix's own custom picker.
pub(crate) const PICKER_ANCHORS: [&[u8]; 2] = [b"official-color-picker", b"folder-custom-color-picker"];
/// The ID of a slider on Phoenix's noise suppression tester.
pub(crate) const SLIDER_ANCHOR: &[u8] = b"devtools-krisp-suppression-level";
/// What Phoenix calls its controls where it turns one into an element.
const TEXT_NAME: &[u8] = b"leyline::hosted::text_input::TextInput";
const PICKER_NAME: &[u8] = b"leyline::hosted::color::ColorPicker";
const SLIDER_NAME: &[u8] = b"leyline::hosted::slider::Slider";
/// The type names of what a colour picker and a slider keep between draws.
pub(crate) const PICKER_STATE: &[u8] = b"leyline::hosted::color::ColorPickerState";
pub(crate) const SLIDER_STATE: &[u8] = b"leyline::slider::value::SliderState";

/// How far into a function `App::new`'s first instruction is.
const PROLOGUE: usize = 0x40;

fn body_of(image: &Image, function: usize, what: &str) -> Result<code::Body, String> {
    code::function(image, function).ok_or_else(|| format!("{what} is unmapped"))
}

/// The instruction of `body` at `address`.
fn index_of(body: &[Instruction], address: usize) -> Option<usize> {
    body.iter().position(|instruction| instruction.ip() as usize == address)
}

/// How the C runtime's `memcpy` starts: `mov rax, rcx; lea r10, [table];
/// cmp r8, 15`. Since 2.0.101652 Phoenix moves a control from one builder
/// to the next with it, where it used an inline `rep movsb` before.
const MEMCPY: Pattern = Pattern::new("48 8B C1 4C 8D 15 ?? ?? ?? ?? 49 83 F8 0F");

/// Whether the function at `function` is the C runtime's `memcpy`.
fn is_memcpy(image: &Image, function: usize) -> bool {
    image.read(function, MEMCPY.span()).is_some_and(|bytes| MEMCPY.matches(bytes))
}

/// The calls of `body` but those to `memcpy`: what builds a control,
/// without the moves between its builders.
fn builder_calls(image: &Image, body: &[Instruction]) -> Vec<Call> {
    code::calls(body).into_iter().filter(|call| !is_memcpy(image, call.target)).collect()
}

/// How many bytes the function moves out as its result: the count of its
/// `rep movsb` (or, a multiple of eight since 2.0.101652, of its
/// `rep movsq`, counted in words), or of the `memcpy` it calls.
pub(super) fn moved_size(body: &[Instruction]) -> Option<usize> {
    let count = |register: Register| {
        move |instruction: &Instruction| {
            (instruction.code() == Code::Mov_r32_imm32 && instruction.op0_register() == register)
                .then(|| instruction.immediate(1) as usize)
        }
    };
    // A small count is loaded as `push imm; pop rcx`.
    let pushed = |window: &[Instruction]| {
        (window[0].mnemonic() == Mnemonic::Push
            && !matches!(window[0].op0_kind(), OpKind::Register | OpKind::Memory)
            && window[1].mnemonic() == Mnemonic::Pop
            && window[1].op0_register() == Register::RCX)
            .then(|| window[0].immediate(0) as usize)
    };
    body.windows(6)
        .find_map(|window| {
            let size = count(Register::ECX)(&window[0]).or_else(|| pushed(window))?;
            window[1..].iter().find_map(|instruction| {
                let unit = match instruction.code() {
                    Code::Movsb_m8_m8 => 1,
                    Code::Movsq_m64_m64 => 8,
                    _ => return None,
                };
                instruction.has_rep_prefix().then(|| size * unit)
            })
        })
        .or_else(|| {
            body.windows(4).find_map(|window| {
                let size = count(Register::R8D)(&window[0])?;
                window[1..].iter().any(|instruction| instruction.mnemonic() == Mnemonic::Call).then_some(size)
            })
        })
}

/// Whether the function at `function` moves a value of `size` bytes out:
/// what it moves first may be a handler it boxes on the way.
pub(super) fn moves(image: &Image, function: usize, size: usize) -> bool {
    code::function(image, function).is_some_and(|body| (0..body.len()).any(|from| moved_size(&body[from..]) == Some(size)))
}

/// Where a setter that boxes a handler in an `Rc` stores it: the box and
/// its vtable are adjacent fields, `mov [value + field], rax` then
/// `lea rax, [vtable]` and `mov [value + field + 8], rax`.
fn handler_slot(image: &Image, function: usize) -> Option<usize> {
    let body = code::function(image, function)?;
    body.windows(3).find_map(|window| {
        let [store, vtable, store_vtable] = window else { return None };
        let base = store.memory_base();
        let field = (store.code() == Code::Mov_rm64_r64
            && store.op1_register() == Register::RAX
            && !matches!(base, Register::RSP | Register::RBP))
        .then(|| code::displacement(store, base))??;
        (vtable.code() == Code::Lea_r64_m
            && vtable.op0_register() == Register::RAX
            && vtable.is_ip_rel_memory_operand()
            && store_vtable.code() == Code::Mov_rm64_r64
            && store_vtable.op1_register() == Register::RAX
            && code::displacement(store_vtable, base) == field.checked_add(8))
        .then_some(field)
    })
}

/// The function that builds Phoenix's analytics search field.
pub(crate) fn find_field_row(anchors: &Anchors) -> Result<usize, String> {
    unique(anchors.functions_loading(FIELD_ANCHOR), "Phoenix's analytics search field")
}

/// The function that builds a dropdown, by the first of
/// [`SELECT_ANCHORS`] that one function builds one with.
pub(crate) fn find_select_row(anchors: &Anchors) -> Result<usize, String> {
    let mut errors = Vec::new();
    for (anchor, held) in SELECT_ANCHORS {
        let rows = anchors.functions_loading(anchor);
        let built: Vec<usize> = rows.iter().copied().filter(|&row| dropdown_at(anchors.image, row, anchor, held).is_ok()).collect();
        match unique(built, SELECT_WHAT) {
            Ok(row) => return Ok(row),
            Err(error) => {
                errors.push(format!("{}: {error}", String::from_utf8_lossy(anchor)));
                errors.extend(rows.iter().filter_map(|&row| dropdown_at(anchors.image, row, anchor, held).err()));
            }
        }
    }
    Err(errors.join("; "))
}

/// What may be the `TypeId` of the type called `type_name`: the sixteen
/// bytes Phoenix stores before the type's name, wherever a unit of its
/// code keeps both, those found before the most copies of the name first.
fn state_types(image: &Image, type_name: &[u8]) -> Vec<[u8; 16]> {
    let mut counts: HashMap<[u8; 16], usize> = HashMap::new();
    for name in image.find_data(type_name) {
        let Some(before) = name.checked_sub(16).and_then(|at| image.read(at, 16)) else { continue };
        // A type's ID is a hash; what stands before other copies of the
        // name is the end of some other text.
        if before.iter().all(|byte| byte.is_ascii_graphic() || *byte == b' ') {
            continue;
        }
        *counts.entry(before.try_into().expect("sixteen bytes were read")).or_default() += 1;
    }
    let mut counts: Vec<([u8; 16], usize)> = counts.into_iter().collect();
    counts.sort_by_key(|&(id, count)| (std::cmp::Reverse(count), id));
    counts.into_iter().map(|(id, _)| id).collect()
}

/// Every `App::new` of Phoenix's that makes an entity of the type called
/// `type_name`. A build may keep the type's ID before one copy of its name
/// only, among other things that stand before a name: the ID is the one
/// an `App::new` makes an entity of.
fn state_makers(image: &Image, type_name: &[u8]) -> Result<Vec<(usize, code::Body)>, String> {
    /// How many of what stands before the name are tried.
    const TRIED: usize = 8;
    state_types(image, type_name)
        .iter()
        .take(TRIED)
        .map(|id| makers(image, id))
        .find(|makers| !makers.is_empty())
        .ok_or_else(|| format!("the type ID of {} is not stored with its name", String::from_utf8_lossy(type_name)))
}

/// Whether `body` loads `id` into a vector register from static data.
fn loads_id(image: &Image, body: &[Instruction], id: &[u8; 16]) -> bool {
    body.iter().any(|instruction| {
        instruction.is_ip_rel_memory_operand()
            && instruction.op0_register().is_xmm()
            && image.read(instruction.ip_rel_memory_address() as usize, 16) == Some(id)
    })
}

/// Every `App::new` of Phoenix's that makes an entity of the type `id`.
fn makers(image: &Image, id: &[u8; 16]) -> Vec<(usize, code::Body)> {
    let mut makers: Vec<(usize, code::Body)> = Vec::new();
    for hit in image.scan(NEW_ENTITY) {
        let Some((start, _)) = image.function(hit) else { continue };
        if hit - start > PROLOGUE || makers.iter().any(|&(known, _)| known == start) {
            continue;
        }
        let Some(body) = code::function(image, start) else { continue };
        if loads_id(image, &body, id) {
            makers.push((start, body));
        }
    }
    makers
}

/// Where `App` keeps its entities, from one of its `App::new`: `inc
/// [cx + depth]`, then `lea map, [cx + offset]` before `cx` is used for
/// anything else.
fn entity_map(body: &[Instruction]) -> Result<usize, String> {
    let counted = body
        .iter()
        .take(16)
        .position(|instruction| instruction.code() == Code::Inc_rm64 && instruction.memory_base() == Register::RDX)
        .ok_or("what makes the state does not start an update")?;
    body[counted..]
        .iter()
        .take(4)
        .find(|instruction| {
            instruction.code() == Code::Lea_r64_m
                && instruction.memory_base() == Register::RDX
                && instruction.memory_index() == Register::None
        })
        .map(|instruction| instruction.memory_displacement64() as usize)
        .ok_or_else(|| "what makes the state does not take App's entity map".to_owned())
}

/// The register a maker keeps its third argument in: what its closure
/// holds, which each maker reads its own way.
fn closure_of(body: &[Instruction]) -> Option<Register> {
    body.iter().take(16).find_map(|instruction| {
        // Either way round a move between registers is written.
        (matches!(instruction.code(), Code::Mov_r64_rm64 | Code::Mov_rm64_r64)
            && instruction.op0_kind() == OpKind::Register
            && instruction.op1_kind() == OpKind::Register
            && instruction.op1_register() == Register::R8)
            .then(|| instruction.op0_register())
    })
}

/// The calls of `body` whose second argument is the function's own third.
fn passes_third(body: &[Instruction]) -> Vec<Call> {
    code::calls(body)
        .into_iter()
        .filter(|call| {
            index_of(body, call.at).and_then(|index| code::argument_in(body, index, Register::RDX)) == Some(Register::R8)
        })
        .collect()
}

/// One of Phoenix's `App::new::<FieldState, _>(cx, |cx| FieldState::new(
/// window, cx))`, compiled as `new(out, cx, window)`: the closure holds
/// nothing but the window, so the call makes an empty field's state. Other
/// copies make a state and go on to set it up; those call more.
pub(crate) fn find_state_new(image: &Image) -> Result<usize, String> {
    let makers = state_makers(image, STATE_NAME)?;
    // `FieldState::new(out, window, cx)` is handed the window by the
    // makers of an empty state, and called by nearly every other maker
    // besides; a closure of one maker's own is called by that maker's
    // copies alone, and what clones an entity takes no third argument.
    // Since 2.0.101989 a maker whose closure is large copies it out of its
    // third argument with `memcpy` (`memcpy(&mut local, closure, size)`),
    // and most makers call `memcpy` to move the state they made: it is no
    // `FieldState::new`.
    let handed: std::collections::HashSet<usize> = makers
        .iter()
        .flat_map(|(_, body)| passes_third(body))
        .map(|call| call.target)
        .filter(|&target| !is_memcpy(image, target) && protoncord_hook::arguments::arguments(image, target) == Some(3))
        .collect();
    let mut built: HashMap<usize, usize> = HashMap::new();
    for (_, body) in &makers {
        let mut called: Vec<usize> = code::calls(body).iter().map(|call| call.target).filter(|target| handed.contains(target)).collect();
        called.sort_unstable();
        called.dedup();
        for target in called {
            *built.entry(target).or_default() += 1;
        }
    }
    let mut built: Vec<(usize, usize)> = built.into_iter().collect();
    built.sort_by_key(|&(target, count)| (std::cmp::Reverse(count), target));
    let state_new = match built[..] {
        [(target, count), ..] if built.get(1).is_none_or(|&(_, next)| next < count) => target,
        _ => return Err(format!("no FieldState::new among {} makers of a field's state", makers.len())),
    };
    makers
        .iter()
        .filter(|(start, body)| passes_third(body).iter().any(|call| call.target == state_new) && state_new_at(image, *start).is_ok())
        .min_by_key(|(start, body)| (code::calls(body).len(), *start))
        .map(|&(start, _)| start)
        .ok_or_else(|| {
            let handing: Vec<String> = makers
                .iter()
                .filter(|(_, body)| passes_third(body).iter().any(|call| call.target == state_new))
                .take(3)
                .map(|&(start, _)| format!("{:#x}: {}", start - image.base(), state_new_at(image, start).err().unwrap_or_default()))
                .collect();
            format!(
                "nothing makes an empty field's state: FieldState::new at {:#x}, {} makers, {:?}",
                state_new - image.base(),
                makers.len(),
                handing
            )
        })
}

/// What makes a field's state, read from the function at `function`.
#[derive(Clone, Copy, Debug)]
pub(crate) struct StateNew {
    pub(crate) function: usize,
    /// `App`'s entity map, which the state is put in.
    pub(crate) map: usize,
    /// How large a `FieldState` is.
    pub(crate) size: usize,
}

pub(crate) fn state_new_at(image: &Image, function: usize) -> Result<StateNew, String> {
    let body = body_of(image, function, "the maker of a field's state")?;
    let map = entity_map(&body)?;
    let (handed, takes) = (passes_third(&body).len(), protoncord_hook::arguments::arguments(image, function));
    if handed != 1 || takes.is_some_and(|count| count != 3) {
        return Err(format!(
            "the maker of a field's state at {:#x} hands the window on {handed} times and takes {takes:?} arguments",
            function - image.base()
        ));
    }
    let size = moved_size(&body).ok_or("the maker of a field's state does not move the state")?;
    Ok(StateNew { function, map, size })
}

/// `EntityMap::get(map, index, version)` as the function at `function`
/// calls it: `lea rcx, [app + map]`, then the entity ID's two halves in
/// `edx` and `r8d`.
fn entity_get(body: &[Instruction], map: usize) -> Vec<usize> {
    let mut found = Vec::new();
    for (index, instruction) in body.iter().enumerate() {
        if instruction.mnemonic() != Mnemonic::Call || instruction.op0_kind() != OpKind::NearBranch64 {
            continue;
        }
        let before = &body[index.saturating_sub(6)..index];
        let half = |register: Register| {
            before.iter().rev().find_map(|loaded| {
                (loaded.code() == Code::Mov_r32_rm32
                    && loaded.op0_register() == register
                    && loaded.op1_kind() == OpKind::Memory
                    && loaded.memory_index() == Register::None)
                    .then(|| (loaded.memory_base(), loaded.memory_displacement64()))
            })
        };
        let of_map = before.iter().any(|loaded| {
            loaded.code() == Code::Lea_r64_m
                && loaded.op0_register() == Register::RCX
                && !loaded.is_ip_rel_memory_operand()
                && loaded.memory_displacement64() as usize == map
        });
        if let (Some((low_base, low)), Some((high_base, high))) = (half(Register::EDX), half(Register::R8D))
            && low_base == high_base
            && high == low + 4
            && of_map
        {
            found.push(instruction.near_branch64() as usize);
        }
    }
    found.sort_unstable();
    found.dedup();
    found
}

/// `FieldState::insert(&mut self, text, window, cx)`: what typing does,
/// the text put where the caret is. Of `FieldState`'s methods it is the
/// one that takes five arguments and looks its text's own entity up.
pub(crate) fn find_state_insert(image: &Image, map: usize) -> Result<usize, String> {
    let methods = code::source_functions(image, STATE_SOURCE);
    let found: Vec<usize> = methods.iter().copied().filter(|&function| state_insert_at(image, function, map).is_ok()).collect();
    match found[..] {
        [insert] => Ok(insert),
        _ => Err(format!(
            "FieldState::insert: {} of FieldState's {} methods take a text: {:?}",
            found.len(),
            methods.len(),
            methods
                .iter()
                .map(|&function| format!("{:#x}: {}", function - image.base(), state_insert_at(image, function, map).err().unwrap_or_default()))
                .collect::<Vec<_>>()
        )),
    }
}

/// The maker of an empty field's state and `FieldState::insert`, searched
/// for in the whole image.
pub(crate) fn find_state(image: &Image) -> (Result<usize, String>, Result<usize, String>) {
    let new = find_state_new(image);
    let insert = new
        .clone()
        .and_then(|function| state_new_at(image, function))
        .and_then(|made| find_state_insert(image, made.map));
    (new, insert)
}

/// `FieldState::placeholder(out, self, text, len)`, which hands the state
/// on with the line it shows while it is empty: of what the makers of a
/// field's state call, the one most of them do that takes a text Phoenix
/// was built with and moves a whole state. `made` is the maker of an empty
/// state.
pub(crate) fn find_state_hint(image: &Image, made: usize) -> Result<usize, String> {
    let size = state_new_at(image, made)?.size;
    let makers = state_makers(image, STATE_NAME)?;
    let mut counted: HashMap<usize, usize> = HashMap::new();
    for (_, body) in &makers {
        let mut called: Vec<usize> = code::calls(body).iter().map(|call| call.target).collect();
        called.sort_unstable();
        called.dedup();
        for target in called {
            if state_hint_at(image, target, size).is_ok() {
                *counted.entry(target).or_default() += 1;
            }
        }
    }
    counted
        .into_iter()
        .max_by_key(|&(target, count)| (count, std::cmp::Reverse(target)))
        .map(|(target, _)| target)
        .ok_or_else(|| format!("none of {} makers of a field's state gives it a placeholder", makers.len()))
}

/// Checks that the function at `function` is what [`find_state_hint`]
/// looks for, for a state of `size` bytes.
pub(crate) fn state_hint_at(image: &Image, function: usize, size: usize) -> Result<usize, String> {
    /// How a `SharedString` is marked as a text the program was built with.
    const BUILT_IN: u64 = 0x18;
    let body = body_of(image, function, "what gives a field's state its placeholder")?;
    let marks = body.iter().any(|instruction| {
        instruction.code() == Code::Mov_rm8_imm8 && instruction.op0_kind() == OpKind::Memory && instruction.immediate(1) == BUILT_IN
    });
    if !marks || moved_size(&body) != Some(size) || protoncord_hook::arguments::arguments(image, function) != Some(4) {
        return Err("what gives a field's state its placeholder changed".into());
    }
    Ok(function)
}

/// `EntityMap::get`, from the `FieldState::insert` at `function`.
pub(crate) fn state_insert_at(image: &Image, function: usize, map: usize) -> Result<usize, String> {
    let body = body_of(image, function, "FieldState::insert")?;
    let takes = protoncord_hook::arguments::arguments(image, function);
    if takes != Some(5) {
        return Err(format!("it takes {takes:?} arguments, not five"));
    }
    unique(entity_get(&body, map), "EntityMap::get in FieldState::insert")
}

/// What builds a `Field`, read from Phoenix's analytics search field.
#[derive(Clone, Copy, Debug)]
pub(crate) struct FieldParts {
    /// `Field::new(out, &Entity<FieldState>)`.
    pub(crate) new: usize,
    /// `Field::id(out, self, id, len)`.
    pub(crate) id: usize,
    /// `Field::placeholder(out, self, &SharedString)`.
    pub(crate) placeholder: usize,
    /// `Field -> AnyElement`: `(out, &field)`.
    pub(crate) into_any: usize,
    pub(crate) size: usize,
    /// `Option<Rc<dyn Fn>>`, called when the text changes.
    pub(crate) on_change: usize,
}

/// Whether the function at `function` makes a search bar over the entity
/// it is handed: it makes one call, which clones the entity into the bar,
/// and never reads the register the entity arrives in.
fn makes_field(image: &Image, function: usize) -> bool {
    code::function(image, function).is_some_and(|body| code::calls(&body).len() == 1)
        && matches!(protoncord_hook::arguments::arguments(image, function), Some(1 | 2))
}

pub(crate) fn field_at(image: &Image, row: usize) -> Result<FieldParts, String> {
    let site = code::loads_text(image, row, FIELD_ANCHOR).ok_or("Phoenix's analytics search field changed")?;
    let body = body_of(image, row, "Phoenix's analytics search field")?;
    let calls = builder_calls(image, &body);
    let new = calls.iter().rev().find(|call| call.at < site).ok_or("the search field is not made before its ID")?;
    if !makes_field(image, new.target) {
        return Err("the search field is not made over its state before its ID".into());
    }
    let after: Vec<&Call> = calls.iter().filter(|call| call.at > site).collect();
    // id, the placeholder's translation, placeholder, on_change, into_any.
    // Up to 2.0.101652 a function of its own built the field and nothing
    // else; since 2.0.101989 it is inlined into the analytics panel, which
    // goes on to add it to a row and build the property filter the same
    // way.
    let [id, _, placeholder, on_change, into_any, ..] = after[..] else {
        return Err(format!("the search field is built in {} calls, not five", after.len()));
    };
    if !matches!(id.args[2], Value::Static(text) if image.read(text, FIELD_ANCHOR.len()) == Some(FIELD_ANCHOR))
        || id.args[3] != Value::Immediate(FIELD_ANCHOR.len() as u64)
    {
        return Err("the search field's ID is not set first".into());
    }
    let size = code::function(image, id.target)
        .and_then(|body| moved_size(&body))
        .ok_or("Field::id does not move the field")?;
    if !moves(image, placeholder.target, size) || !moves(image, on_change.target, size) || !moves(image, into_any.target, size) {
        return Err("the search field's builders disagree on its size".into());
    }
    let on_change = handler_slot(image, on_change.target).ok_or("the search field has no on_change")?;
    if on_change + 16 > size {
        return Err("the search field's on_change lies outside it".into());
    }
    Ok(FieldParts { new: new.target, id: id.target, placeholder: placeholder.target, into_any: into_any.target, size, on_change })
}

/// Whether the function at `function` turns the control Phoenix calls
/// `name` into an element: a few instructions that move the control and
/// note its name and the name's length beside it.
fn names_control(image: &Image, function: usize, name: &[u8]) -> bool {
    let Some(body) = code::function(image, function) else { return false };
    body.len() <= 64
        && body.iter().any(|instruction| {
            instruction.code() == Code::Lea_r64_m
                && instruction.is_ip_rel_memory_operand()
                && image.read(instruction.ip_rel_memory_address() as usize, name.len()) == Some(name)
        })
        && body.iter().any(|instruction| {
            instruction.code() == Code::Mov_rm64_imm32 && instruction.op0_kind() == OpKind::Memory && instruction.immediate(1) as usize == name.len()
        })
}

/// Whether the function at `function` makes a control over an entity it is
/// handed: it clones the entity into a field of the control, and writes the
/// control's many empty options in place.
fn makes_over_entity(image: &Image, function: usize) -> bool {
    let Some(body) = code::function(image, function) else { return false };
    let empty = body
        .iter()
        .filter(|instruction| {
            instruction.code() == Code::Mov_rm8_imm8 && instruction.op0_kind() == OpKind::Memory && matches!(instruction.immediate(1), 0xfe | 0xff)
        })
        .count();
    // The entity is handed on to its clone as it came, so the function may
    // never read the register it arrives in.
    let arguments = protoncord_hook::arguments::arguments(image, function);
    code::calls(&body).len() == 1 && empty >= 8 && matches!(arguments, Some(1 | 2))
}

/// The function that builds the panel that tries toasts out.
pub(crate) fn find_long_select_row(anchors: &Anchors) -> Result<usize, String> {
    unique(anchors.functions_loading(LONG_SELECT_ANCHOR), "Phoenix's dropdown of kinds of toast")
}

/// The function that builds an overlay bug report.
pub(crate) fn find_long_hint_row(anchors: &Anchors) -> Result<usize, String> {
    unique(anchors.functions_loading(LONG_HINT_ANCHOR), "Phoenix's dropdown of games")
}

/// What builds a `SearchableSelect`, read from the panel that tries
/// toasts out and, for what one shows with nothing typed in it, from an
/// overlay bug report.
#[derive(Clone, Copy, Debug)]
pub(crate) struct LongSelectParts {
    /// `SearchableSelect::new(out, id, len)`.
    pub(crate) new: usize,
    /// What gives it its [`Name`]s, as [`Adding`] says.
    pub(crate) options: usize,
    pub(crate) adding: Adding,
    /// `SearchableSelect::selected(out, self, value, len)`; a null value
    /// is none.
    pub(crate) selected: usize,
    /// `SearchableSelect::placeholder` and `::aria_label`, in the order the
    /// report calls them: each `(out, self, &SharedString)`.
    pub(crate) hints: [usize; 2],
    /// `SearchableSelect -> AnyElement`: `(out, &select)`.
    pub(crate) into_any: usize,
    pub(crate) size: usize,
    /// `Option<Rc<dyn Fn(SharedString, &mut Window, &mut App)>>`.
    pub(crate) on_change: usize,
}

pub(crate) fn long_select_at(image: &Image, row: usize, hint_row: usize) -> Result<LongSelectParts, String> {
    let site = code::loads_text(image, row, LONG_SELECT_ANCHOR).ok_or("Phoenix's dropdown of kinds of toast changed")?;
    let body = body_of(image, row, "Phoenix's dropdown of kinds of toast")?;
    let calls = builder_calls(image, &body);
    let after: Vec<&Call> = calls.iter().filter(|call| call.at > site).collect();
    // new, label, options, selected, on_change, and the element it becomes.
    let [new, label, options, selected, on_change, into_any, ..] = after[..] else {
        return Err(format!("the dropdown with a search is built in {} calls, not six", after.len()));
    };
    if !matches!(new.args[1], Value::Static(text) if image.read(text, LONG_SELECT_ANCHOR.len()) == Some(LONG_SELECT_ANCHOR)) {
        return Err("the dropdown with a search is not made with its ID".into());
    }
    let size = code::function(image, selected.target)
        .and_then(|body| moved_size(&body))
        .ok_or("SearchableSelect::selected does not move the dropdown")?;
    if !moves(image, on_change.target, size) {
        return Err("the builders of the dropdown with a search disagree on its size".into());
    }
    // Its options are a word and a string, twenty-four bytes apart.
    let adding = adding(image, label, options, size, size_of::<Name>()).map_err(|error| format!("the dropdown with a search: {error}"))?;
    let on_change = handler_slot(image, on_change.target).ok_or("the dropdown with a search has no on_change")?;
    if on_change + 16 > size {
        return Err("the on_change of the dropdown with a search lies outside it".into());
    }
    if !names_control(image, into_any.target, LONG_SELECT_NAME) {
        return Err("the dropdown with a search is not made an element after its handler".into());
    }
    // The report translates the text once for each of the two it is given
    // to, and hands it over as soon as it is translated.
    let told = builder_calls(image, &body_of(image, hint_row, "Phoenix's dropdown of games")?);
    let hints: Vec<usize> = code::function_loads(image, hint_row)
        .unwrap_or_default()
        .into_iter()
        .filter(|&(_, target)| image.read(target, LONG_HINT_ANCHOR.len()) == Some(LONG_HINT_ANCHOR))
        .filter_map(|(site, _)| {
            told.iter()
                .filter(|call| call.at > site)
                .find(|call| moves(image, call.target, size) && protoncord_hook::arguments::arguments(image, call.target) == Some(3))
                .map(|call| call.target)
        })
        .collect();
    let [first, second] = hints[..] else {
        return Err(format!("the dropdown of games is told what it shows {} times, not twice", hints.len()));
    };
    if first == second {
        return Err("the dropdown of games is told what it shows and what it is called by one function".into());
    }
    Ok(LongSelectParts {
        new: new.target,
        options: options.target,
        adding,
        selected: selected.target,
        hints: [first, second],
        into_any: into_any.target,
        size,
        on_change,
    })
}

/// The function that builds a plain text input, by the first of
/// [`TEXT_ANCHORS`] that one function builds one beside.
pub(crate) fn find_text_row(anchors: &Anchors) -> Result<usize, String> {
    let mut errors = Vec::new();
    for (anchor, side) in TEXT_ANCHORS {
        let built: Vec<usize> = anchors
            .functions_loading(anchor)
            .into_iter()
            .filter(|&row| text_input_at(anchors.image, row, anchor, side).is_ok())
            .collect();
        match unique(built, TEXT_WHAT) {
            Ok(row) => return Ok(row),
            Err(error) => errors.push(format!("{}: {error}", String::from_utf8_lossy(anchor))),
        }
    }
    Err(errors.join("; "))
}

/// The function that hands a plain text input what it shows while it is
/// empty, by the first of [`HINT_ANCHORS`] that one function does it beside.
pub(crate) fn find_hint_row(anchors: &Anchors) -> Result<usize, String> {
    let (_, _, size) = text_input_of(anchors.image, find_text_row(anchors)?)?;
    let mut errors = Vec::new();
    for (anchor, hinted) in HINT_ANCHORS {
        let handed: Vec<usize> = anchors
            .functions_loading(anchor)
            .into_iter()
            .filter(|&row| placeholder_at(anchors.image, row, anchor, hinted, size).is_ok())
            .collect();
        match unique(handed, HINT_WHAT) {
            Ok(row) => return Ok(row),
            Err(error) => errors.push(format!("{}: {error}", String::from_utf8_lossy(anchor))),
        }
    }
    Err(errors.join("; "))
}

/// The function that builds a colour picker of its ID and its state, by
/// the first of [`PICKER_ANCHORS`] that one function builds so.
pub(crate) fn find_picker_row(anchors: &Anchors) -> Result<usize, String> {
    let mut errors = Vec::new();
    for anchor in PICKER_ANCHORS {
        let built: Vec<usize> = anchors
            .functions_loading(anchor)
            .into_iter()
            .filter(|&row| named_at(anchors.image, row, anchor, PICKER_NAME, PICKER_WHAT).is_ok())
            .collect();
        match unique(built, PICKER_WHAT) {
            Ok(row) => return Ok(row),
            Err(error) => errors.push(error),
        }
    }
    Err(errors.join("; "))
}

/// The function that builds the noise suppression tester's sliders.
pub(crate) fn find_slider_row(anchors: &Anchors) -> Result<usize, String> {
    unique(anchors.functions_loading(SLIDER_ANCHOR), "Phoenix's suppression level slider")
}

/// What builds a `TextInput`, read from a plain text field of Phoenix's
/// (see [`TEXT_ANCHORS`]) and, for what an empty one shows, from one that
/// is handed that (see [`HINT_ANCHORS`]).
#[derive(Clone, Copy, Debug)]
pub(crate) struct TextParts {
    /// `TextInput::new(out, &Entity<FieldState>)`.
    pub(crate) new: usize,
    /// `TextInput::placeholder(out, self, &SharedString)`.
    pub(crate) placeholder: usize,
    /// `TextInput -> AnyElement`: `(out, &input)`.
    pub(crate) into_any: usize,
    pub(crate) size: usize,
}

const TEXT_WHAT: &str = "Phoenix's plain text field";
const HINT_WHAT: &str = "Phoenix's text field with a line in it while it is empty";

/// `TextInput -> AnyElement` as the function at `function` reaches it:
/// that function itself, or, since 2.0.102033, a form row's builder,
/// `(out, &input, location)`, which hands the input as it came to its one
/// call, the element, and lays the rest of the row out around it.
fn text_element(image: &Image, function: usize) -> Option<usize> {
    if names_control(image, function, TEXT_NAME) {
        return Some(function);
    }
    let body = code::function(image, function).filter(|body| body.len() <= 64)?;
    let [inner] = code::calls(&body)[..] else { return None };
    let at = index_of(&body, inner.at)?;
    (names_control(image, inner.target, TEXT_NAME) && code::argument_in(&body, at, Register::RDX) == Some(Register::RDX))
        .then_some(inner.target)
}

/// `TextInput::new`, `TextInput -> AnyElement` and the input's size, read
/// from the function at `row`, which makes an input on `side` of the ID
/// `anchor`.
fn text_input_at(image: &Image, row: usize, anchor: &[u8], side: Side) -> Result<(usize, usize, usize), String> {
    let site = code::loads_text(image, row, anchor).ok_or_else(|| format!("{TEXT_WHAT} changed"))?;
    let body = body_of(image, row, TEXT_WHAT)?;
    let calls = code::calls(&body);
    let element = |call: &Call| text_element(image, call.target).map(|into_any| (call.at, into_any));
    let (made, into_any) = match side {
        Side::Before => calls.iter().rev().filter(|call| call.at < site).find_map(element),
        Side::After | Side::Around => calls.iter().filter(|call| call.at > site).find_map(element),
    }
    .ok_or_else(|| format!("{TEXT_WHAT} is not made an element beside its ID"))?;
    let size = code::function(image, into_any)
        .and_then(|body| moved_size(&body))
        .ok_or("what makes a text input an element does not move it")?;
    // Made over its state, then built up to the element: after the ID
    // where that keys the state, before a label it is then given.
    let new = calls
        .iter()
        .rev()
        .filter(|call| {
            call.at < made
                && match side {
                    Side::Before => true,
                    Side::After => call.at > site,
                    Side::Around => call.at < site,
                }
        })
        .find(|call| makes_over_entity(image, call.target))
        .ok_or_else(|| format!("{TEXT_WHAT} is not made over its state"))?;
    // The label is the input's own: a setter of the input's, which moves
    // it, is called between the text and the element.
    if side == Side::Around
        && !calls
            .iter()
            .filter(|call| call.at > site && call.at < made)
            .any(|call| moves(image, call.target, size) && protoncord_hook::arguments::arguments(image, call.target) == Some(3))
    {
        return Err(format!("{TEXT_WHAT} is not given its label"));
    }
    Ok((new.target, into_any, size))
}

/// [`text_input_at`] of the function at `row`, by the first of
/// [`TEXT_ANCHORS`] in it.
fn text_input_of(image: &Image, row: usize) -> Result<(usize, usize, usize), String> {
    let (anchor, side) = TEXT_ANCHORS
        .into_iter()
        .find(|(anchor, _)| code::loads_text(image, row, anchor).is_some())
        .ok_or_else(|| format!("{TEXT_WHAT} changed"))?;
    text_input_at(image, row, anchor, side)
}

/// Where a setter `(out, self, &SharedString)` of a control of `size` bytes
/// keeps the string it is handed: it drops what is there, puts the string's
/// three words in its place and moves the control.
fn string_field(image: &Image, function: usize, size: usize) -> Option<usize> {
    let body = code::function(image, function).filter(|body| body.len() <= 48)?;
    let [dropped, moved] = code::calls(&body)[..] else { return None };
    let field = body
        .iter()
        .take_while(|instruction| (instruction.ip() as usize) < dropped.at)
        .filter(|instruction| instruction.code() == Code::Lea_r64_m && instruction.op0_register() == Register::RCX)
        .find_map(|instruction| code::displacement(instruction, Register::RDX))?;
    let stored = |code: Code, at: usize| {
        body.iter()
            .filter(|instruction| (dropped.at..moved.at).contains(&(instruction.ip() as usize)))
            .any(|instruction| {
                instruction.code() == code
                    && instruction.memory_base() != Register::RBP
                    && code::displacement(instruction, instruction.memory_base()) == Some(at)
            })
    };
    (stored(Code::Movups_xmmm128_xmm, 0) && stored(Code::Mov_rm64_r64, 16) && moves(image, function, size)).then_some(field)
}

/// `TextInput::placeholder(out, self, &SharedString)`, read from the
/// function at `row`, which hands an input of `size` bytes what it shows
/// while empty, as `hinted` says, beside the text `anchor`.
///
/// The test-mode dialog's field has a label over it and nothing in it, and
/// the change log override hands its placeholder to a setter of a `&str`.
/// A poll's answer is handed a `SharedString`, as soon as that is
/// translated. The PayPal account is handed two: its label, right after the
/// text, and what it shows while empty. Its state is set in between.
fn placeholder_at(image: &Image, row: usize, anchor: &[u8], hinted: Hinted, size: usize) -> Result<usize, String> {
    let site = code::loads_text(image, row, anchor).ok_or_else(|| format!("{HINT_WHAT} changed"))?;
    let mut setters = code::calls(&body_of(image, row, HINT_WHAT)?)
        .into_iter()
        .filter(|call| call.at > site)
        .take_while(|call| hinted == Hinted::Next || text_element(image, call.target).is_none())
        .map(|call| call.target)
        .filter(|&target| moves(image, target, size) && protoncord_hook::arguments::arguments(image, target) == Some(3));
    match hinted {
        Hinted::Next => setters.next().ok_or_else(|| format!("{HINT_WHAT} is given none")),
        Hinted::Other => {
            let strings: Vec<(usize, usize)> =
                setters.filter_map(|target| Some((target, string_field(image, target, size)?))).collect();
            match strings[..] {
                [(_, label), (placeholder, field)] if field != label => Ok(placeholder),
                _ => Err(format!("{HINT_WHAT} is handed {} strings, not two", strings.len())),
            }
        }
    }
}

pub(crate) fn text_at(image: &Image, row: usize, hint_row: usize) -> Result<TextParts, String> {
    let (new, into_any, size) = text_input_of(image, row)?;
    let (anchor, hinted) = HINT_ANCHORS
        .into_iter()
        .find(|(anchor, _)| code::loads_text(image, hint_row, anchor).is_some())
        .ok_or_else(|| format!("{HINT_WHAT} changed"))?;
    Ok(TextParts { new, placeholder: placeholder_at(image, hint_row, anchor, hinted, size)?, into_any, size })
}

/// What builds a control made of its ID and its state: a colour picker or
/// a slider.
#[derive(Clone, Copy, Debug)]
pub(crate) struct NamedParts {
    /// `new(out, id, len, &Entity<State>)`.
    pub(crate) new: usize,
    /// The control into an `AnyElement`: `(out, &control)`.
    pub(crate) into_any: usize,
}

/// Reads [`NamedParts`] from the function at `row`, which makes the control
/// Phoenix calls `name` with the ID `anchor`.
fn named_at(image: &Image, row: usize, anchor: &[u8], name: &[u8], what: &str) -> Result<NamedParts, String> {
    let site = code::loads_text(image, row, anchor).ok_or_else(|| format!("{what} changed"))?;
    let body = body_of(image, row, what)?;
    let calls = builder_calls(image, &body);
    let mut after = calls.iter().filter(|call| call.at > site);
    let new = after.next().ok_or_else(|| format!("{what} is not made after its ID"))?;
    if !matches!(new.args[1], Value::Static(text) if image.read(text, anchor.len()) == Some(anchor))
        || matches!(new.args[2], Value::Immediate(length) if length != anchor.len() as u64)
        || protoncord_hook::arguments::arguments(image, new.target) != Some(4)
    {
        return Err(format!("{what} is not made of its ID and its state"));
    }
    let into_any = after
        .find(|call| names_control(image, call.target, name))
        .ok_or_else(|| format!("{what} is not made an element"))?;
    Ok(NamedParts { new: new.target, into_any: into_any.target })
}

const PICKER_WHAT: &str = "Phoenix's colour picker of an ID";

pub(crate) fn picker_at(image: &Image, row: usize) -> Result<NamedParts, String> {
    let anchor = PICKER_ANCHORS
        .into_iter()
        .find(|anchor| code::loads_text(image, row, anchor).is_some())
        .ok_or_else(|| format!("{PICKER_WHAT} changed"))?;
    named_at(image, row, anchor, PICKER_NAME, PICKER_WHAT)
}

pub(crate) fn slider_at(image: &Image, row: usize) -> Result<NamedParts, String> {
    named_at(image, row, SLIDER_ANCHOR, SLIDER_NAME, "Phoenix's suppression level slider")
}

/// What makes a colour picker's state, read from the function at
/// `function`: one of Phoenix's `App::new::<ColorPickerState, _>` whose
/// closure holds the colour to start at, as text.
#[derive(Clone, Copy, Debug)]
pub(crate) struct PickerNew {
    pub(crate) function: usize,
    pub(crate) map: usize,
    /// How large a `ColorPickerState` is.
    pub(crate) size: usize,
    /// `ColorPickerState::new`, as this maker calls it.
    built: usize,
}

pub(crate) fn picker_new_at(image: &Image, function: usize) -> Result<PickerNew, String> {
    let body = body_of(image, function, "the maker of a colour picker's state")?;
    let map = entity_map(&body)?;
    let closure = closure_of(&body).ok_or("the maker of a colour picker's state keeps no closure")?;
    // The closure's text is handed on as it is: `mov rdx, [closure + 8]`
    // and `mov r8, [closure + 16]` before the call.
    let handed: Vec<usize> = body
        .iter()
        .enumerate()
        .filter(|(_, instruction)| instruction.mnemonic() == Mnemonic::Call && instruction.op0_kind() == OpKind::NearBranch64)
        .filter(|&(index, _)| {
            let before = &body[index.saturating_sub(6)..index];
            let word = |register: Register, offset: u64| {
                before.iter().any(|loaded| {
                    loaded.code() == Code::Mov_r64_rm64
                        && loaded.op0_register() == register
                        && loaded.op1_kind() == OpKind::Memory
                        && loaded.memory_base() == closure
                        && loaded.memory_index() == Register::None
                        && loaded.memory_displacement64() == offset
                })
            };
            word(Register::RDX, 8) && word(Register::R8, 16)
        })
        .map(|(_, instruction)| instruction.near_branch64() as usize)
        .collect();
    let [built] = handed[..] else {
        return Err(format!("the maker of a colour picker's state hands its text on {} times", handed.len()));
    };
    // Nothing else of the closure is read.
    let read = body
        .iter()
        .filter(|instruction| instruction.memory_base() == closure && instruction.mnemonic() != Mnemonic::Lea)
        .count();
    if read != 2 {
        return Err("the maker of a colour picker's state reads more than a text".into());
    }
    let size = moved_size(&body).ok_or("the maker of a colour picker's state does not move the state")?;
    Ok(PickerNew { function, map, size, built })
}

/// The maker of a colour picker's state that does the least besides, among
/// those that call what most of them call: `ColorPickerState::new`.
pub(crate) fn find_picker_new(image: &Image) -> Result<usize, String> {
    let makers = state_makers(image, PICKER_STATE)?;
    let found: Vec<(PickerNew, usize)> = makers
        .iter()
        .filter_map(|(start, body)| Some((picker_new_at(image, *start).ok()?, code::calls(body).len())))
        .collect();
    let mut built: HashMap<usize, usize> = HashMap::new();
    for (maker, _) in &found {
        *built.entry(maker.built).or_default() += 1;
    }
    let most = built.iter().max_by_key(|&(&target, &count)| (count, std::cmp::Reverse(target))).map(|(&target, _)| target);
    found
        .iter()
        .filter(|(maker, _)| Some(maker.built) == most)
        .min_by_key(|(maker, calls)| (*calls, maker.function))
        .map(|(maker, _)| maker.function)
        .ok_or_else(|| format!("nothing makes a colour picker's state from a text, of {} makers", makers.len()))
}

/// What makes a slider's state, read from the function at `function`: one
/// of Phoenix's `App::new::<SliderState, _>` whose closure is the value to
/// start at, and where `SliderState::new` puts what a slider goes by.
#[derive(Clone, Copy, Debug)]
pub(crate) struct SliderNew {
    pub(crate) function: usize,
    pub(crate) map: usize,
    /// Where in a `SliderState` its value, its ends and its step are.
    pub(crate) value: usize,
    pub(crate) low: usize,
    pub(crate) high: usize,
    pub(crate) step: usize,
}

pub(crate) fn slider_new_at(image: &Image, function: usize) -> Result<SliderNew, String> {
    /// `1.0f32`, the step of a new slider.
    const ONE: u64 = 0x3f80_0000;
    let body = body_of(image, function, "the maker of a slider's state")?;
    let map = entity_map(&body)?;
    let closure = closure_of(&body).ok_or("the maker of a slider's state keeps no closure")?;
    if protoncord_hook::arguments::arguments(image, function) != Some(3) {
        return Err("the maker of a slider's state takes more than a value".into());
    }
    // The closure is the value and nothing else: `movss xmm3, [closure]`.
    let reads: Vec<usize> = body
        .iter()
        .enumerate()
        .filter(|(_, instruction)| instruction.memory_base() == closure && instruction.mnemonic() != Mnemonic::Lea)
        .map(|(index, _)| index)
        .collect();
    let [read] = reads[..] else {
        return Err(format!("the maker of a slider's state reads its closure {} times", reads.len()));
    };
    if body[read].mnemonic() != Mnemonic::Movss || body[read].op0_register() != Register::XMM3 || body[read].memory_displacement64() != 0 {
        return Err("the maker of a slider's state does not start from its closure's value".into());
    }
    let built = body[read..]
        .iter()
        .find(|instruction| instruction.mnemonic() == Mnemonic::Call && instruction.op0_kind() == OpKind::NearBranch64)
        .map(|instruction| instruction.near_branch64() as usize)
        .ok_or("the maker of a slider's state makes nothing of its value")?;
    let made = body_of(image, built, "SliderState::new")?;
    let of_state = |instruction: &Instruction| {
        instruction.op0_kind() == OpKind::Memory && instruction.memory_base() == Register::RCX && instruction.memory_index() == Register::None
    };
    let step = made
        .iter()
        .find(|instruction| instruction.code() == Code::Mov_rm32_imm32 && of_state(instruction) && instruction.immediate(1) == ONE)
        .map(|instruction| instruction.memory_displacement64() as usize)
        .ok_or("SliderState::new sets no step")?;
    // Its ends are stored first, the low one before the high one, then the
    // value held between them.
    let stored: Vec<usize> = made
        .iter()
        .filter(|instruction| instruction.mnemonic() == Mnemonic::Movss && of_state(instruction))
        .map(|instruction| instruction.memory_displacement64() as usize)
        .collect();
    let [low, high, value] = stored[..] else {
        return Err(format!("SliderState::new stores {} numbers, not three", stored.len()));
    };
    let mut places = [value, low, high, step];
    places.sort_unstable();
    if places.windows(2).any(|pair| pair[1] - pair[0] < 4) || places[3] + 4 > SLIDER_STATE_SIZE {
        return Err("SliderState::new does not lay a slider's numbers out apart".into());
    }
    Ok(SliderNew { function, map, value, low, high, step })
}

/// The maker of a slider's state that starts from a value and does the
/// least besides.
pub(crate) fn find_slider_new(image: &Image) -> Result<usize, String> {
    let makers = state_makers(image, SLIDER_STATE)?;
    makers
        .iter()
        .filter(|(start, _)| slider_new_at(image, *start).is_ok())
        .min_by_key(|(start, body)| (code::calls(body).len(), *start))
        .map(|&(start, _)| start)
        .ok_or_else(|| format!("nothing makes a slider's state from a value, of {} makers", makers.len()))
}

/// What builds a `Select`, read from Phoenix's developer options.
#[derive(Clone, Copy, Debug)]
pub(crate) struct SelectParts {
    /// `Select::new(out, id, len)`.
    pub(crate) new: usize,
    /// What gives it its [`Choice`]s, as [`Adding`] says.
    pub(crate) options: usize,
    pub(crate) adding: Adding,
    /// `Select::selected(out, self, value, len)`; a null value is none.
    pub(crate) selected: usize,
    /// `Select -> AnyElement`: `(out, &select)`.
    pub(crate) into_any: usize,
    pub(crate) size: usize,
    /// `Option<Rc<dyn Fn(SharedString, &mut Window, &mut App)>>`.
    pub(crate) on_change: usize,
    /// `Div::child::<AnyElement>(out, div, &element)`.
    pub(crate) child_any: usize,
}

/// How a dropdown is given its options. Up to 2.0.101321 by a builder,
/// `options(out, self, first, end)`, that extends the dropdown's list of
/// options and moves the dropdown on. Since 2.0.101652 that builder is
/// inlined: the page extends the list where it lies in the dropdown,
/// `extend(&mut list, first, end)`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Adding {
    Builder,
    /// The offset of the list in the dropdown.
    InPlace(usize),
}

/// How the call `options` gives a dropdown of `size` bytes, which the call
/// `before` built, its options of `stride` bytes each: what extends the
/// list steps through the options by their size, and is either called by
/// a builder of the dropdown or handed the list inside the dropdown.
fn adding(image: &Image, before: &Call, options: &Call, size: usize, stride: usize) -> Result<Adding, String> {
    let steps = |function: usize| {
        code::function(image, function).is_some_and(|body| {
            body.iter().any(|instruction| {
                instruction.mnemonic() == Mnemonic::Add
                    && instruction.op0_kind() == OpKind::Register
                    && instruction.op1_kind() != OpKind::Register
                    && instruction.op1_kind() != OpKind::Memory
                    && instruction.immediate(1) as usize == stride
            })
        })
    };
    if moves(image, options.target, size) {
        let each = code::call_targets(image, options.target).and_then(|targets| targets.first().copied());
        return if each.is_some_and(steps) { Ok(Adding::Builder) } else { Err("options are not what Phoenix lists".into()) };
    }
    // A `Vec`: its capacity, its pointer and its length.
    const LIST: usize = 24;
    let offset = match (before.args[0], options.args[0]) {
        (Value::Frame(base, built), Value::Frame(other, list)) if base == other => {
            list.checked_sub(built).and_then(|offset| usize::try_from(offset).ok())
        }
        _ => None,
    }
    .filter(|&offset| offset > 0 && offset + LIST <= size)
    .ok_or("options are given neither by a builder nor in place")?;
    if protoncord_hook::arguments::arguments(image, options.target) != Some(3) || !steps(options.target) {
        return Err("options are not what Phoenix lists".into());
    }
    Ok(Adding::InPlace(offset))
}

/// Whether the code at `function` only moves an `AnyElement`, 32 bytes,
/// from its second argument to its first: what turning an element into
/// an element comes to. It is a leaf, with no unwind data to bound it.
fn moves_element(image: &Image, function: usize) -> bool {
    let Some(bytes) = image.read(function, 24) else { return false };
    // Besides the four moves, it may return its first argument.
    let moved: Vec<Instruction> = code::instructions(bytes, function)
        .take_while(|instruction| instruction.mnemonic() != Mnemonic::Ret)
        .take(6)
        .filter(|instruction| !(instruction.mnemonic() == Mnemonic::Mov && instruction.op0_register() == Register::RAX))
        .collect();
    let through = |base: Register, loads: bool| {
        let mut offsets: Vec<u64> = moved
            .iter()
            .filter(|instruction| {
                instruction.memory_base() == base
                    && instruction.memory_index() == Register::None
                    && (instruction.op0_kind() == OpKind::Register) == loads
                    && (if loads { instruction.op0_register() } else { instruction.op1_register() }).is_xmm()
            })
            .map(|instruction| instruction.memory_displacement64())
            .collect();
        offsets.sort_unstable();
        offsets == [0, 16]
    };
    moved.len() == 4 && through(Register::RDX, true) && through(Register::RCX, false)
}

/// Whether the function at `function` is `Div::child::<AnyElement>`: it
/// takes the element from its third argument as it is, adds it to the
/// `Div`'s children and moves the `Div` out. `Div::child` of anything
/// else first makes an element of it.
fn is_child_any(image: &Image, function: usize, div_size: usize) -> bool {
    let Some(body) = code::function(image, function) else { return false };
    let calls = code::calls(&body);
    let [first, _, last] = calls[..] else { return false };
    body.len() < 48
        && last.args[2] == Value::Immediate(div_size as u64)
        && index_of(&body, first.at).and_then(|index| code::argument_in(&body, index, Register::RDX)) == Some(Register::R8)
        && moves_element(image, first.target)
}

const SELECT_WHAT: &str = "Phoenix's dropdown of options in a table";

/// What builds a dropdown, and what its page calls once it has its ID.
struct Dropdown {
    new: usize,
    options: usize,
    adding: Adding,
    selected: usize,
    into_any: usize,
    size: usize,
    on_change: usize,
    after: Vec<usize>,
}

/// Reads [`Dropdown`] from the function at `row`, which makes one with the
/// ID `anchor` and holds it as `held` says.
fn dropdown_at(image: &Image, row: usize, anchor: &[u8], held: Held) -> Result<Dropdown, String> {
    let site = code::loads_text(image, row, anchor).ok_or_else(|| format!("{SELECT_WHAT} changed"))?;
    let body = body_of(image, row, SELECT_WHAT)?;
    let calls = builder_calls(image, &body);
    let after: Vec<&Call> = calls.iter().filter(|call| call.at > site).collect();
    let (new, description, options, selected, on_change, holder) = match (held, &after[..]) {
        // new, label, description, options, selected, on_change, a second
        // handler, then the settings row that holds it.
        (Held::Row, [new, _label, description, options, selected, on_change, _, holder, ..])
        // new, the label's translation, label, the description's
        // translation, description, options, selected, on_change, then the
        // element it becomes.
        | (Held::Alone, [new, _, _label, _, description, options, selected, on_change, holder, ..]) => {
            (*new, *description, *options, *selected, *on_change, *holder)
        }
        _ => return Err(format!("the dropdown is built in {} calls, too few", after.len())),
    };
    if !matches!(new.args[1], Value::Static(text) if image.read(text, anchor.len()) == Some(anchor))
        // The length may come by way of another register.
        || !matches!(new.args[2], Value::Unknown | Value::Immediate(_))
        || matches!(new.args[2], Value::Immediate(length) if length != anchor.len() as u64)
    {
        return Err("the dropdown is not made with its ID".into());
    }
    let size = code::function(image, selected.target)
        .and_then(|body| moved_size(&body))
        .ok_or("Select::selected does not move the dropdown")?;
    if !moves(image, on_change.target, size) {
        return Err("the dropdown's builders disagree on its size".into());
    }
    // Its options are two strings and a word, forty bytes apart.
    let adding = adding(image, description, options, size, size_of::<Choice>()).map_err(|error| format!("the dropdown's {error}"))?;
    let on_change = handler_slot(image, on_change.target).ok_or("the dropdown has no on_change")?;
    if on_change + 16 > size {
        return Err("the dropdown's on_change lies outside it".into());
    }
    let into_any = match held {
        Held::Row => row_element(image, holder.target, size)?,
        Held::Alone => holder.target,
    };
    if !names_control(image, into_any, SELECT_NAME) {
        return Err("the dropdown is not made an element after its handler".into());
    }
    Ok(Dropdown {
        new: new.target,
        options: options.target,
        adding,
        selected: selected.target,
        into_any,
        size,
        on_change,
        after: after.iter().map(|call| call.target).collect(),
    })
}

/// `Select -> AnyElement` as the settings row at `row` reaches it, for a
/// dropdown of `size` bytes: in either of two branches, in the function it
/// ends with.
fn row_element(image: &Image, row: usize, size: usize) -> Result<usize, String> {
    let inner = code::call_targets(image, row)
        .and_then(|targets| targets.last().copied())
        .ok_or("the dropdown's settings row is unmapped")?;
    let calls = code::call_targets(image, inner).ok_or("the dropdown's settings row is unmapped")?;
    let mut twice: Vec<usize> = calls
        .iter()
        .copied()
        .filter(|&target| calls.iter().filter(|&&other| other == target).count() == 2 && moves(image, target, size))
        .collect();
    twice.sort_unstable();
    twice.dedup();
    unique(twice, "Select into AnyElement")
}

pub(crate) fn select_at(image: &Image, row: usize, div_size: usize) -> Result<SelectParts, String> {
    let (anchor, held) = SELECT_ANCHORS
        .into_iter()
        .find(|(anchor, _)| code::loads_text(image, row, anchor).is_some())
        .ok_or_else(|| format!("{SELECT_WHAT} changed"))?;
    let Dropdown { new, options, adding, selected, into_any, size, on_change, after } = dropdown_at(image, row, anchor, held)?;
    let mut children: Vec<usize> = after.into_iter().filter(|&target| is_child_any(image, target, div_size)).collect();
    children.sort_unstable();
    children.dedup();
    let child_any = unique(children, "Div::child<AnyElement>")?;
    Ok(SelectParts { new, options, adding, selected, into_any, size, on_change, child_any })
}

/// Everything found of Phoenix's controls: a dropdown; a search bar with
/// what makes, fills and reads a field's state; a plain text input over
/// the same state; a colour picker and a slider, each with what makes its
/// state.
#[derive(Clone, Debug)]
pub(crate) struct Located {
    pub(crate) select: Result<SelectParts, String>,
    pub(crate) long_select: Result<LongSelectParts, String>,
    pub(crate) field: Result<(FieldParts, StateNew, usize, usize), String>,
    /// `FieldState::placeholder`.
    pub(crate) hint: Result<usize, String>,
    pub(crate) text: Result<TextParts, String>,
    pub(crate) picker: Result<(NamedParts, PickerNew), String>,
    pub(crate) slider: Result<(NamedParts, SliderNew), String>,
}

/// The cached sites the controls are read from.
pub(crate) struct Rows<'a> {
    pub(crate) select: &'a Result<usize, String>,
    pub(crate) long_select: &'a Result<usize, String>,
    pub(crate) long_hint: &'a Result<usize, String>,
    pub(crate) field: &'a Result<usize, String>,
    pub(crate) state_new: &'a Result<usize, String>,
    pub(crate) state_insert: &'a Result<usize, String>,
    pub(crate) state_hint: &'a Result<usize, String>,
    pub(crate) text: &'a Result<usize, String>,
    pub(crate) hint: &'a Result<usize, String>,
    pub(crate) picker: &'a Result<usize, String>,
    pub(crate) picker_new: &'a Result<usize, String>,
    pub(crate) slider: &'a Result<usize, String>,
    pub(crate) slider_new: &'a Result<usize, String>,
}

/// Reads the builders from the cached sites.
pub(crate) fn locate_at(image: &Image, div_size: usize, rows: &Rows<'_>) -> Located {
    use crate::compatibility::check;
    // Optional controls can fall back independently. In particular, a
    // change to one picker must not take down the whole settings page.
    let select = check(|| select_at(image, rows.select.clone()?, div_size));
    let long_select = check(|| long_select_at(image, rows.long_select.clone()?, rows.long_hint.clone()?));
    let made = check(|| state_new_at(image, rows.state_new.clone()?));
    let field = check(|| {
        let parts = field_at(image, rows.field.clone()?)?;
        let made = made.clone()?;
        let insert = rows.state_insert.clone()?;
        let get = state_insert_at(image, insert, made.map)?;
        Ok((parts, made, insert, get))
    });
    let hint = check(|| state_hint_at(image, rows.state_hint.clone()?, made?.size));
    let text = check(|| text_at(image, rows.text.clone()?, rows.hint.clone()?));
    let picker = check(|| Ok((picker_at(image, rows.picker.clone()?)?, picker_new_at(image, rows.picker_new.clone()?)?)));
    let slider = check(|| Ok((slider_at(image, rows.slider.clone()?)?, slider_new_at(image, rows.slider_new.clone()?)?)));
    Located { select, long_select, field, hint, text, picker, slider }
}

/// One option as `Select::options` reads it: its value and its label,
/// both `&'static str`, and a word Phoenix's own table keeps beside them.
#[repr(C)]
struct Choice {
    value: *const u8,
    value_len: usize,
    label: *const u8,
    label_len: usize,
    kept: usize,
}

/// One option as `SearchableSelect::options` reads it: a word Phoenix's
/// own table keeps, and the name that is both its value and its label.
#[repr(C)]
struct Name {
    kept: usize,
    text: *const u8,
    len: usize,
}

/// How much of a slider's state is read and written: its numbers.
const SLIDER_STATE_SIZE: usize = 0x18;

/// Room for a control while it is built.
const CAPACITY: usize = 0x800;

#[repr(C, align(16))]
struct Room<const N: usize>([u8; N]);

type Built = Room<CAPACITY>;

impl Built {
    fn new() -> Box<Self> {
        Box::new(Room([0; CAPACITY]))
    }

    fn at(&mut self) -> *mut u8 {
        self.0.as_mut_ptr()
    }

    fn word(&self, offset: usize) -> usize {
        usize::from_le_bytes(self.0[offset..offset + 8].try_into().expect("eight bytes"))
    }

    fn set_word(&mut self, offset: usize, value: usize) {
        self.0[offset..offset + 8].copy_from_slice(&value.to_le_bytes());
    }
}

/// GPUI's `Entity<T>`: its ID (an index and a version), its type and its
/// reference. The host's copy is the one reference that is never dropped.
#[repr(C, align(8))]
#[derive(Clone, Copy)]
struct Entity([u8; 32]);

impl Entity {
    fn id(&self) -> (u32, u32) {
        let half = |at: usize| u32::from_le_bytes(self.0[at..at + 4].try_into().expect("four bytes"));
        (half(0), half(4))
    }
}

/// GPUI's `Context<T>`: the `App` and a weak reference to the entity,
/// which is laid out as a strong one is.
#[repr(C)]
struct Context {
    app: *mut c_void,
    entity: Entity,
}

type Setter = unsafe extern "C" fn(*mut u8, *mut u8, *const u8, usize) -> *mut u8;
type FieldNew = unsafe extern "C" fn(*mut u8, *const Entity) -> *mut u8;
type Placeholder = unsafe extern "C" fn(*mut u8, *mut u8, *mut SharedString) -> *mut u8;
type IntoAny = unsafe extern "C" fn(*mut u8, *mut u8) -> *mut u8;
type SelectNew = unsafe extern "C" fn(*mut u8, *const u8, usize) -> *mut u8;
/// What gives a dropdown its options of `T`, as [`Adding`] says.
enum Give<T> {
    /// `options(out, self, first, end)`.
    Builder(unsafe extern "C" fn(*mut u8, *mut u8, *const T, *const T) -> *mut u8),
    /// `extend(&mut list, first, end)`, and the list's offset.
    InPlace(unsafe extern "C" fn(*mut u8, *const T, *const T), usize),
}

impl<T> Give<T> {
    /// # Safety
    /// `function` gives a dropdown its options of `T` as `adding` says.
    unsafe fn found(function: usize, adding: Adding) -> Self {
        // SAFETY: forwarded from the caller.
        unsafe {
            match adding {
                Adding::Builder => Self::Builder(std::mem::transmute::<usize, _>(function)),
                Adding::InPlace(offset) => Self::InPlace(std::mem::transmute::<usize, _>(function), offset),
            }
        }
    }

    /// Gives the dropdown in `first` the options in `options`, and leaves
    /// it in `second`.
    ///
    /// # Safety
    /// `first` holds a dropdown this gives options to, and `options` are
    /// what it reads.
    unsafe fn give(&self, first: &mut Box<Built>, second: &mut Box<Built>, options: std::ops::Range<*const T>) {
        // SAFETY: forwarded from the caller.
        unsafe {
            match self {
                Self::Builder(build) => {
                    build(second.at(), first.at(), options.start, options.end);
                }
                Self::InPlace(extend, offset) => {
                    extend(first.at().add(*offset), options.start, options.end);
                    std::mem::swap(first, second);
                }
            }
        }
    }
}
type MakeState = unsafe extern "C" fn(*mut Entity, *mut c_void, *mut c_void) -> *mut Entity;
type Insert = unsafe extern "C" fn(*mut u8, *const u8, usize, *mut c_void, *mut Context);
type EntityGet = unsafe extern "C" fn(*mut u8, u32, u32) -> *mut u8;
/// `FieldState::placeholder(out, self, text, len)`.
type Hint = unsafe extern "C" fn(*mut u8, *mut u8, *const u8, usize) -> *mut u8;
/// A control made of its ID and its state.
type Named = unsafe extern "C" fn(*mut u8, *const u8, usize, *const Entity) -> *mut u8;
/// `App::new` for a colour picker's state, whose closure is a word and
/// the text of the colour to start at.
type MakePicker = unsafe extern "C" fn(*mut Entity, *mut c_void, *const [usize; 3], usize) -> *mut Entity;
/// `App::new` for a slider's state, whose closure is the value to start at.
type MakeSlider = unsafe extern "C" fn(*mut Entity, *mut c_void, *const f32) -> *mut Entity;

struct SelectFns {
    new: SelectNew,
    options: Give<Choice>,
    selected: Setter,
    into_any: IntoAny,
    on_change: usize,
    child_any: DivChildAny,
}

struct LongSelectFns {
    new: SelectNew,
    options: Give<Name>,
    hints: [Placeholder; 2],
    selected: Setter,
    into_any: IntoAny,
    on_change: usize,
}

/// What makes, fills and reads a field's state, and reads any entity.
struct StateFns {
    make: MakeState,
    insert: Insert,
    get: EntityGet,
    /// Where Phoenix has it: without it a search says only "Search".
    hint: Option<Hint>,
    map: usize,
    state_size: usize,
}

struct SearchFns {
    new: FieldNew,
    id: Setter,
    placeholder: Placeholder,
    into_any: IntoAny,
    on_change: usize,
}

struct TextFns {
    new: FieldNew,
    placeholder: Placeholder,
    into_any: IntoAny,
}

struct PickerFns {
    new: Named,
    into_any: IntoAny,
    make: MakePicker,
    state_size: usize,
}

struct SliderFns {
    new: Named,
    into_any: IntoAny,
    make: MakeSlider,
    places: SliderNew,
}

/// Phoenix's controls, as far as they were found.
pub(super) struct Controls {
    select: Option<SelectFns>,
    long_select: Option<LongSelectFns>,
    state: Option<StateFns>,
    search: Option<SearchFns>,
    text: Option<TextFns>,
    picker: Option<PickerFns>,
    slider: Option<SliderFns>,
}

// SAFETY: immutable after install; only function pointers and offsets.
unsafe impl Send for Controls {}
unsafe impl Sync for Controls {}

static CONTROLS: OnceLock<Controls> = OnceLock::new();
/// Use actual installation results, including size constraints and controls
/// that depend on other builders. The settings page provides fallbacks.
pub(super) fn fallbacks() -> Vec<&'static str> {
    let Some(controls) = CONTROLS.get() else { return vec!["settings fields"] };
    [
        ("dropdowns", controls.select.is_some()),
        ("searchable dropdowns", controls.long_select.is_some()),
        ("search fields", controls.search.is_some()),
        ("text fields", controls.text.is_some()),
        ("colour pickers", controls.picker.is_some()),
        ("sliders", controls.slider.is_some()),
    ].into_iter().filter_map(|(name, found)| (!found).then_some(name)).collect()
}

/// What was not found, to be said once the log is open: the controls are
/// located before it is.
static UNSAID: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// Says in the log that a control is not Discord's, now or once it opens.
fn warn(message: String) {
    if crate::log_open() {
        crate::log("settings", "WARN", &message);
    } else {
        UNSAID.lock().unwrap_or_else(PoisonError::into_inner).push(message);
    }
}

/// Says what [`warn`] could not when it was told.
pub(super) fn say_unsaid() {
    if !crate::log_open() {
        return;
    }
    for message in std::mem::take(&mut *UNSAID.lock().unwrap_or_else(PoisonError::into_inner)) {
        crate::log("settings", "WARN", &message);
    }
}

/// Takes what was located. A part that was not found is said once, and
/// the pages draw their own in its place.
pub(super) fn install(located: Located) {
    use std::mem::transmute as function;
    let own = |what: &str, error: &str| warn(format!("{what} are ProtonnCord's own: {error}"));
    let select = match located.select {
        Ok(parts) if parts.size <= CAPACITY => {
            // SAFETY: the locator checked each function's role and arguments.
            Some(unsafe {
                SelectFns {
                    new: function::<usize, SelectNew>(parts.new),
                    options: Give::found(parts.options, parts.adding),
                    selected: function::<usize, Setter>(parts.selected),
                    into_any: function::<usize, IntoAny>(parts.into_any),
                    on_change: parts.on_change,
                    child_any: function::<usize, DivChildAny>(parts.child_any),
                }
            })
        }
        Ok(parts) => {
            own("dropdowns", &format!("Discord's is {:#x} bytes, more than there is room for", parts.size));
            None
        }
        Err(error) => {
            own("dropdowns", &error);
            None
        }
    };
    let (mut state, mut search) = (None, None);
    match located.field {
        Ok((parts, made, insert, get)) if parts.size <= CAPACITY && (64..=0x1000).contains(&made.size) => {
            // SAFETY: as above.
            unsafe {
                state = Some(StateFns {
                    make: function::<usize, MakeState>(made.function),
                    insert: function::<usize, Insert>(insert),
                    get: function::<usize, EntityGet>(get),
                    hint: located.hint.clone().ok().map(|hint| function::<usize, Hint>(hint)),
                    map: made.map,
                    state_size: made.size,
                });
                search = Some(SearchFns {
                    new: function::<usize, FieldNew>(parts.new),
                    id: function::<usize, Setter>(parts.id),
                    placeholder: function::<usize, Placeholder>(parts.placeholder),
                    into_any: function::<usize, IntoAny>(parts.into_any),
                    on_change: parts.on_change,
                });
            }
        }
        Ok(_) => own("text fields", "Discord's is larger than there is room for"),
        Err(error) => own("text fields", &error),
    }
    // Everything else is added to a row with what the dropdown was found
    // with, and its state read with what a field's is.
    let able = select.is_some() && state.is_some();
    let map = state.as_ref().map(|state| state.map);
    let text = match located.text {
        // SAFETY: as above.
        Ok(parts) if able && parts.size <= CAPACITY => Some(unsafe {
            TextFns {
                new: function::<usize, FieldNew>(parts.new),
                placeholder: function::<usize, Placeholder>(parts.placeholder),
                into_any: function::<usize, IntoAny>(parts.into_any),
            }
        }),
        Ok(_) => None,
        Err(error) => {
            own("fields that are not searches", &error);
            None
        }
    };
    let picker = match located.picker {
        // SAFETY: as above.
        Ok((parts, made)) if able && Some(made.map) == map && (16..=0x400).contains(&made.size) => Some(unsafe {
            PickerFns {
                new: function::<usize, Named>(parts.new),
                into_any: function::<usize, IntoAny>(parts.into_any),
                make: function::<usize, MakePicker>(made.function),
                state_size: made.size,
            }
        }),
        Ok(_) => None,
        Err(error) => {
            own("colour pickers", &error);
            None
        }
    };
    let slider = match located.slider {
        // SAFETY: as above.
        Ok((parts, made)) if able && Some(made.map) == map => Some(unsafe {
            SliderFns {
                new: function::<usize, Named>(parts.new),
                into_any: function::<usize, IntoAny>(parts.into_any),
                make: function::<usize, MakeSlider>(made.function),
                places: made,
            }
        }),
        Ok(_) => None,
        Err(error) => {
            own("sliders", &error);
            None
        }
    };
    let long_select = match located.long_select {
        // SAFETY: as above.
        Ok(parts) if select.is_some() && parts.size <= CAPACITY => Some(unsafe {
            LongSelectFns {
                new: function::<usize, SelectNew>(parts.new),
                options: Give::found(parts.options, parts.adding),
                hints: parts.hints.map(|hint| function::<usize, Placeholder>(hint)),
                selected: function::<usize, Setter>(parts.selected),
                into_any: function::<usize, IntoAny>(parts.into_any),
                on_change: parts.on_change,
            }
        }),
        Ok(_) => None,
        Err(error) => {
            warn(format!("long dropdowns have no search: {error}"));
            None
        }
    };
    let (state, search) = if select.is_some() { (state, search) } else { (None, None) };
    let _ = CONTROLS.set(Controls { select, long_select, state, search, text, picker, slider });
}

thread_local! {
    /// The window and `App` of the page being drawn on this thread.
    static FRAME: Cell<Option<(usize, usize)>> = const { Cell::new(None) };
}

/// While it lives, controls that keep a state can be made: Phoenix is
/// drawing a page with this window and `App`.
pub(crate) struct Frame(Option<(usize, usize)>);

impl Drop for Frame {
    fn drop(&mut self) {
        FRAME.with(|frame| frame.set(self.0));
    }
}

/// Phoenix's `App` behind `cx`, which a render is given either as the
/// `App` itself or as a `Context` that starts with it: whichever is the
/// `App` Phoenix set its theme on.
fn app_of(cx: *mut c_void) -> Option<*mut c_void> {
    let app = crate::palette::app()?;
    if cx.is_null() {
        return None;
    }
    if cx == app {
        return Some(cx);
    }
    // SAFETY: a `Context` is at least a pointer long.
    (unsafe { cx.cast::<*mut c_void>().read_unaligned() } == app).then_some(app)
}

/// Says a page is being drawn with `window` and `cx`, and copies what was
/// typed in Phoenix's fields since the last one to where pages read it.
pub(crate) fn frame(window: *mut c_void, cx: *mut c_void) -> Frame {
    let now = app_of(cx).filter(|_| !window.is_null()).map(|app| (window as usize, app as usize));
    let previous = FRAME.with(|frame| frame.replace(now));
    if let Some((_, app)) = now {
        typed(app as *mut c_void);
    }
    Frame(previous)
}

/// A field's state, and what the pages know of it.
struct Live {
    entity: Entity,
    /// The text the state held when it was last read.
    seen: String,
    /// What is told of text typed in the field, once it has been left
    /// alone for [`SETTLED`].
    commit: Option<Commit>,
    /// When text was last typed that `commit` has not been told of.
    typed: Option<Instant>,
    /// The user has typed in it and not left it: it keeps its text and the
    /// keyboard, whatever the page has made of the text so far. A number
    /// held to its range is not held at the "1" of "120".
    editing: bool,
    /// The user did what leaves it: they are out of it once Phoenix has
    /// dealt with that, and the page's text shows.
    leaving: bool,
}

/// What is told of a colour picker or a slider the user moved: its name,
/// what it is at (a colour as `0xRRGGBB`, a slider's value) and whether
/// the user is done with it.
pub(crate) type Told<T> = fn(&'static str, T, bool);

/// A colour picker's or a slider's state, and what the pages know of it.
struct Moved<T> {
    entity: Entity,
    /// What the state held when it was last read.
    seen: T,
    told: Told<T>,
    /// When the user last moved it and has not been said to be done.
    moved: Option<Instant>,
}

/// A slider's ends and step, which its state is made with.
#[derive(Clone, Copy, PartialEq)]
struct Range {
    low: f32,
    high: f32,
    step: f32,
}

#[derive(Default)]
struct States {
    fields: HashMap<&'static str, Live>,
    pickers: HashMap<&'static str, Moved<u32>>,
    sliders: HashMap<&'static str, (Moved<f32>, Range)>,
}

// SAFETY: an entity handle is plain bytes; it is only used on Phoenix's
// UI thread.
unsafe impl Send for States {}

static LIVE: Mutex<Option<States>> = Mutex::new(None);
/// Whether any control with a state was ever made: until then, nothing
/// the user does is looked into.
static ANY: AtomicBool = AtomicBool::new(false);
/// Whether a thread is waiting to have what was typed or moved settled.
static WAITING: AtomicBool = AtomicBool::new(false);
/// Whether the states are about to be read on Phoenix's UI thread, and
/// whether the mouse was let go since they last were.
static READING: AtomicBool = AtomicBool::new(false);
static LET_GO: AtomicBool = AtomicBool::new(false);
/// How many times the user did something a control may have changed by,
/// and whether a thread is waiting to have the states read once more
/// after the last of them.
static INPUTS: AtomicUsize = AtomicUsize::new(0);
/// Whether the mouse's button is down in Phoenix's window: what is
/// dragged is not done with while it is, however still it is held.
static HELD: AtomicBool = AtomicBool::new(false);
static TRAILING: AtomicBool = AtomicBool::new(false);
/// Where in a `FieldState` its text is, once found; `Some(None)` when it
/// could not be, and the pages draw their own fields.
static TEXT_AT: OnceLock<Option<usize>> = OnceLock::new();
/// Where in a `ColorPickerState` the colour being picked is, as its hue,
/// saturation and brightness, and whether the hue is in degrees.
static COLOUR_AT: OnceLock<Option<(usize, bool)>> = OnceLock::new();

/// How long after the last key or drag what a control holds is taken as
/// what was meant.
const SETTLED: Duration = Duration::from_millis(600);
/// How long Phoenix is given to deal with a key or the mouse before the
/// states are read for the last time: it puts off some of what it does
/// with them to the frame it draws next.
const DEALT_WITH: Duration = Duration::from_millis(80);

fn live<T>(f: impl FnOnce(&mut States) -> T) -> T {
    let mut guard = LIVE.lock().unwrap_or_else(PoisonError::into_inner);
    f(guard.get_or_insert_with(States::default))
}

/// Whether two texts are one to a field: a page may trim what was typed
/// or write a colour its own way, and the field keeps what was typed.
fn same(left: &str, right: &str) -> bool {
    left.trim().eq_ignore_ascii_case(right.trim())
}

/// Whether `length` bytes at `address` can be read.
fn readable(address: usize, length: usize) -> bool {
    use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEMORY_BASIC_INFORMATION, PAGE_GUARD, PAGE_NOACCESS, VirtualQuery};
    if address < 0x10000 || length == 0 {
        return false;
    }
    let Some(end) = address.checked_add(length) else { return false };
    let mut at = address;
    while at < end {
        // SAFETY: VirtualQuery only reads the address space's layout.
        let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        if unsafe { VirtualQuery(at as *const c_void, &mut info, size_of::<MEMORY_BASIC_INFORMATION>()) } == 0
            || info.State != MEM_COMMIT
            || info.Protect & (PAGE_GUARD | PAGE_NOACCESS) != 0
        {
            return false;
        }
        at = info.BaseAddress as usize + info.RegionSize;
    }
    true
}

/// The longest text read out of a field.
const LONGEST: usize = 1 << 16;

/// The text of the `SharedString` at `at`: bytes kept in the string
/// itself, a `&'static str`, or an `Arc<str>` whose bytes follow its two
/// counts.
///
/// # Safety
/// `at` is readable for a `SharedString`'s 24 bytes.
unsafe fn shared_text(at: *const u8) -> Option<String> {
    /// Below it, the tag is the length of a string kept in the value.
    const STATIC: u8 = 0x18;
    const ARC: u8 = 0x19;
    // SAFETY: the caller's guarantee.
    let (tag, pointer, length) = unsafe { (at.read(), at.add(8).cast::<usize>().read_unaligned(), at.add(16).cast::<usize>().read_unaligned()) };
    let bytes = match tag {
        // SAFETY: an inline string's bytes follow its length.
        tag if tag < STATIC => unsafe { std::slice::from_raw_parts(at.add(1), usize::from(tag)) },
        STATIC | ARC => {
            let start = if tag == ARC { pointer.checked_add(16)? } else { pointer };
            if length > LONGEST || (length > 0 && !readable(start, length)) {
                return None;
            }
            // SAFETY: the bytes were just checked to be readable.
            unsafe { std::slice::from_raw_parts(start as *const u8, length) }
        }
        _ => return None,
    };
    std::str::from_utf8(bytes).ok().map(str::to_owned)
}

impl StateFns {
    /// The first `size` bytes of `entity`'s state, where `app` still has
    /// it.
    fn state(&self, app: *mut c_void, entity: &Entity, size: usize) -> Option<*mut u8> {
        let (index, version) = entity.id();
        // SAFETY: `EntityMap::get` on the `App`'s own map, with the ID of
        // an entity the host holds a reference to.
        let state = unsafe { (self.get)(app.cast::<u8>().add(self.map), index, version) };
        (!state.is_null() && readable(state as usize, size)).then_some(state)
    }

    /// Makes an empty field's state.
    fn make(&self, window: *mut c_void, app: *mut c_void) -> Entity {
        let mut entity = Entity([0; 32]);
        // SAFETY: Phoenix's own `App::new` for a `FieldState`, with the
        // `App` and window of the page being drawn.
        unsafe { (self.make)(&raw mut entity, app, window) };
        entity
    }

    /// Types `text` into the state: into an empty one, it is its text.
    fn insert(&self, window: *mut c_void, app: *mut c_void, entity: &Entity, text: &str) -> bool {
        let Some(state) = self.state(app, entity, self.state_size) else { return false };
        let mut context = Context { app, entity: *entity };
        // SAFETY: `FieldState::insert` on the live state, with the text
        // borrowed for the call.
        unsafe { (self.insert)(state, text.as_ptr(), text.len(), window, &raw mut context) };
        true
    }

    /// Has `entity`'s state show `text` while it is empty.
    fn hint(&self, app: *mut c_void, entity: &Entity, text: &'static str) {
        let (Some(hint), Some(state)) = (self.hint, self.state(app, entity, self.state_size)) else { return };
        let mut moved = vec![0u8; self.state_size];
        // SAFETY: `FieldState::placeholder` takes the state by value: it
        // writes the text into the one it is handed, and moves that out.
        // Handed the live state, the state has its text; what is moved out
        // is the same state's bytes over again, and is only forgotten.
        unsafe { hint(moved.as_mut_ptr(), state, text.as_ptr(), text.len()) };
    }

    /// Where a `FieldState` keeps its text: found once, by typing a text
    /// no field holds into a state made for it and looking for the string
    /// that then holds it.
    fn text_at(&self, window: *mut c_void, app: *mut c_void) -> Option<usize> {
        *TEXT_AT.get_or_init(|| {
            const MARK: &str = "protonncord looks for a field's text here";
            let entity = self.make(window, app);
            if !self.insert(window, app, &entity, MARK) {
                crate::log("settings", "WARN", "text fields are ProtonnCord's own: Discord's field state cannot be read");
                return None;
            }
            let state = self.state(app, &entity, self.state_size)?;
            let found = (0..=self.state_size - 24).step_by(8).find(|&offset| {
                // SAFETY: within the state, which was checked readable.
                unsafe { shared_text(state.add(offset)) }.is_some_and(|text| text == MARK)
            });
            match found {
                Some(offset) => crate::log("settings", "INFO", &format!("Discord's text fields hold their text at {offset:#x}")),
                None => crate::log("settings", "WARN", "text fields are ProtonnCord's own: Discord's field state does not hold what is typed into it"),
            }
            found
        })
    }

    /// The text of `entity`'s state.
    fn text(&self, app: *mut c_void, entity: &Entity) -> Option<String> {
        let offset = TEXT_AT.get().copied().flatten()?;
        let state = self.state(app, entity, self.state_size)?;
        // SAFETY: the offset was found inside a state of this size.
        unsafe { shared_text(state.add(offset)) }
    }
}

/// A colour as a colour picker's state is made from it.
fn hex(colour: u32) -> String {
    format!("#{:06x}", colour & 0xff_ffff)
}

impl PickerFns {
    /// Makes the state of a picker that starts at `colour`.
    fn make(&self, app: *mut c_void, colour: u32) -> Entity {
        let text = hex(colour);
        let closure = [0, text.as_ptr() as usize, text.len()];
        let mut entity = Entity([0; 32]);
        // SAFETY: Phoenix's own `App::new` for a `ColorPickerState`, whose
        // closure borrows the text for the call.
        unsafe { (self.make)(&raw mut entity, app, &raw const closure, 0) };
        entity
    }

    /// Where a `ColorPickerState` keeps the colour being picked, as its
    /// hue, saturation and brightness, and whether the hue is in degrees:
    /// found once, in a state made from a colour no other part of it comes
    /// to. The bytes of the colour it was made from are in it too, and
    /// stay as they were while the user picks.
    fn colour_at(&self, states: &StateFns, app: *mut c_void) -> Option<(usize, bool)> {
        *COLOUR_AT.get_or_init(|| {
            // A blue a little grey: 210 degrees round, 17 parts in 30
            // saturated, 4 in 17 bright.
            const MARK: u32 = 0x1a_2b_3c;
            const HSV: [f32; 3] = [210.0 / 360.0, 34.0 / 60.0, 60.0 / 255.0];
            let entity = self.make(app, MARK);
            let state = states.state(app, &entity, self.state_size)?;
            let near = |value: f32, wanted: f32| (value - wanted).abs() < 0.002;
            let found: Vec<(usize, bool)> = (0..=self.state_size.saturating_sub(12))
                .step_by(4)
                .filter_map(|offset| {
                    // SAFETY: the state was checked readable for its size.
                    let [hue, saturation, brightness] = unsafe { state.add(offset).cast::<[f32; 3]>().read_unaligned() };
                    let degrees = near(hue / 360.0, HSV[0]);
                    ((degrees || near(hue, HSV[0])) && near(saturation, HSV[1]) && near(brightness, HSV[2])).then_some((offset, degrees))
                })
                .collect();
            match found[..] {
                [(offset, degrees)] => {
                    crate::log("settings", "INFO", &format!("Discord's colour pickers hold the colour being picked at {offset:#x}"));
                    Some((offset, degrees))
                }
                _ => {
                    crate::log("settings", "WARN", "colour pickers are ProtonnCord's own: Discord's does not hold the colour it was made with");
                    None
                }
            }
        })
    }

    /// The colour of `entity`'s state, `0xRRGGBB`.
    fn colour(&self, states: &StateFns, app: *mut c_void, entity: &Entity) -> Option<u32> {
        let (offset, degrees) = COLOUR_AT.get().copied().flatten()?;
        let state = states.state(app, entity, self.state_size)?;
        // SAFETY: the offset was found inside a state of this size.
        let [hue, saturation, brightness] = unsafe { state.add(offset).cast::<[f32; 3]>().read_unaligned() };
        if ![hue, saturation, brightness].iter().all(|part| part.is_finite()) {
            return None;
        }
        Some(rgb_of(if degrees { hue / 360.0 } else { hue }, saturation.clamp(0.0, 1.0), brightness.clamp(0.0, 1.0)))
    }
}

/// The colour `0xRRGGBB` with this hue (0 to 1, round and round), this
/// saturated and this bright.
fn rgb_of(hue: f32, saturation: f32, brightness: f32) -> u32 {
    let sixth = hue.rem_euclid(1.0) * 6.0;
    let within = sixth - sixth.floor();
    let low = brightness * (1.0 - saturation);
    let falling = brightness * (1.0 - saturation * within);
    let rising = brightness * (1.0 - saturation * (1.0 - within));
    let [red, green, blue] = match sixth as u32 % 6 {
        0 => [brightness, rising, low],
        1 => [falling, brightness, low],
        2 => [low, brightness, rising],
        3 => [low, falling, brightness],
        4 => [rising, low, brightness],
        _ => [brightness, low, falling],
    }
    .map(|part| (part.clamp(0.0, 1.0) * 255.0).round() as u8);
    u32::from_be_bytes([0, red, green, blue])
}

impl SliderFns {
    /// Makes the state of a slider at `value` between the ends of `range`.
    fn make(&self, states: &StateFns, app: *mut c_void, value: f32, range: Range) -> Option<Entity> {
        let mut entity = Entity([0; 32]);
        // SAFETY: Phoenix's own `App::new` for a `SliderState`, whose
        // closure is the value, borrowed for the call.
        unsafe { (self.make)(&raw mut entity, app, &raw const value) };
        let state = states.state(app, &entity, SLIDER_STATE_SIZE)?;
        // Phoenix's own maker has ends of its own: the state is given
        // these before anything is drawn from it.
        // SAFETY: the locator checked each number lies in the state.
        let set = |offset: usize, number: f32| unsafe { state.add(offset).cast::<f32>().write_unaligned(number) };
        set(self.places.low, range.low);
        set(self.places.high, range.high);
        set(self.places.step, range.step);
        set(self.places.value, value.clamp(range.low, range.high));
        Some(entity)
    }

    fn value(&self, states: &StateFns, app: *mut c_void, entity: &Entity) -> Option<f32> {
        let state = states.state(app, entity, SLIDER_STATE_SIZE)?;
        // SAFETY: within the state's numbers, which were checked readable.
        let value = unsafe { state.add(self.places.value).cast::<f32>().read_unaligned() };
        value.is_finite().then_some(value)
    }
}

/// Copies what was typed in each field to [`super::field`], and has a
/// field's commit told of it once the typing stops. Whether anything was.
fn typed(app: *mut c_void) -> bool {
    let Some(states) = CONTROLS.get().and_then(|controls| controls.state.as_ref()) else { return false };
    let (mut any, mut arm) = (false, false);
    live(|all| {
        for (key, field) in all.fields.iter_mut() {
            let Some(text) = states.text(app, &field.entity) else { continue };
            if text != field.seen {
                super::field::set_text(key, &text);
                field.seen = text;
                any = true;
                if field.commit.is_some() {
                    field.typed = Some(Instant::now());
                    field.editing = true;
                    arm = true;
                }
            }
        }
    });
    if arm {
        settle();
    }
    any
}

/// Tells of each colour picker and slider the user moved since they were
/// last read, and, where the mouse was `let_go`, that the user is done
/// with those. Whether anything was told.
fn moved(app: *mut c_void, let_go: bool) -> bool {
    let Some(controls) = CONTROLS.get() else { return false };
    let Some(states) = controls.state.as_ref() else { return false };
    let mut colours: Vec<(Told<u32>, &'static str, u32, bool)> = Vec::new();
    let mut values: Vec<(Told<f32>, &'static str, f32, bool)> = Vec::new();
    let mut arm = false;
    live(|all| {
        if let Some(pickers) = controls.picker.as_ref() {
            for (key, picker) in all.pickers.iter_mut() {
                let Some(colour) = pickers.colour(states, app, &picker.entity) else { continue };
                let changed = colour != picker.seen;
                picker.seen = colour;
                if changed {
                    picker.moved = Some(Instant::now());
                }
                let done = let_go && picker.moved.take().is_some();
                arm |= picker.moved.is_some();
                if changed || done {
                    colours.push((picker.told, key, colour, done));
                }
            }
        }
        if let Some(sliders) = controls.slider.as_ref() {
            for (key, (slider, _)) in all.sliders.iter_mut() {
                let Some(value) = sliders.value(states, app, &slider.entity) else { continue };
                let changed = value != slider.seen;
                slider.seen = value;
                if changed {
                    slider.moved = Some(Instant::now());
                }
                let done = let_go && slider.moved.take().is_some();
                arm |= slider.moved.is_some();
                if changed || done {
                    values.push((slider.told, key, value, done));
                }
            }
        }
    });
    if arm {
        settle();
    }
    let any = !colours.is_empty() || !values.is_empty();
    for (told, key, colour, done) in colours {
        told(key, colour, done);
    }
    for (told, key, value, done) in values {
        told(key, value, done);
    }
    any
}

/// Something the user did in Phoenix's window may have changed what a
/// control holds: a key, the mouse dragged with its button down, or the
/// button `let_go`. The states are read once Phoenix has dealt with it.
/// Called on Phoenix's UI thread, for every such message.
pub(crate) fn input(let_go: bool) {
    if !ANY.load(Ordering::Relaxed) {
        return;
    }
    if let_go {
        LET_GO.store(true, Ordering::Release);
    }
    INPUTS.fetch_add(1, Ordering::AcqRel);
    trail();
    if READING.swap(true, Ordering::AcqRel) {
        return;
    }
    let now = || {
        READING.store(false, Ordering::Release);
        read(false);
    };
    if crate::ui_thread::post(Box::new(now)).is_err() {
        READING.store(false, Ordering::Release);
    }
}

/// The mouse's button went down in Phoenix's window. Called on Phoenix's
/// UI thread.
/// `over` is the dropdown with a search it went down on, if any, and
/// `field` the text field.
pub(crate) fn pressed(over: Option<&'static str>, field: Option<&'static str>) {
    leave_fields(field);
    let entered = {
        let mut searched = searched();
        match over {
            Some(key) => {
                searched.leaving = false;
                searched.key.replace(key) != Some(key)
            }
            None => {
                searched.leaving = searched.key.is_some();
                false
            }
        }
    };
    if entered {
        redraw();
    }
    HELD.store(true, Ordering::Release);
    input(false);
}

/// The mouse's button was let go: what was dragged is done with. Called
/// on Phoenix's UI thread.
pub(crate) fn let_go() {
    HELD.store(false, Ordering::Release);
    leave();
    input(true);
}

/// The dropdown with a search the user is in: the one the mouse was last
/// pressed on, until it is pressed somewhere else. Discord's dropdown
/// keeps its chosen option as the text of its search, so what is typed
/// in it is typed after the option's name and finds nothing. While the
/// user is in one it is given no chosen option, and what it shows with
/// nothing typed is the choice: the search starts empty. An open one
/// keeps its text whatever it is given, so the one the mouse is over is
/// made so before it is pressed.
struct Searched {
    key: Option<&'static str>,
    /// The one the mouse is over.
    under: Option<&'static str>,
    /// The mouse went down somewhere else: the user is out of it once
    /// Phoenix has dealt with that press, which may be on one of its
    /// options, found by what its list shows now.
    leaving: bool,
}

fn searched() -> std::sync::MutexGuard<'static, Searched> {
    static SEARCHED: Mutex<Searched> = Mutex::new(Searched { key: None, under: None, leaving: false });
    SEARCHED.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Whether a dropdown with a search is open.
pub(crate) fn searching() -> bool {
    searched().key.is_some()
}

/// Has Phoenix draw its window again, and what the host draws in it:
/// what a dropdown is given changed.
fn redraw() {
    crate::palette::refresh_windows_ui();
    crate::window::refresh();
}

/// As [`redraw`], from any thread.
pub(super) fn redraw_soon() {
    let _ = crate::ui_thread::post(Box::new(redraw));
}

/// Has the window drawn again a little later, twice: for a control that
/// has just been put on the page. Discord's colour picker has been seen
/// with its square half painted in its first frame, and left so until
/// something else had Phoenix draw another.
pub(crate) fn redraw_once_made() {
    let _ = std::thread::Builder::new().name("protoncord-redraw".into()).stack_size(64 * 1024).spawn(|| {
        for wait in MADE_AFTER {
            std::thread::sleep(wait);
            let _ = crate::ui_thread::post(Box::new(redraw));
        }
    });
}

/// How long after a control is put on the page it is drawn again, each
/// counted from the one before.
const MADE_AFTER: [Duration; 2] = [Duration::from_millis(150), Duration::from_millis(450)];

/// The user is in no dropdown now: one of its options was taken, or
/// another page is shown.
pub(crate) fn shut() {
    let was = {
        let mut searched = searched();
        searched.leaving = false;
        searched.key.take()
    };
    if was.is_some() {
        redraw();
    }
}

/// The keyboard was taken out of whatever had it with Tab, or what was
/// open was shut with Escape.
pub(crate) fn left_by_key() {
    leave_fields(None);
    {
        let mut searched = searched();
        searched.leaving = searched.key.is_some();
    }
    leave();
}

/// The user leaves the fields they typed in, all but `still`: with a press
/// elsewhere, a key, or for another window. Called with [`input`], whose
/// last read has them out of those.
pub(crate) fn leave_fields(still: Option<&'static str>) {
    if !ANY.load(Ordering::Relaxed) {
        return;
    }
    live(|all| {
        for (key, field) in all.fields.iter_mut() {
            field.leaving = field.editing && still != Some(*key);
        }
    });
}

/// Has the user out of the fields they were leaving. Whether they were in
/// any.
fn left_fields() -> bool {
    live(|all| {
        let mut any = false;
        for field in all.fields.values_mut().filter(|field| field.leaving) {
            (field.editing, field.leaving) = (false, false);
            any = true;
        }
        any
    })
}

/// Has the user out of the dropdown they are leaving, [`DEALT_WITH`] from
/// now on Phoenix's UI thread.
fn leave() {
    if !searched().leaving {
        return;
    }
    let _ = std::thread::Builder::new().name("protoncord-dropdown".into()).stack_size(64 * 1024).spawn(|| {
        std::thread::sleep(DEALT_WITH);
        let _ = crate::ui_thread::post(Box::new(|| {
            if searched().leaving {
                shut();
            }
        }));
    });
}

/// The mouse moved in Phoenix's window with its button up. If it was last
/// known down, it was let go where the window did not hear of it.
/// `over` is the dropdown with a search it is on, if any.
pub(crate) fn hovered(over: Option<&'static str>) {
    mouse_over(over);
    if HELD.swap(false, Ordering::AcqRel) {
        leave();
        input(true);
    }
}

/// The mouse is over the dropdown with a search `over`, or over none: it
/// moved, or left the window. Called on Phoenix's UI thread.
pub(crate) fn mouse_over(over: Option<&'static str>) {
    let moved = {
        let mut searched = searched();
        std::mem::replace(&mut searched.under, over) != over
    };
    if moved {
        redraw();
    }
}

/// Reads every state and tells of what changed. The `last` read after
/// something the user did is the one that forgets the mouse was let go:
/// what Phoenix put off may only show by then.
fn read(last: bool) {
    let let_go = if last { LET_GO.swap(false, Ordering::AcqRel) } else { LET_GO.load(Ordering::Acquire) };
    let Some(app) = crate::palette::app() else { return };
    // All are read, whichever changed.
    let (typed, moved, left) = (typed(app), moved(app, let_go), last && left_fields());
    if typed || moved || left {
        crate::palette::refresh_windows_ui();
        crate::window::refresh();
    }
}

/// Has the states read once more on Phoenix's UI thread, [`DEALT_WITH`]
/// after the last thing the user did.
fn trail() {
    if TRAILING.swap(true, Ordering::AcqRel) {
        return;
    }
    let started = std::thread::Builder::new().name("protoncord-controls".into()).stack_size(64 * 1024).spawn(|| {
        loop {
            let seen = INPUTS.load(Ordering::Acquire);
            std::thread::sleep(DEALT_WITH);
            if INPUTS.load(Ordering::Acquire) != seen {
                continue;
            }
            let _ = crate::ui_thread::post(Box::new(|| read(true)));
            TRAILING.store(false, Ordering::Release);
            // Something done since is waited for here, unless the thread
            // it started already does.
            if INPUTS.load(Ordering::Acquire) == seen || TRAILING.swap(true, Ordering::AcqRel) {
                break;
            }
        }
    });
    if started.is_err() {
        TRAILING.store(false, Ordering::Release);
    }
}

/// Has [`settled`] run on Phoenix's UI thread once the typing or dragging
/// has had time to stop.
fn settle() {
    if WAITING.swap(true, Ordering::AcqRel) {
        return;
    }
    let started = std::thread::Builder::new().name("protoncord-fields".into()).stack_size(64 * 1024).spawn(|| {
        std::thread::sleep(SETTLED);
        WAITING.store(false, Ordering::Release);
        let _ = crate::ui_thread::post(Box::new(settled));
    });
    if started.is_err() {
        WAITING.store(false, Ordering::Release);
    }
}

/// Whether what was last touched at `since` has been left alone for
/// [`SETTLED`], forgetting when it was if so; `again` where it has not yet.
fn rested(since: &mut Option<Instant>, again: &mut bool) -> bool {
    match *since {
        Some(at) if at.elapsed() < SETTLED => {
            *again = true;
            false
        }
        Some(_) => {
            *since = None;
            true
        }
        None => false,
    }
}

/// Tells each field's commit of the text typed in it, and of each colour
/// picker and slider that the user is done, where they were last touched
/// [`SETTLED`] ago; waits again for the others.
fn settled() {
    let mut again = false;
    let (texts, colours, values) = live(|all| {
        let mut texts: Vec<(&'static str, Commit, String)> = Vec::new();
        for (key, field) in all.fields.iter_mut() {
            if rested(&mut field.typed, &mut again)
                && let Some(commit) = field.commit
            {
                texts.push((*key, commit, field.seen.clone()));
            }
        }
        let mut colours: Vec<(Told<u32>, &'static str, u32)> = Vec::new();
        // What is held is being dragged still.
        let held = HELD.load(Ordering::Acquire);
        for (key, picker) in all.pickers.iter_mut() {
            if held && picker.moved.is_some() {
                again = true;
            } else if rested(&mut picker.moved, &mut again) {
                colours.push((picker.told, *key, picker.seen));
            }
        }
        let mut values: Vec<(Told<f32>, &'static str, f32)> = Vec::new();
        for (key, (slider, _)) in all.sliders.iter_mut() {
            if held && slider.moved.is_some() {
                again = true;
            } else if rested(&mut slider.moved, &mut again) {
                values.push((slider.told, *key, slider.seen));
            }
        }
        (texts, colours, values)
    });
    if again {
        settle();
    }
    if texts.is_empty() && colours.is_empty() && values.is_empty() {
        return;
    }
    for (key, commit, text) in texts {
        // The page may have shown the value before it since.
        super::field::set_text(key, &text);
        commit(key, &text);
    }
    for (told, key, colour) in colours {
        told(key, colour, true);
    }
    for (told, key, value) in values {
        told(key, value, true);
    }
    crate::palette::refresh_windows_ui();
    crate::window::refresh();
}

/// Tells each field's commit of text typed in it that it has not heard
/// of, now: before something is done that goes by what the fields hold.
pub(super) fn commit_typed() {
    let due: Vec<(&'static str, Commit, String)> = live(|all| {
        all.fields
            .iter_mut()
            .filter_map(|(key, field)| {
                field.typed.take()?;
                Some((*key, field.commit?, field.seen.clone()))
            })
            .collect()
    });
    for (key, commit, text) in due {
        super::field::set_text(key, &text);
        commit(key, &text);
    }
}

/// `RcBox<u64>`: what a search bar's `Rc<dyn Fn>` points to.
#[repr(C)]
struct Heard {
    strong: usize,
    weak: usize,
    nothing: u64,
}

#[repr(C)]
struct HeardVtable {
    drop: unsafe extern "C" fn(*mut u64),
    size: usize,
    align: usize,
    call: [unsafe extern "C" fn(*const u64); 3],
}

unsafe extern "C" fn drop_nothing(_: *mut u64) {}

/// A search bar's text changed: the page that reads it is drawn again.
unsafe extern "C" fn on_typed(_: *const u64) {
    crate::window::refresh();
}

static HEARD_VTABLE: HeardVtable = HeardVtable { drop: drop_nothing, size: size_of::<u64>(), align: align_of::<u64>(), call: [on_typed; 3] };

/// `RcBox` of a dropdown's handler: the action of each option, by place.
#[repr(C)]
struct Chosen {
    strong: usize,
    weak: usize,
    actions: *mut u64,
    count: usize,
    /// The options' names where an option's value is its name, as in a
    /// dropdown with a search; null where it is its place.
    names: *mut &'static str,
}

#[repr(C)]
struct ChosenVtable {
    drop: unsafe extern "C" fn(*mut [usize; 3]),
    size: usize,
    align: usize,
    call: [unsafe extern "C" fn(*const [usize; 3], *const u8, *mut c_void, *mut c_void); 3],
}

/// Frees the actions a dropped handler held.
unsafe extern "C" fn drop_chosen(held: *mut [usize; 3]) {
    // SAFETY: the boxed slices `select` leaked into it, of one length.
    unsafe {
        let [actions, count, names] = held.read();
        drop(Box::from_raw(std::ptr::slice_from_raw_parts_mut(actions as *mut u64, count)));
        if names != 0 {
            drop(Box::from_raw(std::ptr::slice_from_raw_parts_mut(names as *mut &'static str, count)));
        }
    }
}

/// An option was taken: its value is its place among the options, or
/// its name where the handler holds their names.
unsafe extern "C" fn on_chosen(held: *const [usize; 3], value: *const u8, _window: *mut c_void, app: *mut c_void) {
    let _ = std::panic::catch_unwind(|| {
        // SAFETY: Phoenix passes the handler's own box and the value of
        // the option taken, a `SharedString`.
        let (actions, index) = unsafe {
            let [actions, count, names] = held.read();
            let value = shared_text(value);
            let index = match names {
                0 => value.and_then(|value| value.parse::<usize>().ok()),
                names => value.and_then(|value| std::slice::from_raw_parts(names as *const &'static str, count).iter().position(|name| **name == value)),
            };
            (std::slice::from_raw_parts(actions as *const u64, count), index)
        };
        // An option taken from a dropdown with a search: the user is out
        // of it.
        shut();
        if let Some(&action) = index.and_then(|index| actions.get(index)) {
            super::gpui::run_registered(action, app);
        }
    });
}

static CHOSEN_VTABLE: ChosenVtable =
    ChosenVtable { drop: drop_chosen, size: size_of::<[usize; 3]>(), align: align_of::<[usize; 3]>(), call: [on_chosen; 3] };

/// The places of a dropdown's options, as the values Phoenix gives back.
fn place(index: usize) -> &'static str {
    static PLACES: OnceLock<Vec<&'static str>> = OnceLock::new();
    let places = PLACES.get_or_init(|| (0..1024).map(|index| &*Box::leak(index.to_string().into_boxed_str())).collect());
    places.get(index).copied().unwrap_or_else(|| intern(&index.to_string()))
}

/// The window and `App` of the page being drawn, with the user's input
/// listened to from now on: a control with a state is about to be made.
fn drawing() -> Option<(*mut c_void, *mut c_void)> {
    let (window, app) = FRAME.with(Cell::get)?;
    listening();
    Some((window as *mut c_void, app as *mut c_void))
}

/// Has the user's input in Phoenix's window listened to from now on.
fn listening() {
    if !ANY.swap(true, Ordering::AcqRel) {
        super::field::listen();
    }
}

impl LongSelectFns {
    /// Phoenix's dropdown with a search as an element: the options
    /// `names`, with the one at `chosen` shown, each doing its action.
    fn build(&self, id: &'static str, names: Vec<&'static str>, chosen: Option<usize>, actions: Vec<u64>, searched: bool) -> Option<[u8; 32]> {
        // The mouse says which dropdown the user is in, wherever one is
        // drawn: on a page, or in a menu over the chat.
        listening();
        let handler = super::gpui::phoenix_alloc(size_of::<Chosen>())?.cast::<Chosen>();
        let listed: Vec<Name> = names.iter().enumerate().map(|(kept, name)| Name { kept, text: name.as_ptr(), len: name.len() }).collect();
        let shown = chosen.and_then(|chosen| names.get(chosen).copied());
        let (mut first, mut second) = (Built::new(), Built::new());
        let mut element = [0u8; 32];
        let count = actions.len();
        let actions = Box::into_raw(actions.into_boxed_slice()).cast::<u64>();
        let names = Box::into_raw(names.into_boxed_slice()).cast::<&'static str>();
        // SAFETY: as for a dropdown without a search.
        unsafe {
            handler.write(Chosen { strong: 1, weak: 1, actions, count, names });
            (self.new)(first.at(), id.as_ptr(), id.len());
            self.options.give(&mut first, &mut second, listed.as_ptr_range());
            // The dropdown is in `second`, and is left there. While the
            // user is in it the choice is what it shows with nothing
            // typed, and what it is called; otherwise its chosen option.
            if let Some(shown) = shown {
                if searched {
                    let [mut one, mut other] = [SharedString::from_static(shown), SharedString::from_static(shown)];
                    (self.hints[0])(first.at(), second.at(), &raw mut one);
                    (self.hints[1])(second.at(), first.at(), &raw mut other);
                } else {
                    (self.selected)(first.at(), second.at(), shown.as_ptr(), shown.len());
                    std::mem::swap(&mut first, &mut second);
                }
            }
            std::ptr::copy_nonoverlapping(second.0.as_ptr(), first.0.as_mut_ptr(), CAPACITY);
            if first.word(self.on_change) == 0 {
                first.set_word(self.on_change, handler as usize);
                first.set_word(self.on_change + 8, &raw const CHOSEN_VTABLE as usize);
            }
            (self.into_any)(element.as_mut_ptr(), first.at());
        }
        Some(element)
    }
}

impl Controls {
    /// `Div::child::<AnyElement>`, where Phoenix's dropdown was found.
    pub(super) fn child_any(&self) -> Option<DivChildAny> {
        self.select.as_ref().map(|select| select.child_any)
    }

    /// Whether a dropdown of `options` options is one with a search.
    pub(super) fn searches(&self, options: usize) -> bool {
        /// A list longer than this is one to search.
        const LONG: usize = 12;
        options > LONG && self.long_select.is_some()
    }

    /// Phoenix's dropdown as an element: `options`, with the one at
    /// `chosen` shown, and `actions` the registered action of each.
    /// `None` where it was not found.
    pub(super) fn select(&self, id: &str, options: &[String], chosen: Option<usize>, actions: Vec<u64>) -> Option<[u8; 32]> {
        let fns = self.select.as_ref()?;
        if self.searches(options.len())
            && let Some(long) = self.long_select.as_ref()
        {
            // An option of a dropdown with a search is known by its name.
            let names: Vec<&'static str> = options.iter().map(|option| intern(option)).collect();
            let distinct = names.iter().collect::<std::collections::HashSet<_>>().len() == names.len();
            if distinct && actions.len() == names.len() {
                let id = intern(id);
                let searched = {
                    let searched = searched();
                    searched.key == Some(id) || searched.under == Some(id)
                };
                return long.build(id, names, chosen, actions, searched);
            }
        }
        let handler = super::gpui::phoenix_alloc(size_of::<Chosen>())?.cast::<Chosen>();
        let id = intern(id);
        let choices: Vec<Choice> = options
            .iter()
            .enumerate()
            .map(|(index, label)| {
                let (value, label) = (place(index), intern(label));
                Choice { value: value.as_ptr(), value_len: value.len(), label: label.as_ptr(), label_len: label.len(), kept: index }
            })
            .collect();
        let (mut first, mut second) = (Built::new(), Built::new());
        let mut element = [0u8; 32];
        let count = actions.len();
        let actions = Box::into_raw(actions.into_boxed_slice()).cast::<u64>();
        // SAFETY: each builder moves the dropdown from one buffer to the
        // other, as Phoenix's own page calls them; the handler's box is on
        // Phoenix's heap, which frees it with the dropdown.
        unsafe {
            handler.write(Chosen { strong: 1, weak: 1, actions, count, names: std::ptr::null_mut() });
            (fns.new)(first.at(), id.as_ptr(), id.len());
            fns.options.give(&mut first, &mut second, choices.as_ptr_range());
            let shown = chosen.filter(|&chosen| chosen < options.len()).map(place);
            (fns.selected)(first.at(), second.at(), shown.map_or(std::ptr::null(), str::as_ptr), shown.map_or(0, str::len));
            // A new dropdown has no handler to drop.
            if first.word(fns.on_change) == 0 {
                first.set_word(fns.on_change, handler as usize);
                first.set_word(fns.on_change + 8, &raw const CHOSEN_VTABLE as usize);
            }
            (fns.into_any)(element.as_mut_ptr(), first.at());
        }
        Some(element)
    }

    /// Phoenix's text field for `key` as an element, holding what
    /// [`super::field`] has under that key; what is typed in it goes
    /// there, and to `commit` once the typing stops. A `search` is
    /// Phoenix's search bar, anything else its plain text input. `None`
    /// where it was not found, or no page is being drawn.
    pub(super) fn field(&self, key: &'static str, placeholder: &str, commit: Option<Commit>, search: bool) -> Option<[u8; 32]> {
        let states = self.state.as_ref()?;
        let (bar, input) = (self.search.as_ref().filter(|_| search), self.text.as_ref().filter(|_| !search));
        if bar.is_none() && input.is_none() {
            return None;
        }
        let (window, app) = drawing()?;
        states.text_at(window, app)?;
        let wanted = super::field::text(key);
        let entity = live(|all| {
            if let Some(field) = all.fields.get_mut(key) {
                field.commit = commit;
                if same(&wanted, &field.seen) {
                    return Some(field.entity);
                }
                // Text typed and not yet committed is newer than what a
                // page still shows of the value before it.
                if field.typed.is_some() {
                    super::field::set_text(key, &field.seen);
                    return Some(field.entity);
                }
                if field.editing {
                    return Some(field.entity);
                }
            }
            None
        });
        let entity = match entity {
            Some(entity) => entity,
            None => {
                // The page's text is not the field's: a state is made that
                // holds it. The one before, if any, is left to Phoenix.
                let entity = states.make(window, app);
                states.hint(app, &entity, intern(placeholder));
                if !wanted.is_empty() && !states.insert(window, app, &entity, &wanted) {
                    return None;
                }
                let seen = states.text(app, &entity).unwrap_or_default();
                // What the field made of the text is what it holds.
                if seen != wanted {
                    super::field::set_text(key, &seen);
                }
                live(|all| all.fields.insert(key, Live { entity, seen, commit, typed: None, editing: false, leaving: false }));
                entity
            }
        };
        let mut placeholder = SharedString::from_str(placeholder);
        let (mut first, mut second) = (Built::new(), Built::new());
        let mut element = [0u8; 32];
        if let Some(fns) = input {
            // SAFETY: as for a dropdown; `TextInput::new` takes its own
            // reference to the state.
            unsafe {
                (fns.new)(first.at(), &raw const entity);
                (fns.placeholder)(second.at(), first.at(), &raw mut placeholder);
                (fns.into_any)(element.as_mut_ptr(), second.at());
            }
            return Some(element);
        }
        let fns = bar?;
        let handler = super::gpui::phoenix_alloc(size_of::<Heard>())?.cast::<Heard>();
        let id = intern(&format!("protonncord-field-{key}"));
        // SAFETY: as above.
        unsafe {
            handler.write(Heard { strong: 1, weak: 1, nothing: 0 });
            (fns.new)(first.at(), &raw const entity);
            (fns.id)(second.at(), first.at(), id.as_ptr(), id.len());
            (fns.placeholder)(first.at(), second.at(), &raw mut placeholder);
            if first.word(fns.on_change) == 0 {
                first.set_word(fns.on_change, handler as usize);
                first.set_word(fns.on_change + 8, &raw const HEARD_VTABLE as usize);
            }
            (fns.into_any)(element.as_mut_ptr(), first.at());
        }
        Some(element)
    }

    /// Phoenix's colour picker for `key` as an element, at `colour`
    /// (`0xRRGGBB`): `told` hears of each colour the user picks with it.
    /// `None` where it was not found, or no page is being drawn.
    pub(super) fn picker(&self, key: &'static str, colour: u32, told: Told<u32>) -> Option<[u8; 32]> {
        let (states, fns) = (self.state.as_ref()?, self.picker.as_ref()?);
        let (_, app) = drawing()?;
        fns.colour_at(states, app)?;
        let colour = colour & 0xff_ffff;
        let known = live(|all| {
            let picker = all.pickers.get_mut(key)?;
            picker.told = told;
            // A colour being picked is newer than the page's.
            (picker.seen == colour || picker.moved.is_some()).then_some(picker.entity)
        });
        let entity = match known {
            Some(entity) => entity,
            None => {
                let entity = fns.make(app, colour);
                let seen = fns.colour(states, app, &entity)?;
                live(|all| all.pickers.insert(key, Moved { entity, seen, told, moved: None }));
                entity
            }
        };
        let id = intern(&format!("protonncord-picker-{key}"));
        let mut built = Built::new();
        let mut element = [0u8; 32];
        // SAFETY: as for a dropdown; the picker takes its own reference to
        // the state.
        unsafe {
            (fns.new)(built.at(), id.as_ptr(), id.len(), &raw const entity);
            (fns.into_any)(element.as_mut_ptr(), built.at());
        }
        Some(element)
    }

    /// Phoenix's slider for `key` as an element, at `value` between `low`
    /// and `high` in steps of `step`: `told` hears of each value the user
    /// moves it to. `None` where it was not found, or no page is being
    /// drawn.
    pub(super) fn slider(&self, key: &'static str, value: f32, (low, high, step): (f32, f32, f32), told: Told<f32>) -> Option<[u8; 32]> {
        let (states, fns) = (self.state.as_ref()?, self.slider.as_ref()?);
        if low.partial_cmp(&high) != Some(std::cmp::Ordering::Less) || step.partial_cmp(&0.0) != Some(std::cmp::Ordering::Greater) || !value.is_finite() {
            return None;
        }
        let (_, app) = drawing()?;
        let range = Range { low, high, step };
        let known = live(|all| {
            let (slider, made) = all.sliders.get_mut(key)?;
            slider.told = told;
            // A slider being dragged is ahead of the page.
            (*made == range && ((slider.seen - value).abs() <= step / 2.0 || slider.moved.is_some())).then_some(slider.entity)
        });
        let entity = match known {
            Some(entity) => entity,
            None => {
                let entity = fns.make(states, app, value, range)?;
                let seen = fns.value(states, app, &entity)?;
                live(|all| all.sliders.insert(key, (Moved { entity, seen, told, moved: None }, range)));
                entity
            }
        };
        let id = intern(&format!("protonncord-slider-{key}"));
        let mut built = Built::new();
        let mut element = [0u8; 32];
        // SAFETY: as for a colour picker.
        unsafe {
            (fns.new)(built.at(), id.as_ptr(), id.len(), &raw const entity);
            (fns.into_any)(element.as_mut_ptr(), built.at());
        }
        Some(element)
    }
}

/// Phoenix's controls, once the settings integration has located them.
pub(super) fn controls() -> Option<&'static Controls> {
    CONTROLS.get()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_field_keeps_what_was_typed_when_the_page_only_tidied_it() {
        assert!(same("My theme ", "My theme"));
        assert!(same("#5865F2", "#5865f2"));
        assert!(!same("My theme", "My themes"));
    }

    /// Every anchor of the dropdown and of the plain text field that a
    /// build still has must read the same control. The first one is what
    /// is used; the others are only worth keeping while they agree. That
    /// one of them is found is `locates_every_target_build`'s to check.
    #[test]
    fn the_anchors_of_a_control_agree() {
        use protoncord_hook::builds;
        let ui = crate::startup::UiFeatures { messaging: true, translation: true, theme: true };
        let mut paths = builds::windows_history();
        paths.extend(std::env::var_os("PROTONCORD_PHOENIX").map(|path| ("candidate".to_owned(), path.into())));
        for (target, path) in paths {
            let image = Image::open(&path, None).unwrap_or_else(|error| panic!("{target}: {error}"));
            let sites = crate::sites::Sites::find(&image, ui);
            let div_size = crate::settings::plan(&image, &sites).unwrap_or_else(|error| panic!("{target}: {error}")).div_info().size;
            let anchors = Anchors::new(&image, ui);
            let mut selects = Vec::new();
            for (anchor, _) in SELECT_ANCHORS {
                for row in anchors.functions_loading(anchor) {
                    if let Ok(parts) = select_at(&image, row, div_size) {
                        eprintln!("{target}: {} {:x?}", String::from_utf8_lossy(anchor), parts);
                        selects.push((parts.into_any, parts.size, parts.on_change, parts.adding));
                    }
                }
            }
            let mut texts = Vec::new();
            for (anchor, side) in TEXT_ANCHORS {
                for row in anchors.functions_loading(anchor) {
                    if let Ok((new, into_any, size)) = text_input_at(&image, row, anchor, side) {
                        eprintln!("{target}: {} new {new:#x} into_any {into_any:#x} size {size:#x}", String::from_utf8_lossy(anchor));
                        texts.push((into_any, size));
                    }
                }
            }
            assert!(selects.iter().all(|parts| *parts == selects[0]), "{target}: dropdowns {selects:x?}");
            assert!(texts.iter().all(|parts| *parts == texts[0]), "{target}: text fields {texts:x?}");
            // The host's own text fields are drawn where Phoenix's are not
            // found, as on the oldest builds.
            let Some(&(_, size)) = texts.first() else { continue };
            let mut hints = Vec::new();
            for (anchor, hinted) in HINT_ANCHORS {
                for row in anchors.functions_loading(anchor) {
                    match placeholder_at(&image, row, anchor, hinted, size) {
                        Ok(setter) => {
                            eprintln!("{target}: {} placeholder {setter:#x}", String::from_utf8_lossy(anchor));
                            hints.push((setter, string_field(&image, setter, size)));
                        }
                        Err(error) => eprintln!("{target}: {} {error}", String::from_utf8_lossy(anchor)),
                    }
                }
            }
            // One found alone may be compiled in a way whose field is not
            // read, as in 2.0.101321; two have to keep it in one place.
            let agree = hints.len() < 2 || hints.iter().all(|&(_, field)| field.is_some() && field == hints[0].1);
            assert!(!hints.is_empty() && agree, "{target}: placeholders {hints:x?}");
        }
    }

    #[test]
    fn a_picked_colour_is_the_one_its_hue_saturation_and_brightness_make() {
        assert_eq!(rgb_of(210.0 / 360.0, 34.0 / 60.0, 60.0 / 255.0), 0x1a_2b_3c);
        assert_eq!(rgb_of(0.0, 1.0, 1.0), 0xff_00_00);
        assert_eq!(rgb_of(1.0, 1.0, 1.0), 0xff_00_00);
        assert_eq!(rgb_of(1.0 / 3.0, 1.0, 1.0), 0x00_ff_00);
        assert_eq!(rgb_of(0.5, 0.0, 0.5), 0x80_80_80);
    }

    #[test]
    fn options_are_valued_by_their_place() {
        assert_eq!(place(0), "0");
        assert_eq!(place(17), "17");
        assert_eq!(place(5000), "5000");
        assert_eq!(size_of::<Choice>(), 0x28);
    }

    #[test]
    fn a_string_kept_in_itself_is_read() {
        let mut string = [0u8; 24];
        string[0] = 3;
        string[1..4].copy_from_slice(b"abc");
        // SAFETY: 24 readable bytes.
        assert_eq!(unsafe { shared_text(string.as_ptr()) }.as_deref(), Some("abc"));
        let text = "a text that is not kept in the string itself";
        let mut arc = vec![0u8; 16];
        arc.extend_from_slice(text.as_bytes());
        string[0] = 0x19;
        string[8..16].copy_from_slice(&(arc.as_ptr() as usize).to_le_bytes());
        string[16..24].copy_from_slice(&text.len().to_le_bytes());
        // SAFETY: as above, and the pointer is to the vector.
        assert_eq!(unsafe { shared_text(string.as_ptr()) }.as_deref(), Some(text));
    }
}
