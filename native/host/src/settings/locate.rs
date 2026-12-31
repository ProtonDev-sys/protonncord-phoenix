//! Finds the Phoenix code the settings integration calls or patches.
//!
//! Every locator anchors on behaviour that a rebuild keeps: string IDs the
//! code loads, the order builders are called in, and field names from
//! derived `Debug` impls. Results found by more than one route are checked
//! against each other, and any mismatch disables the integration.

use super::leyline::{self, Leyline};
use crate::code::{self, Call, Value};
use iced_x86::{Code, Instruction, Mnemonic, OpKind, Register};
use protoncord_hook::{Image, Pattern};
use std::collections::HashSet;

pub(super) fn unique<T: PartialEq + std::fmt::Debug>(mut found: Vec<T>, what: &str) -> Result<T, String> {
    found.dedup();
    match found.len() {
        1 => Ok(found.pop().unwrap()),
        count => Err(format!("{what}: expected one match, found {count}")),
    }
}

/// The string literals the locators anchor on.
const COMMON: &[&[u8]] = &[
    ROW_SWITCHES[0],
    ROW_SWITCHES[1],
    ROW_SWITCHES[2],
    ROW_SWITCHES[3],
    leyline::SWITCHES[0],
    leyline::SWITCHES[1],
    SECTION_HEADINGS[0],
    SECTION_HEADINGS[1],
    SECTION_HEADINGS[2],
    SECTION_HEADINGS[3],
    SECTION_IDS[0],
    SECTION_IDS[1],
    SECTION_IDS[2],
    SECTION_IDS[3],
    SECTION_IDS[4],
    SECTION_IDS[5],
    SECTION_IDS[6],
    SECTION_IDS[7],
    SECTION_IDS[8],
    SECTION_IDS[9],
    SECTION_IDS[10],
    SECTION_IDS[11],
    SECTION_IDS[12],
    SECTION_IDS[13],
    SECTION_IDS[14],
    b"phoenix-upload-logs",
    BUTTON_ROWS[0],
    BUTTON_ROWS[1],
    BUTTON_ROWS[2],
    BUTTON_RENDER,
    super::native::FIELD_ANCHOR,
    super::native::SELECT_ANCHORS[0].0,
    super::native::SELECT_ANCHORS[1].0,
    super::native::LONG_SELECT_ANCHOR,
    super::native::LONG_HINT_ANCHOR,
    super::native::TEXT_ANCHORS[0].0,
    super::native::TEXT_ANCHORS[1].0,
    super::native::TEXT_ANCHORS[2].0,
    super::native::TEXT_ANCHORS[3].0,
    super::native::TEXT_ANCHORS[4].0,
    super::native::TEXT_ANCHORS[5].0,
    super::native::HINT_ANCHORS[0].0,
    super::native::PICKER_ANCHORS[0],
    super::native::PICKER_ANCHORS[1],
    super::native::SLIDER_ANCHOR,
    b"StyleRefinement",
    b"SizeRefinement",
    crate::send::BODY_ANCHOR,
    crate::send::REST_ANCHOR,
    crate::send::REST_SECOND_ANCHOR,
    crate::send::SERIALIZER_ANCHOR,
];
const THEME: &[&[u8]] = &[
    crate::palette::MANA_THEME_TYPE,
    crate::palette::WINDOW_THEME_OWNERS,
    crate::palette::BUILTIN_THEME_PARSES,
    crate::fonts::RESOLVE_PANIC,
];
const MESSAGING: &[&[u8]] = &[
    crate::composer::GIFT_WRAP,
    crate::composer::COMPOSER_FIELD,
    crate::composer::APPS_BUTTON,
    crate::composer::OPEN_STICKER,
    crate::composer::SEND_MESSAGE_LABEL,
    crate::composer::SEND_MESSAGE_ID,
    crate::composer::THREAD_SEND,
    crate::composer::REPLY_MENTION_ON,
    crate::composer::REPLY_MENTION_OFF,
    crate::composer::ATTACH_A11Y,
    crate::reveal::MD_REFUSED,
    crate::projection::MESSAGE_FIELDS_ANCHOR,
    crate::projection::ROW_ANCHOR,
    crate::projection::VIEWER_NOT_CACHED,
];
const QUESTS: &[&[u8]] = &[
    crate::quests::ANCHOR,
    crate::quests::BOUNTY_ANCHOR,
    crate::quests::HOME_ANCHOR,
    crate::quests::HOME_TABS,
];
const TRANSLATION: &[&[u8]] = &[
    crate::translation::MENU_ANCHOR,
    crate::projection::ROW_ANCHOR,
    crate::translation::USER_MENU_ANCHOR,
    crate::translation::CHANNEL_MENU_ANCHORS[0],
    crate::translation::CHANNEL_MENU_ANCHORS[1],
    crate::translation::GUILD_MENU_ANCHORS[0],
    crate::translation::GUILD_MENU_ANCHORS[1],
    crate::translation::ROLE_MENU_ANCHOR,
    crate::translation::COPY_ROLE_ID_ANCHOR,
];

/// Every anchor string and every `lea` that loads one, gathered in a single
/// pass over the code, since each pass over Phoenix's code is costly.
pub(crate) struct Anchors<'a> {
    pub(crate) image: &'a Image,
    strings: Vec<(&'static [u8], Vec<usize>)>,
    /// The page's name, its localization ID, and the name's byte length
    /// (`"Phoenix Dev"` = 11 or `"Phoenix"` = 7), stored as one literal.
    labels: Vec<(usize, usize, u8)>,
    /// `(target, lea address)`, sorted.
    references: Vec<(usize, usize)>,
}

/// Phoenix's Spotify integration, adjusted by `protoncord.spotify`.
const SPOTIFY: &[&[u8]] = &[
    crate::spotify::AUTO_PAUSE_ANCHOR,
    crate::spotify::ACCOUNT_ANCHOR,
];

/// Phoenix's chat timeline and notification hooks, adjusted by `protoncord.blocked_messages`.
const BLOCKED_MESSAGES: &[&[u8]] = &[
    crate::blocked_messages::SPAM_REDACTION_ANCHOR,
    crate::blocked_messages::NOT_LOADED_ANCHOR,
    crate::blocked_messages::NOT_LOADED_KIND_ANCHOR,
    crate::blocked_messages::RECEIVE_MESSAGE_ANCHOR,
    crate::blocked_messages::RELATIONSHIP_ADD_ANCHOR,
    crate::blocked_messages::USER_POPOUT_ANCHOR,
    crate::blocked_messages::USER_OVERFLOW_ANCHOR,
    crate::blocked_messages::USER_SERIALIZE_ANCHOR,
    crate::blocked_messages::USER_BOT_ANCHOR,
    crate::blocked_messages::SOUND_MESSAGE_ANCHOR,
    crate::blocked_messages::REPLY_BLOCKED_ANCHOR,
    crate::blocked_messages::REPLY_NOT_LOADED_ANCHOR,
    crate::translation::CONTENT_ANCHOR,
];

fn anchor_strings(ui: crate::startup::UiFeatures) -> impl Iterator<Item = &'static &'static [u8]> {
    COMMON
        .iter()
        .chain(QUESTS)
        .chain(SPOTIFY)
        .chain(BLOCKED_MESSAGES)
        .chain(ui.theme.then_some(THEME).into_iter().flatten())
        .chain(ui.messaging.then_some(MESSAGING).into_iter().flatten())
        .chain(ui.translation.then_some(TRANSLATION).into_iter().flatten())
}

pub(crate) fn all_needles(ui: crate::startup::UiFeatures) -> Vec<&'static [u8]> {
    let mut needles: Vec<&'static [u8]> = anchor_strings(ui).copied().collect();
    needles.push(b"Phoenix");
    needles
}

/// The localization IDs the Phoenix settings page's title has had:
/// `DESKTOP_PHOENIX` (2208), `PHOENIX` (2498), and `DESKTOP_PHOENIX_DEV` (2.0.100863).
const LABEL_IDS: [&[u8]; 3] = [b"DESKTOP_PHOENIX_DEV", b"DESKTOP_PHOENIX", b"PHOENIX"];

/// Whether one of [`LABEL_IDS`] is stored at `id`.
pub(crate) fn is_label_id(image: &Image, id: usize) -> bool {
    LABEL_IDS.iter().any(|known| image.read(id, known.len()) == Some(known))
}

impl<'a> Anchors<'a> {
    pub(crate) fn new(image: &'a Image, ui: crate::startup::UiFeatures) -> Self {
        let mut needles: Vec<&[u8]> = anchor_strings(ui).copied().collect();
        needles.push(b"Phoenix");
        let mut found = image.find_data_all(&needles);
        let names = found.pop().unwrap_or_default();
        let strings: Vec<_> = needles.iter().copied().zip(found).collect();
        let labels: Vec<_> = names
            .into_iter()
            .filter_map(|name| {
                if image.read(name, 11) == Some(b"Phoenix Dev") && is_label_id(image, name + 11) {
                    Some((name, name + 11, 11u8))
                } else if is_label_id(image, name + 7) {
                    Some((name, name + 7, 7u8))
                } else {
                    None
                }
            })
            .collect();
        let targets: Vec<usize> = strings
            .iter()
            .flat_map(|(_, addresses)| addresses.iter().copied())
            .chain(labels.iter().map(|&(name, _, _)| name))
            .collect();
        Self {
            image,
            references: image.lea_references(&targets),
            strings,
            labels,
        }
    }

    pub(crate) fn labels(&self) -> &[(usize, usize, u8)] {
        &self.labels
    }

    /// Every `lea` of `target`.
    pub(crate) fn loads_of(&self, target: usize) -> impl Iterator<Item = usize> + '_ {
        let first = self
            .references
            .partition_point(|&(value, _)| value < target);
        self.references[first..]
            .iter()
            .take_while(move |&&(value, _)| value == target)
            .map(|&(_, site)| site)
    }

    /// Every `lea` of the exact start of an anchor string.
    fn loads(&self, text: &[u8]) -> impl Iterator<Item = usize> + '_ {
        let addresses = self
            .strings
            .iter()
            .find(|(known, _)| *known == text)
            .map(|(_, addresses)| addresses.as_slice())
            .expect("requested anchor must belong to the selected startup features");
        addresses.iter().flat_map(|&address| self.loads_of(address))
    }

    /// Functions that load the exact start of `text`.
    pub(crate) fn functions_loading(&self, text: &[u8]) -> Vec<usize> {
        let mut functions: Vec<usize> = self
            .loads(text)
            .filter_map(|site| self.image.function(site).map(|(start, _)| start))
            .collect();
        functions.sort_unstable();
        functions.dedup();
        functions
    }

    /// The first `lea` of `text` in the function starting at `function`.
    pub(crate) fn load_site(&self, function: usize, text: &[u8]) -> Option<usize> {
        let (start, end) = self.image.function(function)?;
        (start == function).then_some(())?;
        self.loads(text)
            .filter(|site| (start..end).contains(site))
            .min()
    }
}

/// The settings page renderer and the offset of the active page byte in its
/// state.
pub(crate) struct Section {
    pub(crate) function: usize,
    pub(crate) page_offset: usize,
    /// How the renderer is called, which its hook must follow.
    pub(crate) arguments: SectionArguments,
    /// The renderer's code, decoded once; it is one of Phoenix's largest
    /// functions and several locators read it.
    body: code::Body,
    calls: Vec<Call>,
}

impl Section {
    pub(super) fn body(&self) -> &[Instruction] {
        &self.body
    }

    pub(super) fn calls(&self) -> &[Call] {
        &self.calls
    }
}

/// How the settings page renderer takes its arguments.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SectionArguments {
    /// `fn(out, state, data, vtable, window, cx)`: every build until
    /// 2.0.102033, where a GPUI wrapper `fn(out, scope, &[state, data,
    /// vtable, window, cx])` unpacks the five for it.
    Registers,
    /// `fn(out, scope, &[state, data, vtable, window, cx])`: from
    /// 2.0.102034 that wrapper is inlined into the renderer.
    Packed,
}

/// The fields of [`SectionArguments::Packed`]'s third argument.
const PACKED_FIELDS: usize = 5;

/// How many arguments the renderer of [`SectionArguments::Packed`] reads,
/// and its hook passes on.
pub(crate) const PACKED_ARGUMENTS: usize = 3;

/// Placeholder IDs of User Settings pages, which `host::section` shows
/// while a page loads, since it renders every User Settings page that has
/// no renderer of its own. Discord gives pages renderers of their own build
/// by build, and their IDs leave `host::section`: it loads 15 of these on
/// 2.0.101321, 13 on 2.0.101652, 8 on 2.0.101989, 6 on 2.0.102028 (where
/// `subscriptions-loading` and `nitro-loading` are gone) and 4 on 2.0.102033
/// and 2.0.102034. Other renderers' placeholders (`guild-overview-loading`
/// and the like) are not among them.
const SECTION_IDS: [&[u8]; 15] = [
    b"billing-loading",
    b"notifications-loading",
    b"accessibility-loading",
    b"subscriptions-loading",
    b"family-center-loading",
    b"build-overrides-loading",
    b"developer-options-loading",
    b"overlay-loading",
    b"nitro-loading",
    b"guild-boosting-loading",
    b"gift-inventory-loading",
    b"phoenix-switch-loading",
    b"system-loading",
    b"privacy-loading",
    b"messaging-loading",
];

/// How many of [`SECTION_IDS`] the renderer must load.
const SECTION_IDS_NEEDED: usize = 3;

/// The renderer is the one function that loads at least
/// [`SECTION_IDS_NEEDED`] of [`SECTION_IDS`]. [`section_at`] then checks
/// how it reads its state.
pub(crate) fn find_section(anchors: &Anchors) -> Result<usize, String> {
    let mut loaded: std::collections::HashMap<usize, usize> = std::collections::HashMap::new();
    let mut used = 0;
    for id in SECTION_IDS {
        let functions = anchors.functions_loading(id);
        used += usize::from(!functions.is_empty());
        for function in functions {
            *loaded.entry(function).or_default() += 1;
        }
    }
    if used < SECTION_IDS_NEEDED {
        return Err(format!("settings page renderer: {used} of its page IDs are loaded"));
    }
    let mut found: Vec<usize> = loaded
        .into_iter()
        .filter(|&(_, count)| count >= SECTION_IDS_NEEDED)
        .map(|(function, _)| function)
        .collect();
    found.sort_unstable();
    unique(found, "settings page renderer")
}

/// How many instructions after keeping its state the renderer reads the
/// active page: within [`PAGE_READ_EARLY`] in every build until 2.0.101989,
/// later in 2.0.102028.
const PAGE_READ_WITHIN: usize = 128;
const PAGE_READ_EARLY: usize = 64;

/// Whether the byte read at `body[index]` is switched on: compared with a
/// page there (`cmp byte [state+off], imm8`), or loaded into a register
/// that is compared with a page or indexes a jump table before anything
/// else is written to it.
fn dispatches_on(body: &[Instruction], index: usize) -> bool {
    use iced_x86::InstructionInfoFactory;
    let read = &body[index];
    if read.mnemonic() == Mnemonic::Cmp {
        return read.op0_kind() == OpKind::Memory && read.op1_kind() == OpKind::Immediate8;
    }
    if read.op0_kind() != OpKind::Register {
        return false;
    }
    let page = read.op0_register().full_register();
    let mut info = InstructionInfoFactory::new();
    for instruction in body.iter().skip(index + 1).take(8) {
        let compared = instruction.mnemonic() == Mnemonic::Cmp
            && instruction.op0_kind() == OpKind::Register
            && instruction.op0_register().full_register() == page
            && matches!(instruction.op1_kind(), OpKind::Immediate8 | OpKind::Immediate32 | OpKind::Immediate8to32);
        // `movsxd rax, [table + rax*4]`
        let indexes = instruction.op_count() == 2
            && instruction.op1_kind() == OpKind::Memory
            && instruction.memory_index().full_register() == page
            && instruction.memory_index_scale() == 4;
        if compared || indexes {
            return true;
        }
        let writes = info.info(instruction).used_registers().iter().any(|used| {
            used.register().full_register() == page
                && matches!(
                    used.access(),
                    iced_x86::OpAccess::Write | iced_x86::OpAccess::ReadWrite | iced_x86::OpAccess::CondWrite | iced_x86::OpAccess::ReadCondWrite
                )
        });
        if writes || instruction.mnemonic() == Mnemonic::Call {
            return false;
        }
    }
    false
}

pub(crate) fn section_at(image: &Image, function: usize) -> Result<Section, String> {
    let body = code::function(image, function).ok_or("settings page renderer is unmapped")?;
    let loads_text = |text: &[u8]| {
        body.iter().any(|instruction| {
            instruction.code() == Code::Lea_r64_m
                && instruction.is_ip_rel_memory_operand()
                && image.read(instruction.ip_rel_memory_address() as usize, text.len())
                    == Some(text)
        })
    };
    if SECTION_IDS.iter().filter(|id| loads_text(id)).count() < SECTION_IDS_NEEDED {
        return Err("settings page renderer changed".into());
    }
    // The renderer keeps its state in a callee-saved register, then reads
    // the active page as a byte of it.
    let (copy, state, arguments) = kept_state(image, function, &body)?;
    // 2208 loads it (`mov bl, [state+off]`), 2498 compares it with a page
    // (`cmp byte [state+off], 0x19`), within 64 instructions of the copy.
    // 2.0.102028 first hands the state to a function that reads the page
    // itself, and reads it later: there the read must be what the renderer
    // switches on (`movzx eax, byte [state+off]`, then a jump table).
    // 2.0.102034 reads it the same way, 93 instructions after it loads the
    // state from its packed arguments.
    let (read, page_offset) = body
        .iter()
        .enumerate()
        .skip(copy + 1)
        .take(PAGE_READ_WITHIN)
        .find_map(|(index, instruction)| {
            let byte_read = instruction.op_count() == 2
                && instruction.memory_size().size() == 1
                && match (instruction.op0_kind(), instruction.op1_kind()) {
                    (OpKind::Register, OpKind::Memory) => true,
                    (OpKind::Memory, OpKind::Immediate8) => instruction.mnemonic() == Mnemonic::Cmp,
                    _ => false,
                };
            byte_read.then(|| code::displacement(instruction, state)).flatten().map(|offset| (index, offset))
        })
        .filter(|&(_, offset)| (0x100..0x2000).contains(&offset))
        .ok_or("settings page renderer does not read the active page")?;
    // Since 2.0.102306 a branch between the two shows a notice in place of
    // the page, and has another use for the register.
    if code::reaching_writes(&body, read, state).as_deref() != Some(&[copy]) {
        return Err("settings page renderer reads the page from something else".into());
    }
    if read - copy > PAGE_READ_EARLY && !dispatches_on(&body, read) {
        return Err("settings page renderer does not switch on the page it reads".into());
    }
    let calls = code::calls(&body);
    Ok(Section {
        function,
        page_offset,
        arguments,
        body,
        calls,
    })
}

/// The register-to-register copy of the incoming argument `from` among the
/// renderer's first 64 instructions: its index and the register it goes to.
fn kept_argument(body: &[Instruction], from: Register) -> Option<(usize, Register)> {
    body.iter()
        .take(64)
        .enumerate()
        .find(|(_, instruction)| {
            instruction.mnemonic() == Mnemonic::Mov
                && instruction.op0_kind() == OpKind::Register
                && instruction.op1_kind() == OpKind::Register
                && instruction.op1_register() == from
        })
        .map(|(index, instruction)| (index, instruction.op0_register()))
}

/// Where the renderer keeps its state: the instruction that writes it to
/// the register it is read through, that register, and how the renderer is
/// called.
///
/// The packed form keeps its third argument (`mov args, r8`) and reads the
/// five fields from it (`mov r64, [args + 8 * field]`) while it still holds
/// them, the state first, and it reads no argument past the third.
/// Otherwise the state arrives in `rdx` and is copied (`mov state, rdx`).
fn kept_state(image: &Image, function: usize, body: &[Instruction]) -> Result<(usize, Register, SectionArguments), String> {
    let three = protoncord_hook::arguments::arguments(image, function).is_some_and(|takes| takes <= PACKED_ARGUMENTS);
    let packed = kept_argument(body, Register::R8).filter(|_| three).and_then(|(keep, args)| {
        let mut fields = [None; PACKED_FIELDS];
        for (index, instruction) in body.iter().enumerate().skip(keep + 1).take(64) {
            if instruction.code() != Code::Mov_r64_rm64 || instruction.op1_kind() != OpKind::Memory {
                continue;
            }
            let Some(offset) = code::displacement(instruction, args) else { continue };
            if offset % 8 == 0
                && offset / 8 < PACKED_FIELDS
                && code::last_write(body, index, args) == Some(keep)
            {
                fields[offset / 8].get_or_insert((index, instruction.op0_register()));
            }
        }
        fields.iter().all(Option::is_some).then_some(fields[0]).flatten()
    });
    if let Some((load, state)) = packed {
        return Ok((load, state, SectionArguments::Packed));
    }
    kept_argument(body, Register::RDX)
        .map(|(copy, state)| (copy, state, SectionArguments::Registers))
        .ok_or_else(|| "settings page renderer does not keep its state".into())
}

/// The jump-table entry `is_page_visible` uses for the ProtonnCord page, and
/// the value that sends it to the function's always-visible path.
pub(crate) struct Visibility {
    pub(crate) entry: usize,
    pub(crate) value: i32,
}

/// How one build lays out `is_page_visible`'s switch: it switches on pages 9
/// to `9 + last` and returns `page != 0` for any other page. Pointing the
/// ProtonnCord page's case at that default path shows the page without
/// changing any other page's rule.
struct Switch {
    pattern: Pattern,
    /// Offsets of the `cmp`'s immediate, the `ja`'s rel8 and the table's rel32.
    last: usize,
    jump: usize,
    table: usize,
}

const SWITCHES: [Switch; 3] = [
    // movzx ecx, cl; mov al, 1; lea r8d, [rcx-9]; cmp r8d, last; ja default;
    // lea rcx, [rip+table]; movsxd r8, [rcx+r8*4]; add r8, rcx; jmp r8
    Switch {
        pattern: Pattern::new("0F B6 C9 B0 01 44 8D 41 F7 41 83 F8 ?? 77 ?? 48 8D 0D ?? ?? ?? ?? 4E 63 04 81 49 01 C8 41 FF E0"),
        last: 12,
        jump: 14,
        table: 18,
    },
    // The same with r9.
    Switch {
        pattern: Pattern::new("0F B6 C9 B0 01 44 8D 49 F7 41 83 F9 ?? 77 ?? 48 8D 0D ?? ?? ?? ?? 4E 63 0C 89 49 01 C9 41 FF E1"),
        last: 12,
        jump: 14,
        table: 18,
    },
    // 2.0.101321: movzx r9d, cl; lea ecx, [r9-9]; cmp ecx, last; ja default;
    // lea r9, [rip+table]; movsxd rcx, [r9+rcx*4]; add rcx, r9; jmp rcx
    Switch {
        pattern: Pattern::new("44 0F B6 C9 41 8D 49 F7 83 F9 ?? 77 ?? 4C 8D 0D ?? ?? ?? ?? 49 63 0C 89 4C 01 C9 FF E1"),
        last: 10,
        jump: 12,
        table: 16,
    },
];

/// The default path, `return page != 0`, with the page in ecx or r9d.
const VISIBLE_DEFAULTS: [Pattern; 2] = [Pattern::new("85 C9 75 ?? 31 C0"), Pattern::new("45 85 C9 75 ?? 31 C0")];

/// The switch's layouts, for the one pass over the code that finds sites.
pub(crate) fn visibility_patterns() -> impl Iterator<Item = Pattern> {
    SWITCHES.iter().map(|switch| switch.pattern)
}

fn switch_at(code: &[u8]) -> Option<&'static Switch> {
    SWITCHES.iter().find(|switch| switch.pattern.matches(code))
}

pub(crate) fn find_visibility(image: &Image) -> Result<usize, String> {
    let mut found: Vec<usize> = SWITCHES.iter().flat_map(|switch| image.scan(switch.pattern)).collect();
    found.sort_unstable();
    unique(found, "settings page visibility switch")
}

/// `is_page_visible`'s jump table, as one build lays it out.
pub(crate) struct SwitchTable {
    /// The table: one rel32 from its own start per page from 9.
    pub(crate) table: usize,
    /// The last page it switches on.
    pub(crate) last: u8,
    /// The path that returns `page != 0`.
    pub(crate) default: usize,
}

impl SwitchTable {
    /// The table entry for `page`, and the case it sends `page` to.
    pub(crate) fn case(&self, image: &Image, page: u8) -> Result<(usize, usize), String> {
        if !(9..=self.last).contains(&page) {
            return Err(format!("the settings page visibility switch stops at page {}, before page {page}", self.last));
        }
        let entry = self.table + usize::from(page - 9) * 4;
        let case = self
            .table
            .checked_add_signed(image.read_u32(entry).ok_or("visibility entry is unmapped")? as i32 as isize)
            .filter(|&target| image.is_code(target))
            .ok_or("settings page visibility table changed")?;
        Ok((entry, case))
    }

    /// The entry value that sends a page to the default path.
    pub(crate) fn default_value(&self) -> Result<i32, String> {
        i32::try_from(self.default as isize - self.table as isize).map_err(|_| "visibility default is out of range".to_owned())
    }
}

pub(crate) fn switch_table(image: &Image, site: usize) -> Result<SwitchTable, String> {
    let switch = image
        .read(site, SWITCHES.iter().map(|switch| switch.pattern.span()).max().unwrap_or(0))
        .and_then(switch_at)
        .filter(|_| image.is_code(site))
        .ok_or("settings page visibility switch changed")?;
    let last = 9u8.saturating_add(image.read(site + switch.last, 1).ok_or("visibility switch is unmapped")?[0]);
    let jump = image
        .read(site + switch.jump, 1)
        .ok_or("visibility switch is unmapped")?[0] as i8;
    let default = (site + switch.jump + 1)
        .checked_add_signed(jump.into())
        .filter(|&default| image.is_code(default))
        .ok_or("visibility default is out of range")?;
    let table = image
        .rel32(site + switch.table)
        .ok_or("visibility table is unmapped")?;
    // The default path returns `page != 0`.
    let tail = image
        .read(default, 7)
        .ok_or("visibility default is unmapped")?;
    if !VISIBLE_DEFAULTS.iter().any(|pattern| pattern.matches(tail)) {
        return Err("settings page visibility default changed".into());
    }
    Ok(SwitchTable { table, last, default })
}

pub(crate) fn visibility_at(image: &Image, site: usize, page: u8) -> Result<Visibility, String> {
    let switch = switch_table(image, site)?;
    let (entry, _) = switch.case(image, page)?;
    Ok(Visibility { entry, value: switch.default_value()? })
}

/// What a builder of Phoenix's pages makes: a `Div`, moved to where its
/// first argument points, or one of `leyline`'s elements (see
/// [`super::leyline`]).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Form {
    Div(usize),
    Leyline(usize),
}

/// Discord's GPUI and Mana builders, and the layouts the page writes by hand.
pub(crate) struct Gpui {
    /// A static `core::panic::Location` that `Div::new` records.
    pub(crate) location: usize,
    pub(crate) div_new: usize,
    pub(crate) flex: usize,
    pub(crate) flex_col: usize,
    pub(crate) child: usize,
    pub(crate) into_any: usize,
    /// A title over a line of text: `fn(out, title, subtitle)`, or
    /// `fn(title, subtitle) -> El`.
    pub(crate) text_block: Form,
    pub(crate) button_new: usize,
    pub(crate) child_button: usize,
    /// `__rust_alloc(size, align)`, Phoenix's global allocator; it returns
    /// null when out of memory.
    pub(crate) alloc: usize,
    pub(crate) div_size: usize,
    /// `style = *(*(div + interactivity) + base_style)`.
    pub(crate) interactivity: usize,
    pub(crate) base_style: usize,
    /// `StyleRefinement.gap`, a `Size` whose width is followed by its height.
    pub(crate) gap: usize,
    /// `Option<AlignItems>` and `Option<JustifyContent>`, Taffy's enums.
    pub(crate) align_items: usize,
    pub(crate) justify_content: usize,
    /// `Option<f32>`s, and `min_size`, a `SizeRefinement` of lengths.
    pub(crate) flex_grow: usize,
    pub(crate) flex_shrink: usize,
    pub(crate) min_size: usize,
    /// An `Option<FlexDirection>`, Taffy's enum, in a byte.
    pub(crate) flex_direction: usize,
    /// An `EdgesRefinement` of lengths, as `inset` is. Only a card's
    /// description under its name needs it.
    pub(crate) margin: Option<usize>,
    pub(crate) position: usize,
    pub(crate) inset: usize,
    pub(crate) size: usize,
    pub(crate) max_size: usize,
    /// Card styling, each checked against its type's size:
    /// `EdgesRefinement`s and `CornersRefinement` of 8-byte lengths,
    /// `Option<Fill>` (GPUI's `repr(C)` `Background`) and `Option<Hsla>`.
    /// `Option<Length>`, 8 bytes like the other lengths.
    pub(crate) flex_basis: usize,
    pub(crate) padding: usize,
    pub(crate) border_widths: usize,
    pub(crate) corner_radii: usize,
    pub(crate) background: usize,
    pub(crate) border_color: usize,
    pub(crate) overflow: Option<usize>,
    pub(crate) button_size: usize,
    pub(crate) button_variant: usize,
    pub(crate) secondary_variant: u8,
    pub(crate) on_click: usize,
    /// `Switch::new(out, id, id_len, checked)`.
    pub(crate) switch_new: usize,
    /// `fn(out, switch)`: lays a switch out as a settings row, a padded
    /// `Div` holding it, or makes an `AnyElement` of the switch alone.
    pub(crate) switch_row: Form,
    pub(crate) switch_size: usize,
    /// `Rc<dyn Fn(bool, &mut Window, &mut App)>`.
    pub(crate) on_change: usize,
    /// A settings section title, as Phoenix's own pages start sections.
    pub(crate) heading: usize,
    /// `Div::child` for headings, or `El::child`: `fn(el, heading) -> El`.
    pub(crate) child_heading: Form,
    /// What puts an element in a `Div`, where any of the above is one of
    /// `leyline`'s.
    pub(crate) leyline: Option<Leyline>,
}

/// A `Div::new` → `flex` → `flex_col` chain, each consuming the last's
/// output: how settings pages start a column.
struct Column {
    location: usize,
    div_new: usize,
    flex: usize,
    flex_col: usize,
    output: Value,
    end: usize,
}

fn columns(calls: &[Call]) -> Vec<Column> {
    calls
        .windows(3)
        .filter_map(|window| {
            let [new, flex, flex_col] = window else {
                return None;
            };
            let Value::Static(location) = new.args[1] else {
                return None;
            };
            matches!(new.args[0], Value::Frame(..)).then_some(())?;
            (flex.args[1] == new.args[0] && matches!(flex.args[0], Value::Frame(..)))
                .then_some(())?;
            (flex_col.args[1] == flex.args[0] && matches!(flex_col.args[0], Value::Frame(..)))
                .then_some(())?;
            Some(Column {
                location,
                div_new: new.target,
                flex: flex.target,
                flex_col: flex_col.target,
                output: flex_col.args[0],
                end: flex_col.at,
            })
        })
        .collect()
}

/// How `flex`-style setters reach the style: `mov rax, [rdx+a]; mov rax,
/// [rax+b]; mov byte [rax+field], 1`, then a `memcpy` of the whole `Div`.
struct Setter {
    interactivity: usize,
    base_style: usize,
    field: usize,
    div_size: usize,
}

fn setter(image: &Image, function: usize) -> Result<Setter, String> {
    let body = code::function(image, function).ok_or("style setter is unmapped")?;
    let is_load = |instruction: &Instruction, base| {
        instruction.code() == Code::Mov_r64_rm64
            && instruction.op0_register() == Register::RAX
            && instruction.memory_base() == base
    };
    let (interactivity, base_style) = body
        .windows(2)
        .find_map(|window| {
            let [first, second] = window else { return None };
            (is_load(first, Register::RDX) && is_load(second, Register::RAX)).then(|| {
                (
                    first.memory_displacement64() as usize,
                    second.memory_displacement64() as usize,
                )
            })
        })
        .ok_or("style setter does not load the style")?;
    let field = body
        .iter()
        .find(|instruction| {
            instruction.code() == Code::Mov_rm8_imm8 && instruction.immediate(1) == 1
        })
        .and_then(|store| code::displacement(store, Register::RAX))
        .ok_or("style setter does not set a field")?;
    let div_size = body
        .iter()
        .find(|instruction| {
            instruction.mnemonic() == Mnemonic::Mov
                && instruction.op0_register() == Register::R8D
                && instruction.op1_kind() == OpKind::Immediate32
        })
        .map(|instruction| instruction.immediate(1) as usize)
        .ok_or("style setter does not copy the div")?;
    Ok(Setter {
        interactivity,
        base_style,
        field,
        div_size,
    })
}

/// A setter that boxes a handler in an `Rc`, such as `Button::on_click` or
/// `Switch::on_change`: it allocates the box, stores the box and its vtable
/// as adjacent fields, then copies the whole value out.
pub(crate) struct RcSetter {
    /// The first call: the allocator.
    pub(crate) alloc: usize,
    pub(crate) field: usize,
    pub(crate) size: usize,
}

pub(crate) fn rc_setter(image: &Image, function: usize) -> Option<RcSetter> {
    let body = code::function(image, function)?;
    let alloc = code::calls(&body).first()?.target;
    let (field, store_at) = body.windows(3).enumerate().find_map(|(index, window)| {
        let [store, vtable, store_vtable] = window else {
            return None;
        };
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
        .then_some((field, index + window.len()))
    })?;
    let mut count = None;
    let size = body.iter().find_map(|instruction| {
        if instruction.code() == Code::Mov_r32_imm32 && instruction.op0_register() == Register::ECX
        {
            count = Some(instruction.immediate(1) as usize);
        }
        (instruction.code() == Code::Movsb_m8_m8 && instruction.has_rep_prefix())
            .then_some(count)
            .flatten()
    }).or_else(|| super::native::moved_size(&body[store_at..]))?;
    Some(RcSetter { alloc, field, size })
}

/// Phoenix's `__rust_alloc(size, align)`, called by the allocation helper
/// at `helper`: the one call whose result is tested for null, before the
/// out-of-memory handler. 2208's helper is `alloc(size)` and passes the
/// alignment, 8, itself; 2498's is `alloc(align, size)`.
pub(crate) fn rust_alloc_in(image: &Image, helper: usize) -> Option<usize> {
    let body = code::function(image, helper)?;
    let mut found = body.windows(2).filter_map(|pair| {
        (pair[0].mnemonic() == Mnemonic::Call
            && pair[0].op0_kind() == OpKind::NearBranch64
            && pair[1].code() == Code::Test_rm64_r64
            && pair[1].op0_register() == Register::RAX
            && pair[1].op1_register() == Register::RAX)
            .then(|| pair[0].near_branch64() as usize)
    });
    let alloc = found.next()?;
    let shape = code::calls(&body).iter().any(|call| call.target == alloc && call.args[1] == Value::Immediate(8))
        || code::argument_in(&body, body.iter().position(|i| i.near_branch64() as usize == alloc)?, Register::RCX)
            == Some(Register::RDX);
    (found.next().is_none() && shape && image.function(alloc).map(|(start, _)| start) == Some(alloc)).then_some(alloc)
}

/// Whether the function at `function` copies a value of `size` bytes out.
pub(crate) fn copies(image: &Image, function: usize, size: usize) -> bool {
    code::function(image, function).is_some_and(|body| {
        body.windows(2).any(|window| {
            window[0].code() == Code::Mov_r32_imm32
                && window[0].op0_register() == Register::ECX
                && window[0].immediate(1) as usize == size
        })
    })
}

/// Field name to offset in a derived `Debug::fmt`, and each field's
/// `&dyn Debug` vtable. Each field is passed as `lea r9, [self + offset]`,
/// `lea rax, [vtable]`, `lea rdx, [name]`, `mov r8d, len`, then a call.
fn debug_fields(image: &Image, function: usize) -> Vec<(String, usize, usize)> {
    let Some(body) = code::function(image, function) else {
        return Vec::new();
    };
    let mut fields = Vec::new();
    let (mut value, mut vtable, mut name) = (None, None, None);
    for instruction in body.iter() {
        match instruction.code() {
            Code::Lea_r64_m if instruction.op0_register() == Register::R9 => {
                value = (!instruction.is_ip_rel_memory_operand())
                    .then(|| instruction.memory_displacement64() as usize);
            }
            Code::Lea_r64_m
                if instruction.op0_register() == Register::RAX
                    && instruction.is_ip_rel_memory_operand() =>
            {
                vtable = Some(instruction.ip_rel_memory_address() as usize);
            }
            Code::Lea_r64_m
                if instruction.op0_register() == Register::RDX
                    && instruction.is_ip_rel_memory_operand() =>
            {
                name = Some(instruction.ip_rel_memory_address() as usize);
            }
            Code::Mov_r32_imm32 if instruction.op0_register() == Register::R8D => {
                let length = instruction.immediate(1) as usize;
                if let (Some(offset), Some(vtable), Some(text)) = (
                    value,
                    vtable,
                    name.and_then(|name| image.read(name, length)),
                ) && let Ok(text) = std::str::from_utf8(text)
                {
                    fields.push((text.to_owned(), offset, vtable));
                }
            }
            _ if instruction.mnemonic() == Mnemonic::Call => {
                (value, vtable, name) = (None, None, None);
            }
            _ => {}
        }
    }
    fields
}

/// `StyleRefinement`'s field offsets, read from its derived `Debug`.
pub(crate) struct StyleFields {
    pub(crate) position: usize,
    pub(crate) inset: usize,
    pub(crate) display: usize,
    pub(crate) flex_direction: usize,
    pub(crate) gap: usize,
    pub(crate) size: usize,
    pub(crate) max_size: usize,
    pub(crate) align_items: usize,
    pub(crate) justify_content: usize,
    pub(crate) flex_grow: usize,
    pub(crate) flex_shrink: usize,
    pub(crate) min_size: usize,
    pub(crate) flex_basis: usize,
    pub(crate) padding: usize,
    pub(crate) margin: Option<usize>,
    pub(crate) border_widths: usize,
    pub(crate) corner_radii: usize,
    pub(crate) background: usize,
    pub(crate) border_color: usize,
    /// An `Option<Overflow>` for each axis, a byte each. Only a dialog
    /// that scrolls needs it.
    pub(crate) overflow: Option<usize>,
}

pub(crate) fn find_style_debug(anchors: &Anchors) -> Result<usize, String> {
    unique(
        anchors
            .functions_loading(b"StyleRefinement")
            .into_iter()
            .filter(|&function| {
                debug_fields(anchors.image, function)
                    .iter()
                    .any(|(name, ..)| name == "gap")
            })
            .collect(),
        "StyleRefinement Debug",
    )
}

pub(crate) fn style_fields(image: &Image, function: usize) -> Result<StyleFields, String> {
    if code::loads_text(image, function, b"StyleRefinement").is_none() {
        return Err("StyleRefinement Debug changed".into());
    }
    let fields = debug_fields(image, function);
    let find = |name: &str| {
        fields
            .iter()
            .find(|(field, ..)| field == name)
            .map(|&(_, offset, vtable)| (offset, vtable))
            .ok_or_else(|| format!("StyleRefinement has no {name}"))
    };
    let (gap, gap_vtable) = find("gap")?;
    // gap is a SizeRefinement: a 16-byte width then height. Its `&dyn Debug`
    // vtable holds drop, size, alignment, then fmt, which names the type.
    let size = image.read_usize(gap_vtable + 8);
    let named = image
        .read_usize(gap_vtable + 24)
        .and_then(|fmt| code::loads_text(image, fmt, b"SizeRefinement"));
    if size != Some(16) || named.is_none() {
        return Err("StyleRefinement gap is not a SizeRefinement".into());
    }
    // A field whose `&dyn Debug` vtable records `size` bytes.
    let sized = |name: &str, size: usize| {
        let (offset, vtable) = find(name)?;
        if image.read_usize(vtable + 8) != Some(size) {
            return Err(format!("StyleRefinement {name} changed size"));
        }
        Ok(offset)
    };
    Ok(StyleFields {
        position: find("position")?.0,
        inset: sized("inset", 0x20)?,
        flex_basis: sized("flex_basis", 8)?,
        padding: sized("padding", 0x20)?,
        margin: sized("margin", 0x20).ok(),
        border_widths: sized("border_widths", 0x20)?,
        corner_radii: sized("corner_radii", 0x20)?,
        background: sized("background", 0x48)?,
        border_color: sized("border_color", 0x14)?,
        overflow: sized("overflow", 2).ok(),
        display: find("display")?.0,
        flex_direction: find("flex_direction")?.0,
        gap,
        size: sized("size", 0x10)?,
        max_size: sized("max_size", 0x10)?,
        align_items: find("align_items")?.0,
        justify_content: find("justify_content")?.0,
        flex_grow: find("flex_grow")?.0,
        flex_shrink: find("flex_shrink")?.0,
        min_size: sized("min_size", 0x10)?,
    })
}

const UPLOAD: &[u8] = b"phoenix-upload-logs";

/// Switches of Phoenix's settings pages that are laid out with the padded
/// settings switch row (`Switch::new`, `on_change`, then the row wrapper):
/// "Always underline links" and "Apply saturation setting to custom colors" on
/// the Accessibility page, and "Use Compatibility Mode" and "Enable overlay
/// clickable regions" on the Game Overlay page. Since 2.0.102155 the first,
/// and since 2.0.102196 the second, are functions of their own that hand their
/// ID to a shared settings row and call no `Switch::new`. The Game Overlay
/// switches use the same padded row in place from 2.0.101652 on.
const ROW_SWITCHES: [&[u8]; 4] = [
    b"a11y-underline",
    b"a11y-desaturate",
    b"overlay-limited-interaction",
    b"overlay-clickable-regions",
];

/// Section titles of Phoenix's settings pages that are localized, turned into
/// a heading, and added to the section's column: three sections of the
/// Accessibility page and "Current Game" on the Registered Games page. Each
/// string is also loaded by `section_nav` for search; only a page renderer
/// passes the localized text to the heading builder and adds that heading to a
/// column.
const SECTION_HEADINGS: [&[u8]; 4] = [
    b"ACCESSIBILITY_TEXT_READABILITY",
    b"ACCESSIBILITY_COLOR_AND_CONTRAST",
    b"ACCESSIBILITY_AUDIO_AND_SCREEN_READER",
    b"SETTINGS_GAMES_CURRENT_GAME_LABEL",
];

/// A settings page function that builds one of [`ROW_SWITCHES`] in place, and
/// where it loads the switch's ID.
pub(crate) fn find_switch_row(anchors: &Anchors) -> Result<(usize, usize), String> {
    let mut errors = Vec::new();
    for id in ROW_SWITCHES {
        match switch_section(anchors, id) {
            Ok(found) => return Ok(found),
            Err(error) => errors.push(format!("{}: {error}", String::from_utf8_lossy(id))),
        }
    }
    for id in leyline::SWITCHES {
        match leyline_switch(anchors, id) {
            Ok((found, _)) => return Ok(found),
            Err(error) => errors.push(format!("{}: {error}", String::from_utf8_lossy(id))),
        }
    }
    Err(errors.join("; "))
}

/// The function that builds `leyline`'s switch `id`, where it loads the ID,
/// and what it shows of the switch.
fn leyline_switch(anchors: &Anchors, id: &[u8]) -> Result<((usize, usize), SwitchParts), String> {
    let section = unique(anchors.functions_loading(id), "settings switch")?;
    let site = anchors.load_site(section, id).ok_or("settings switch ID is not loaded")?;
    Ok(((section, site), leyline::switch_parts(anchors.image, section, site, id)?))
}

/// The function that builds the switch `id`, and where it loads the ID.
fn switch_section(anchors: &Anchors, id: &[u8]) -> Result<(usize, usize), String> {
    let section = unique(anchors.functions_loading(id), "settings switch row")?;
    let site = anchors.load_site(section, id).ok_or("settings switch ID is not loaded")?;
    let body = code::function(anchors.image, section).ok_or("settings switch section is unmapped")?;
    let calls = code::calls_with_frame_aliases(&body);
    let (_, builders) = switch_calls(anchors.image, &calls, site, id)?;
    if switch_builder_pair(anchors.image, &builders, None, None).is_none() {
        return Err("switch builders disagree on the switch layout".into());
    }
    Ok((section, site))
}

/// Of a section's `calls`, the one that makes the switch whose ID `id` is
/// loaded at `site`, `Switch::new(out, id, len, checked)`, and those after
/// it, up to the next switch made: its label, description, handler and row.
pub(super) fn switch_calls<'a>(image: &Image, calls: &'a [Call], site: usize, id: &[u8]) -> Result<(&'a Call, Vec<&'a Call>), String> {
    let mut after = calls.iter().skip_while(|call| call.at <= site);
    let switch = after.next().ok_or("settings switch row is incomplete")?;
    let [Value::Frame(..), Value::Static(text), Value::Immediate(len), _] = switch.args else {
        return Err("settings switch constructor has unexpected arguments".into());
    };
    if len != id.len() as u64 || image.read(text, id.len()) != Some(id) {
        return Err("settings switch constructor does not receive the switch ID".into());
    }
    Ok((switch, after.take_while(|call| call.target != switch.target).take(16).collect()))
}

fn switch_builder_pair(
    image: &Image,
    builders: &[&Call],
    div_new: Option<usize>,
    alloc: Option<usize>,
) -> Option<(RcSetter, usize)> {
    builders.windows(2).find_map(|pair| {
        let [on_change, row] = pair else { return None };
        if !matches!(on_change.args[0], Value::Frame(..)) || row.args[1] != on_change.args[0] {
            return None;
        }
        if let Some(div_new) = div_new
            && code::call_targets(image, row.target).and_then(|targets| targets.first().copied())
                != Some(div_new)
        {
            return None;
        }
        let setter = rc_setter(image, on_change.target)?;
        let found = rust_alloc_in(image, setter.alloc)
            .or_else(|| rust_alloc_in(image, on_change.target))?;
        if let Some(alloc) = alloc
            && found != alloc
        {
            return None;
        }
        let size_agrees = super::native::moves(image, row.target, setter.size)
            || builders.iter().take(2).all(|call| copies(image, call.target, setter.size));
        size_agrees.then_some((setter, row.target))
    })
}

/// What a settings switch row shows of `Switch`.
#[derive(Debug, PartialEq)]
pub(super) struct SwitchParts {
    /// `Switch::new(out, id, len, checked)`.
    pub(super) new: usize,
    /// `fn(out, switch)`: the switch laid out in a `Div`, or as an element.
    pub(super) row: Form,
    pub(super) size: usize,
    /// The switch's boxed handler.
    pub(super) on_change: usize,
}

/// Reads the switch whose ID the function at `section` loads at `site`.
/// `div_new` and `alloc` are as other rows gave them.
fn switch_parts(image: &Image, (section, site): (usize, usize), div_new: usize, alloc: usize) -> Result<SwitchParts, String> {
    let loaded = |id: &&[u8]| code::loads_text(image, section, id) == Some(site);
    if let Some(id) = leyline::SWITCHES.into_iter().find(loaded) {
        return leyline::switch_parts(image, section, site, id);
    }
    let id = ROW_SWITCHES.into_iter().find(loaded).ok_or("settings switch row changed")?;
    let body = code::function(image, section).ok_or("settings switch section is unmapped")?;
    let calls = code::calls_with_frame_aliases(&body);
    // Some builds inline the label or description into copies of the switch.
    let (switch, builders) = switch_calls(image, &calls, site, id)?;
    let (change, row) = switch_builder_pair(image, &builders, Some(div_new), Some(alloc))
        .ok_or("switch builders disagree on the switch layout")?;
    Ok(SwitchParts {
        new: switch.target,
        row: Form::Div(row),
        size: change.size,
        on_change: change.field,
    })
}

/// What a settings section heading shows of heading elements.
#[derive(Debug, PartialEq)]
pub(super) struct HeadingParts {
    /// `fn(out, text)`: a section's heading.
    pub(super) heading: usize,
    /// `fn(out, div, heading)`: `Div::child` of a heading, or `El::child`.
    pub(super) child_heading: Form,
}

/// A settings page function that builds one of [`SECTION_HEADINGS`] and adds
/// it to its column, and where it loads the title's key.
pub(crate) fn find_heading_row(anchors: &Anchors) -> Result<(usize, usize), String> {
    let mut errors = Vec::new();
    for title in SECTION_HEADINGS {
        match heading_section(anchors, title) {
            Ok(found) => return Ok(found),
            Err(error) => errors.push(format!("{}: {error}", String::from_utf8_lossy(title))),
        }
    }
    Err(errors.join("; "))
}

fn heading_section(anchors: &Anchors, title: &[u8]) -> Result<(usize, usize), String> {
    let mut found = Vec::new();
    for section in anchors.functions_loading(title) {
        let Some(site) = anchors.load_site(section, title) else { continue };
        if heading_calls(anchors.image, section, site, title).is_ok() {
            found.push((section, site));
        }
    }
    unique(found, "settings section heading")
}

/// The heading of the section titled `title`, which the function at
/// `section` loads at `site`: added to a `Div`, or to an `El`.
fn heading_calls(image: &Image, section: usize, site: usize, title: &[u8]) -> Result<HeadingParts, String> {
    div_heading_calls(image, section, site, title)
        .or_else(|error| leyline::heading_calls(image, section, site, title).map_err(|other| format!("{error}; {other}")))
}

/// The three calls after `site` (where `title` is loaded): localize `title`,
/// build the heading from the localized text, and add it to the column.
fn div_heading_calls(image: &Image, section: usize, site: usize, title: &[u8]) -> Result<HeadingParts, String> {
    let body = code::function(image, section).ok_or("settings heading section is unmapped")?;
    let calls = code::calls_with_frame_aliases(&body);
    let title_calls: Vec<&Call> = calls.iter().filter(|call| call.at > site).take(3).collect();
    let [localize, heading, child_heading] = title_calls[..] else {
        return Err("settings section title is incomplete".into());
    };
    let loads_title = matches!(
        localize.args[1],
        Value::Static(text) if image.read(text, title.len()) == Some(title)
    );
    if !loads_title
        || !matches!(localize.args[0], Value::Frame(..))
        || !matches!(heading.args[0], Value::Frame(..))
        || heading.args[1] != localize.args[0]
        || heading.target == localize.target
        || child_heading.args[2] != heading.args[0]
        || !matches!(child_heading.args[1], Value::Frame(..))
    {
        return Err("settings section title is not added to its column".into());
    }
    Ok(HeadingParts {
        heading: heading.target,
        child_heading: Form::Div(child_heading.target),
    })
}

fn heading_parts(image: &Image, (section, site): (usize, usize), div_size: usize) -> Result<HeadingParts, String> {
    let title = SECTION_HEADINGS
        .into_iter()
        .find(|title| code::loads_text(image, section, title) == Some(site))
        .ok_or("settings section heading changed")?;
    let parts = heading_calls(image, section, site, title)?;
    if let Form::Div(child) = parts.child_heading
        && !copies(image, child, div_size)
        && !super::native::moves(image, child, div_size)
    {
        return Err("settings section heading child builder disagrees on Div size".into());
    }
    Ok(parts)
}

/// Phoenix's debug-log upload row, and where it loads the button's ID.
pub(crate) fn find_upload_row(anchors: &Anchors) -> Result<(usize, usize), String> {
    let page = unique(anchors.functions_loading(UPLOAD), "debug log upload row")?;
    let site = anchors
        .load_site(page, UPLOAD)
        .ok_or("debug log upload ID is not loaded")?;
    Ok((page, site))
}

/// Secondary buttons of Phoenix's own that a page still lays out in GPUI's
/// `Div`s: one of the bug report dialog, and two of the developer tools.
/// Since 2.0.102306 Phoenix's settings pages are made of its own elements
/// (see [`super::leyline`]), and the debug-log upload row with them.
const BUTTON_ROWS: [&[u8]; 3] =
    [b"bug-report-view-diagnostics", b"devtools-generated-test-user-clear", b"premium-gift-date-clear"];

/// A function that builds a secondary button among `Div`s, and where it
/// loads the button's ID: the debug-log upload row at `upload`, or where
/// that has no columns of `Div`s one of [`BUTTON_ROWS`].
pub(crate) fn find_button_row(
    anchors: &Anchors,
    upload: &Result<(usize, usize), String>,
    style_debug: &crate::sites::Site,
) -> Result<(usize, usize), String> {
    let mut errors = Vec::new();
    if let Ok((page, site)) = *upload {
        let body = code::function(anchors.image, page).ok_or("debug log upload row is unmapped")?;
        if columns(&code::calls_with_frame_aliases(&body)).len() >= 2 {
            return Ok((page, site));
        }
        errors.push("the debug log upload row has no columns".to_owned());
    }
    let style = style_fields(anchors.image, style_debug.clone()?)?;
    for id in BUTTON_ROWS {
        match button_row(anchors, id, &style) {
            Ok((found, _)) => return Ok(found),
            Err(error) => errors.push(format!("{}: {error}", String::from_utf8_lossy(id))),
        }
    }
    Err(errors.join("; "))
}

fn button_row(anchors: &Anchors, id: &[u8], style: &StyleFields) -> Result<((usize, usize), DivParts), String> {
    let row = unique(anchors.functions_loading(id), "button row")?;
    let site = anchors.load_site(row, id).ok_or("button row ID is not loaded")?;
    Ok(((row, site), div_parts(anchors.image, row, site, id, style)?))
}

/// What a page that lays a secondary button out in `Div`s shows of both.
#[derive(Clone, Copy, Debug, PartialEq)]
struct DivParts {
    location: usize,
    div_new: usize,
    flex: usize,
    flex_col: usize,
    child: usize,
    into_any: usize,
    child_button: usize,
    button_new: usize,
    button_variant: usize,
    secondary_variant: u8,
    button_size: usize,
    on_click: usize,
    alloc: usize,
}

/// `Button::new(out, id, id_len, label)`, the byte of the button the page
/// then writes for the secondary variant, and `on_click`.
struct MadeButton {
    new: Call,
    variant: usize,
    secondary: u8,
    click: RcSetter,
}

fn made_button(image: &Image, body: &[Instruction], calls: &[Call], site: usize, id: &[u8]) -> Result<MadeButton, String> {
    let new = *calls
        .iter()
        .find(|call| call.at > site)
        .filter(|call| {
            matches!(call.args[0], Value::Frame(..))
                && matches!(call.args[1], Value::Static(text) if image.read(text, id.len()) == Some(id))
                && call.args[2] == Value::Immediate(id.len() as u64)
                && matches!(call.args[3], Value::Frame(..))
        })
        .ok_or("the button is not built")?;
    // `Button::new` returns where it built the button.
    let holds_button = |index: usize, base: Register| {
        base == Register::RAX
            || code::last_write(body, index, base).is_some_and(|at| {
                let lea = &body[at];
                lea.code() == Code::Lea_r64_m
                    && lea.memory_index() == Register::None
                    && new.args[0] == Value::Frame(lea.memory_base(), lea.memory_displacement64() as i64)
            })
    };
    let (variant, secondary) = body
        .iter()
        .enumerate()
        .skip_while(|(_, instruction)| instruction.ip() as usize <= new.at)
        .take(8)
        .find_map(|(index, store)| {
            let base = store.memory_base();
            (store.code() == Code::Mov_rm8_r8 && store.op0_kind() == OpKind::Memory && holds_button(index, base)).then_some(())?;
            let value = &body[code::last_write(body, index, store.op1_register())?];
            (value.code() == Code::Mov_r8_imm8).then_some(())?;
            Some((code::displacement(store, base)?, value.immediate(1) as u8))
        })
        .ok_or("the button's variant is not set")?;
    let click = calls
        .iter()
        .filter(|call| call.at > new.at)
        .find_map(|call| {
            let setter = rc_setter(image, call.target)?;
            if setter.size <= variant || setter.field.checked_add(16)? > setter.size {
                return None;
            }
            let alloc = rust_alloc_in(image, setter.alloc).or_else(|| rust_alloc_in(image, call.target))?;
            Some(RcSetter { alloc, ..setter })
        })
        .ok_or("the button has no on_click")?;
    Ok(MadeButton { new, variant, secondary, click })
}

/// Whether `function` is `Div::child::<Button>`: it copies the `Div` and
/// moves the button. The latter copy can appear in the builder itself or
/// its first callee.
fn adds_button(image: &Image, function: usize, div_size: usize, button_size: usize) -> bool {
    let moves = |function: usize, size: usize| copies(image, function, size) || super::native::moves(image, function, size);
    moves(function, div_size)
        && (moves(function, button_size)
            || code::call_targets(image, function)
                .and_then(|targets| targets.first().copied())
                .is_some_and(|inner| moves(inner, button_size)))
}

/// Reads the builders from the function at `row`, which loads the button's
/// ID at `site`: the button goes into a `Div`, and that into another.
fn div_parts(image: &Image, row: usize, site: usize, id: &[u8], style: &StyleFields) -> Result<DivParts, String> {
    let body = code::function(image, row).ok_or("the button's page is unmapped")?;
    let calls = code::calls_with_frame_aliases(&body);
    let button = made_button(image, &body, &calls, site, id)?;
    // Two other setters in a row make no column.
    let sets = |function: usize, field: usize| setter(image, function).is_ok_and(|setter| setter.field == field);
    let mut made = columns(&calls);
    made.retain(|column| sets(column.flex, style.display) && sets(column.flex_col, style.flex_direction));
    let first = made.first().ok_or("the button's page builds no column")?;
    if made.iter().any(|column| (column.div_new, column.flex, column.flex_col) != (first.div_new, first.flex, first.flex_col)) {
        return Err("the columns of the button's page disagree".into());
    }
    let div_size = setter(image, first.flex)?.div_size;
    let mut added = Vec::new();
    for (index, call) in calls.iter().enumerate().filter(|(_, call)| call.at > button.new.at) {
        if !matches!(call.args, [Value::Frame(..), Value::Frame(..), Value::Frame(..), _])
            || !adds_button(image, call.target, div_size, button.click.size)
        {
            continue;
        }
        // What the `Div` with the button in it is added to next.
        let child = calls[index + 1..].iter().find(|next| next.args[2] == call.args[0] && matches!(next.args[1], Value::Frame(..)));
        added.extend(child.map(|child| (call.target, child.target)));
    }
    added.retain(|&(child_button, child)| child_button != child);
    let (child_button, child) = unique(added, "Div::child<Button>, then Div::child<Div>")?;
    // `Div::child(out, div, child)` makes an element of the child first.
    let body = code::function(image, child).ok_or("Div::child is unmapped")?;
    let into_any = code::calls(&body)
        .first()
        .filter(|call| {
            (copies(image, child, div_size) || super::native::moves(image, child, div_size))
                && body
                    .iter()
                    .position(|instruction| instruction.ip() as usize == call.at)
                    .and_then(|index| code::argument_in(&body, index, Register::RDX))
                    == Some(Register::R8)
        })
        .map(|call| call.target)
        .ok_or("Div::child does not make an element of the Div it is given")?;
    Ok(DivParts {
        location: first.location,
        div_new: first.div_new,
        flex: first.flex,
        flex_col: first.flex_col,
        child,
        into_any,
        child_button,
        button_new: button.new.target,
        button_variant: button.variant,
        secondary_variant: button.secondary,
        button_size: button.click.size,
        on_click: button.click.field,
        alloc: button.click.alloc,
    })
}

/// A style name only Mana's `Button` render uses, for a disabled button.
const BUTTON_RENDER: &[u8] = b"disabled-fade";

/// Mana's `Button` render: what turns a button's fields into its `Div`.
pub(crate) fn find_button_render(anchors: &Anchors) -> Result<usize, String> {
    unique(anchors.functions_loading(BUTTON_RENDER), "button render")
}

/// The builders of the debug-log upload row, where Phoenix lays it out in
/// `Div`s: a column, a Mana button with an `on_click`, and an `ActionRow`
/// holding it, whose text block is the second of what is returned.
fn upload_parts(image: &Image, section: &Section, page: usize, site: usize) -> Result<(DivParts, usize), String> {
    let body = code::function(image, page).ok_or("debug log upload row is unmapped")?;
    let calls = code::calls_with_frame_aliases(&body);
    let button = made_button(image, &body, &calls, site, UPLOAD).map_err(|error| format!("debug log upload row: {error}"))?;
    let section_calls = &section.calls;

    let row_columns = columns(&calls);
    let [first, .., last] = &row_columns[..] else {
        return Err("debug log row does not build two columns".into());
    };
    if row_columns.iter().any(|column| {
        (column.div_new, column.flex, column.flex_col)
            != (first.div_new, first.flex, first.flex_col)
    }) {
        return Err("debug log row columns disagree".into());
    }
    // ActionRow(out, title, subtitle, button), then `parent.child(row)`.
    let after = |at: usize| calls.iter().filter(move |call| call.at > at);
    let action_row = after(last.end)
        .find(|call| call.args.iter().all(|arg| matches!(arg, Value::Frame(..))))
        .ok_or("debug log action row is not built")?;
    let child = after(action_row.at)
        .find(|call| {
            call.args[2] == action_row.args[0]
                && row_columns
                    .iter()
                    .any(|column| call.args[1] == column.output)
        })
        .ok_or("debug log action row is not added to its column")?;

    // TextBlock::new(out, title, subtitle), called by ActionRow, also starts
    // with a column.
    let starts_column = |function: usize| {
        code::call_targets(image, function).is_some_and(|targets| {
            targets.starts_with(&[first.div_new, first.flex, first.flex_col])
        })
    };
    let row_targets =
        code::call_targets(image, action_row.target).ok_or("action row is unmapped")?;
    let text_block = row_targets
        .iter()
        .copied()
        .find(|&target| {
            ![first.div_new, first.flex, first.flex_col, child.target].contains(&target)
                && starts_column(target)
        })
        .ok_or("action row has no text block")?;
    if !row_targets.contains(&child.target) {
        return Err("action row does not add children with the same builder".into());
    }

    // `into_any(sret, div)` turns a fresh `Div::new` into the page result.
    let into_any = unique(
        section_calls
            .windows(2)
            .filter(|window| {
                window[0].target == first.div_new
                    && window[1].args[0] == Value::Unknown
                    && window[1].args[1] == window[0].args[0]
            })
            .map(|window| window[1].target)
            .collect::<HashSet<_>>()
            .into_iter()
            .collect(),
        "settings page into_any",
    )?;
    if columns(section_calls)
        .iter()
        .all(|column| column.div_new != first.div_new)
    {
        return Err("settings page and debug log row use different builders".into());
    }

    let div_size = setter(image, first.flex)?.div_size;
    let child_button = unique(
        row_targets
            .iter()
            .copied()
            .filter(|&target| {
                ![
                    first.div_new,
                    first.flex,
                    first.flex_col,
                    child.target,
                    text_block,
                ]
                .contains(&target)
                    && adds_button(image, target, div_size, button.click.size)
            })
            .collect(),
        "Div::child<Button>",
    )?;
    let parts = DivParts {
        location: first.location,
        div_new: first.div_new,
        flex: first.flex,
        flex_col: first.flex_col,
        child: child.target,
        into_any,
        child_button,
        button_new: button.new.target,
        button_variant: button.variant,
        secondary_variant: button.secondary,
        button_size: button.click.size,
        on_click: button.click.field,
        alloc: button.click.alloc,
    };
    Ok((parts, text_block))
}

/// Reads the builders from Phoenix's pages: the `Div`s and a button from
/// the page at `button_row`, and a title over a line of text from the
/// debug-log upload row at `upload`, which can be the same.
pub(crate) fn gpui_at(
    image: &Image,
    section: &Section,
    upload: (usize, usize),
    button_row: (usize, usize),
    switch_row: (usize, usize),
    heading_row: (usize, usize),
    style_debug: usize,
) -> Result<Gpui, String> {
    let (page, site) = upload;
    if code::loads_text(image, page, UPLOAD) != Some(site) {
        return Err("debug log upload row changed".into());
    }
    let style = style_fields(image, style_debug)?;
    let (parts, text_block, leyline) = if button_row == upload {
        let (parts, text_block) = upload_parts(image, section, page, site)?;
        (parts, Form::Div(text_block), None)
    } else {
        let (row, site) = button_row;
        let id = BUTTON_ROWS
            .into_iter()
            .find(|id| code::loads_text(image, row, id) == Some(site))
            .ok_or("button row changed")?;
        let parts = div_parts(image, row, site, id, &style)?;
        let (leyline, text_block) = leyline::leyline_at(image, section, upload, parts.child)?;
        (parts, Form::Leyline(text_block), Some(leyline))
    };

    let flex = setter(image, parts.flex)?;
    let flex_col = setter(image, parts.flex_col)?;
    if (flex.interactivity, flex.base_style, flex.div_size)
        != (
            flex_col.interactivity,
            flex_col.base_style,
            flex_col.div_size,
        )
        || flex.field != style.display
        || flex_col.field != style.flex_direction
    {
        return Err("flex setters disagree with StyleRefinement".into());
    }

    let switch = switch_parts(image, switch_row, parts.div_new, parts.alloc)?;
    let heading = heading_parts(image, heading_row, flex.div_size)?;
    if leyline.is_none() && [switch.row, heading.child_heading].iter().any(|form| matches!(form, Form::Leyline(_))) {
        return Err("settings page elements are not ones a Div can be given".into());
    }
    // Some renderers inline the Developer Mode switch, which provides a
    // second reference to the same constructor.
    let devmode = section
        .body
        .iter()
        .find(|instruction| {
            instruction.code() == Code::Lea_r64_m
                && instruction.is_ip_rel_memory_operand()
                && image.read(instruction.ip_rel_memory_address() as usize, 11)
                    == Some(b"set-devmode")
        })
        .map(|instruction| instruction.ip() as usize);
    if let Some(devmode) = devmode
        && section
            .calls
            .iter()
            .find(|call| call.at > devmode)
            .map(|call| call.target)
        != Some(switch.new)
    {
        return Err("settings switches use different constructors".into());
    }

    Ok(Gpui {
        switch_new: switch.new,
        switch_row: switch.row,
        switch_size: switch.size,
        on_change: switch.on_change,
        heading: heading.heading,
        child_heading: heading.child_heading,
        leyline,
        location: parts.location,
        div_new: parts.div_new,
        flex: parts.flex,
        flex_col: parts.flex_col,
        child: parts.child,
        into_any: parts.into_any,
        text_block,
        button_new: parts.button_new,
        child_button: parts.child_button,
        alloc: parts.alloc,
        div_size: flex.div_size,
        interactivity: flex.interactivity,
        base_style: flex.base_style,
        gap: style.gap,
        align_items: style.align_items,
        justify_content: style.justify_content,
        flex_grow: style.flex_grow,
        flex_shrink: style.flex_shrink,
        min_size: style.min_size,
        flex_direction: style.flex_direction,
        margin: style.margin,
        position: style.position,
        inset: style.inset,
        size: style.size,
        max_size: style.max_size,
        flex_basis: style.flex_basis,
        padding: style.padding,
        border_widths: style.border_widths,
        corner_radii: style.corner_radii,
        background: style.background,
        border_color: style.border_color,
        overflow: style.overflow,
        button_size: parts.button_size,
        button_variant: parts.button_variant,
        secondary_variant: parts.secondary_variant,
        on_click: parts.on_click,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    /// The first of [`ROW_SWITCHES`] and [`SECTION_HEADINGS`] a build has is
    /// what is used; the others are only worth keeping while they read the
    /// same switch and heading builders.
    #[test]
    fn the_switches_and_headings_of_the_settings_pages_agree() {
        use protoncord_hook::builds;
        let ui = crate::startup::UiFeatures { messaging: true, translation: true, theme: true };
        let mut paths = builds::windows_history();
        paths.extend(std::env::var_os("PROTONCORD_PHOENIX").map(|path| ("candidate".to_owned(), path.into())));
        for (target, path) in paths {
            let image = Image::open(&path, None).unwrap_or_else(|error| panic!("{target}: {error}"));
            let sites = crate::sites::Sites::find(&image, ui);
            let (_, gpui) = crate::settings::builders_at(&image, &sites).unwrap_or_else(|error| panic!("{target}: {error}"));
            let anchors = Anchors::new(&image, ui);
            let mut switches = Vec::new();
            for id in ROW_SWITCHES {
                let parts = switch_section(&anchors, id)
                    .and_then(|found| switch_parts(&image, found, gpui.div_new, gpui.alloc));
                eprintln!("{target}: {} {parts:x?}", String::from_utf8_lossy(id));
                switches.extend(parts.ok());
            }
            for id in leyline::SWITCHES {
                let parts = leyline_switch(&anchors, id).map(|(_, parts)| parts);
                eprintln!("{target}: {} {parts:x?}", String::from_utf8_lossy(id));
                // A build with settings rows for switches uses those.
                switches.extend(parts.ok().filter(|parts| gpui.switch_row == parts.row));
            }
            assert!(
                switches.len() >= 2 && switches.iter().all(|parts| *parts == switches[0]),
                "{target}: switches {switches:x?}"
            );
            let mut headings = Vec::new();
            for title in SECTION_HEADINGS {
                let parts = heading_section(&anchors, title)
                    .and_then(|found| heading_parts(&image, found, gpui.div_size));
                eprintln!("{target}: {} {parts:x?}", String::from_utf8_lossy(title));
                headings.extend(parts.ok());
            }
            assert!(
                headings.len() >= 2 && headings.iter().all(|parts| *parts == headings[0]),
                "{target}: headings {headings:x?}"
            );
        }
    }

    /// Every one of [`BUTTON_ROWS`] a build lays out in `Div`s shows the
    /// same builders.
    #[test]
    fn the_buttons_of_phoenixs_pages_agree() {
        use protoncord_hook::builds;
        let ui = crate::startup::UiFeatures { messaging: true, translation: true, theme: true };
        let mut paths = builds::windows_history();
        paths.extend(std::env::var_os("PROTONCORD_PHOENIX").map(|path| ("candidate".to_owned(), path.into())));
        for (target, path) in paths {
            let image = Image::open(&path, None).unwrap_or_else(|error| panic!("{target}: {error}"));
            let anchors = Anchors::new(&image, ui);
            let style = style_fields(&image, find_style_debug(&anchors).unwrap()).unwrap();
            let mut rows = Vec::new();
            for id in BUTTON_ROWS {
                let parts = button_row(&anchors, id, &style).map(|(_, parts)| parts);
                eprintln!("{target}: {} {parts:x?}", String::from_utf8_lossy(id));
                rows.extend(parts.ok());
            }
            let sites = crate::sites::Sites::find(&image, ui);
            let section = section_at(&image, sites.section.clone().unwrap()).unwrap();
            let parts = upload_parts(&image, &section, sites.upload_row.clone().unwrap(), sites.upload_id.clone().unwrap());
            eprintln!("{target}: upload {parts:x?}");
            // Each crate has its own copies of what adds to a `Div`, so
            // only what is made and what a button is like are compared.
            let made = |parts: &DivParts| {
                (
                    [parts.div_new, parts.flex, parts.flex_col, parts.child, parts.button_new, parts.alloc],
                    (parts.button_variant, parts.secondary_variant, parts.button_size, parts.on_click),
                )
            };
            let mut found: Vec<_> = rows.iter().map(made).collect();
            // Its page is one of `El`s since 2.0.102306.
            match &parts {
                Ok((parts, _)) => found.push(made(parts)),
                Err(error) => assert!(rows.len() >= 2, "{target}: {} rows with a button, and {error}", rows.len()),
            }
            assert!(found.iter().all(|parts| *parts == found[0]), "{target}: the buttons {found:x?}");
        }
    }

    #[test]
    fn finds_settings_on_selected_build() {
        let Some(path) = std::env::var_os("PROTONCORD_PHOENIX").map(PathBuf::from) else {
            return;
        };
        let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
        // SAFETY: the executable is mapped for inspection without executing it.
        let base = unsafe {
            LoadLibraryExW(wide.as_ptr(), std::ptr::null_mut(), DONT_RESOLVE_DLL_REFERENCES)
        };
        assert!(!base.is_null(), "could not map {}", path.display());
        // SAFETY: the module stays mapped for the rest of the test process.
        let image = unsafe { Image::at(base as usize) }.unwrap();
        let sites = crate::sites::Sites::find(
            &image,
            crate::startup::UiFeatures {
                messaging: true,
                translation: true,
                theme: true,
            },
        );
        crate::settings::plan(&image, &sites)
            .unwrap_or_else(|error| panic!("{}: {error}", path.display()));
    }

    #[test]
    fn optional_ui_searches_only_selected_anchors() {
        use crate::startup::UiFeatures;
        let base = UiFeatures::default();
        for (ui, expected) in [
            (base, &[][..]),
            (
                UiFeatures {
                    theme: true,
                    ..base
                },
                THEME,
            ),
            (
                UiFeatures {
                    translation: true,
                    ..base
                },
                TRANSLATION,
            ),
            (
                UiFeatures {
                    messaging: true,
                    ..base
                },
                MESSAGING,
            ),
        ] {
            let optional: Vec<_> = anchor_strings(ui)
                .copied()
                .filter(|text| {
                    !COMMON.contains(text)
                        && !QUESTS.contains(text)
                        && !SPOTIFY.contains(text)
                        && !BLOCKED_MESSAGES.contains(text)
                })
                .collect();
            assert_eq!(optional, expected);
        }
    }

    /// Maps the installed Phoenix without running any of its code and checks
    /// that every locator succeeds. Skipped when Phoenix is not installed;
    /// set PROTONCORD_PHOENIX to check another build.
    #[test]
    fn locates_installed_phoenix() {
        let path = std::env::var_os("PROTONCORD_PHOENIX")
            .map(PathBuf::from)
            .or_else(protoncord_hook::builds::installed);
        let Some(path) = path.filter(|path| path.is_file()) else {
            eprintln!("Phoenix is not installed; skipping");
            return;
        };
        let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
        // SAFETY: DONT_RESOLVE_DLL_REFERENCES maps and relocates the image
        // without resolving imports or running any of its code.
        let base = unsafe {
            LoadLibraryExW(
                wide.as_ptr(),
                std::ptr::null_mut(),
                DONT_RESOLVE_DLL_REFERENCES,
            )
        };
        assert!(!base.is_null(), "could not map {}", path.display());
        // SAFETY: the module stays mapped for the rest of the test process.
        let image = unsafe { Image::at(base as usize) }.unwrap();
        let rva = |address: usize| address - image.base();
        let form = |form: Form| match form {
            Form::Div(function) => format!("{:#x} (Div)", rva(function)),
            Form::Leyline(function) => format!("{:#x} (leyline)", rva(function)),
        };

        let start = std::time::Instant::now();
        let sites = crate::sites::Sites::find(
            &image,
            crate::startup::UiFeatures {
                messaging: true,
                translation: true,
                theme: true,
            },
        );
        eprintln!("full search: {:?}", start.elapsed());
        // One pass over the data finds what a pass for each string does.
        let needles: Vec<&[u8]> = anchor_strings(crate::startup::UiFeatures {
            messaging: true,
            translation: true,
            theme: true,
        })
        .copied()
        .chain([b"Phoenix".as_slice()])
        .collect();
        let each: Vec<Vec<usize>> = needles.iter().map(|needle| image.find_data(needle)).collect();
        let all = image.find_data_all(&needles);
        assert!(each == all, "one pass over the data found other strings");
        // The call index answers exactly as a scan of all the code does.
        let called: Vec<usize> = [
            &sites.message_clone,
            &sites.markdown_parse,
            &sites.theme_sync,
            &sites.composer_when_apps,
            &sites.send_body,
        ]
        .into_iter()
        .filter_map(|site| site.clone().ok())
        .collect();
        let scanned = image.call_references(&called);
        let indexed = {
            let _calls = image.index_calls();
            image.call_references(&called)
        };
        assert!(scanned.len() > 3, "the sample of functions has few callers");
        assert_eq!(scanned, indexed);
        let section = section_at(&image, sites.section.clone().unwrap()).unwrap();
        let page = crate::settings::page_of(&image, sites.label.clone().unwrap()).unwrap();
        let visibility = visibility_at(&image, sites.visibility.clone().unwrap(), page).unwrap();
        let gpui = gpui_at(
            &image,
            &section,
            (
                sites.upload_row.clone().unwrap(),
                sites.upload_id.clone().unwrap(),
            ),
            (
                sites.button_row.clone().unwrap(),
                sites.button_row_id.clone().unwrap(),
            ),
            (
                sites.switch_section.clone().unwrap(),
                sites.switch_id.clone().unwrap(),
            ),
            (
                sites.heading_section.clone().unwrap(),
                sites.heading_id.clone().unwrap(),
            ),
            sites.style_debug.clone().unwrap(),
        )
        .unwrap();
        let settings_plan = crate::settings::plan(&image, &sites).unwrap();
        let div = settings_plan.div_info();
        // The Developer link's wrench, by name from Phoenix's table of icons.
        let start = std::time::Instant::now();
        let wrench = settings_plan.developer_icon(&image).unwrap();
        eprintln!("developer icon: {wrench} in {:?}", start.elapsed());
        assert!(wrench > 0);
        // What a dialog over the window is made with.
        let overlay = &settings_plan.overlay;
        eprintln!(
            "dialog: deferred {:#x} hitbox behavior {:#x} insert_hitbox {:#x} element id {:#x} overflow {:#x}",
            rva(overlay.deferred.clone().unwrap()),
            overlay.hitbox_behavior.clone().unwrap(),
            rva(overlay.insert_hitbox.clone().unwrap()),
            overlay.element_id.clone().unwrap(),
            gpui.overflow.unwrap(),
        );
        for (name, result) in settings_plan.control_checks() {
            assert!(result.is_ok(), "the {name} failed its check: {result:?}");
        }
        eprintln!("button size {:#x}", overlay.button_size.clone().unwrap());
        // Discord's own dropdown and text field.
        let native = settings_plan.native();
        let select = native.select.clone().unwrap();
        eprintln!(
            "select: new {:#x} options {:#x} {:?} selected {:#x} into_any {:#x} size {:#x} on_change {:#x} child_any {:#x}",
            rva(select.new),
            rva(select.options),
            select.adding,
            rva(select.selected),
            rva(select.into_any),
            select.size,
            select.on_change,
            rva(select.child_any),
        );
        let (field, made, insert, get) = native.field.clone().unwrap();
        eprintln!(
            "field: new {:#x} id {:#x} placeholder {:#x} into_any {:#x} size {:#x} on_change {:#x}; state new {:#x} map {:#x} size {:#x} insert {:#x} get {:#x}",
            rva(field.new),
            rva(field.id),
            rva(field.placeholder),
            rva(field.into_any),
            field.size,
            field.on_change,
            rva(made.function),
            made.map,
            made.size,
            rva(insert),
            rva(get),
        );
        let long = native.long_select.clone().unwrap();
        eprintln!(
            "searchable select: new {:#x} options {:#x} {:?} selected {:#x} hints {:#x} {:#x} into_any {:#x} size {:#x} on_change {:#x}",
            rva(long.new),
            rva(long.options),
            long.adding,
            rva(long.selected),
            rva(long.hints[0]),
            rva(long.hints[1]),
            rva(long.into_any),
            long.size,
            long.on_change
        );
        eprintln!("field state placeholder: {:#x}", rva(native.hint.clone().unwrap()));
        let text = native.text.clone().unwrap();
        eprintln!(
            "text input: new {:#x} placeholder {:#x} into_any {:#x} size {:#x}",
            rva(text.new),
            rva(text.placeholder),
            rva(text.into_any),
            text.size
        );
        let (picker, made) = native.picker.clone().unwrap();
        eprintln!(
            "colour picker: new {:#x} into_any {:#x}; state new {:#x} map {:#x} size {:#x}",
            rva(picker.new),
            rva(picker.into_any),
            rva(made.function),
            made.map,
            made.size
        );
        let (slider, made) = native.slider.clone().unwrap();
        eprintln!(
            "slider: new {:#x} into_any {:#x}; state new {:#x} map {:#x} value {:#x} low {:#x} high {:#x} step {:#x}",
            rva(slider.new),
            rva(slider.into_any),
            rva(made.function),
            made.map,
            made.value,
            made.low,
            made.high,
            made.step
        );
        crate::composer::plan(
            &image,
            &sites.composer_render,
            &sites.composer_when_apps,
            &sites.composer_apps_closure,
            &sites.composer_references,
            &sites.composer_sticker_closure,
            &sites.composer_send_closure,
            &sites.composer_thread_send,
            &sites.composer_reply_mention,
            &sites.style_debug,
            div,
        )
        .unwrap();
        crate::window::refresh_token_offset(&image, sites.refresh_check.clone().unwrap()).unwrap();
        let send = crate::send::plan(
            &image,
            &sites.send_body,
            &sites.send_rest,
            &sites.send_executor,
            &sites.send_serializer,
        )
        .unwrap();
        let serializer = send.serializer().clone().unwrap();
        crate::reveal::plan(&image, &sites.markdown_parse, &sites.markdown_old).unwrap();
        let quests = crate::quests::plan(
            &image,
            &sites.quest_bar,
            &sites.bounty_bar,
            &sites.quest_home,
        )
        .unwrap();
        eprintln!("{}", quests.describe_home(image.base()));
        let translation = crate::translation::plan(
            &image,
            &sites.translation_menu,
            &sites.translation_content,
            &sites.translation_row,
            [&sites.menu_user, &sites.menu_channel, &sites.menu_guild, &sites.menu_role, &sites.menu_profile_role],
        )
        .unwrap();
        assert!(translation.menu_checks().into_iter().all(|available| available));
        let projection = crate::projection::plan(
            &image,
            &sites.translation_row,
            &sites.message_parse,
            &sites.message_drop,
            &sites.message_clone,
            &sites.arc_message_new,
            &sites.arc_prepared_new,
            &sites.viewer_content,
            true,
        )
        .unwrap();
        projection.viewer_check().expect("media viewer requested").unwrap();
        let editing = crate::editing::plan(&image, &sites.edit_text).unwrap();
        let spotify =
            crate::spotify::plan(&image, &sites.spotify_pause, &sites.spotify_premium).unwrap();
        let blocked_messages = crate::blocked_messages::plan(
            &image,
            &sites.blocked_spam_redaction,
            &sites.blocked_build_timeline,
            &sites.blocked_as_slices,
            &sites.blocked_timeline_tick,
            &sites.blocked_prepare_row,
            &sites.blocked_rel_type,
            &sites.blocked_is_ignored,
            &sites.blocked_update_read_state,
            &sites.blocked_update_last_msg,
            &sites.blocked_update_dm_unread,
            &sites.blocked_should_notify,
            &sites.blocked_should_sound,
            &sites.blocked_user_serialize,
            &sites.blocked_reply_quote,
            &sites.blocked_reply_call,
        )
        .unwrap();
        blocked_messages.reply_check().unwrap();
        blocked_messages.group_check().unwrap();
        eprintln!(
            "spotify: auto pause {:#x} premium {:#x}",
            rva(sites.spotify_pause.clone().unwrap()),
            rva(sites.spotify_premium.clone().unwrap())
        );
        eprintln!(
            "blocked_messages: timeline {:#x} slices {:#x} tick {:#x} read_state {:#x} sound {:#x}",
            rva(sites.blocked_build_timeline.clone().unwrap()),
            rva(sites.blocked_as_slices.clone().unwrap()),
            rva(sites.blocked_timeline_tick.clone().unwrap()),
            rva(sites.blocked_update_read_state.clone().unwrap()),
            rva(sites.blocked_should_sound.clone().unwrap()),
        );
        assert!(image.find_import("ole32.dll", "CoCreateInstance").is_some());
        assert!(image.find_import("shell32.dll", "DragQueryFileW").is_some());
        assert!(image.find_import("user32.dll", "GetClipboardData").is_some());
        // The offline test module never executes. Check the ABI validators
        // and that all detours can be installed on the located entries.
        unsafe {
            crate::quests::install(&image, quests).unwrap();
            crate::translation::install(&image, translation).unwrap();
            crate::projection::install(&image, projection).unwrap();
            crate::projection::viewer_status().unwrap().unwrap();
            crate::editing::install(&image, editing).unwrap();
            crate::spotify::install(&image, spotify).unwrap();
            crate::blocked_messages::install(&image, blocked_messages).unwrap();
        }
        eprintln!(
            "send gates: body {:#x} rest {:#x} serializer {:#x}",
            rva(sites.send_body.clone().unwrap()),
            rva(sites.send_rest.clone().unwrap()),
            rva(serializer)
        );
        eprintln!("editable text of a message: {:#x}", rva(editing));
        eprintln!("planning from sites: {:?}", start.elapsed());
        eprintln!(
            "section {:#x} page {:#x}; visibility entry {:#x} -> {:#x}",
            rva(section.function),
            section.page_offset,
            rva(visibility.entry),
            visibility.value
        );
        eprintln!(
            "location {:#x} div_new {:#x} flex {:#x} flex_col {:#x} child {:#x} into_any {:#x} \
             child_button {:#x} button_new {:#x} alloc {:#x}",
            rva(gpui.location),
            rva(gpui.div_new),
            rva(gpui.flex),
            rva(gpui.flex_col),
            rva(gpui.child),
            rva(gpui.into_any),
            rva(gpui.child_button),
            rva(gpui.button_new),
            rva(gpui.alloc)
        );
        eprintln!(
            "text_block {} switch new {:#x} row {} size {:#x} on_change {:#x}; heading {:#x} child {}",
            form(gpui.text_block),
            rva(gpui.switch_new),
            form(gpui.switch_row),
            gpui.switch_size,
            gpui.on_change,
            rva(gpui.heading),
            form(gpui.child_heading)
        );
        if let Some(leyline) = gpui.leyline {
            eprintln!(
                "leyline: El::new {:#x} into_any {:#x}; a Div's children {:#x} extend {:#x}",
                rva(leyline.el_new),
                rva(leyline.el_into_any),
                leyline.children,
                rva(leyline.extend)
            );
        }
        eprintln!(
            "div {:#x} interactivity {:#x} style {:#x} gap {:#x} button {:#x} variant {:#x}={} on_click {:#x}",
            gpui.div_size,
            gpui.interactivity,
            gpui.base_style,
            gpui.gap,
            gpui.button_size,
            gpui.button_variant,
            gpui.secondary_variant,
            gpui.on_click
        );
    }

    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::System::LibraryLoader::{DONT_RESOLVE_DLL_REFERENCES, LoadLibraryExW};
}
