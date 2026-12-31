//! Finds the elements of `leyline`, Discord's own UI crate, that a page of
//! ProtonnCord's is drawn with.
//!
//! Since 2.0.102306 Phoenix's settings pages are made of `leyline`'s `El`s
//! in place of GPUI's `Div`s: an `El` is a pointer that each builder takes
//! and returns, where a `Div` is moved from one buffer to the next. GPUI's
//! `Div` is still there, unchanged, and pages mix the two: an `El` or a
//! `leyline` control becomes an `AnyElement`, which a `Div` holds like any
//! other. ProtonnCord's pages do the same. They are laid out in `Div`s, and
//! only what `Div`s no longer come with is one of these elements: a title
//! over a line of text, a section's heading and a switch.

use super::locate::{Form, HeadingParts, Section, SwitchParts, rc_setter, rust_alloc_in, switch_calls, unique};
use super::overlay::{stored_vtable, through_jump};
use crate::code::{self, Call, Value};
use iced_x86::{Code, Instruction, Mnemonic, OpKind, Register};
use protoncord_hook::Image;

/// What it takes to put an `El`, or any element, in a `Div`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Leyline {
    /// `El::new() -> El`.
    pub(crate) el_new: usize,
    /// `El::into_any(out, el)`.
    pub(crate) el_into_any: usize,
    /// The children of a `Div`, and what adds an `AnyElement` to them:
    /// `fn(&mut children, &any)`, which takes the element.
    pub(crate) children: usize,
    pub(crate) extend: usize,
}

/// The source an `El`'s box comes from, and goes back to when it is drawn.
const BOX_POOL: &[u8] = b"leyline/src\\box_pool.rs";
/// The name a switch's element gives itself.
const SWITCH: &[u8] = b"leyline::hosted::Switch";

/// Switches of Phoenix's Game Overlay page: which overlay is used, and
/// whether one is at all.
pub(super) const SWITCHES: [&[u8]; 2] = [b"overlay-current-oop-switch", b"overlay-enable"];

/// Where a chain of `jmp`s starting at `address` ends.
pub(super) fn through_jumps(image: &Image, address: usize) -> usize {
    (0..4).fold(address, |address, _| through_jump(image, address))
}

fn index_of(body: &[Instruction], at: usize) -> Option<usize> {
    body.iter().position(|instruction| instruction.ip() as usize == at)
}

/// Whether `body[index]`, a call, has what the call before it returned as
/// its second argument: `mov rdx, rax`.
fn takes_returned(body: &[Instruction], index: usize) -> bool {
    code::last_write(body, index, Register::RDX).is_some_and(|at| {
        body[at].mnemonic() == Mnemonic::Mov
            && body[at].op1_kind() == OpKind::Register
            && body[at].op1_register() == Register::RAX
            && code::last_write(body, at, Register::RAX).is_some_and(|at| body[at].mnemonic() == Mnemonic::Call)
    })
}

/// `El::into_any(out, el)`, which the settings page renderer returns its
/// pages with: it makes an element, and gives the `El`'s box back to
/// `leyline`'s pool.
fn el_into_any(image: &Image, section: &Section) -> Result<usize, String> {
    let is = |function: usize| {
        let constructor = through_jumps(image, function);
        protoncord_hook::arguments::arguments(image, constructor).is_some_and(|takes| takes <= 2)
            && stored_vtable(image, constructor).is_some()
            && code::call_targets(image, constructor)
                .is_some_and(|targets| targets.into_iter().any(|target| code::names_source(image, target, BOX_POOL)))
    };
    let mut found: Vec<usize> = section
        .calls()
        .iter()
        .filter(|call| index_of(section.body(), call.at).is_some_and(|index| takes_returned(section.body(), index)))
        .map(|call| call.target)
        .collect();
    found.sort_unstable();
    found.dedup();
    found.retain(|&function| is(function));
    unique(found, "settings page El::into_any")
}

/// The title over a line of text in Phoenix's `ActionRow`, which the
/// function at `page` builds after `site`: the `El::new` both begin with,
/// and `fn(title, subtitle) -> El`.
fn text_block(image: &Image, (page, site): (usize, usize)) -> Result<(usize, usize), String> {
    let body = code::function(image, page).ok_or("debug log upload row is unmapped")?;
    let mut found: Vec<(usize, usize)> = code::calls_with_frame_aliases(&body)
        .into_iter()
        // ActionRow(title, subtitle, button, cx).
        .filter(|call| call.at > site && matches!(call.args, [Value::Frame(..), Value::Frame(..), Value::Frame(..), _]))
        .filter_map(|call| {
            let row = code::function(image, call.target)?;
            let calls = code::calls_with_frame_aliases(&row);
            let el_new = calls.first()?.target;
            let mut blocks = calls.iter().filter(|call| {
                matches!(call.args, [Value::Frame(..), Value::Frame(..), ..])
                    && code::call_targets(image, call.target).and_then(|targets| targets.first().copied()) == Some(el_new)
                    && protoncord_hook::arguments::arguments(image, call.target) == Some(2)
            });
            let block = blocks.next()?;
            blocks.next().is_none().then_some((el_new, block.target))
        })
        .collect();
    found.sort_unstable();
    unique(found, "action row text block")
}

/// The children of a `Div` and what adds an element to them, from
/// `Div::child::<Div>`: it makes an element of the child, `extend(&mut
/// div.children, &element)`, then moves the `Div` out.
pub(super) fn extend(image: &Image, child: usize) -> Option<(usize, usize)> {
    let body = code::function(image, child)?;
    let calls = code::calls(&body);
    let [into_any, extend, _] = calls[..] else { return None };
    let lea = code::last_write(&body, index_of(&body, extend.at)?, Register::RCX)?;
    let children = &body[lea];
    (children.code() == Code::Lea_r64_m
        && children.memory_index() == Register::None
        && code::argument_in_or_slot(&body, lea, children.memory_base()) == Some(Register::RDX)
        && matches!(into_any.args[0], Value::Frame(..))
        && matches!(extend.args[1], Value::Frame(..))
        && crate::composer::starts_loading_element(&code::function(image, extend.target)?))
    .then_some((children.memory_displacement64() as usize, extend.target))
}

/// What puts `leyline`'s elements in a `Div`, and the text block, from the
/// debug-log upload row at `upload` and the page's own `Div::child`.
pub(super) fn leyline_at(image: &Image, section: &Section, upload: (usize, usize), child: usize) -> Result<(Leyline, usize), String> {
    let (el_new, text) = text_block(image, upload)?;
    let (children, extend) = extend(image, child).ok_or("Div::child does not add an element to the Div's children")?;
    Ok((Leyline { el_new, el_into_any: el_into_any(image, section)?, children, extend }, text))
}

/// The heading of a section titled `title`, which the function at `section`
/// loads at `site`: it localizes the title and hands it to a function that
/// makes the section, `fn(id, id_len, title, marker) -> El`. That one makes
/// the heading of it and adds it to its `El`.
pub(super) fn heading_calls(image: &Image, section: usize, site: usize, title: &[u8]) -> Result<HeadingParts, String> {
    let body = code::function(image, section).ok_or("settings heading section is unmapped")?;
    let calls = code::calls_with_frame_aliases(&body);
    let after: Vec<&Call> = calls.iter().filter(|call| call.at > site).take(3).collect();
    let [localize, rest @ ..] = &after[..] else {
        return Err("settings section title is incomplete".into());
    };
    if !matches!(localize.args[0], Value::Frame(..))
        || !matches!(localize.args[1], Value::Static(text) if image.read(text, title.len()) == Some(title))
    {
        return Err("settings section title is not localized".into());
    }
    let made = rest
        .iter()
        .find(|call| {
            matches!(call.args, [Value::Static(_), Value::Immediate(_), text, Value::Frame(..)] if text == localize.args[0])
        })
        .ok_or("settings section title is not handed to a section")?;
    let body = code::function(image, made.target).ok_or("settings section is unmapped")?;
    let calls = code::calls_with_frame_aliases(&body);
    let heads = calls.windows(2).filter_map(|pair| {
        let [heading, add] = pair else { return None };
        (matches!(heading.args, [Value::Frame(..), Value::Frame(..), ..])
            && add.args[1] == heading.args[0]
            && !matches!(add.args[0], Value::Frame(..) | Value::Static(_))
            && protoncord_hook::arguments::arguments(image, heading.target) == Some(2))
        .then_some(HeadingParts { heading: heading.target, child_heading: Form::Leyline(add.target) })
    });
    unique(heads.collect(), "settings section heading")
}

/// The switch `id`, which the function at `section` loads at `site`:
/// `Switch::new`, its label, `on_change`, then the element it becomes.
pub(super) fn switch_parts(image: &Image, section: usize, site: usize, id: &[u8]) -> Result<SwitchParts, String> {
    let body = code::function(image, section).ok_or("settings switch section is unmapped")?;
    let calls = code::calls_with_frame_aliases(&body);
    let (switch, builders) = switch_calls(image, &calls, site, id)?;
    let (at, setter) = builders
        .iter()
        .enumerate()
        .find_map(|(at, call)| {
            let setter = rc_setter(image, call.target)?;
            rust_alloc_in(image, setter.alloc).or_else(|| rust_alloc_in(image, call.target))?;
            Some((at, setter))
        })
        .ok_or("the switch has no on_change")?;
    let into_any = builders[at + 1..]
        .iter()
        .find(|call| {
            matches!(call.args, [Value::Frame(..), Value::Frame(..), ..]) && code::loads_text(image, call.target, SWITCH).is_some()
        })
        .filter(|call| super::native::moves(image, call.target, setter.size))
        .ok_or("the switch is not made an element")?;
    Ok(SwitchParts { new: switch.target, row: Form::Leyline(into_any.target), size: setter.size, on_change: setter.field })
}
