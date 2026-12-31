//! Native menu injection and message-body projection on the checked Phoenix ABI.
//!
//! The message menu's builder is hooked here for Translate, and the items
//! plugins add through `protoncord.menus` go into the same menu: after the
//! builder returns its list of items, below a separator. Last, [`fold`]
//! puts the menu in order.

use super::{Action, MAX_TEXT, Message, TOUCHED, action, invoke, keep_built, rebuild, registered, replacement, row_translation};
use crate::{
    code,
    menus::{self, order::Menu},
    send,
    settings::{self, SharedString},
    sites::Site,
};
use iced_x86::{Code, OpKind, Register};
use protoncord_hook::{Image, Pattern};
use std::{
    cell::RefCell,
    ffi::c_void,
    sync::{Arc, Mutex, OnceLock, PoisonError, atomic::Ordering},
};

pub(crate) mod apps;
pub(crate) mod fold;
pub(crate) mod mention;

pub(crate) const MENU_ANCHOR: &[u8] = b"MessageContextMenu";
pub(crate) const CONTENT_ANCHOR: &[u8] = b"useMessageRenderedContent";

/// Only the user menu's builder names its menu so.
pub(crate) const USER_MENU_ANCHOR: &[u8] = b"guild channel user menu";
/// The channel menu's builder, and a helper of it, load both.
pub(crate) const CHANNEL_MENU_ANCHORS: [&[u8]; 2] = [b"Copy Category ID", b"Copy Channel ID"];
/// Only the server menu's builder loads both, or (since 2.0.102306) loads one
/// and calls what makes the item of the other.
pub(crate) const GUILD_MENU_ANCHORS: [&[u8]; 2] = [b"Hide Muted Channels", b"Move to..."];
/// Only the role menu's builder loads its Open in Server Settings item's ID.
pub(crate) const ROLE_MENU_ANCHOR: &[u8] = b"ROLE_MENTION_OPEN_IN_SERVER_SETTINGS";
/// The Copy Role ID item's builders load its label; the menu of a role in a
/// profile calls one.
pub(crate) const COPY_ROLE_ID_ANCHOR: &[u8] = b"Copy Role ID";

pub(crate) struct Found {
    pub(crate) menu: Site,
    pub(crate) content: Site,
    pub(crate) row: Site,
    /// The builders of the user, channel, server and role menus, and of a
    /// role's menu in a profile, in that order.
    pub(crate) others: [Site; 5],
}

const LARGE_ENTRY: Pattern = Pattern::new("55 41 57 41 56 41 55 41 54 56 57 53 B8 ?? ?? 00 00 E8");
// The builder's frame differs between builds (2208, 2498, 2.0.100863); what it reads
// from the options and the message does not.
const MENU_OPTIONS: [Pattern; 2] = [
    Pattern::new("48 8B 85 ?? ?? 00 00 48 8B 88 88 00 00 00"),
    Pattern::new("48 8B 8D ?? ?? 00 00 48 8B 81 88 00 00 00"),
];
const MENU_MESSAGE_FIELD: Pattern = Pattern::new("48 8D 4A 70 E8 ?? ?? ?? ?? 90 48 89");

/// Where the message menu's options (its builder's second argument) keep
/// what the host reads (see docs/phoenix-internals.md).
#[derive(Clone, Copy, Debug)]
struct Options {
    /// The message it was opened on, a pointer.
    message: usize,
    /// The link it was opened on: a `String`, absent as a capacity of -1,
    /// then its kind, a byte, 0x18 on.
    link: usize,
    /// The emoji or sticker it was opened on, an enum (see
    /// `EXPRESSION_SERVER_EMOJI`), none as -2.
    expression: usize,
    /// The image or attachment it was opened on: a pointer to a media item.
    media: usize,
    /// `mov reg, [options + media]`.
    media_read: Pattern,
}

/// The options from 2208 to 2.0.101652.
const OPTIONS_V1: Options =
    Options { message: 0x70, link: 0x30, expression: 0x50, media: 0x98, media_read: Pattern::new("8B ?? 98 00 00 00") };
/// 2.0.101989 moved every field the host reads 16 bytes on: its builder
/// reads two new ones first, at 0 and 8.
const OPTIONS_V2: Options =
    Options { message: 0x80, link: 0x40, expression: 0x60, media: 0xa8, media_read: Pattern::new("8B ?? A8 00 00 00") };

/// Which options the message menu's builder reads. Until 2.0.101321 it
/// reloads them from its frame for 0x88 (`MENU_OPTIONS`) and clones the
/// boxed message in place (`lea rcx, [options + 0x70]`,
/// `MENU_MESSAGE_FIELD`). Since 2.0.101652 it clones the message itself,
/// `mov rdx, [options + message]`, and reads the field 0x18 after it and
/// the media item through registers and frame slots: 2.0.101652 at 0x70,
/// 0x88 and 0x98, 2.0.101989 at 0x80, 0x98 and 0xa8, and neither reads the
/// other's message or media item. Exactly one layout must fit.
fn menu_options(image: &Image, menu: usize, body: &[iced_x86::Instruction]) -> Option<Options> {
    let fields = code::argument_fields(body, Register::RDX);
    let reads = |options: &Options| [options.message, options.message + 0x18, options.media].iter().all(|field| fields.contains(field));
    let v1 = (MENU_OPTIONS.iter().any(|&pattern| has(image, menu, pattern)) && has(image, menu, MENU_MESSAGE_FIELD))
        || reads(&OPTIONS_V1);
    match (v1, reads(&OPTIONS_V2)) {
        (true, false) => Some(OPTIONS_V1),
        (false, true) => Some(OPTIONS_V2),
        _ => None,
    }
}
/// The message's ID and channel, read one at a time (2208) or as a pair
/// (2498 at +0x1d8, 2.0.100863 at +0x1e8).
const MENU_MESSAGE_IDS: Pattern = Pattern::new("4C 8B B8 D8 01 00 00 4C 8B B0 E0 01 00 00");
const MENU_MESSAGE_ID_PAIR: Pattern = Pattern::new("0F 10 ?? D8 01 00 00");
const MENU_MESSAGE_ID_PAIR_V2: Pattern = Pattern::new("0F 10 ?? E8 01 00 00");
/// The server menu's builder has a fixed frame of less than a page (a larger
/// one probes the stack first, as `LARGE_ENTRY`).
const SMALL_ENTRY: Pattern = Pattern::new("55 41 57 41 56 41 55 41 54 56 57 53 48 81 EC ?? ?? 00 00");
/// The user menu's builder keeps the user's ID (`rdx`) in its frame.
const USER_MENU_ID: Pattern = Pattern::new("48 89 95 ?? ?? 00 00");
/// The channel menu's builder keeps its arguments, the channel's ID in
/// `r14`, and passes them to its helper. 2.0.101652 keeps them in other
/// registers (see `passes_arguments_on`).
const CHANNEL_MENU_ID: Pattern = Pattern::new("4D 89 ?? 4C 89 C6 49 89 D6 48 89 CF 48 89 D1");
/// The role menu's builder is `fn(out, server: Option<GuildId>, role, ...)`,
/// the server as a tag (`rdx`, 1 for one) and an ID (`r8`): it keeps them,
/// the role (`r9`) and `out` (`mov r14, r9; mov r15, r8; mov rsi, rdx; mov
/// rbx, rcx`), builds only for a role of a server (`cmp rsi, 1`), and
/// returns an `Option<Vec<Item>>`, `None` as a capacity of -1 (`or qword
/// [rbx], -1`).
const ROLE_MENU_ARGS: Pattern = Pattern::new("4D 89 CE 4D 89 C7 48 89 D6 48 89 CB");
const ROLE_MENU_IN_SERVER: Pattern = Pattern::new("48 83 FE 01");
const ROLE_MENU_NONE: Pattern = Pattern::new("48 83 0B FF");
/// The menu of a role in a profile is either a standalone helper
/// `fn(out, &RoleId) -> out` of under 256 bytes (2498), or inlined into the
/// right-click closure of under 512 bytes (since 2.0.100863) that reads the
/// role's ID through `*(*rcx)`, builds the single `Copy Role ID` item in a
/// frame slot, makes that slot a one-item `Vec<MenuItem>` and passes it as
/// the fifth argument (`[rsp + 0x20]`) of `open_context_menu` (see
/// `inlined_profile_role_open_target`).
const PROFILE_ROLE_ARGS: Pattern = Pattern::new("48 89 D6 48 89 CB");
const PROFILE_ROLE_ITEM: Pattern = Pattern::new("48 8B 16 48 8D 4D A0 E8");
/// The message menu's builder adds Copy Link and Open Link when the
/// options' link is there, copying its text (8 on) and its kind (0x18 on):
/// `cmp qword [options + link], -1`, then `movupd xmm, [options + link +
/// 8]` and `mov reg8, [options + link + 0x18]`, with whatever the build
/// schedules in between.
fn menu_link_option(link: usize) -> [code::FieldStep; 3] {
    [
        code::FieldStep { displacement: link, is: |instruction| compares_with(instruction, -1) },
        code::FieldStep { displacement: link + 8, is: |instruction| {
            matches!(instruction.mnemonic(), iced_x86::Mnemonic::Movupd | iced_x86::Mnemonic::Movups | iced_x86::Mnemonic::Movdqu)
        } },
        code::FieldStep { displacement: link + 0x18, is: |instruction| {
            instruction.mnemonic() == iced_x86::Mnemonic::Mov && instruction.memory_size() == iced_x86::MemorySize::UInt8
        } },
    ]
}
/// It adds the image items when the options' media item is there, after
/// loading it and its kind (at 0x10): `mov reg, [options + media]` (the
/// layout's `media_read`), then `mov rax, [item + 0x10]; lea ecx, [rax -
/// 2]; cmp ecx, 3; jb`. 2.0.102028 switches on the kind instead (see
/// `switches_on_media`).
const MENU_MEDIA_KIND: Pattern = Pattern::new("10 8D 48 FE 83 F9 03 0F 82");
/// It adds the emoji and sticker items when the options' expression is
/// there: `lea reg, [options + expression]; cmp qword [options +
/// expression], -2`, then a branch. Since 2.0.101652 it compares first.
fn menu_emoji_option(expression: usize, compared_first: bool) -> [code::FieldStep; 2] {
    let lea = code::FieldStep { displacement: expression, is: |instruction| instruction.mnemonic() == iced_x86::Mnemonic::Lea };
    let compare = code::FieldStep { displacement: expression, is: |instruction| compares_with(instruction, -2) };
    if compared_first { [compare, lea] } else { [lea, compare] }
}
/// 2.0.101652 inlines `Vec<Item>::push` into the builders: `cmp len, cap;
/// jne; lea rcx, vec; call grow_one; imul rcx, len, size; ...; memcpy`.
/// Its `RawVec<Item>::grow_one(&mut RawVec)` asks to grow by one item of
/// the item's alignment (8) and size: `sub rsp, 0x28; mov rdx, [rcx]; mov
/// qword [rsp + 0x20], size; mov r8d, 1; mov r9d, 8; call`.
const GROW_ONE: Pattern =
    Pattern::new("48 83 EC 28 48 8B 11 48 C7 44 24 20 ?? ?? 00 00 41 B8 01 00 00 00 41 B9 08 00 00 00 E8");
/// 2.0.101652 inlines the icon setter's inner function: `fn(out, &item,
/// icon)` finds the base by the item's variant (`mov eax, 0x20` for an
/// action item) and writes `mov word [rdx + rax + disp], r8w`.
const INLINE_ICON_STORE: Pattern = Pattern::new("66 44 89 84 02 ?? ?? 00 00");
const ACTION_BASE: Pattern = Pattern::new("B8 20 00 00 00");
/// Phoenix's `enabled` setter, `fn(out, &item, enabled) -> out`, keeps in
/// the base whether the item is off. It finds the base as the icon setter
/// does and moves the item out: `xor r8b, 1; mov [rdx + rax + disp], r8b;
/// mov r8d, size; ...; memcpy`.
const INLINE_DISABLED_STORE: Pattern = Pattern::new("41 80 F0 01 44 88 84 02 ?? ?? 00 00 41 B8 ?? ?? 00 00");
/// Until 2.0.101321 the one function it calls does that, given where
/// `enabled` is: `mov cl, [rdi]; xor cl, 1; mov [rax + disp], cl; mov ecx,
/// size; ...; rep movsb`.
const INNER_DISABLED_STORE: Pattern = Pattern::new("8A 0F 80 F1 01 88 88 ?? ?? 00 00 B9 ?? ?? 00 00");

/// Whether `instruction` compares its memory operand with `value`.
fn compares_with(instruction: &iced_x86::Instruction, value: i64) -> bool {
    instruction.mnemonic() == iced_x86::Mnemonic::Cmp
        && instruction.op_count() == 2
        && matches!(
            instruction.op1_kind(),
            iced_x86::OpKind::Immediate8to64 | iced_x86::OpKind::Immediate32to64 | iced_x86::OpKind::Immediate8
        )
        && instruction.immediate(1) as i64 == value
}

/// Where Phoenix reads a media item's link: its `url` (`ptr`, `len` at
/// 0x90) when the proxy link (0xd0) is absent, and its content type at
/// 0x148, in the function that gives the link to open.
/// 2.0.101652 inlines the reads: `lea rcx, [item + 0x90]; lea r10, [item
/// + 0xd8]; test; cmovne r10, rcx; mov rcx, [item + 0x98]; cmove; mov r9,
/// [r10]; cmp qword [item + 0x148], -1`.
#[cfg(test)]
const MEDIA_URL_READ: [Pattern; 2] = [
    Pattern::new("?? 8B ?? 90 00 00 00 ?? 8B ?? 98 00 00 00 48 81 ?? 48 01 00 00"),
    Pattern::new(
        "?? 8D ?? 90 00 00 00 ?? 8D ?? D8 00 00 00 ?? ?? ?? ?? 0F 45 ?? ?? 8B ?? 98 00 00 00 ?? 0F 44 ?? ?? 8B ?? ?? 83 ?? 48 01 00 00 FF",
    ),
];
const ITEM_BASE: Pattern =
    Pattern::new("48 89 C8 B1 FF 88 88 ?? ?? 00 00 0F 10 02 0F 11 80 ?? ?? 00 00");

fn unique(candidates: impl IntoIterator<Item = usize>, name: &str) -> Site {
    let mut candidates: Vec<_> = candidates.into_iter().collect();
    candidates.sort_unstable();
    candidates.dedup();
    match candidates.as_slice() {
        [site] => Ok(*site),
        _ => Err(format!("{name} was not found uniquely")),
    }
}

pub(crate) fn find(anchors: &settings::Anchors) -> Found {
    let image = anchors.image;
    let menu = unique(
        anchors
            .functions_loading(MENU_ANCHOR)
            .into_iter()
            .filter(|&site| at(image, site, LARGE_ENTRY)),
        "message context menu",
    );
    let content = crate::projection::find_content(anchors);
    let row = crate::projection::find_row(anchors);
    let loading_all = |texts: [&[u8]; 2]| -> Vec<usize> {
        let [first, second] = texts.map(|text| anchors.functions_loading(text));
        first.into_iter().filter(|function| second.contains(function)).collect()
    };
    // The function naming the menu is its builder, or (2.0.101989) plans
    // it for its one caller, the builder (see `builds_user_menu_with`).
    let user = unique(
        anchors.functions_loading(USER_MENU_ANCHOR).into_iter().flat_map(|loader| {
            if is_user_menu(image, loader) {
                vec![loader]
            } else {
                image
                    .call_references(&[loader])
                    .into_iter()
                    .filter_map(|(_, call)| image.function(call).map(|(start, _)| start))
                    .filter(|&caller| builds_user_menu_with(image, caller).is_some())
                    .collect()
            }
        }),
        "user menu",
    );
    // The builder calls its helper (2498), or is the unique large entry
    // that keeps its arguments as `keeps_channel_menu_arguments` describes
    // (since 2.0.100863).
    let channels = loading_all(CHANNEL_MENU_ANCHORS);
    let channel_callers: Vec<usize> = channels
        .iter()
        .copied()
        .filter(|&function| {
            code::call_targets(image, function)
                .is_some_and(|targets| channels.iter().any(|other| *other != function && targets.contains(other)))
        })
        .collect();
    let channel = if !channel_callers.is_empty() {
        unique(channel_callers, "channel menu")
    } else {
        unique(
            channels
                .into_iter()
                .filter(|&function| at(image, function, LARGE_ENTRY) && keeps_channel_menu_arguments(image, function)),
            "channel menu",
        )
    };
    // As the user menu: its builder, or (since 2.0.101321) what plans it for
    // its one caller, the builder (see `builds_server_menu_with`).
    let mut guild_loaders: Vec<usize> =
        GUILD_MENU_ANCHORS.iter().flat_map(|text| anchors.functions_loading(text)).collect();
    guild_loaders.sort_unstable();
    guild_loaders.dedup();
    guild_loaders.retain(|&function| names_server_menu(image, function));
    let guild = unique(
        guild_loaders.into_iter().flat_map(|loader| {
            if is_server_menu(image, loader) {
                vec![loader]
            } else {
                image
                    .call_references(&[loader])
                    .into_iter()
                    .filter_map(|(_, call)| image.function(call).map(|(start, _)| start))
                    .filter(|&caller| builds_server_menu_with(image, caller).is_some())
                    .collect()
            }
        }),
        "server menu",
    );
    let role = unique(anchors.functions_loading(ROLE_MENU_ANCHOR), "role menu");
    let copy_role_id = anchors.functions_loading(COPY_ROLE_ID_ANCHOR);
    let copy_role_callers: Vec<usize> = image
        .call_references(&copy_role_id)
        .into_iter()
        .filter_map(|(_, call)| image.function(call).map(|(start, _)| start))
        .collect();
    let direct_profile_roles: Vec<usize> = copy_role_callers
        .iter()
        .copied()
        .filter(|&function| is_profile_role_menu(image, function))
        .collect();
    let profile_role = if !direct_profile_roles.is_empty() {
        unique(direct_profile_roles, "profile role menu")
    } else {
        unique(
            copy_role_callers
                .into_iter()
                .filter(|&function| inlined_profile_role_open_target(image, function).is_some()),
            "profile role menu",
        )
    };
    Found { menu, content, row, others: [user, channel, guild, role, profile_role] }
}

/// Whether `function` starts as the channel menu's builder: `CHANNEL_MENU_ID`
/// until 2.0.101321; since 2.0.101652, with other registers, its first call,
/// in the prologue, is given its second, third and fourth arguments as its
/// first three. 2.0.101989 gives the builder the menu's name, a `&str`, as
/// its third and fourth arguments (`ChannelListVoiceChannelContextMenu`
/// and the like): the call gets its second, fifth and sixth.
fn keeps_channel_menu_arguments(image: &Image, function: usize) -> bool {
    in_prologue(image, function, CHANNEL_MENU_ID)
        || matches!(passed_arguments_on(image, function), Some([1, 2, 3] | [1, 4, 5]))
}

/// Which of `function`'s arguments, counted from 0, its first call in the
/// prologue is given as its first three, through `mov reg, reg` copies and
/// (in a `LARGE_ENTRY` frame) loads of arguments passed on the stack.
fn passed_arguments_on(image: &Image, function: usize) -> Option<[usize; 3]> {
    use iced_x86::{InstructionInfoFactory, Mnemonic, OpAccess};
    let body = code::function(image, function)?;
    // After the eight pushes, `sub rsp, frame` and `lea rbp, [rsp + 0x80]`,
    // argument `n` (from 4) is at `[rbp + frame - 0x38 + 8 * n]`.
    let frame = at(image, function, LARGE_ENTRY).then(|| image.read_u32(function + 13)).flatten().map(|frame| frame as usize);
    let sets_rbp = |instruction: &iced_x86::Instruction| {
        instruction.code() == Code::Lea_r64_m
            && instruction.op0_register() == Register::RBP
            && code::displacement(instruction, Register::RSP) == Some(0x80)
    };
    // Whether rbp is where the arguments are found from.
    let mut based = false;
    let mut info = InstructionInfoFactory::new();
    // Which incoming argument each register holds.
    let mut holds: Vec<(Register, usize)> =
        [Register::RCX, Register::RDX, Register::R8, Register::R9].into_iter().zip(0..).collect();
    for (index, instruction) in body.iter().enumerate() {
        if instruction.ip() as usize - function >= 0x80 || !matches!(instruction.flow_control(), iced_x86::FlowControl::Next | iced_x86::FlowControl::Call) {
            return None;
        }
        if instruction.mnemonic() == Mnemonic::Call {
            // `__chkstk`, followed by `sub rsp, rax`, keeps every register.
            let probe = body.get(index + 1).is_some_and(|next| {
                next.mnemonic() == Mnemonic::Sub && next.op0_register() == Register::RSP && next.op1_register() == Register::RAX
            });
            if probe {
                continue;
            }
            let held = |register: Register| holds.iter().find(|&&(held, _)| held == register).map(|&(_, argument)| argument);
            return Some([held(Register::RCX)?, held(Register::RDX)?, held(Register::R8)?]);
        }
        let copied = (instruction.mnemonic() == Mnemonic::Mov
            && instruction.op0_kind() == OpKind::Register
            && instruction.op0_register().is_gpr64())
        .then(|| match instruction.op1_kind() {
            OpKind::Register => holds.iter().find(|&&(held, _)| held == instruction.op1_register()).map(|&(_, argument)| argument),
            OpKind::Memory if based && instruction.code() == Code::Mov_r64_rm64 => {
                let frame = frame?;
                let slot = code::displacement(instruction, Register::RBP)?.checked_sub(frame.checked_sub(0x38)?)?;
                (slot % 8 == 0 && slot / 8 >= 4).then_some(slot / 8)
            }
            _ => None,
        })
        .flatten();
        for used in info.info(instruction).used_registers() {
            if matches!(used.access(), OpAccess::Write | OpAccess::ReadWrite | OpAccess::CondWrite | OpAccess::ReadCondWrite) {
                let written = used.register().full_register();
                holds.retain(|&(held, _)| held != written);
                based &= written != Register::RBP;
            }
        }
        based |= sets_rbp(instruction);
        if let Some(argument) = copied {
            holds.push((instruction.op0_register(), argument));
        }
    }
    None
}

/// Whether `function` is the user menu's builder that names the menu
/// itself, as until 2.0.101652: `fn(out, id, ...)`, keeping the user's ID in
/// its frame.
fn is_user_menu(image: &Image, function: usize) -> bool {
    at(image, function, LARGE_ENTRY)
        && in_prologue(image, function, USER_MENU_ID)
        && code::loads_text(image, function, USER_MENU_ANCHOR).is_some()
}

/// The function that names the user menu, where `function` is the user
/// menu's builder that has it plan the menu (2.0.101989): the builder is
/// still `fn(out, id, ...)` with the same seven arguments, but the function
/// that loads `USER_MENU_ANCHOR` now fills a plan of the menu in the
/// builder's frame (`fn(&mut plan, id, ...)`, the user's ID passed on in
/// `rdx`), and a later call turns the plan into the builder's `out`, its
/// list of items (`fn(out, &plan)`, `rcx` still the builder's own).
/// 2.0.102028 inlines the builder into the larger function its shortcut
/// path called (`dm_menu::apps`, a frame of 0x10e8, the same seven
/// arguments), which keeps the user's ID in a frame slot at entry and
/// hands it to the planner from there.
fn builds_user_menu_with(image: &Image, function: usize) -> Option<usize> {
    if !(at(image, function, SMALL_ENTRY) || at(image, function, LARGE_ENTRY))
        || image.function(function).is_none_or(|(start, _)| start != function)
    {
        return None;
    }
    let body = code::function(image, function)?;
    let calls = code::calls_with_frame_aliases(&body);
    let index_of = |call: &code::Call| body.iter().position(|instruction| instruction.ip() as usize == call.at);
    let plan = calls.iter().find(|call| {
        matches!(call.args[0], code::Value::Frame(Register::RBP | Register::RSP, _))
            && code::loads_text(image, call.target, USER_MENU_ANCHOR).is_some()
            && index_of(call).is_some_and(|index| code::argument_in_or_slot(&body, index, Register::RDX) == Some(Register::RDX))
    })?;
    calls
        .iter()
        .any(|call| {
            call.at > plan.at
                && index_of(call).is_some_and(|index| code::argument_in(&body, index, Register::RCX) == Some(Register::RCX))
        })
        .then_some(plan.target)
}

/// Whether `function` loads both of the server menu's labels, or one of them
/// and calls the function that loads the other: 2.0.102306 makes Hide Muted
/// Channels in a function of its own, which the channel list's menu shares.
fn names_server_menu(image: &Image, function: usize) -> bool {
    let missing: Vec<&[u8]> =
        GUILD_MENU_ANCHORS.into_iter().filter(|text| code::loads_text(image, function, text).is_none()).collect();
    match missing[..] {
        [] => true,
        [text] => code::call_targets(image, function)
            .is_some_and(|targets| targets.into_iter().any(|target| code::loads_text(image, target, text).is_some())),
        _ => false,
    }
}

/// Whether `function` is the server menu's builder that names the menu
/// itself, as until 2.0.100863: `fn(out, id, u32, window)`, which copies its
/// third argument as the `u32` it is before anything is called.
fn is_server_menu(image: &Image, function: usize) -> bool {
    if !(at(image, function, SMALL_ENTRY) || at(image, function, LARGE_ENTRY)) || !names_server_menu(image, function) {
        return false;
    }
    let Some(body) = code::function(image, function) else { return false };
    body.iter()
        .take_while(|instruction| instruction.ip() as usize - function < 0x80)
        .any(|instruction| {
            instruction.code() == Code::Mov_r32_rm32 && instruction.op1_register() == Register::R8D
                || instruction.code() == Code::Mov_rm32_r32 && instruction.op1_register() == Register::R8D
        })
}

/// The function that names the server menu, where `function` is the
/// builder that has it plan the menu. Since 2.0.101321 the builder is a
/// short `fn(out, id, u32, window)`: it has the menu planned into its frame
/// (`fn(&mut plan, state, id, ...)`, the server's ID passed on in `r8`), and
/// a later call turns the plan into the builder's `out`
/// (`fn(out, &mut plan, ...)`). A plan is a `Vec` too, but not of menu items:
/// each is 0x498 bytes in 2.0.101652 and 0x4b0 in 2.0.101989.
fn builds_server_menu_with(image: &Image, function: usize) -> Option<usize> {
    if image.function(function).is_none_or(|(start, _)| start != function) {
        return None;
    }
    let body = code::function(image, function)?;
    let calls = code::calls_with_frame_aliases(&body);
    let passes = |call: &code::Call, register, argument| {
        body.iter()
            .position(|instruction| instruction.ip() as usize == call.at)
            .is_some_and(|index| code::argument_in(&body, index, register) == Some(argument))
    };
    let slot = |value| match value {
        code::Value::Frame(base, at) => Some((base, at)),
        _ => None,
    };
    let (plan, planned) = calls.iter().find_map(|call| {
        let planned = slot(call.args[0])?;
        (passes(call, Register::R8, Register::RDX) && names_server_menu(image, call.target)).then_some((call, planned))
    })?;
    calls
        .iter()
        .any(|call| call.at > plan.at && slot(call.args[1]) == Some(planned) && passes(call, Register::RCX, Register::RCX))
        .then_some(plan.target)
}

/// Whether `function` is the role menu's builder as `ROLE_MENU_ARGS`,
/// `ROLE_MENU_IN_SERVER` and `ROLE_MENU_NONE` describe it, whichever
/// registers it keeps its arguments in (they changed in 2.0.101652): it
/// keeps all four, compares the server's tag (`rdx`) with 1, and writes
/// `None` (-1) to `out` (`rcx`).
fn is_role_menu(image: &Image, function: usize) -> bool {
    use iced_x86::{InstructionInfoFactory, Mnemonic, OpAccess};
    let Some(body) = code::function(image, function) else { return false };
    let arguments = [Register::RCX, Register::RDX, Register::R8, Register::R9];
    let mut info = InstructionInfoFactory::new();
    let mut written = Vec::new();
    let mut kept = Vec::new();
    for instruction in body.iter().take_while(|instruction| {
        instruction.ip() as usize - function < 0x80 && instruction.mnemonic() != Mnemonic::Call
    }) {
        if instruction.code() == Code::Mov_r64_rm64 || instruction.code() == Code::Mov_rm64_r64 {
            let source = instruction.op1_register();
            if instruction.op0_kind() == OpKind::Register
                && instruction.op1_kind() == OpKind::Register
                && arguments.contains(&source)
                && !written.contains(&source)
            {
                kept.push(source);
            }
        }
        for used in info.info(instruction).used_registers() {
            if matches!(used.access(), OpAccess::Write | OpAccess::ReadWrite | OpAccess::CondWrite | OpAccess::ReadCondWrite) {
                written.push(used.register().full_register());
            }
        }
    }
    let holds = |index: usize, register: Register, argument: Register| {
        register.is_gpr64() && code::argument_in(&body, index, register) == Some(argument)
    };
    let in_server = (0..body.len()).any(|index| {
        let instruction = &body[index];
        instruction.op0_kind() == OpKind::Register
            && compares_with(instruction, 1)
            && holds(index, instruction.op0_register(), Register::RDX)
    });
    let none = (0..body.len()).any(|index| {
        let instruction = &body[index];
        matches!(instruction.code(), Code::Or_rm64_imm8 | Code::Mov_rm64_imm32)
            && instruction.op0_kind() == OpKind::Memory
            && instruction.immediate(1) as i64 == -1
            && code::displacement(instruction, instruction.memory_base()) == Some(0)
            && holds(index, instruction.memory_base(), Register::RCX)
    });
    arguments.iter().all(|argument| kept.contains(argument)) && in_server && none
}

/// Whether `function` is shaped as the menu of a role in a profile (see
/// `PROFILE_ROLE_ARGS`).
fn is_profile_role_menu(image: &Image, function: usize) -> bool {
    image.function(function).is_some_and(|(start, end)| start == function && end - start < 0x100)
        && in_prologue(image, function, PROFILE_ROLE_ARGS)
        && has(image, function, PROFILE_ROLE_ITEM)
}

/// Since 2.0.100863, the profile role menu builder is inlined into the
/// right-click closure (`< 0x200` bytes). Returns the `open_context_menu`
/// target: the first call after the closure passes, as its fifth argument
/// (`mov [rsp + 0x20], reg`), the frame slot it built the `Copy Role ID`
/// item in (`lea rcx, [rbp + slot]; call item`) and then made a `Vec` of
/// that one item (`lea reg, [rbp + slot]`). Which registers hold what
/// changes between builds.
fn inlined_profile_role_open_target(image: &Image, function: usize) -> Option<usize> {
    if !image.function(function).is_some_and(|(start, end)| start == function && end - start < 0x200) {
        return None;
    }
    let body = code::function(image, function)?;
    let calls = code::calls(&body);
    let item = calls.iter().find(|call| {
        matches!(call.args[0], code::Value::Frame(Register::RBP, _))
            && code::loads_text(image, call.target, COPY_ROLE_ID_ANCHOR).is_some()
    })?;
    let code::Value::Frame(_, slot) = item.args[0] else { return None };
    let after = body.iter().position(|instruction| instruction.ip() as usize > item.at)?;
    let list = (after..body.len()).find(|&index| {
        let instruction = &body[index];
        instruction.code() == Code::Mov_rm64_r64
            && code::displacement(instruction, Register::RSP) == Some(0x20)
            && code::last_write(&body, index, instruction.op1_register()).is_some_and(|written| {
                let lea = &body[written];
                written >= after
                    && lea.code() == Code::Lea_r64_m
                    && lea.memory_base() == Register::RBP
                    && lea.memory_index() == Register::None
                    && lea.memory_displacement64() as i64 == slot
            })
    })?;
    calls.iter().find(|call| call.at > body[list].ip() as usize).map(|call| call.target)
}

fn at(image: &Image, address: usize, pattern: Pattern) -> bool {
    image
        .read(address, pattern.span())
        .is_some_and(|bytes| pattern.matches(bytes))
}

fn has(image: &Image, function: usize, pattern: Pattern) -> bool {
    image
        .function_code(function)
        .is_some_and(|bytes| !pattern.find_in(bytes).is_empty())
}

fn calls_after(image: &Image, function: usize, address: usize) -> Result<Vec<code::Call>, String> {
    let body = code::function(image, function).ok_or("missing native function")?;
    Ok(code::calls(&body)
        .into_iter()
        .filter(|call| call.at > address)
        .collect())
}

/// How items are pushed onto a native menu's `Vec<Item>`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Push {
    /// Phoenix's own `Vec<Item>::push`, which the host hooks (until
    /// 2.0.101321).
    Function(usize),
    /// Inlined into every builder (2.0.101652): the host pushes as they do,
    /// with Phoenix's `RawVec<Item>::grow_one` when the list is full.
    Inlined { grow: usize },
}

/// Whether one of the few instructions after the call at `call` is the
/// `imul reg, len, size` that finds where an item of `size` bytes goes.
fn copies_after(body: &[iced_x86::Instruction], call: usize, size: usize) -> bool {
    body.iter().position(|instruction| instruction.ip() as usize == call).is_some_and(|at| {
        body[at + 1..]
            .iter()
            .take(4)
            .any(|instruction| instruction.code() == Code::Imul_r64_rm64_imm32 && instruction.immediate(2) as usize == size)
    })
}

/// Phoenix's functions that finish an item of a menu, as one item's code
/// calls them: the ID setter, the icon setter and the push, with the size
/// of the item pushed.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct ItemCalls {
    id: usize,
    icon: usize,
    push: Push,
    size: usize,
}

/// How `function` finishes the item whose ID is `id`: the three calls after
/// the ID's load give it the ID, its icon (`mov r8w, icon` just before, and
/// `icon` if that is given) and a place in the menu's list.
fn item_calls(image: &Image, function: usize, id: &[u8], icon: Option<u16>) -> Option<ItemCalls> {
    let load = code::loads_text(image, function, id)?;
    let calls = calls_after(image, function, load).ok()?;
    let [set_id, set_icon, append, ..] = calls.as_slice() else { return None };
    let &[0x66, 0x41, 0xB8, low, high] = image.read(set_icon.at - 5, 5)? else { return None };
    if icon.is_some_and(|icon| icon != u16::from_le_bytes([low, high])) {
        return None;
    }
    let read_u32 = |address: usize| image.read_u32(address).map(|size| size as usize);
    let item_size = |size: &usize| (0x100..=MAX_ITEM).contains(size) && size % 8 == 0;
    // The push copies one item (`mov ecx, size; ...; rep movsb`): 0x1f8
    // bytes in 2208, 0x210 in 2498/2.0.100863. Since 2.0.101652 the push is
    // inlined, and the call after the icon's is its `grow_one`, which names
    // the size too; the item is then copied in at `imul reg, len, size`.
    let (push, size) = match first_match(image, append.target, Pattern::new("B9 ?? ?? 00 00 48 8B 75 F0 F3 A4")) {
        Some(at) => (Push::Function(append.target), read_u32(at + 1).filter(item_size)?),
        None => {
            let size = at(image, append.target, GROW_ONE).then(|| read_u32(append.target + 12)).flatten().filter(item_size)?;
            if !copies_after(&code::function(image, function)?, append.at, size) {
                return None;
            }
            (Push::Inlined { grow: append.target }, size)
        }
    };
    Some(ItemCalls { id: set_id.target, icon: set_icon.target, push, size })
}

/// The function that builds the message menu's items for a link (Copy Link
/// and Open Link): the menu's builder itself until 2.0.102196, the one
/// function it calls for them in 2.0.102201.
fn links_builder(image: &Image, menu: usize) -> Option<usize> {
    let builds = |function: usize| {
        [&b"copy-native-link"[..], b"open-native-link"].iter().all(|id| code::loads_text(image, function, id).is_some())
    };
    if builds(menu) {
        return Some(menu);
    }
    let mut callees = code::call_targets(image, menu)?;
    callees.sort_unstable();
    callees.dedup();
    callees.retain(|&callee| builds(callee));
    match callees[..] {
        [links] => Some(links),
        _ => None,
    }
}

/// How items of the message menu are made, read at each that shows it: Copy
/// Text (in the builder itself until 0.1.0.2498), Copy Link (in `links`, see
/// [`links_builder`]) and Copy Image.
fn known_items(image: &Image, menu: usize, links: Option<usize>) -> [Option<ItemCalls>; 3] {
    [
        item_calls(image, menu, b"copy-text", Some(COPY_TEXT_ICON)),
        links.and_then(|links| item_calls(image, links, b"copy-native-link", None)),
        item_calls(image, menu, b"copy-image", None),
    ]
}

/// Where in an item's base `function` writes that the item is off, if it is
/// Phoenix's setter of that for items of `size` bytes (see
/// `INLINE_DISABLED_STORE`).
fn disabled_in_base(image: &Image, function: usize, size: usize) -> Option<usize> {
    let short = |function: usize| image.function(function).is_some_and(|(start, end)| start == function && end - start < 0x80);
    let read_u32 = |address: usize| image.read_u32(address).map(|value| value as usize);
    if !short(function) {
        return None;
    }
    let (offset, moved) = match first_match(image, function, INLINE_DISABLED_STORE) {
        Some(at) => (at + 8, at + 14),
        None => {
            let &[inner] = code::call_targets(image, function)?.as_slice() else { return None };
            let at = short(inner).then(|| first_match(image, inner, INNER_DISABLED_STORE)).flatten()?;
            (at + 7, at + 12)
        }
    };
    (read_u32(moved)? == size).then(|| read_u32(offset)).flatten()
}

/// Where in an item's base Phoenix keeps that the item is off, as its setter
/// writes it. The setter is among what the `menus` call, some of whose items
/// can be off, and since 2.0.101652 is one of the few functions after the
/// icon's, of the same source file. Every one found must agree.
fn disabled_offset(image: &Image, menus: &[usize], icon_setter: usize, size: usize) -> Option<usize> {
    let next_function = |function: usize| {
        let (_, end) = image.function(function)?;
        image
            .function(end)
            .or_else(|| image.function((end + 15) & !15))
            .map(|(start, _)| start)
            .filter(|&start| start >= end)
    };
    let after_icon = std::iter::successors(Some(icon_setter), |&function| next_function(function)).skip(1).take(8);
    let called = menus.iter().filter_map(|&menu| code::call_targets(image, menu)).flatten();
    let setters: std::collections::BTreeSet<usize> = after_icon.chain(called).collect();
    let mut offsets = setters.into_iter().filter_map(|function| disabled_in_base(image, function, size));
    let offset = offsets.next()?;
    offsets.all(|other| other == offset).then_some(offset)
}

/// Whether `function` is the constructor of an item's base, `fn(base,
/// &label, ...) -> base`: it moves the label in, after which it marks the
/// text beside the label as none.
fn is_item_base(image: &Image, function: usize) -> bool {
    at(image, function, ITEM_BASE)
        && image.read_u32(function + 17).is_some_and(|label| image.read_u32(function + 7) == label.checked_add(size_of::<SharedString>() as u32))
}

/// Whether the item base constructor leaves zero in the byte at
/// `displacement`, by itself or in a wider store. It is a leaf with no
/// unwind entry, so it is read up to its `ret`.
fn clears_byte(image: &Image, function: usize, displacement: usize) -> bool {
    use iced_x86::Mnemonic;
    let Some(bytes) = image.read(function, 0x200) else { return false };
    let mut info = iced_x86::InstructionInfoFactory::new();
    let mut zeroed = std::collections::HashSet::new();
    let mut cleared = false;
    for instruction in
        code::instructions(bytes, function).take_while(|instruction| instruction.flow_control() != iced_x86::FlowControl::Return)
    {
        let register = |operand: u32| (instruction.op_kind(operand) == OpKind::Register).then(|| instruction.op_register(operand).full_register());
        if instruction.op0_kind() == OpKind::Memory
            && code::displacement(&instruction, Register::RAX)
                .is_some_and(|start| (start..start + instruction.memory_size().size()).contains(&displacement))
        {
            cleared = match instruction.mnemonic() {
                Mnemonic::And | Mnemonic::Mov if register(1).is_none() => instruction.immediate(1) == 0,
                Mnemonic::Mov | Mnemonic::Movups | Mnemonic::Movdqu | Mnemonic::Movaps | Mnemonic::Movdqa => {
                    register(1).is_some_and(|source| zeroed.contains(&source))
                }
                _ => false,
            };
        }
        code::each_written(&mut info, &instruction, |written| {
            zeroed.remove(&written);
        });
        if matches!(instruction.mnemonic(), Mnemonic::Xor | Mnemonic::Xorps | Mnemonic::Xorpd | Mnemonic::Pxor)
            && register(0) == register(1)
        {
            zeroed.extend(register(0));
        }
    }
    cleared
}

/// The first function `function` calls, or else one those call, that loads
/// `text`.
fn helper_loading(image: &Image, function: usize, text: &[u8]) -> Option<usize> {
    let callees = code::call_targets(image, function)?;
    let mut seen = std::collections::HashSet::from([function]);
    let callees: Vec<usize> = callees.into_iter().filter(|&callee| seen.insert(callee)).collect();
    if let Some(&helper) = callees.iter().find(|&&callee| code::loads_text(image, callee, text).is_some()) {
        return Some(helper);
    }
    callees
        .iter()
        .filter_map(|&callee| code::call_targets(image, callee))
        .flatten()
        .find(|&target| seen.insert(target) && code::loads_text(image, target, text).is_some())
}

pub(crate) struct Plan {
    menu: usize,
    push: Push,
    item_base: usize,
    item_id: usize,
    layout: Layout,
    /// Where the message menu's options keep what the host reads.
    options: Options,
    /// The size of the message the builder copies, where it says (see
    /// `copied_message_size`).
    message_size: Option<usize>,
    /// The user, channel, server and role menus' builders, and the profile's
    /// role menu's, or why each is not the code its hook expects.
    others: [Result<usize, String>; 5],
    /// When the profile role menu is inlined into its click closure
    /// (2.0.100863), the `open_context_menu` target that receives `&Vec<Item>`.
    inlined_profile_role_open: Option<usize>,
    /// Whether the message menu's options hold the image and the link it
    /// was opened on where the host reads them, or why not.
    media: Result<(), String>,
    link: Result<(), String>,
    emoji: Result<(), String>,
    /// Phoenix's icon for each `MENU_ICON_*` from 1, where this build has it.
    icons: [Option<u16>; ICONS.len()],
    /// Translate's own half, the Markdown cache and where the message ID is
    /// in its key, or why this build lacks it. The menu works without it:
    /// plugins' items need only the half above.
    parse: Result<(usize, usize), String>,
}

/// The item of Phoenix's message menu whose icon each `MENU_ICON_*` is, by
/// the item's ID, in the order of the constants from 1.
const ICONS: [&[u8]; 6] = [b"copy-text", b"copy-link", b"copy-id", b"search-google", b"open-native-link", b"message-details"];

/// The icon Phoenix gives the menu item with ID `id`: the 16-bit immediate
/// passed to the icon setter `icon` among the calls after the ID's load.
fn icon_of(image: &Image, menu: usize, icon: usize, id: &[u8]) -> Option<u16> {
    let load = code::loads_text(image, menu, id)?;
    let call = calls_after(image, menu, load).ok()?.into_iter().take(3).find(|call| call.target == icon)?;
    // mov r8w, imm16
    if !at(image, call.at - 5, Pattern::new("66 41 B8 ?? ??")) {
        return None;
    }
    let bytes = image.read(call.at - 2, 2)?;
    Some(u16::from_le_bytes([bytes[0], bytes[1]]))
}

/// 2.0.101989 builds a message's own items (Copy Text, Copy Message Link,
/// Copy Message ID, Message Details and the rest) by kind: an item builder
/// two calls from the menu's gets each kind's ID from one switch (`names`)
/// and gives it to the ID setter, then its icon from another (`icons`) and
/// gives that to the icon setter, call after call. Each switch is `movzx
/// eax, byte [rcx]; lea rdx, [table]; movsxd rax, [rdx + rax * 4]; add rax,
/// rdx; jmp rax` on the kind, with the two tables of relative cases one
/// after the other; a name's case is `lea rax, [id]; mov edx, length; ret`
/// (or a jump to a shared `mov edx; ret`), an icon's `mov ax, icon; ret`.
const KIND_SWITCH: Pattern = Pattern::new("0F B6 01 48 8D 15 ?? ?? ?? ?? 48 63 04 82 48 01 D0 FF E0");

/// The `(names, icons)` switches of the item builder the menu's builder
/// reaches in at most two calls (see `KIND_SWITCH`), if exactly one pair is
/// used so.
fn kind_switches(image: &Image, menu: usize, id_setter: usize, icon_setter: usize) -> Option<(usize, usize)> {
    let mut seen = std::collections::HashSet::from([menu]);
    let callees: Vec<usize> = code::call_targets(image, menu)?.into_iter().filter(|&callee| seen.insert(callee)).collect();
    let mut builders = callees.clone();
    for &callee in &callees {
        builders.extend(code::call_targets(image, callee).unwrap_or_default().into_iter().filter(|&target| seen.insert(target)));
    }
    let mut found = None;
    for builder in builders {
        let Some(targets) = code::call_targets(image, builder) else { continue };
        for window in targets.windows(4) {
            let &[names, id, icons, icon] = window else { continue };
            if id == id_setter && icon == icon_setter && at(image, names, KIND_SWITCH) && at(image, icons, KIND_SWITCH) {
                if found.is_some_and(|pair| pair != (names, icons)) {
                    return None;
                }
                found = Some((names, icons));
            }
        }
    }
    found
}

/// The icon the `icons` switch gives the kind the `names` switch gives `id`.
fn kind_icon(image: &Image, (names, icons): (usize, usize), id: &[u8]) -> Option<u16> {
    let relative = |base: usize, address: usize| image.read_u32(address).map(|offset| base.wrapping_add_signed(offset as i32 as isize));
    // `lea rdx, [rip + table]` is the switch's second instruction.
    let (names, icons) = (relative(names + 10, names + 6)?, relative(icons + 10, icons + 6)?);
    let kinds = names.abs_diff(icons) / 4;
    if names.abs_diff(icons) % 4 != 0 || !(1..=256).contains(&kinds) {
        return None;
    }
    let kind = (0..kinds).find(|&kind| relative(names, names + 4 * kind).and_then(|case| case_text(image, case)) == Some(id))?;
    match image.read(relative(icons, icons + 4 * kind)?, 5)? {
        &[0x66, 0xB8, low, high, 0xC3] => Some(u16::from_le_bytes([low, high])),
        _ => None,
    }
}

/// The text a `names` case returns as `(rax, rdx)` (see `KIND_SWITCH`).
fn case_text(image: &Image, case: usize) -> Option<&[u8]> {
    use iced_x86::Mnemonic;
    let mut text = None;
    let mut address = case;
    for _ in 0..4 {
        let instruction = code::instructions(image.read(address, 16)?, address).next()?;
        address = instruction.next_ip() as usize;
        match instruction.mnemonic() {
            Mnemonic::Lea if text.is_none() && instruction.op0_register() == Register::RAX && instruction.is_ip_rel_memory_operand() => {
                text = Some(instruction.ip_rel_memory_address() as usize);
            }
            Mnemonic::Mov if instruction.op0_register() == Register::EDX && instruction.op1_kind() == OpKind::Immediate32 => {
                return image.read(text?, instruction.immediate(1) as usize);
            }
            Mnemonic::Jmp if instruction.op0_kind() == OpKind::NearBranch64 => address = instruction.near_branch64() as usize,
            _ => return None,
        }
    }
    None
}

/// The kinds of menu the other builders make, in the order of `Found::others`.
pub(crate) const OTHER_MENUS: [u32; 5] = [
    protoncord_phoenix_api::MENU_USER,
    protoncord_phoenix_api::MENU_CHANNEL,
    protoncord_phoenix_api::MENU_GUILD,
    protoncord_phoenix_api::MENU_ROLE,
    protoncord_phoenix_api::MENU_ROLE,
];
const OTHER_NAMES: [&str; 5] = ["user menu", "channel menu", "server menu", "role menu", "profile role menu"];
/// Where the role menus are in `OTHER_MENUS`: a role mention's, and a
/// role's in a profile.
const ROLE: usize = 3;
const PROFILE_ROLE: usize = 4;

/// Whether `pattern` matches in the first bytes of the function.
fn in_prologue(image: &Image, function: usize, pattern: Pattern) -> bool {
    first_match(image, function, pattern).is_some_and(|at| at - function < 0x80)
}

/// The builder of the other menu `index` (user, channel, server), if it is
/// `fn(out, id, ...) -> out` as on the checked builds: its list of items
/// out first, the ID of what it was opened on second. The role menu's is
/// `fn(out, server, role, ...)` (see `ROLE_MENU_ARGS`).
fn plan_other(image: &Image, index: usize, site: &Site) -> Result<usize, String> {
    let function = site.clone()?;
    let loads = |texts: &[&[u8]]| texts.iter().all(|text| code::loads_text(image, function, text).is_some());
    let checked = match index {
        0 => is_user_menu(image, function) || builds_user_menu_with(image, function).is_some(),
        1 => {
            at(image, function, LARGE_ENTRY)
                && keeps_channel_menu_arguments(image, function)
                && loads(&CHANNEL_MENU_ANCHORS)
        }
        2 => is_server_menu(image, function) || builds_server_menu_with(image, function).is_some(),
        4 => {
            (is_profile_role_menu(image, function) || inlined_profile_role_open_target(image, function).is_some())
                && code::call_targets(image, function).is_some_and(|targets| {
                    targets.iter().any(|&target| code::loads_text(image, target, COPY_ROLE_ID_ANCHOR).is_some())
                })
        }
        _ => {
            at(image, function, SMALL_ENTRY)
                && ((in_prologue(image, function, ROLE_MENU_ARGS)
                    && has(image, function, ROLE_MENU_IN_SERVER)
                    && has(image, function, ROLE_MENU_NONE))
                    || is_role_menu(image, function))
                && loads(&[ROLE_MENU_ANCHOR])
        }
    };
    if checked { Ok(function) } else { Err(format!("{} ABI changed", OTHER_NAMES[index])) }
}

impl Plan {
    pub(crate) fn menu_checks(&self) -> [bool; 5] {
        self.others.each_ref().map(Result::is_ok)
    }
}

/// The plan for the message menu, with Translate's half if this build's
/// content and row sites are found and checked, and the user, channel,
/// server and role menus where theirs are.
pub(crate) fn plan(image: &Image, menu: &Site, content: &Site, row: &Site, others: [&Site; 5]) -> Result<Plan, String> {
    let menu = menu.clone()?;
    let menu_body = code::function(image, menu).unwrap_or_default();
    let options = menu_options(image, menu, &menu_body);
    let Some(options) = options.filter(|_| {
        at(image, menu, LARGE_ENTRY)
            && (has(image, menu, MENU_MESSAGE_IDS)
                || has(image, menu, MENU_MESSAGE_ID_PAIR)
                || has(image, menu, MENU_MESSAGE_ID_PAIR_V2))
            && code::loads_text(image, menu, MENU_ANCHOR).is_some()
    }) else {
        return Err("message menu ABI changed".into());
    };

    // Any one item says how all of them are made, so that one built
    // elsewhere in a new build loses nothing, but those read must agree.
    let links = links_builder(image, menu);
    let items = known_items(image, menu, links);
    let mut made = items.iter().flatten();
    let made_as = made.next().ok_or("no menu item is made in a known way")?;
    if made.any(|item| item != made_as) {
        return Err("menu items are made in several ways".into());
    }
    let &ItemCalls { id: id_setter, icon: icon_setter, push, size } = made_as;
    let chain = |callee, index| {
        code::call_targets(image, callee).and_then(|calls| calls.get(index).copied())
    };
    let read_u32 = |address: usize| image.read_u32(address).map(|value| value as usize);
    // The icon setter stores the icon in the item's base, which starts 0x20
    // into an action item: `mov word [rax + offset], cx` in an inner function
    // (until 2.0.101321), or `mov word [rdx + rax + offset], r8w` in itself.
    let inner_icon = || {
        chain(icon_setter, 0)
            .and_then(|setter| first_match(image, setter, Pattern::new("66 89 88 ?? ?? 00 00")))
            .and_then(|at| read_u32(at + 3))
    };
    let inline_icon = || {
        has(image, icon_setter, ACTION_BASE)
            .then(|| first_match(image, icon_setter, INLINE_ICON_STORE))
            .flatten()
            .filter(|&at| at - icon_setter < 0x40)
            .and_then(|at| read_u32(at + 5))
    };
    // The inlined setter's first call is a `memcpy`, so it is not read as an
    // inner function.
    let icon = 0x20 + inline_icon().or_else(inner_icon).ok_or("menu item icon ABI changed")?;
    if icon + 2 > size {
        return Err("menu item icon ABI changed".into());
    }
    let others = [0, 1, 2, 3, 4].map(|index| plan_other(image, index, others[index]));
    let menus: Vec<usize> = others[..ROLE].iter().flatten().copied().collect();
    let disabled = 0x20 + disabled_offset(image, &menus, icon_setter, size).ok_or("menu item disabled ABI changed")?;
    if disabled >= size {
        return Err("menu item disabled ABI changed".into());
    }
    let layout = Layout { size, icon, disabled, copy_text_pushed: items[0].is_some() };
    let copy_builder = code::loads_text(image, menu, b"COPY_TEXT")
        .or_else(|| code::loads_text(image, menu, b"COPY_IMAGE_MENU_ITEM"))
        .ok_or("Copy Text label is missing")?;
    let copy_builder = calls_after(image, menu, copy_builder)?
        .get(1)
        .ok_or("Copy Text builder is missing")?
        .target;
    // The builder's second call reaches the base constructor through one
    // more wrapper until 2.0.101321 than in 2.0.101652.
    let item_base = chain(copy_builder, 1)
        .and_then(|target| chain(target, 0))
        .and_then(|target| if is_item_base(image, target) { Some(target) } else { chain(target, 0) })
        .filter(|&target| is_item_base(image, target))
        .ok_or("menu item builder ABI changed")?;
    // A new item is on: the base constructor clears the flag the setter
    // writes.
    if !clears_byte(image, item_base, layout.disabled - 0x20) {
        return Err("menu item disabled ABI changed".into());
    }
    // Copy Text and the other items of a message's own are built by a
    // helper the builder calls, or (2.0.101652) one its helper calls, or
    // (2.0.101989) by kind (see `KIND_SWITCH`).
    let helper_menu = helper_loading(image, menu, b"copy-text");
    let switches = std::cell::OnceCell::new();
    let icon_in = |function: Option<usize>, id: &[u8]| icon_of(image, function?, icon_setter, id);
    let icons = ICONS.map(|id| {
        icon_in(Some(menu), id)
            .or_else(|| icon_in(links, id))
            .or_else(|| icon_in(helper_menu, id))
            .or_else(|| {
                let switches = *switches.get_or_init(|| kind_switches(image, menu, id_setter, icon_setter));
                switches.and_then(|switches| kind_icon(image, switches, id))
            })
            .or_else(|| (id == b"copy-text").then(|| icon_in(Some(menu), b"copy")).flatten())
            .or_else(|| (id == b"copy-link").then(|| icon_in(links, b"copy-native-link")).flatten())
    });
    let inlined_profile_role_open = others[PROFILE_ROLE]
        .as_ref()
        .ok()
        .and_then(|&site| (!is_profile_role_menu(image, site)).then(|| inlined_profile_role_open_target(image, site)).flatten());
    let link = if code::field_sequence(&menu_body, &menu_link_option(options.link), 8).is_some() {
        Ok(())
    } else {
        Err("the message menu's link ABI changed".to_owned())
    };
    let media = if reads_media(image, menu, options) || switches_on_media(image, &menu_body, options) {
        Ok(())
    } else {
        Err("the message menu's image ABI changed".to_owned())
    };
    let emoji = if code::field_sequence(&menu_body, &menu_emoji_option(options.expression, false), 4).is_some()
        || code::field_sequence(&menu_body, &menu_emoji_option(options.expression, true), 4).is_some()
    {
        Ok(())
    } else {
        Err("the message menu's emoji ABI changed".to_owned())
    };

    let parse = (|| {
        let (content, row) = (content.clone()?, row.clone()?);
        let (_, _, msg_layout) = crate::projection::row_with_layout(image, row)?;
        let toggle = crate::projection::content_toggle(image, content)
            .ok_or("message rendering anchor changed")?;
        // The nearest parser says it. That the others agree is checked
        // offline, so a start need not read every function called here.
        own_text_caches(image, content, toggle, msg_layout)?.next().ok_or_else(|| "message parser is missing".into())
    })();

    Ok(Plan {
        menu,
        push,
        item_base,
        item_id: id_setter,
        layout,
        options,
        message_size: copied_message_size(&menu_body, options),
        others,
        inlined_profile_role_open,
        media,
        link,
        emoji,
        icons,
        parse,
    })
}

/// The size of the message the menu's builder copies out of its options,
/// since 2.0.101652: `mov rdx, [options + message]`, a clone into its
/// frame, then `mov r8d, size` for the copy (0x2b0 bytes, `LAYOUT_V2`, on
/// 2.0.101652 and 2.0.101989). Until 2.0.101321 it clones the message in
/// place and does not say.
fn copied_message_size(body: &[iced_x86::Instruction], options: Options) -> Option<usize> {
    let read = body.iter().position(|instruction| {
        instruction.code() == Code::Mov_r64_rm64
            && instruction.op0_register() == Register::RDX
            && instruction.memory_index() == Register::None
            && instruction.memory_base() != Register::RIP
            && instruction.memory_displacement64() == options.message as u64
    })?;
    body[read..]
        .iter()
        .take(8)
        .find(|instruction| instruction.code() == Code::Mov_r32_imm32 && instruction.op0_register() == Register::R8D)
        .map(|instruction| instruction.immediate(1) as usize)
        .filter(|&size| [crate::projection::LAYOUT_V1.message_size, crate::projection::LAYOUT_V2.message_size].contains(&size))
}

/// Whether the message menu's builder loads the media item from its
/// options and checks its kind (0x10) just after.
fn reads_media(image: &Image, menu: usize, options: Options) -> bool {
    let Some(bytes) = image.function_code(menu) else { return false };
    MENU_MEDIA_KIND
        .find_in(bytes)
        .into_iter()
        .any(|at| !options.media_read.find_in(&bytes[at.saturating_sub(40)..at]).is_empty())
}

/// Whether the message menu's builder loads the media item from its
/// options and switches on its kind, as 2.0.102028 does: `mov item,
/// [options + media]; test item, item; je none`, then `mov rax, [item +
/// 0x10]` indexes a jump table (`movsxd rax, [table + rax*4]`). The cases
/// of kinds 2 and 3 are `none` too, as the older range test skips them,
/// and that of kind 0, an attachment, is not.
fn switches_on_media(image: &Image, body: &[iced_x86::Instruction], options: Options) -> bool {
    use iced_x86::Mnemonic;
    let case = |table: usize, kind: usize| {
        let entry = image.read_u32(table + kind * 4)? as i32;
        table.checked_add_signed(entry as isize).filter(|&target| image.is_code(target))
    };
    body.iter().enumerate().any(|(index, load)| {
        if load.code() != Code::Mov_r64_rm64
            || load.memory_base() == Register::RIP
            || load.memory_index() != Register::None
            || load.memory_displacement64() != options.media as u64
        {
            return false;
        }
        let item = load.op0_register();
        let after = &body[index + 1..body.len().min(index + 16)];
        let Some(test) = after.iter().position(|instruction| {
            instruction.mnemonic() == Mnemonic::Test
                && instruction.op0_kind() == OpKind::Register
                && instruction.op0_register() == item
                && instruction.op1_kind() == OpKind::Register
                && instruction.op1_register() == item
        }) else {
            return false;
        };
        let Some(none) = after[test + 1..]
            .iter()
            .take(4)
            .find(|instruction| instruction.mnemonic() == Mnemonic::Je)
            .map(|branch| branch.near_branch_target() as usize)
        else {
            return false;
        };
        let Some(kind_at) = after.iter().position(|instruction| {
            instruction.code() == Code::Mov_r64_rm64
                && instruction.memory_base() == item
                && instruction.memory_index() == Register::None
                && instruction.memory_displacement64() == 0x10
        }) else {
            return false;
        };
        let kind = after[kind_at].op0_register();
        let dispatch = &after[kind_at + 1..];
        dispatch.iter().enumerate().any(|(at, case_read)| {
            if case_read.code() != Code::Movsxd_r64_rm32
                || case_read.memory_index() != kind
                || case_read.memory_index_scale() != 4
            {
                return false;
            }
            let Some(table) = dispatch[..at].iter().rev().find_map(|lea| {
                (lea.code() == Code::Lea_r64_m && lea.op0_register() == case_read.memory_base() && lea.is_ip_rel_memory_operand())
                    .then(|| lea.ip_rel_memory_address() as usize)
            }) else {
                return false;
            };
            case(table, 2) == Some(none) && case(table, 3) == Some(none) && case(table, 0).is_some_and(|attachment| attachment != none)
        })
    })
}

/// The Markdown cache as each message parser that the content builder calls
/// after its toggle gives it the message's own text, in order (see
/// [`markdown_cache`]). The parser is told from the builder's other calls by
/// that text, not by its place among them: it is the second call until
/// 2.0.102203, but in 2.0.102213 the parsers of a forwarded message come
/// first, which give the cache the text of its snapshot.
fn own_text_caches<'a>(
    image: &'a Image,
    content: usize,
    toggle: usize,
    msg_layout: &'a crate::projection::MessageLayout,
) -> Result<impl Iterator<Item = (usize, usize)> + 'a, String> {
    let mut seen = std::collections::BTreeSet::new();
    Ok(calls_after(image, content, toggle)?
        .into_iter()
        .filter(move |call| seen.insert(call.target))
        .filter_map(move |call| markdown_cache(image, unwrapped(image, call.target), msg_layout).ok()))
}

/// What `function` ends in a jump to, or itself: in 2.0.100863 the message
/// parser is wrapped in a short helper that tail-jumps to the real one.
fn unwrapped(image: &Image, function: usize) -> usize {
    code::function(image, function)
        .and_then(|body| {
            let last = body.last()?;
            (last.mnemonic() == iced_x86::Mnemonic::Jmp && last.op0_kind() == OpKind::NearBranch64)
                .then(|| last.near_branch64() as usize)
        })
        .filter(|&tail| image.function(tail).is_some_and(|(start, _)| start == tail))
        .unwrap_or(function)
}

/// The Markdown cache the message parser calls, `cache(out, store, &key,
/// &text, track)` with the key and text in the parser's frame, and where
/// the message ID is in the key. The parser fills the key itself (2208), or
/// has the first function it calls fill one and copies it whole (2498).
fn markdown_cache(
    image: &Image,
    parser: usize,
    msg_layout: &crate::projection::MessageLayout,
) -> Result<(usize, usize), String> {
    let changed = || "message parser changed".to_owned();
    let body = code::function(image, parser).ok_or_else(changed)?;
    let calls = code::calls(&body);
    let in_frame = |value: code::Value| {
        matches!(value, code::Value::Frame(Register::RSP | Register::RBP, _))
    };
    let caches: Vec<&code::Call> = calls
        .iter()
        .filter(|call| in_frame(call.args[0]) && in_frame(call.args[2]) && in_frame(call.args[3]))
        .collect();
    let [cache] = caches.as_slice() else {
        return Err(changed());
    };
    let code::Value::Frame(_, key) = cache.args[2] else {
        return Err(changed());
    };
    let (filler, copied) = if message_id_store(&body, msg_layout.message_id).is_some() {
        (body, false)
    } else {
        let first = calls.first().filter(|call| call.at < cache.at && in_frame(call.args[0])).ok_or_else(changed)?;
        (code::function(image, first.target).ok_or_else(changed)?, true)
    };
    // The text given is the message's content.
    if !filler.iter().any(|instruction| {
        instruction.code() == Code::Add_rm64_imm32 && instruction.immediate(1) == msg_layout.content as u64
    }) {
        return Err("message parser input changed".into());
    }
    let (base, displacement) = message_id_store(&filler, msg_layout.message_id).ok_or_else(changed)?;
    let offset = match (copied, base) {
        (false, Register::RSP | Register::RBP) => displacement - key,
        (true, Register::RCX) => displacement,
        _ => return Err(changed()),
    };
    let offset = usize::try_from(offset).map_err(|_| changed())?;
    if image.function(cache.target).is_none_or(|(start, _)| start != cache.target) || offset > 0x100 {
        return Err("message Markdown cache ABI changed".into());
    }
    Ok((cache.target, offset))
}

/// Where `body` stores the message ID it loads: the first store of the
/// register `mov reg, [message + message_id]` filled, as `(base,
/// displacement)`. A store through rcx counts only while rcx is still the
/// first argument.
fn message_id_store(body: &[iced_x86::Instruction], message_id: usize) -> Option<(Register, i64)> {
    let loaded = body.iter().position(|instruction| {
        instruction.code() == Code::Mov_r64_rm64
            && instruction.op1_kind() == OpKind::Memory
            && instruction.memory_displacement64() == message_id as u64
    })?;
    let register = body[loaded].op0_register();
    let store = (loaded + 1..body.len()).find(|&at| {
        let instruction = &body[at];
        instruction.code() == Code::Mov_rm64_r64
            && instruction.op0_kind() == OpKind::Memory
            && instruction.op1_register() == register
    })?;
    let base = body[store].memory_base();
    if base == Register::RCX && code::argument_in(body, store, Register::RCX) != Some(Register::RCX) {
        return None;
    }
    Some((base, body[store].memory_displacement64() as i64))
}

impl Plan {
    /// Whether Translate's own half was found and checked, or why not.
    pub(crate) fn translate(&self) -> Result<(), &str> {
        self.parse.as_ref().map(|_| ()).map_err(String::as_str)
    }
}

/// Where this build keeps what the host sets in a native menu item.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Layout {
    /// Bytes in an item.
    size: usize,
    /// The icon's `u16`.
    icon: usize,
    /// The byte that is 1 in an item that is off.
    disabled: usize,
    /// Whether the menu's builder pushes Copy Text with the hooked push,
    /// where Translate is added as it goes by. In 2.0.100863 a helper
    /// builds a message's own items another way, and the hooked push only
    /// takes those for a link or an image: Translate is put under Copy
    /// Text once the menu is built.
    copy_text_pushed: bool,
}

/// Copy Text's icon in every build so far.
const COPY_TEXT_ICON: u16 = 0x99;

static LAYOUT: OnceLock<Layout> = OnceLock::new();
/// The message menu's options, as the plan found them.
static OPTIONS: OnceLock<Options> = OnceLock::new();
/// The size of the message the menu's builder copies, where it says.
static MESSAGE_SIZE: OnceLock<Option<usize>> = OnceLock::new();

/// Whether the message a menu was opened on can be read with the message
/// layout the host has: one of the size the menu copies. A build whose row
/// renderer the host cannot read leaves the layout unknown (the oldest's),
/// and then neither Translate nor the plugins' items read the message.
fn messages_readable() -> bool {
    let size = MESSAGE_SIZE.get().copied().flatten();
    let readable = size.is_none_or(|size| size == crate::projection::message_layout().message_size);
    if !readable {
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| {
            crate::log(
                "menus",
                "WARN",
                &format!(
                    "the message menu's messages are {size:#x?} bytes, not the message layout's {:#x}: its messages are not read",
                    crate::projection::message_layout().message_size
                ),
            );
        });
    }
    readable
}

fn layout() -> Layout {
    *LAYOUT.get().expect("menu item layout")
}

/// Where `pattern` first matches in the function starting at `function`.
fn first_match(image: &Image, function: usize, pattern: Pattern) -> Option<usize> {
    let bytes = image.function_code(function)?;
    pattern.find_in(bytes).first().map(|&offset| function + offset)
}

/// Whether each other menu's hook was installed, or why not.
static OTHER_STATUS: OnceLock<[Result<(), String>; 5]> = OnceLock::new();
/// Whether the message menu tells plugins the image or link it was opened
/// on, or why not.
static MEDIA_STATUS: OnceLock<Result<(), String>> = OnceLock::new();
static LINK_STATUS: OnceLock<Result<(), String>> = OnceLock::new();
static EMOJI_STATUS: OnceLock<Result<(), String>> = OnceLock::new();

/// Whether plugins' items go into the menu of this `MENU_*` kind (user,
/// channel, server or role, or an image's or link's in the message menu),
/// or why not.
pub(crate) fn menu_status(kind: u32) -> Result<(), String> {
    let in_message_menu = match kind {
        protoncord_phoenix_api::MENU_MEDIA => Some(&MEDIA_STATUS),
        protoncord_phoenix_api::MENU_LINK => Some(&LINK_STATUS),
        protoncord_phoenix_api::MENU_EMOJI => Some(&EMOJI_STATUS),
        _ => None,
    };
    if let Some(status) = in_message_menu {
        return status.get().cloned().unwrap_or_else(|| Err("menus were not installed".into()));
    }
    let status = OTHER_STATUS.get().ok_or("menus were not installed")?;
    // Role items go in either role menu: one found is enough.
    let mut hooks = OTHER_MENUS.iter().zip(status).filter(|(other, _)| **other == kind).map(|(_, status)| status);
    let first = hooks.next().ok_or("not a menu with a hook of its own")?;
    if first.is_ok() { Ok(()) } else { hooks.find(|status| status.is_ok()).unwrap_or(first).clone() }
}

/// Whether Translate's half of the plan was installed, or why not.
static TRANSLATE: OnceLock<Result<(), String>> = OnceLock::new();
/// Phoenix's icons by `MENU_ICON_*` from 1, as the plan found them.
static ICON_IDS: OnceLock<[Option<u16>; ICONS.len()]> = OnceLock::new();

/// Whether Translate can show translations on this build: the menu alone
/// is not enough.
pub(crate) fn translate_status() -> Result<(), String> {
    TRANSLATE.get().cloned().unwrap_or_else(|| Err("translation was not installed".into()))
}

type Ptr = *mut c_void;
/// The message menu's builder, `fn(out, options, source, cx, ...)`. What
/// follows on the stack has changed: `rem: f32, a: u8, b: u8, window`
/// until 2.0.101321; in 2.0.101652 the sixth and seventh are pointers, the
/// seventh the window. Each is passed on as the whole slot it came in, so
/// none is cut to the type an earlier build gave it.
type MenuFn = unsafe extern "C" fn(Ptr, Ptr, Ptr, Ptr, usize, usize, usize, usize) -> Ptr;
type AppendFn = unsafe extern "C" fn(Ptr, Ptr);
type BaseFn = unsafe extern "C" fn(Ptr, *mut SharedString, u8, u8) -> Ptr;
type IdFn = unsafe extern "C" fn(Ptr, Ptr, *const u8, usize) -> Ptr;
type ParseFn = unsafe extern "C" fn(Ptr, Ptr, *const u64, *const [usize; 2], u8) -> Ptr;

static MENU: OnceLock<MenuFn> = OnceLock::new();
static APPEND: OnceLock<AppendFn> = OnceLock::new();
/// `RawVec<Item>::grow_one(&mut RawVec)`, where the push is inlined.
type GrowFn = unsafe extern "C" fn(Ptr);
static GROW: OnceLock<GrowFn> = OnceLock::new();
static BASE: OnceLock<BaseFn> = OnceLock::new();
static ID: OnceLock<IdFn> = OnceLock::new();
static PARSE: OnceLock<ParseFn> = OnceLock::new();
/// Where the message ID is in the Markdown cache's key.
static KEY_ID: OnceLock<usize> = OnceLock::new();
/// A menu builder `fn(out, id, ...) -> out`, with as many arguments as the
/// largest takes (the user menu's seven) and room to spare. Extra ones are
/// the caller's stack, passed on unread.
type OtherFn = unsafe extern "C" fn(Ptr, u64, usize, usize, usize, usize, usize, usize, usize, usize) -> Ptr;
static OTHER: [OnceLock<OtherFn>; 5] = [const { OnceLock::new() }; 5];

macro_rules! other_menu {
    ($name:ident, $index:expr, $menu:expr) => {
        unsafe extern "C" fn $name(
            out: Ptr,
            id: u64,
            a: usize,
            b: usize,
            c: usize,
            d: usize,
            e: usize,
            f: usize,
            g: usize,
            h: usize,
        ) -> Ptr {
            // SAFETY: the original builder, called as Phoenix called it.
            let result = unsafe { OTHER[$index].get().expect("menu original")(out, id, a, b, c, d, e, f, g, h) };
            let kind = OTHER_MENUS[$index];
            if let Some(id) = menu_id([id as usize, a, b])
                && menus::wanted(kind)
            {
                // SAFETY: the checked builder returned its items in `out`.
                let _ = std::panic::catch_unwind(|| unsafe { add_plugin_items(out, &[kind], menus::Target::on(kind, id)) });
            }
            // SAFETY: as above. The user menu's builder has the menu's host
            // object and its vtable last.
            unsafe {
                if $menu == Menu::User
                    && let Some(user) = menu_id([id as usize, a, b])
                {
                    mention::add(out, user, d, e);
                }
                fold::arrange(out, $menu);
            }
            result
        }
    };
}
/// The ID a menu was opened on: the first of its builder's arguments after
/// `out` that is a snowflake. A builder may take it behind other
/// arguments (a context, a flag); those are pointers, below 2^47 in user
/// space, or small, and any snowflake of Discord's is at least 2^48.
fn menu_id(arguments: [usize; 3]) -> Option<u64> {
    arguments
        .into_iter()
        .map(|argument| argument as u64)
        .find(|&argument| (1 << 48..1 << 63).contains(&argument))
}

other_menu!(user_menu, 0, Menu::User);
other_menu!(channel_menu, 1, Menu::Channel);
other_menu!(guild_menu, 2, Menu::Server);

/// The role menu's builder: `fn(out, server tag, server, role, ...)`.
unsafe extern "C" fn role_menu(
    out: Ptr,
    in_server: u64,
    guild: usize,
    role: usize,
    c: usize,
    d: usize,
    e: usize,
    f: usize,
    g: usize,
    h: usize,
) -> Ptr {
    // SAFETY: the original builder, called as Phoenix called it.
    let result = unsafe { OTHER[ROLE].get().expect("menu original")(out, in_server, guild, role, c, d, e, f, g, h) };
    let kind = OTHER_MENUS[ROLE];
    // SAFETY: the checked builder wrote its `Option<Vec<Item>>` to `out`.
    let built = unsafe { out.cast::<isize>().read() } != -1;
    if built && in_server == 1 && guild != 0 && role != 0 && menus::wanted(kind) {
        let (guild, role) = (guild as u64, role as u64);
        let _ = std::panic::catch_unwind(|| {
            // Its name and colour, where the client state has the role.
            let known = crate::events::from_stores(|store| crate::members::role(store, guild, role));
            let target = menus::Target {
                role: Some(menus::RoleTarget {
                    id: role,
                    guild_id: Some(guild),
                    name: known.as_ref().map(|known| known.name.clone()),
                    color: known.map(|known| known.color),
                }),
                ..menus::Target::default()
            };
            // SAFETY: as in `other_menu!`; `out` holds a list of items.
            unsafe { add_plugin_items(out, &[kind], target) }
        });
    }
    result
}

type OpenMenuFn = unsafe extern "C" fn(Ptr, Ptr, f32, f32, Ptr, usize) -> usize;
static PROFILE_ROLE_OPEN: OnceLock<OpenMenuFn> = OnceLock::new();

thread_local! {
    static INLINED_PROFILE_ROLE: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

fn add_profile_role_items(list: Ptr, id: u64) {
    let kind = OTHER_MENUS[PROFILE_ROLE];
    let _ = std::panic::catch_unwind(|| {
        let found = crate::members::role_anywhere(id);
        let target = menus::Target {
            role: Some(menus::RoleTarget {
                id,
                guild_id: found.as_ref().map(|(guild, _)| *guild),
                name: found.as_ref().map(|(_, known)| known.name.clone()),
                color: found.map(|(_, known)| known.color),
            }),
            ..menus::Target::default()
        };
        // SAFETY: the checked builder/opener holds a live Vec<Item> at `list`.
        unsafe { add_plugin_items(list, &[kind], target) }
    });
}

/// The menu of a role in a profile: `fn(out, &RoleId)`. It knows no
/// server, so the role's is found in the client state.
unsafe extern "C" fn profile_role_menu(
    out: Ptr,
    role: u64,
    a: usize,
    b: usize,
    c: usize,
    d: usize,
    e: usize,
    f: usize,
    g: usize,
    h: usize,
) -> Ptr {
    let kind = OTHER_MENUS[PROFILE_ROLE];
    // The role's ID, read while Phoenix lends it.
    let id = if menus::wanted(kind) { protoncord_hook::memory::read_usize(role as usize).unwrap_or(0) as u64 } else { 0 };
    // SAFETY: the original builder, called as Phoenix called it.
    let result = unsafe { OTHER[PROFILE_ROLE].get().expect("menu original")(out, role, a, b, c, d, e, f, g, h) };
    if id != 0 {
        add_profile_role_items(out, id);
    }
    result
}

/// The profile role click closure that inlines its menu (since 2.0.100863):
/// stashes the role ID from `*(*closure_env)` while
/// `inlined_profile_role_open` intercepts `&Vec<Item>`.
unsafe extern "C" fn inlined_profile_role_closure(
    closure: Ptr,
    a: u64,
    b: usize,
    c: usize,
    d: usize,
    e: usize,
    f: usize,
    g: usize,
    h: usize,
    i: usize,
) -> Ptr {
    let kind = OTHER_MENUS[PROFILE_ROLE];
    let id = if menus::wanted(kind) {
        protoncord_hook::memory::read_usize(closure as usize)
            .and_then(|slot| protoncord_hook::memory::read_usize(slot))
            .and_then(|role_ptr| protoncord_hook::memory::read_usize(role_ptr))
            .unwrap_or(0) as u64
    } else {
        0
    };
    let previous = INLINED_PROFILE_ROLE.replace(id);
    // SAFETY: forwards to the original right-click closure.
    let result = unsafe { OTHER[PROFILE_ROLE].get().expect("menu original")(closure, a, b, c, d, e, f, g, h, i) };
    INLINED_PROFILE_ROLE.set(previous);
    result
}

/// `open_context_menu`, given the closure's one-item list as its fifth
/// argument (see `inlined_profile_role_open_target`).
unsafe extern "C" fn inlined_profile_role_open(
    a: Ptr,
    b: Ptr,
    x: f32,
    y: f32,
    list: Ptr,
    f: usize,
) -> usize {
    let id = INLINED_PROFILE_ROLE.replace(0);
    if id != 0 && !list.is_null() {
        add_profile_role_items(list, id);
    }
    // SAFETY: forwards to Phoenix's open_context_menu.
    unsafe { PROFILE_ROLE_OPEN.get().expect("profile role open original")(a, b, x, y, list, f) }
}

const OTHER_DETOURS: [OtherFn; 5] = [user_menu, channel_menu, guild_menu, role_menu, profile_role_menu];

pub(crate) unsafe fn install(image: &Image, plan: Plan) -> Result<(), String> {
    // SAFETY: all targets were checked by `plan`. Phoenix has not started.
    unsafe {
        let _ = BASE.set(std::mem::transmute::<usize, BaseFn>(plan.item_base));
        let _ = ID.set(std::mem::transmute::<usize, IdFn>(plan.item_id));
        let _ = ICON_IDS.set(plan.icons);
        let _ = LAYOUT.set(plan.layout);
        let _ = OPTIONS.set(plan.options);
        let _ = MESSAGE_SIZE.set(plan.message_size);
        let orig = protoncord_hook::hook(image, plan.menu, protoncord_hook::detour!(menu, 8))?;
        let _ = MENU.set(std::mem::transmute::<usize, MenuFn>(orig));
        match plan.push {
            Push::Function(push) => {
                let orig = protoncord_hook::hook(image, push, protoncord_hook::detour!(append, 2))?;
                let _ = APPEND.set(std::mem::transmute::<usize, AppendFn>(orig));
            }
            Push::Inlined { grow } => {
                let _ = GROW.set(std::mem::transmute::<usize, GrowFn>(grow));
                let _ = APPEND.set(push_inlined as AppendFn);
            }
        }
        let translate = match plan.parse {
            Ok((target, id)) => protoncord_hook::hook(image, target, protoncord_hook::detour!(parse, 5))
                .map(|orig| {
                    let _ = KEY_ID.set(id);
                    let _ = PARSE.set(std::mem::transmute::<usize, ParseFn>(orig));
                }),
            Err(why) => Err(why),
        };
        let _ = TRANSLATE.set(translate);
        let inlined_open = plan.inlined_profile_role_open;
        let others = plan.others.into_iter().enumerate().map(|(index, site)| {
            let site = site?;
            if index == PROFILE_ROLE
                && let Some(open_target) = inlined_open
            {
                let open_orig = protoncord_hook::hook(
                    image,
                    open_target,
                    protoncord_hook::detour!(inlined_profile_role_open, 6),
                )?;
                let _ = PROFILE_ROLE_OPEN.set(std::mem::transmute::<usize, OpenMenuFn>(open_orig));
                let orig = protoncord_hook::hook(
                    image,
                    site,
                    protoncord_hook::detour!(inlined_profile_role_closure, 10),
                )?;
                let _ = OTHER[index].set(std::mem::transmute::<usize, OtherFn>(orig));
                menus::support(OTHER_MENUS[index]);
                return Ok(());
            }
            let orig = protoncord_hook::hook(image, site, protoncord_hook::Detour::of(OTHER_DETOURS[index]))?;
            let _ = OTHER[index].set(std::mem::transmute::<usize, OtherFn>(orig));
            menus::support(OTHER_MENUS[index]);
            Ok(())
        });
        let _ = OTHER_STATUS.set(others.collect::<Vec<_>>().try_into().expect("five menus"));
        for (status, plan, kind) in [
            (&MEDIA_STATUS, plan.media, protoncord_phoenix_api::MENU_MEDIA),
            (&LINK_STATUS, plan.link, protoncord_phoenix_api::MENU_LINK),
            (&EMOJI_STATUS, plan.emoji, protoncord_phoenix_api::MENU_EMOJI),
        ] {
            if plan.is_ok() {
                menus::support(kind);
            }
            let _ = status.set(plan);
        }
    }
    Ok(())
}

struct MenuMessage {
    key: Message,
    source: Arc<str>,
    action: Action,
}

thread_local! {
    static MENU_MESSAGE: RefCell<Option<MenuMessage>> = const { RefCell::new(None) };
}

/// Says, a few times a run, why a message's menu got no Translate while
/// a plugin translates: the menu is the only way to it.
fn note_no_translate(why: &str) {
    static SAID: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    if SAID.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 6 {
        crate::log("translation", "INFO", &format!("a message's menu has no Translate: {why}"));
    }
}

unsafe fn menu_message(options: Ptr) -> Option<MenuMessage> {
    if !registered() {
        return None;
    }
    let found = unsafe { menu_message_or_why(options) };
    if let Err(Some(why)) = &found {
        note_no_translate(why);
    }
    found.ok()
}

/// The message a menu was opened on, if Translate is offered for it. The
/// error says why not, where that is worth a line in the log: a message
/// without text, or one in a protected conversation, is no surprise.
unsafe fn menu_message_or_why(options: Ptr) -> Result<MenuMessage, Option<String>> {
    let account = send::account().ok_or_else(|| Some("no account is signed in".to_owned()))?;
    let layout = crate::projection::message_layout();
    let fields = OPTIONS.get().ok_or_else(|| Some("the menu's options are not known".to_owned()))?;
    // SAFETY: menu construction owns these populated options and keeps the
    // source Message alive until the builder returns.
    let message = unsafe { options.cast::<u8>().add(fields.message).cast::<*const u8>().read() };
    if message.is_null() {
        return Err(Some("the menu was opened on no message".into()));
    }
    let key = unsafe {
        Message {
            account,
            channel: message.add(layout.channel_id).cast::<u64>().read(),
            id: message.add(layout.message_id).cast::<u64>().read(),
        }
    };
    let [arc, len] = unsafe { message.add(layout.content).cast::<[usize; 2]>().read() };
    if arc == 0 || !(1..=MAX_TEXT).contains(&len) {
        return Err((len > MAX_TEXT).then(|| format!("its text is {len} bytes long")));
    }
    let source =
        std::str::from_utf8(unsafe { std::slice::from_raw_parts((arc + 16) as *const u8, len) })
            .map_err(|_| Some("its text is not text".to_owned()))?;
    Ok(MenuMessage {
        key,
        action: action(key, source).ok_or(None)?,
        source: Arc::from(source),
    })
}

unsafe extern "C" fn menu(
    out: Ptr,
    options: Ptr,
    source: Ptr,
    cx: Ptr,
    e: usize,
    f: usize,
    g: usize,
    h: usize,
) -> Ptr {
    let readable = std::panic::catch_unwind(messages_readable).unwrap_or(false);
    let message = readable
        .then(|| std::panic::catch_unwind(|| unsafe { menu_message(options) }).ok().flatten())
        .flatten();
    let target = readable
        .then(|| std::panic::catch_unwind(|| unsafe { plugin_target(options) }).ok().flatten())
        .flatten();
    let (result, left) = MENU_MESSAGE.with(|slot| {
        let previous = slot.replace(message);
        let result = unsafe {
            MENU.get().expect("menu original")(out, options, source, cx, e, f, g, h)
        };
        (result, slot.replace(previous))
    });
    // Before any item of the host's: a plugin's item may have Copy Text's icon.
    if readable {
        let _ = std::panic::catch_unwind(|| unsafe { copy_opened_text(out, options) });
    }
    // Not added as Copy Text went by: put under it in the finished menu.
    if let Some(message) = left {
        let _ = std::panic::catch_unwind(|| unsafe { place_translate_item(out, message) });
    }
    if let Some(target) = target {
        let _ = std::panic::catch_unwind(|| unsafe { add_plugin_items(out, &MESSAGE_MENU_KINDS, target) });
    }
    // Last, with every item there. SAFETY: the builder returned its items in
    // `out`.
    unsafe { fold::arrange(out, Menu::Message) };
    result
}

/// The kinds of plugin items a message's menu takes: its own, and those
/// for the image or link it was opened on.
const MESSAGE_MENU_KINDS: [u32; 4] = [
    protoncord_phoenix_api::MENU_MESSAGE,
    protoncord_phoenix_api::MENU_MEDIA,
    protoncord_phoenix_api::MENU_LINK,
    protoncord_phoenix_api::MENU_EMOJI,
];

// A media item.
/// 0 for an attachment, which has its ID at 0x20.
const MEDIA_KIND: usize = 0x10;
const MEDIA_ATTACHMENT_ID: usize = 0x20;
/// Its link, a `String`.
const MEDIA_URL: usize = 0x88;
/// Its content type, a `String` absent as a capacity of -1.
const MEDIA_CONTENT_TYPE: usize = 0x148;
/// The longest link given to a plugin.
const MAX_URL: usize = 8 * 1024;
/// The emoji or sticker a message menu was opened on is an enum: a server
/// emoji is the tag `1 << 63` with its ID at 0x8 and whether it is animated
/// at 0x10; a standard emoji (`1 << 63 | 1`) and a sticker give no emoji
/// items.
const EXPRESSION_SERVER_EMOJI: u64 = 1 << 63;

/// What the plugins' message, image and link items are given, if any
/// plugin adds one. The image and link are left out in a conversation
/// Secure Messaging protects, as the message's text is.
unsafe fn plugin_target(options: Ptr) -> Option<menus::Target> {
    if !MESSAGE_MENU_KINDS.iter().any(|&kind| menus::wanted(kind)) {
        return None;
    }
    let options = options.cast::<u8>().cast_const();
    let fields = *OPTIONS.get()?;
    // SAFETY: as in `menu_message`.
    let message = unsafe { options.add(fields.message).cast::<*const u8>().read() };
    let account = send::account().unwrap_or(0);
    let mut target = unsafe { menus::message_target(message, account) }?;
    let channel = target.message.as_ref().map_or(0, |message| message.channel_id);
    if menus::protected(account, channel) {
        return Some(target);
    }
    if menu_status(protoncord_phoenix_api::MENU_LINK).is_ok() {
        // SAFETY: the options are readable well past the link, which the
        // checked builder reads there.
        target.link = unsafe { menus::plain_str(options.add(fields.link).cast(), MAX_URL) };
    }
    if menu_status(protoncord_phoenix_api::MENU_MEDIA).is_ok() {
        // SAFETY: as above, for the media item's pointer.
        let item = unsafe { options.add(fields.media).cast::<usize>().read() };
        target.media = unsafe { media_target(item) };
    }
    if menu_status(protoncord_phoenix_api::MENU_EMOJI).is_ok() {
        // SAFETY: as above; the checked builder reads the expression there.
        let (tag, id, animated) = unsafe {
            let expression = options.add(fields.expression);
            (expression.cast::<u64>().read(), expression.add(8).cast::<u64>().read(), expression.add(0x10).read())
        };
        if tag == EXPRESSION_SERVER_EMOJI && id != 0 {
            let name = target.message.as_ref().and_then(|message| menus::emoji_name(message.content.as_deref()?, id));
            target.emoji = Some(menus::EmojiTarget { id, name, animated: animated != 0 });
        }
    }
    Some(target)
}

/// The image or attachment a media item is, if it is readable.
///
/// # Safety
/// `item` must be null or a media item the menu's options point at.
unsafe fn media_target(item: usize) -> Option<menus::MediaTarget> {
    if !menus::readable(item, MEDIA_CONTENT_TYPE + 24) {
        return None;
    }
    let item = item as *const u8;
    // SAFETY: the item was checked to be readable to its content type.
    unsafe {
        let url = menus::plain_str(item.add(MEDIA_URL).cast(), MAX_URL)?;
        let attachment_id = match item.add(MEDIA_KIND).cast::<usize>().read() {
            0 => Some(item.add(MEDIA_ATTACHMENT_ID).cast::<u64>().read()).filter(|&id| id != 0),
            _ => None,
        };
        Some(menus::MediaTarget {
            url,
            content_type: menus::plain_str(item.add(MEDIA_CONTENT_TYPE).cast(), 256),
            attachment_id,
        })
    }
}

/// The most items a native menu holds that the host will add to.
const MAX_MENU_LENGTH: usize = 256;

/// Adds the plugins' items for menus of these kinds to the end of the menu
/// the builder returned in `list`, a `Vec` of native items, below a
/// separator.
unsafe fn add_plugin_items(list: Ptr, kinds: &[u32], target: menus::Target) {
    let shown = menus::items(kinds, &target);
    if shown.is_empty() {
        return;
    }
    // SAFETY: the checked builder returns its items in `out`.
    if unsafe { item_list(list) }.is_none() {
        // A menu is built again and again while it is open: said once a kind.
        static SAID: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let kind = kinds.first().map_or(0, |kind| 1u32.wrapping_shl(*kind));
        if SAID.fetch_or(kind, std::sync::atomic::Ordering::Relaxed) & kind == 0 {
            crate::log("menus", "WARN", &format!("menu {kinds:?} is not a list of items; nothing was added"));
        }
        return;
    }
    let orig = *APPEND.get().expect("append original");
    let target = Arc::new(target);
    // SAFETY: a separator is the variant without a payload.
    let mut separator = Item([0; MAX_ITEM]);
    unsafe {
        separator.0.as_mut_ptr().cast::<usize>().write(SEPARATOR);
        orig(list, separator.0.as_mut_ptr().cast());
    }
    for (place, item) in shown.into_iter().enumerate() {
        let target = Arc::clone(&target);
        // Phoenix keeps an item's ID for good; by place, there are only as
        // many as the longest list of plugin items ever shown.
        // The prefix tells `fold` whether the item is about what was clicked.
        let here = item.row
            || matches!(
                item.menu,
                protoncord_phoenix_api::MENU_MEDIA | protoncord_phoenix_api::MENU_LINK | protoncord_phoenix_api::MENU_EMOJI
            );
        let prefix = if here { menus::order::PLUGIN_HERE } else { menus::order::PLUGIN };
        let id = settings::intern(&format!("{prefix}{place}"));
        let (owner, menu, item_id, row, listing) = (item.owner, item.menu, item.id, item.row, item.list);
        let on_click: OnClick = Box::new(move || {
            if let Some(listing) = &listing {
                menus::click_list(&item_id, listing);
                return;
            }
            match target.message.as_ref() {
                Some(message) if row => crate::projection::click_row(message.channel_id, message.id, &item_id),
                _ => menus::click(owner, menu, &item_id, &target),
            }
        });
        // SAFETY: `list` is the menu's item list, as checked above.
        let label = SharedString::from_str(&item.label);
        unsafe { add_item(orig, list, label, id, Look { disabled: false, icon: native_icon(item.icon) }, on_click) };
    }
}

/// Phoenix's icon for a plugin item's `MENU_ICON_*`: the one its own item
/// of that kind has in this build's message menu (see `ICONS`).
fn native_icon(icon: u32) -> Option<u16> {
    if icon == menus::TICK {
        return tick_icon();
    }
    let index = usize::try_from(icon).ok()?.checked_sub(1)?;
    ICON_IDS.get()?.get(index).copied().flatten()
}

/// What a native menu item does when clicked, on Phoenix's UI thread.
type OnClick = Box<dyn Fn()>;

/// The `Rc<dyn Fn>` a native item owns: the counts, then the closure.
#[repr(C)]
struct MenuCallback {
    strong: usize,
    weak: usize,
    on_click: OnClick,
}

type Click = unsafe extern "C" fn(*const OnClick, Ptr, Ptr, Ptr);

#[repr(C)]
struct Vtable {
    drop: unsafe extern "C" fn(*mut OnClick),
    size: usize,
    alignment: usize,
    click: [Click; 3],
}

unsafe extern "C" fn drop_callback(on_click: *mut OnClick) {
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe { std::ptr::drop_in_place(on_click) }));
}

unsafe extern "C" fn click(on_click: *const OnClick, _: Ptr, _: Ptr, _: Ptr) {
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        // SAFETY: the native menu keeps the owning Rc alive for the callback.
        unsafe { (*on_click)() };
    }));
}

static VTABLE: Vtable = Vtable {
    drop: drop_callback,
    size: size_of::<OnClick>(),
    alignment: align_of::<OnClick>(),
    click: [click; 3],
};

/// The most bytes a native menu item may have: 0x1f8 in 2208, 0x210 in
/// 2498. [`Item`] is a buffer for one, aligned beyond what it needs.
const MAX_ITEM: usize = 0x300;

#[repr(C, align(16))]
struct Item([u8; MAX_ITEM]);

/// The native item variant that is a separator line.
const SEPARATOR: usize = 4;

unsafe fn add_translate_item(orig: AppendFn, list: Ptr, message: MenuMessage) {
    let (label, id, disabled) = match message.action {
        Action::Translate => ("Translate", "protoncord-translate", false),
        Action::Pending => ("Translating…", "protoncord-translating", true),
        Action::Undo => ("Untranslate", "protoncord-untranslate", false),
    };
    let on_click: OnClick = Box::new(move || {
        if action(message.key, &message.source) == Some(message.action) && message.action != Action::Pending {
            invoke(message.key, message.source.clone());
        }
    });
    // SAFETY: passed on from the caller.
    unsafe { add_item(orig, list, SharedString::from_static(label), id, Look { disabled, icon: translate_icon() }, on_click) };
}

/// Phoenix's own icon for languages, beside Translate as every item of the
/// menu has one: by its name in the icon table, where that table is the
/// one the menu's icons are numbered by. Copy Text's says so.
fn translate_icon() -> Option<u16> {
    static ICON: OnceLock<Option<u16>> = OnceLock::new();
    *ICON.get_or_init(|| {
        let copy = crate::composer::icon_name(COPY_TEXT_ICON);
        let icon = copy.filter(|name| name.starts_with("Copy")).and_then(|_| crate::composer::icon_id("Language"));
        if icon.is_none() {
            crate::log("translation", "INFO", &format!("Translate has no icon in its menu: icon {COPY_TEXT_ICON:#x} is {copy:?}"));
        }
        icon
    })
}

/// Phoenix's tick, beside an item that is on: by its name, as
/// [`translate_icon`].
fn tick_icon() -> Option<u16> {
    static ICON: OnceLock<Option<u16>> = OnceLock::new();
    *ICON.get_or_init(|| {
        let copy = crate::composer::icon_name(COPY_TEXT_ICON);
        copy.filter(|name| name.starts_with("Copy")).and_then(|_| crate::composer::icon_id("CircleCheck"))
    })
}

/// How an added item looks: greyed out or not, and Phoenix's icon beside it.
struct Look {
    disabled: bool,
    icon: Option<u16>,
}

/// Pushes an action item to a native item list.
///
/// # Safety
/// `list` must be a native menu's item list and `orig` its push.
unsafe fn add_item(orig: AppendFn, list: Ptr, mut label: SharedString, id: &'static str, look: Look, on_click: OnClick) {
    let Some(rc) = settings::phoenix_alloc(size_of::<MenuCallback>()) else {
        return;
    };
    let mut item = Item([0; MAX_ITEM]);
    let mut identified = Item([0; MAX_ITEM]);
    let layout = layout();
    // SAFETY: native item variant 2 owns an Rc callback followed by its
    // base, at most `MAX_ITEM` bytes in all. Its ID setter and push move the
    // completed item.
    unsafe {
        rc.cast::<MenuCallback>().write(MenuCallback {
            strong: 1,
            weak: 1,
            on_click,
        });
        let ptr = item.0.as_mut_ptr();
        ptr.cast::<[usize; 4]>()
            .write([2, 0, rc as usize, &raw const VTABLE as usize]);
        BASE.get().expect("item base")(ptr.add(0x20).cast(), &raw mut label, 0, 0);
        ptr.add(layout.disabled).write(u8::from(look.disabled));
        // Phoenix's icon setter writes the icon here, in the base.
        if let Some(icon) = look.icon {
            ptr.add(layout.icon).cast::<u16>().write_unaligned(icon);
        }
        ID.get().expect("item id")(
            identified.0.as_mut_ptr().cast(),
            ptr.cast(),
            id.as_ptr(),
            id.len(),
        );
        orig(list, identified.0.as_mut_ptr().cast());
    }
}

/// Whether the native item at `item` is Copy Text: an action item with
/// its icon.
///
/// # Safety
/// `item` must be a built native menu item.
unsafe fn is_copy_text(item: *const u8, layout: Layout) -> bool {
    // SAFETY: an item starts with its variant, and an action item (2) has
    // its icon where the plan found it.
    unsafe { item.cast::<usize>().read() == 2 && item.add(layout.icon).cast::<u16>().read_unaligned() == COPY_TEXT_ICON }
}

/// The vtable of an `Rc<dyn Fn>`: drop (null for a closure with nothing to
/// drop), size, alignment, then `call_once`, `call_mut` and `call`.
#[repr(C)]
struct ClickVtable {
    drop: Option<unsafe extern "C" fn(*mut u8)>,
    size: usize,
    alignment: usize,
    click: [Click; 3],
}

/// Copy Text's own vtable, and the one standing in for it on encrypted
/// messages. Only one is ever wrapped: Copy Text is one closure of one
/// builder, and the stand-in's drop has to know which drop to pass on to.
static COPY_ORIGINAL: OnceLock<(usize, Option<unsafe extern "C" fn(*mut u8)>)> = OnceLock::new();
static COPY_WRAPPER: OnceLock<&'static ClickVtable> = OnceLock::new();

/// What each wrapped Copy Text copies, by its closure's address.
static COPY_TEXTS: Mutex<Vec<(usize, zeroize::Zeroizing<String>)>> = Mutex::new(Vec::new());
/// The most wrapped Copy Text items kept at once: an open menu has one.
const MOST_COPY_TEXTS: usize = 16;

/// Copy Text on an encrypted message copies the text its row shows: the
/// plaintext the row projection opened that very message as (see
/// `replies.rs`), not its envelope. Phoenix's item stays where it is and
/// keeps its closure; only what a click on it does changes. A message not
/// opened, or opened only as a copy, keeps Phoenix's Copy Text.
///
/// # Safety
/// `list` must be the `Vec` of native items the message menu's builder
/// returned, and `options` its options, whose message is live.
unsafe fn copy_opened_text(list: Ptr, options: Ptr) -> Option<()> {
    let fields = *OPTIONS.get()?;
    // SAFETY: as in `menu_message`.
    let message = unsafe { options.cast::<u8>().add(fields.message).cast::<*const u8>().read() };
    if message.is_null() {
        return None;
    }
    // SAFETY: the menu's message is live until its builder returned.
    let (channel, id, author, content) = unsafe { crate::projection::message_text(message) }?;
    let quoted = crate::replies::Quoted::new(channel, id, author, content)?;
    let text = crate::replies::text_of(&quoted)?;
    let layout = layout();
    // SAFETY: passed on from the caller.
    let (pointer, length) = unsafe { item_list(list) }?;
    // The last item with the icon: Copy, for text selected in the message,
    // has it too, further up the menu, and copies what the row shows.
    let item = (0..length)
        .rev()
        .map(|index| (pointer + index * layout.size) as *mut u8)
        .find(|&item| unsafe { is_copy_text(item, layout) })?;
    // SAFETY: an action item is `[2, 0, Rc<dyn Fn>, vtable]`, then its base.
    unsafe { wrap_copy(item.cast::<usize>(), text) }
}

/// Makes the action item at `item` copy `text` when clicked.
///
/// # Safety
/// `item` must be a built native action item, which owns its `Rc<dyn Fn>`.
unsafe fn wrap_copy(item: *mut usize, text: zeroize::Zeroizing<String>) -> Option<()> {
    let (rc, vtable) = unsafe { (item.add(2).read(), item.add(3).read()) };
    if rc == 0 || vtable == 0 || !crate::menus::readable(vtable, size_of::<ClickVtable>()) {
        return None;
    }
    // SAFETY: checked readable; a `dyn Fn` vtable starts with these.
    let original = unsafe { &*(vtable as *const ClickVtable) };
    let wrapper = if Some(vtable) == COPY_WRAPPER.get().map(|wrapper| *wrapper as *const ClickVtable as usize) {
        // Already ours: only the text changes.
        *COPY_WRAPPER.get()?
    } else {
        let &(known, _) = COPY_ORIGINAL.get_or_init(|| (vtable, original.drop));
        if known != vtable {
            return None;
        }
        *COPY_WRAPPER.get_or_init(|| {
            Box::leak(Box::new(ClickVtable {
                drop: Some(drop_copy),
                size: original.size,
                alignment: original.alignment,
                click: [click_copy; 3],
            }))
        })
    };
    let alignment = wrapper.alignment;
    if !alignment.is_power_of_two() {
        return None;
    }
    // The closure follows the counts, at its alignment.
    let closure = rc + 16usize.next_multiple_of(alignment);
    let mut texts = COPY_TEXTS.lock().unwrap_or_else(PoisonError::into_inner);
    texts.retain(|(at, _)| *at != closure);
    if texts.len() >= MOST_COPY_TEXTS {
        return None;
    }
    texts.push((closure, text));
    drop(texts);
    // SAFETY: the item's vtable slot; the stand-in has the closure's own
    // size, alignment and drop.
    unsafe { item.add(3).write(wrapper as *const ClickVtable as usize) };
    Some(())
}

/// A wrapped Copy Text's click: the text it copies, put on the clipboard.
unsafe extern "C" fn click_copy(closure: *const OnClick, _: Ptr, _: Ptr, _: Ptr) {
    let closure = closure as usize;
    let _ = std::panic::catch_unwind(|| {
        let texts = COPY_TEXTS.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((_, text)) = texts.iter().find(|(at, _)| *at == closure) {
            crate::desktop::set_clipboard_text(crate::window::handle(), text);
        }
    });
}

/// A wrapped Copy Text's drop: its text goes, then Phoenix's closure is
/// dropped as it would have been.
unsafe extern "C" fn drop_copy(closure: *mut u8) {
    let at = closure as usize;
    let _ = std::panic::catch_unwind(|| {
        COPY_TEXTS.lock().unwrap_or_else(PoisonError::into_inner).retain(|(kept, _)| *kept != at);
    });
    if let Some(&(_, Some(drop))) = COPY_ORIGINAL.get() {
        // SAFETY: the closure is Phoenix's, of the type this drop is for.
        unsafe { drop(closure) };
    }
}

/// The `Vec` of native items at `list`, as (pointer, length), if it is
/// one: each item starts with its variant.
///
/// # Safety
/// `list` must be readable for three pointers.
unsafe fn item_list(list: Ptr) -> Option<(usize, usize)> {
    let size = layout().size;
    // SAFETY: the checked builder returns its items as a `Vec` (capacity,
    // pointer, length); items are a multiple of eight bytes, so
    // eight-byte aligned.
    let [capacity, pointer, length] = unsafe { list.cast::<[usize; 3]>().read() };
    let listed = length <= capacity
        && capacity <= MAX_MENU_LENGTH
        && pointer != 0
        && pointer % 8 == 0
        && (0..length).all(|index| unsafe { ((pointer + index * size) as *const usize).read() } <= 8);
    listed.then_some((pointer, length))
}

/// Adds Translate to the finished menu in `list`: pushed last, then moved
/// up to stand under Copy Text, where the menu has one.
///
/// # Safety
/// `list` must be the `Vec` of native items a menu's builder returned.
unsafe fn place_translate_item(list: Ptr, message: MenuMessage) {
    let layout = layout();
    // SAFETY: passed on from the caller.
    let Some((_, before)) = (unsafe { item_list(list) }) else {
        return note_no_translate("the menu is not a list of items");
    };
    let orig = *APPEND.get().expect("append original");
    // SAFETY: `list` is the menu's item list, as checked above.
    unsafe { add_translate_item(orig, list, message) };
    // The push may have moved the items.
    let Some((pointer, length)) = (unsafe { item_list(list) }) else { return };
    if length != before + 1 {
        return;
    }
    let item = |index: usize| (pointer + index * layout.size) as *mut u8;
    // SAFETY: every index is below the length just read. The last item
    // with the icon: Copy, for text selected in the message, has it too,
    // further up the menu.
    let Some(copy) = (0..before).rev().find(|&index| unsafe { is_copy_text(item(index), layout) }) else {
        return;
    };
    // SAFETY: as above.
    unsafe { move_last(list, copy + 1) };
}

/// Moves the last item of a menu up to `index`.
///
/// # Safety
/// `list` must be the `Vec` of native items a menu's builder returned.
unsafe fn move_last(list: Ptr, index: usize) {
    let size = layout().size;
    // SAFETY: passed on from the caller.
    let Some((pointer, length)) = (unsafe { item_list(list) }) else { return };
    if index + 1 >= length {
        return;
    }
    let item = |index: usize| (pointer + index * size) as *mut u8;
    // SAFETY: a native item is moved by copying its bytes, as the push
    // does: the last one is lifted out, those from `index` on move down by
    // one, and it goes in the place that leaves. All of it is inside the
    // list's `length` items.
    unsafe {
        let mut lifted = Item([0; MAX_ITEM]);
        std::ptr::copy_nonoverlapping(item(length - 1), lifted.0.as_mut_ptr(), size);
        std::ptr::copy(item(index), item(index + 1), (length - 1 - index) * size);
        std::ptr::copy_nonoverlapping(lifted.0.as_ptr(), item(index), size);
    }
}

unsafe extern "C" fn append(list: Ptr, item: Ptr) {
    let orig = *APPEND.get().expect("append original");
    let message = std::panic::catch_unwind(|| {
        MENU_MESSAGE.with(|slot| {
            let mut slot = slot.borrow_mut();
            // SAFETY: append receives a fully built menu item. The Copy Text
            // item is the only plain item with this icon in a builder that
            // pushes it here.
            let layout = layout();
            if slot.is_some() && layout.copy_text_pushed && unsafe { is_copy_text(item.cast(), layout) } {
                slot.take()
            } else {
                None
            }
        })
    })
    .ok()
    .flatten();
    unsafe { orig(list, item) };
    if let Some(message) = message {
        let _ = std::panic::catch_unwind(|| unsafe { add_translate_item(orig, list, message) });
    }
}

/// `Vec<Item>::push` where Phoenix inlines it (2.0.101652): as its
/// builders do, grows the list by Phoenix's `grow_one` when it is full,
/// then copies the item in after the last.
///
/// # Safety
/// `list` must be a native menu's `Vec<Item>` (capacity, pointer, length)
/// and `item` a built item of the plan's size, which the list now owns.
unsafe extern "C" fn push_inlined(list: Ptr, item: Ptr) {
    let size = layout().size;
    let vec = list.cast::<usize>();
    // SAFETY: as above; `grow_one` leaves room for one more item.
    unsafe {
        let length = vec.add(2).read();
        if length == vec.read() {
            GROW.get().expect("grow_one")(list);
        }
        let pointer = vec.add(1).read();
        std::ptr::copy_nonoverlapping(item.cast::<u8>().cast_const(), (pointer + length * size) as *mut u8, size);
        vec.add(2).write(length + 1);
    }
}

unsafe extern "C" fn parse(
    out: Ptr,
    cache: Ptr,
    key: *const u64,
    input: *const [usize; 2],
    track: u8,
) -> Ptr {
    let orig = *PARSE.get().expect("Markdown cache original");
    let translated = std::panic::catch_unwind(|| {
        // SAFETY: the plan found the message ID's place in the key. Input is
        // either a borrowed string pair or a null tag followed by an Arc
        // string pair.
        let id = unsafe { key.cast::<u8>().add(*KEY_ID.get()?).cast::<u64>().read() };
        // A reply's header quoting this message: the cache is given what the
        // header shows, so it parses again once the message is opened rather
        // than keep what it parsed for the envelope before.
        let quoted = crate::replies::quotes(id);
        if !quoted && !rebuild(id) {
            return None;
        }
        let [data, len_or_pair] = unsafe { input.read() };
        let (data, len) = if data == 0 {
            let [arc, len] = unsafe { (len_or_pair as *const [usize; 2]).read() };
            (arc + 16, len)
        } else {
            (data, len_or_pair)
        };
        if data <= 16 || !(1..=MAX_TEXT).contains(&len) {
            return None;
        }
        let source =
            std::str::from_utf8(unsafe { std::slice::from_raw_parts(data as *const u8, len) })
                .ok()?;
        if quoted && let Some(shown) = crate::replies::quoted_text(source.as_bytes()) {
            return Some(Arc::from(shown));
        }
        if quoted && !rebuild(id) {
            return None;
        }
        replacement(id, source)
    })
    .ok()
    .flatten();
    if let Some(text) = translated {
        // Phoenix copies a borrowed string when caching it. This stack pair
        // and its backing text stay valid until the parser returns.
        let projected = [text.as_ptr() as usize, text.len()];
        return unsafe { orig(out, cache, key, &raw const projected, track) };
    }
    unsafe { orig(out, cache, key, input, track) }
}

/// Gives the row of `this` its message with the translation in place of
/// its text, for the length of this draw, if it has one. Returns the guard
/// that puts Phoenix's own back.
///
/// # Safety
/// The arguments are the row renderer's own, on Phoenix's UI thread.
pub(crate) unsafe fn prepare_row(
    this: Ptr,
    prepared: Ptr,
    row_ctx: Ptr,
    app_cx: usize,
    ops: crate::projection::MessageOps,
) -> Option<crate::projection::SwapGuard> {
    if !TOUCHED.load(Ordering::Acquire) || (prepared as usize) < 0x10000 {
        return None;
    }
    let msg = crate::projection::row_message(this.cast())?;
    let (channel, id, author, text) = unsafe { crate::projection::message_text(msg)? };
    let source = std::str::from_utf8(text).ok()?;
    let kept = row_translation(id, channel, source, |translation, entry| match entry.built_from(msg) {
        Some(row) => Ok(unsafe { row.swap(this, prepared) }),
        None => Err(Arc::clone(translation)),
    })?;
    let translation = match kept {
        Ok(guard) => return guard,
        Err(translation) => translation,
    };
    let built = unsafe {
        crate::projection::rebuild_with_text(
            ops, msg, row_ctx, app_cx, channel, id, author, &translation,
            crate::projection::Leave::default(),
        )?
    };
    let guard = unsafe { built.swap(this, prepared) };
    keep_built(id, &translation, built);
    guard
}

pub(crate) fn should_force_row(this: Ptr) -> bool {
    if !TOUCHED.load(Ordering::Acquire) {
        return false;
    }
    std::panic::catch_unwind(|| {
        let layout = crate::projection::message_layout();
        // SAFETY: `row_message` checked the whole message is readable.
        crate::projection::row_message(this.cast())
            .is_some_and(|message| rebuild(unsafe { message.add(layout.message_id).cast::<u64>().read() }))
    })
    .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copy_text_on_an_opened_message_keeps_its_closure_and_copies_the_text() {
        use std::sync::atomic::AtomicUsize;
        static DROPPED: AtomicUsize = AtomicUsize::new(0);
        unsafe extern "C" fn dropped(closure: *mut u8) {
            DROPPED.store(closure as usize, Ordering::SeqCst);
        }
        unsafe extern "C" fn clicked(_: *const OnClick, _: Ptr, _: Ptr, _: Ptr) {}
        let copy_text: &'static ClickVtable =
            Box::leak(Box::new(ClickVtable { drop: Some(dropped), size: 8, alignment: 8, click: [clicked; 3] }));
        // `Rc<dyn Fn>`: the counts, then the closure.
        let rc: &'static mut [usize; 3] = Box::leak(Box::new([1, 1, 0xab]));
        let closure = rc.as_ptr() as usize + 16;
        let mut item = [2, 0, rc.as_ptr() as usize, copy_text as *const ClickVtable as usize, 0, 0];
        // SAFETY: an action item of this test's, owning its closure.
        unsafe { wrap_copy(item.as_mut_ptr(), zeroize::Zeroizing::new("hello".to_owned())) }.expect("wrapped");
        assert_eq!(item[2], rc.as_ptr() as usize, "the closure is Phoenix's still");
        assert_ne!(item[3], copy_text as *const ClickVtable as usize);
        // SAFETY: the stand-in vtable `wrap_copy` wrote.
        let wrapper = unsafe { &*(item[3] as *const ClickVtable) };
        assert_eq!((wrapper.size, wrapper.alignment), (8, 8));
        let kept = |at: usize| COPY_TEXTS.lock().unwrap().iter().find(|(kept, _)| *kept == at).map(|(_, text)| text.to_string());
        assert_eq!(kept(closure).as_deref(), Some("hello"));
        // Dropped as Phoenix drops it: the text goes, and Phoenix's drop runs.
        // SAFETY: the closure the stand-in was written for.
        unsafe { wrapper.drop.expect("a drop")(closure as *mut u8) };
        assert_eq!(DROPPED.load(Ordering::SeqCst), closure);
        assert_eq!(kept(closure), None);
        // Another closure type is never wrapped: its drop would be unknown.
        let other: &'static ClickVtable =
            Box::leak(Box::new(ClickVtable { drop: None, size: 16, alignment: 8, click: [clicked; 3] }));
        let mut item = [2, 0, rc.as_ptr() as usize, other as *const ClickVtable as usize, 0, 0];
        // SAFETY: as above.
        assert!(unsafe { wrap_copy(item.as_mut_ptr(), zeroize::Zeroizing::new("hello".to_owned())) }.is_none());
        assert_eq!(item[3], other as *const ClickVtable as usize);
    }

    #[test]
    fn a_menu_is_opened_on_the_first_snowflake_after_out() {
        let server = 1_152_921_504_606_846_977_usize;
        // 2.0.100863: `fn(out, id, flag, cx)`.
        assert_eq!(menu_id([server, 1, 0x1f0_0000_1000]), Some(server as u64));
        // 2.0.101321: `fn(out, &context, id, flag)`.
        assert_eq!(menu_id([0x7ff6_1234_5678, server, 1]), Some(server as u64));
        assert_eq!(menu_id([0x7ff6_1234_5678, 0, 1]), None);
    }

    /// Every menu plans, with Phoenix's icon for every `MENU_ICON_*`
    /// and Translate's own half, on each Windows x64 Phoenix kept for the
    /// tests (docs/platforms.md).
    #[test]
    fn every_menu_plans_on_every_windows_build() {
        let mut builds = protoncord_hook::builds::all();
        if let Some(installed) = protoncord_hook::builds::installed() {
            builds.push(("installed".into(), installed));
        }
        builds.extend(
            protoncord_hook::builds::windows_history().into_iter().map(|(version, path)| (format!("win-x64/{version}"), path)),
        );
        // A build given to try, as `sites::tests::locates_every_target_build`.
        if let Some(candidate) = std::env::var_os("PROTONCORD_PHOENIX") {
            builds.push(("candidate".into(), candidate.into()));
        }
        for (target, path) in builds {
            if !matches!(target.split('/').next(), Some("win-x64" | "installed" | "candidate")) {
                continue;
            }
            let image = Image::open(&path, None).unwrap_or_else(|error| panic!("{target}: {error}"));
            let ui = crate::startup::UiFeatures { messaging: true, translation: true, theme: true };
            let sites = crate::sites::Sites::find(&image, ui);
            let others = [&sites.menu_user, &sites.menu_channel, &sites.menu_guild, &sites.menu_role, &sites.menu_profile_role];
            let start = std::time::Instant::now();
            let plan = plan(&image, &sites.translation_menu, &sites.translation_content, &sites.translation_row, others)
                .unwrap_or_else(|error| panic!("{}: {error}", path.display()));
            eprintln!("{}: planned in {:?}, {:x?}", path.display(), start.elapsed(), plan.push);
            // How items are made is read at more than one of them, so that
            // one moving does not cost the menu.
            let items = known_items(&image, plan.menu, links_builder(&image, plan.menu));
            eprintln!("{}: Copy Text, Copy Link and Copy Image read: {:?}", path.display(), items.map(|item| item.is_some()));
            assert!(items.iter().flatten().count() >= 2, "{}: {items:x?}", path.display());
            eprintln!("{}: Markdown cache {:x?}", path.display(), plan.parse.as_ref().map(|&(target, id)| (target - image.base(), id)));
            // The user, channel, server and both role menus each plan too,
            // on builders of their own.
            let builders: Vec<usize> = plan
                .others
                .iter()
                .map(|other| other.clone().unwrap_or_else(|error| panic!("{}: {error}", path.display())))
                .collect();
            assert!(builders.iter().all(|&builder| builder != plan.menu));
            // The message menu gives the image and the link it was opened
            // on, and a media item keeps its link where it is read.
            plan.media.clone().unwrap_or_else(|error| panic!("{}: {error}", path.display()));
            plan.link.clone().unwrap_or_else(|error| panic!("{}: {error}", path.display()));
            plan.emoji.clone().unwrap_or_else(|error| panic!("{}: {error}", path.display()));
            assert!(
                MEDIA_URL_READ.iter().any(|&read| !image.scan(read).is_empty()),
                "{}: a media item's link moved",
                path.display()
            );
            let mut distinct = builders.clone();
            distinct.sort_unstable();
            distinct.dedup();
            assert_eq!(distinct.len(), builders.len(), "{}: two menus share a builder", path.display());
            eprintln!(
                "{}: other menus at {:x?}",
                path.display(),
                builders.iter().map(|builder| builder - image.base()).collect::<Vec<_>>()
            );
            eprintln!(
                "{}: {:x?}, options {:x?}, message {:x?}, icons {:x?}, Translate {:?}",
                path.display(),
                plan.layout,
                (plan.options.message, plan.options.link, plan.options.expression, plan.options.media),
                plan.message_size,
                plan.icons,
                plan.parse.as_ref().map(|&(target, id)| (target - image.base(), id))
            );
            plan.translate().unwrap_or_else(|error| panic!("{}: Translate: {error}", path.display()));
            // Every parser of the message's own text that the content
            // builder calls gives it to one cache, with the ID in one place.
            let content = *sites.translation_content.as_ref().unwrap();
            let toggle = crate::projection::content_toggle(&image, content).unwrap();
            let (_, _, layout) = crate::projection::row_with_layout(&image, *sites.translation_row.as_ref().unwrap()).unwrap();
            let caches: Vec<_> = own_text_caches(&image, content, toggle, layout).unwrap().collect();
            eprintln!("{}: {} parsers of a message's own text", path.display(), caches.len());
            assert!(caches.iter().all(|cache| Ok(cache) == plan.parse.as_ref()), "{}: {caches:x?}", path.display());
            // An action item's base is 0x20 in; the icon and the disabled
            // flag lie inside the item.
            assert!(plan.layout.icon > 0x20 && plan.layout.disabled < plan.layout.size);
            assert_eq!(plan.icons[0], Some(COPY_TEXT_ICON), "Copy Text's icon");
            assert!(plan.icons.iter().all(Option::is_some), "{}: {:x?}", path.display(), plan.icons);
        }
    }
}
