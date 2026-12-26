//! Live Phoenix theme colour engine.
//!
//! Phoenix compiles its ~749 semantic design tokens into a flat `Colors`
//! struct (`[u32; N]` in `0xRRGGBBAA` order matching the sorted token names in
//! the embedded `themes.json`, followed by `saturation: f32`). Every theme
//! change flows through `resolve_palettes` (`ResolvedColorsSlot`), and
//! `update_saturation_inner(cx, &sat)` runs Phoenix's full propagation
//! pipeline (`resolve_palettes` → `set_global::<ManaTheme>` →
//! `sync_gpui_base_theme` → `WindowThemes::sync_with_global` →
//! `App::refresh_windows`) without equality early-returns.
//!
//! Post-hooking `resolve_palettes` (plus pre-hooking `set_global::<ManaTheme>`
//! for the initial boot palette) allocates a fresh `Arc<Colors>` via Phoenix's
//! allocator, applies `theme.json` overrides, and keeps Phoenix's original
//! base in `base_opt` so High Contrast, Saturation, Dark/Light/Midnight/Darker
//! and reverting to Discord's colours all work cleanly with zero per-frame
//! cost.

use crate::{
    code::{self, Value},
    settings::Anchors,
    sites::Site,
};
use iced_x86::{Code, Mnemonic, OpKind, Register};
use protoncord_hook::Image;
use serde::{Deserialize, de::IgnoredAny};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashMap},
    ffi::c_void,
    ops::Bound,
    sync::{
        Arc, LazyLock, Mutex, OnceLock, PoisonError, RwLock,
        atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering},
    },
};
use windows_sys::Win32::{
    Foundation::{HWND, LPARAM, LRESULT, WPARAM},
    UI::WindowsAndMessaging::{
        CallWindowProcW, GWLP_WNDPROC, PostMessageW, RegisterWindowMessageW, SetWindowLongPtrW,
        WNDPROC,
    },
};

pub(crate) const MANA_THEME_TYPE: &[u8] = b"mana_gpui::theme::ManaTheme";
pub(crate) const WINDOW_THEME_OWNERS: &[u8] = b"mana_gpui::window_theme::Owners";
pub(crate) const BUILTIN_THEME_PARSES: &[u8] = b"built-in theme file parses";

/// `ManaTheme.resolved_slot` (`ResolvedColorsSlot`) offset inside `ManaTheme`
/// (checked by [`theme_layout`]).
const MANA_THEME_SLOT_OFFSET: usize = 0x10;
/// `ArcInner<Colors>` header (`strong: usize`, `weak: usize`).
const ARC_HEADER_SIZE: usize = 0x10;

/// What a palette reference (a tag, then a pointer) points to: a `Colors`
/// for good, one inside an `ArcInner<BuiltInTheme>`, or an `ArcInner<Colors>`.
const STATIC_COLORS: u64 = 0;
const BUILTIN_COLORS: u64 = 1;
const OWN_COLORS: u64 = 2;
/// From 2.0.102220, an `Arc` of two palette references, which a part of the
/// interface is drawn with where the theme's colours are not a built-in
/// theme's: the theme's own, then the built-in theme's. Colours are read from
/// the first.
const LAYERED_COLORS: u64 = 3;

/// `active` and, where its tag is not -1, `base_opt` are palette references.
#[repr(C)]
struct ResolvedColorsSlot {
    active_tag: u64,
    active_ptr: usize,
    base_opt_tag: i64,
    base_opt_ptr: usize,
    mix_fn: usize,
    mix_data: u64,
}

type ResolvePalettesFn =
    unsafe extern "C" fn(*mut ResolvedColorsSlot, *const c_void) -> *mut ResolvedColorsSlot;
type SetGlobalFn = unsafe extern "C" fn(*mut c_void, *mut c_void);
type DropSlotFn = unsafe extern "C" fn(*mut ResolvedColorsSlot);
type TryGlobalFn = unsafe extern "C" fn(*const c_void) -> *const u8;
type UpdateSatFn = unsafe extern "C" fn(*mut c_void, *const f32);
type RefreshWindowsFn = unsafe extern "C" fn(*mut c_void);
type FinishUpdateFn = unsafe extern "C" fn(*mut c_void);
type RustAllocFn = unsafe extern "C" fn(usize, usize) -> *mut u8;

struct State {
    resolve_orig: ResolvePalettesFn,
    set_global_orig: SetGlobalFn,
    drop_slot: DropSlotFn,
    try_global: TryGlobalFn,
    update_sat: UpdateSatFn,
    refresh_windows: Option<RefreshWindowsFn>,
    finish_update: Option<(FinishUpdateFn, usize)>,
    rust_alloc: RustAllocFn,
    /// Where `ManaTheme.saturation` (`f32`) is.
    theme_saturation: usize,
    colors_size: usize,
    arc_inner_size: usize,
    /// Where an `ArcInner<BuiltInTheme>` has its `Colors`.
    builtin_colors: usize,
    token_offsets: BTreeMap<String, usize>,
    /// The themes built into Phoenix, as the JSON it reads them from.
    themes: &'static [u8],
    /// Their colours, by theme ID (`dark`, `light`, ...), once one is asked
    /// for.
    builtins: OnceLock<BTreeMap<String, BTreeMap<String, u32>>>,
}

// SAFETY: immutable after startup install; holds only Phoenix function pointers and static layout metadata.
unsafe impl Send for State {}
unsafe impl Sync for State {}

#[derive(Default)]
struct ActivePalette {
    /// Raw token-name → `0xRRGGBBAA` map (preserved so themes set before or
    /// after install compile cleanly against `token_offsets`).
    tokens: BTreeMap<String, u32>,
    /// Pre-resolved `(byte_offset, 0xRRGGBBAA)` pairs ready for the detour.
    compiled: Arc<Vec<(usize, u32)>>,
}

struct WrappedRecord {
    /// SHA-256 of the themed `Colors` bytes we wrote (guards against ABA heap
    /// address reuse by Phoenix's allocator).
    themed_digest: [u8; 32],
    /// Exact un-overridden `Colors` bytes before our theme was applied.
    pristine: Vec<u8>,
}

static STATE: OnceLock<State> = OnceLock::new();
static ACTIVE: RwLock<Option<ActivePalette>> = RwLock::new(None);
static REAPPLYING: AtomicBool = AtomicBool::new(false);
static REFRESHING: AtomicBool = AtomicBool::new(false);
/// Maps each `ArcInner<Colors>` pointer we allocated with theme overrides to
/// `(themed_digest, pristine_base)` so `update_saturation_inner` /
/// `WindowThemes::sync_with_global` / scoped themes always switch cleanly and
/// revert to Discord's exact original colours without stacking or ABA issues.
static WRAPPED: LazyLock<Mutex<HashMap<usize, WrappedRecord>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
const MAX_WRAPPED_RECORDS: usize = 128;

pub(crate) struct FoundSites {
    pub(crate) init: Site,
    pub(crate) sync: Site,
    pub(crate) update_sat: Site,
    /// All the colour lookup candidates, not just the first one that
    /// agreed. Their token offsets must still be checked on each launch.
    pub(crate) lookups: Vec<usize>,
}

fn unique(mut found: Vec<usize>, what: &str) -> Site {
    found.sort_unstable();
    found.dedup();
    match found[..] {
        [one] => Ok(one),
        [] => Err(format!("this Phoenix build has no known {what}")),
        _ => Err(format!("{what}: {} candidates", found.len())),
    }
}

/// Locates the three anchor functions for the theme engine in a full image scan.
pub(crate) fn find_sites(anchors: &Anchors) -> FoundSites {
    let init = unique(
        anchors.functions_loading(BUILTIN_THEME_PARSES),
        "built-in theme initializer",
    );
    let sync = find_sync_with_global(anchors);
    let update_sat = sync
        .as_ref()
        .map_err(Clone::clone)
        .and_then(|&sync_fn| find_update_sat(anchors.image, sync_fn));
    // Keep the full-image part of token validation in the discovery pass,
    // while the shared search index is available.
    let lookups = init.as_ref().ok().and_then(|&address| {
        let offsets = embedded_themes(anchors.image, address).and_then(token_offsets).ok()?;
        let first = offsets.keys().next()?;
        Some(token_lookups(anchors.image, first))
    }).unwrap_or_default();
    FoundSites { init, sync, update_sat, lookups }
}

fn find_sync_with_global(anchors: &Anchors) -> Site {
    let global = unique(
        anchors.functions_loading(MANA_THEME_TYPE),
        "ManaTheme global getter",
    )?;
    let matches: Vec<usize> = anchors
        .functions_loading(WINDOW_THEME_OWNERS)
        .into_iter()
        .filter(|&func| {
            code::call_targets(anchors.image, func)
                .is_some_and(|targets| targets.contains(&global))
        })
        .collect();
    unique(matches, "WindowThemes::sync_with_global")
}

/// Where `body` reads the `f32` its second argument points to (`movss
/// xmm0, dword ptr [reg]`), as `update_saturation_inner(cx, &saturation)`
/// does. Which register keeps the argument is up to the compiler: `rdi`
/// until 2.0.102196, `r14` in 2.0.102201.
fn saturation_reads(body: &[iced_x86::Instruction]) -> Vec<usize> {
    body.iter()
        .enumerate()
        .filter(|(at, ins)| {
            ins.code() == Code::Movss_xmm_xmmm32
                && ins.op0_register() == Register::XMM0
                && ins.op1_kind() == OpKind::Memory
                && ins.memory_base().is_gpr64()
                && ins.memory_index() == Register::None
                && ins.memory_displacement64() == 0
                && code::argument_in(body, *at, ins.memory_base()) == Some(Register::RDX)
        })
        .map(|(at, _)| at)
        .collect()
}

/// What the host needs to know of `ManaTheme`, which grows now and then:
/// 0xC0 bytes with the saturation at 0xA8 until 2.0.102196, 0xC8 and 0xB0
/// in 2.0.102201.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ThemeLayout {
    size: usize,
    saturation: usize,
}

/// The layout of the `ManaTheme` that `update_saturation_inner` changes in
/// its frame. `copy` is its last copy of that theme, whose length is the
/// size; the new saturation is stored in it as soon as it is read; and
/// `drop_slot` is given its `ResolvedColorsSlot` once `resolve_palettes` has
/// read the theme, which must be where the host reads it.
fn theme_layout(
    body: &[iced_x86::Instruction],
    copy: &code::Call,
    resolve_palettes: usize,
    drop_slot: usize,
) -> Option<ThemeLayout> {
    let (Value::Frame(base, theme), Value::Immediate(size)) = (copy.args[1], copy.args[2]) else { return None };
    let size = usize::try_from(size).ok()?;
    let mut saturation = None;
    for read in saturation_reads(body) {
        let stored = body[read + 1..].iter().take(4).find(|ins| {
            ins.code() == Code::Movss_xmmm32_xmm && ins.op1_register() == Register::XMM0 && ins.op0_kind() == OpKind::Memory
        })?;
        if stored.memory_base() != base || stored.memory_index() != Register::None {
            return None;
        }
        let offset = usize::try_from(stored.memory_displacement64() as i64 - theme).ok()?;
        if *saturation.get_or_insert(offset) != offset {
            return None;
        }
    }
    let saturation = saturation?;
    let slots: Vec<i64> = code::calls_with_frame_aliases(body)
        .windows(2)
        .filter(|pair| {
            pair[0].target == resolve_palettes && pair[0].args[1] == Value::Frame(base, theme) && pair[1].target == drop_slot
        })
        .filter_map(|pair| match pair[1].args[0] {
            Value::Frame(register, slot) if register == base => Some(slot - theme),
            _ => None,
        })
        .collect();
    let slot_end = MANA_THEME_SLOT_OFFSET + size_of::<ResolvedColorsSlot>();
    (!slots.is_empty()
        && slots.iter().all(|&slot| slot == MANA_THEME_SLOT_OFFSET as i64)
        && saturation >= slot_end
        && saturation % 4 == 0
        && saturation + 4 <= size)
        .then_some(ThemeLayout { size, saturation })
}

fn find_update_sat(image: &Image, sync_fn: usize) -> Site {
    let mut callers: Vec<usize> = image
        .call_references(&[sync_fn])
        .into_iter()
        .filter_map(|(_, site)| image.function(site).map(|(start, _)| start))
        .collect();
    callers.sort_unstable();
    callers.dedup();
    let matches: Vec<usize> = callers
        .into_iter()
        .filter(|&func| code::function(image, func).is_some_and(|body| !saturation_reads(&body).is_empty()))
        .collect();
    unique(matches, "ManaTheme update_saturation_inner")
}

pub(crate) struct Plan {
    resolve_palettes: usize,
    set_global: usize,
    drop_slot: usize,
    try_global: usize,
    update_sat: usize,
    refresh_windows: Option<usize>,
    finish_update: Option<(usize, usize)>,
    rust_alloc: usize,
    theme: ThemeLayout,
    colors_size: usize,
    arc_inner_size: usize,
    builtin_colors: usize,
    token_offsets: BTreeMap<String, usize>,
    /// Where the themes built into Phoenix are, and how long they are.
    themes: (usize, usize),
}

/// Validates cached sites and resolves every function pointer and token offset
/// dynamically from Phoenix's embedded `themes.json`.
pub(crate) fn plan(
    image: &Image,
    init_site: &Site,
    sync_site: &Site,
    update_sat_site: &Site,
    lookups: &[usize],
) -> Result<Plan, String> {
    let init_fn = init_site.clone()?;
    let sync_fn = sync_site.clone()?;
    let update_sat = update_sat_site.clone()?;

    // 1. Parse token names from the embedded themes JSON in `builtin_themes_init`.
    if code::loads_text(image, init_fn, BUILTIN_THEME_PARSES).is_none() {
        return Err("built-in theme initializer changed".into());
    }
    let themes = embedded_themes(image, init_fn)?;
    let token_offsets = token_offsets(themes)?;
    // Phoenix's own lookup of a token by name says where each one is; the
    // themes ProtonnCord writes go there, so every one must agree.
    verify_token_offsets(image, &token_offsets, lookups)?;
    let tokens_size = token_offsets.len().checked_mul(4).ok_or("token table size overflow")?;

    // 2. Validate `update_saturation_inner` and resolve the pipeline functions.
    let body = code::function(image, update_sat).ok_or("update_saturation_inner is unmapped")?;
    if saturation_reads(&body).is_empty() {
        return Err("update_saturation_inner changed".into());
    }
    let calls = code::calls(&body);
    let sync_idx = calls
        .iter()
        .position(|call| call.target == sync_fn)
        .ok_or("update_saturation_inner no longer calls WindowThemes::sync_with_global")?;
    // Found by what each call is given rather than by index: 2208 makes a
    // call before the first and another just before the sync that 2498
    // does not. The first call with an output in the frame reads the
    // global's slot; `try_global` follows it.
    let layout = || "update_saturation_inner call layout changed".to_owned();
    let first_out = calls
        .iter()
        .position(|call| matches!(call.args[0], Value::Frame(..)))
        .ok_or_else(layout)?;
    let try_global = calls.get(first_out + 1).ok_or_else(layout)?.target;
    // The new `ManaTheme` is copied within the frame last of all before
    // `set_global` takes it.
    let copy = calls[..sync_idx]
        .iter()
        .rposition(|call| matches!((call.args[1], call.args[2]), (Value::Frame(..), Value::Immediate(_))))
        .ok_or_else(layout)?;
    let set_global = calls.get(copy + 1).filter(|_| copy + 1 < sync_idx).ok_or_else(layout)?.target;
    // `resolve_palettes` writes the copied value's palettes, then the old
    // slot is dropped.
    let resolve = calls[..copy]
        .iter()
        .rposition(|call| matches!(call.args[0], Value::Frame(..)) && call.args[1] == calls[copy].args[1])
        .ok_or_else(layout)?;
    let resolve_palettes = calls[resolve].target;
    let drop_slot = calls.get(resolve + 1).ok_or_else(layout)?.target;
    let theme = theme_layout(&body, &calls[copy], resolve_palettes, drop_slot).ok_or("ManaTheme's layout changed")?;

    // 3. Locate `__rust_alloc` inside `App::set_global::<ManaTheme>`, which
    //    boxes the theme: its size again, 8-byte aligned.
    let set_global_body = code::function(image, set_global).ok_or("set_global is unmapped")?;
    // 2208 calls it directly; 2498 calls an `alloc(align, size)` helper.
    let rust_alloc = code::calls(&set_global_body)
        .into_iter()
        .find_map(|call| match call.args {
            [Value::Immediate(size), Value::Immediate(8), ..] if size == theme.size as u64 => Some(call.target),
            [Value::Immediate(8), Value::Immediate(size), ..] if size == theme.size as u64 => {
                crate::settings::rust_alloc_in(image, call.target)
            }
            _ => None,
        })
        .ok_or("cannot locate Phoenix __rust_alloc in set_global::<ManaTheme>")?;

    // 4. `ArcInner<Colors>`'s size, as `drop_resolved_slot` frees it: the
    //    tokens, then the struct's own fields after them (one until
    //    2.0.100863, two since 2.0.101321). ProtonnCord allocates the
    //    colours it hands Phoenix at this size, as Phoenix frees them.
    let arc_inner_size = arc_inner_size(image, drop_slot, tokens_size)?;
    let colors_size = arc_inner_size - ARC_HEADER_SIZE;
    let builtin_colors = builtin_colors(image, resolve_palettes)
        .filter(|&offset| builtin_theme_freed(image, drop_slot, offset, colors_size))
        .ok_or("where a built-in theme has its colours was not found")?;

    // 5. Locate `gpui::App::refresh_windows(&mut App)` from the app-wide redraw
    //    call right after `WindowThemes::sync_with_global`, and its sibling
    //    `gpui::App::finish_update(&mut App)` + `flushing_depth` offset.
    let refresh_windows = find_refresh_windows(image, &calls[sync_idx + 1..]);
    let finish_update = refresh_windows.and_then(|addr| find_finish_update(image, addr));

    Ok(Plan {
        resolve_palettes,
        set_global,
        drop_slot,
        try_global,
        update_sat,
        refresh_windows,
        finish_update,
        rust_alloc,
        theme,
        colors_size,
        arc_inner_size,
        builtin_colors,
        token_offsets,
        themes: (themes.as_ptr() as usize, themes.len()),
    })
}

/// Locates `gpui::App::finish_update(&mut App)` and its `flushing_depth`
/// field offset near `refresh_windows` in the `gpui::app` compilation unit:
/// `push rsi; sub rsp, 0x20; mov rsi, rcx; mov rax, [rcx + off]; cmp rax, 1;
/// jne +disp8; mov rcx, rsi; call flush_effects`.
fn find_finish_update(image: &Image, refresh_windows: usize) -> Option<(usize, usize)> {
    const WINDOW: usize = 0x40000;
    const PREFIX: &[u8] = &[0x56, 0x48, 0x83, 0xec, 0x20, 0x48, 0x89, 0xce, 0x48, 0x8b, 0x81];
    let start = refresh_windows.saturating_sub(WINDOW);
    let mut found = Vec::new();
    let mut cursor = start;
    let end = refresh_windows.saturating_add(WINDOW);
    while cursor < end {
        let len = (end - cursor).min(0x4000);
        let Some(bytes) = image.read(cursor, len) else {
            cursor += 0x1000;
            continue;
        };
        let mut i = 0;
        while i + 26 <= bytes.len() {
            if bytes[i..].starts_with(PREFIX)
                && bytes[i + 15..i + 20] == [0x48, 0x83, 0xf8, 0x01, 0x75]
                && bytes[i + 21..i + 25] == [0x48, 0x89, 0xf1, 0xe8]
            {
                let depth_offset = u32::from_le_bytes(bytes[i + 11..i + 15].try_into().unwrap()) as usize;
                let func = cursor + i;
                if image.function(func).is_some_and(|(fn_start, _)| fn_start == func) {
                    found.push((func, depth_offset));
                }
            }
            i += 1;
        }
        cursor += len.saturating_sub(32).max(1);
    }
    found.sort_unstable();
    found.dedup();
    (found.len() == 1).then(|| found[0])
}

/// Whether `target` is `gpui::App::refresh_windows(&mut App)`: pushes the
/// 64-byte `Effect::RefreshWindows` (discriminant `2`) onto `cx.pending_effects`.
fn is_app_refresh_windows(image: &Image, target: usize) -> bool {
    let Some(body) = code::function(image, target) else {
        return false;
    };
    if body.len() > 80 {
        return false;
    }
    let writes_effect_tag = body.iter().any(|ins| {
        ins.code() == Code::Mov_rm16_imm16
            && ins.op0_kind() == OpKind::Memory
            && ins.memory_base() == Register::RBP
            && ins.immediate16() == 2
    });
    let scales_effect_slot = body.iter().any(|ins| {
        ins.mnemonic() == Mnemonic::Shl && ins.op_count() >= 2 && ins.immediate(1) == 6
    });
    writes_effect_tag && scales_effect_slot
}

fn find_refresh_windows(image: &Image, after_sync: &[code::Call]) -> Option<usize> {
    for call in after_sync.iter().take(4) {
        if is_app_refresh_windows(image, call.target) {
            return Some(call.target);
        }
        if let Some(helper_body) = code::function(image, call.target) {
            for inner in code::calls(&helper_body) {
                if is_app_refresh_windows(image, inner.target) {
                    return Some(inner.target);
                }
            }
        }
    }
    None
}

/// The themes JSON built into Phoenix, from its initializer's first call to
/// parse it.
fn embedded_themes(image: &Image, init_fn: usize) -> Result<&[u8], String> {
    let body = code::function(image, init_fn).ok_or("built-in theme initializer is unmapped")?;
    let (json_ptr, json_len) = code::calls(&body)
        .into_iter()
        .find_map(|call| match (call.args[1], call.args[2]) {
            (Value::Static(ptr), Value::Immediate(len))
                if len >= 4096 && image.read(ptr, 1) == Some(b"{") =>
            {
                Some((ptr, len))
            }
            _ => None,
        })
        .ok_or("cannot locate embedded themes JSON slice")?;
    let len = usize::try_from(json_len).map_err(|_| "embedded themes JSON length invalid")?;
    image.read(json_ptr, len).ok_or_else(|| "embedded themes JSON is unmapped".to_owned())
}

/// The first element of an array; the others are only read past.
struct First<T>(Option<T>);

impl<'de, T: Deserialize<'de>> Deserialize<'de> for First<T> {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Elements<T>(std::marker::PhantomData<T>);
        impl<'de, T: Deserialize<'de>> serde::de::Visitor<'de> for Elements<T> {
            type Value = First<T>;

            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("an array")
            }

            fn visit_seq<A: serde::de::SeqAccess<'de>>(self, mut elements: A) -> Result<First<T>, A::Error> {
                let first = elements.next_element()?;
                while elements.next_element::<IgnoredAny>()?.is_some() {}
                Ok(First(first))
            }
        }
        deserializer.deserialize_seq(Elements(std::marker::PhantomData))
    }
}

/// Each token's byte offset in `Colors`: they are laid out by name.
fn token_offsets(themes: &[u8]) -> Result<BTreeMap<String, usize>, String> {
    #[derive(Deserialize)]
    struct Themes {
        themes: First<Theme>,
    }
    #[derive(Deserialize)]
    struct Theme {
        colors: BTreeMap<String, IgnoredAny>,
    }
    let themes: Themes = serde_json::from_slice(themes).map_err(|e| format!("cannot parse embedded themes JSON: {e}"))?;
    let colors = themes.themes.0.ok_or("embedded themes JSON has no themes")?.colors;
    if colors.len() < 100 {
        return Err(format!("unexpected embedded token count: {}", colors.len()));
    }
    Ok(colors.into_keys().enumerate().map(|(index, name)| (name, index * 4)).collect())
}

/// The colours of each of Phoenix's own themes. One without all `tokens` of
/// them is not offered as a base.
fn builtin_colours(themes: &[u8], tokens: usize) -> BTreeMap<String, BTreeMap<String, u32>> {
    #[derive(Deserialize)]
    struct Themes {
        themes: Vec<serde_json::Value>,
    }
    let Ok(root) = serde_json::from_slice::<Themes>(themes) else { return BTreeMap::new() };
    root.themes
        .iter()
        .filter_map(|theme| {
            let id = theme.get("id")?.as_str()?;
            let colors: BTreeMap<String, u32> = theme
                .get("colors")?
                .as_object()?
                .iter()
                .filter_map(|(token, value)| Some((token.clone(), crate::theme::parse_color(value.as_str()?)?)))
                .collect();
            (colors.len() == tokens).then(|| (id.to_owned(), colors))
        })
        .collect()
}

/// Where an `ArcInner<BuiltInTheme>` has its `Colors`, from a palette
/// reference dereference in `body`: `cmp tag, 1|2; jne|je other` with
/// `add pointer, 0x10` on the `OWN_COLORS` arm and `add pointer, offset` on
/// the `BUILTIN_COLORS` arm, whether the other arm sits right after a `jmp`
/// (until 2.0.102223) or further on in the function (from 2.0.102228).
/// 0x40 until 2.0.100863, 0x70 since 2.0.101321.
fn builtin_colors_in(body: &[iced_x86::Instruction]) -> Option<usize> {
    let added = |ins: &iced_x86::Instruction| -> Option<(Register, usize)> {
        (matches!(ins.code(), Code::Add_rm64_imm8 | Code::Add_rm64_imm32)
            && ins.op0_kind() == OpKind::Register)
            .then(|| usize::try_from(ins.immediate(1) as i64).ok().map(|offset| (ins.op0_register(), offset)))?
    };
    let mut found = body.windows(3).filter_map(|window| {
        let [tag, branch, fallthrough] = window else { return None };
        if !matches!(tag.code(), Code::Cmp_rm32_imm8 | Code::Cmp_rm64_imm8)
            || tag.op0_kind() != OpKind::Register
        {
            return None;
        }
        let compared = tag.immediate(1);
        if compared != OWN_COLORS && compared != BUILTIN_COLORS {
            return None;
        }
        let equal_falls = match branch.mnemonic() {
            Mnemonic::Jne => true,
            Mnemonic::Je => false,
            _ => return None,
        };
        let target_idx = body.binary_search_by_key(&branch.near_branch_target(), iced_x86::Instruction::ip).ok()?;
        let target = &body[target_idx];
        let (own, builtin) = if (compared == OWN_COLORS) == equal_falls {
            (fallthrough, target)
        } else {
            (target, fallthrough)
        };
        let ((pointer, ARC_HEADER_SIZE), (same, offset)) = (added(own)?, added(builtin)?) else { return None };
        (pointer == same && offset > ARC_HEADER_SIZE && offset % 8 == 0 && offset <= 0x200).then_some(offset)
    });
    let offset = found.next()?;
    found.all(|other| other == offset).then_some(offset)
}

/// Reads where an `ArcInner<BuiltInTheme>` has its `Colors` from
/// `resolve_palettes`, or if it no longer dereferences a reference inline,
/// from the direct callees that do (all of which must agree).
fn builtin_colors(image: &Image, resolve_palettes: usize) -> Option<usize> {
    let body = code::function(image, resolve_palettes)?;
    if let Some(offset) = builtin_colors_in(&body) {
        return Some(offset);
    }
    let mut targets: Vec<usize> = code::calls(&body).into_iter().map(|call| call.target).collect();
    targets.sort_unstable();
    targets.dedup();
    let mut found = targets
        .into_iter()
        .filter_map(|target| code::function(image, target).and_then(|callee| builtin_colors_in(&callee)));
    let offset = found.next()?;
    found.all(|other| other == offset).then_some(offset)
}

/// Whether `drop_slot` frees an `ArcInner<BuiltInTheme>` at a size that
/// holds its `Colors` at `builtin_colors` with little after them.
fn builtin_theme_freed(image: &Image, drop_slot: usize, builtin_colors: usize, colors_size: usize) -> bool {
    let Some(end) = builtin_colors.checked_add(colors_size) else { return false };
    let Some(body) = code::function(image, drop_slot) else { return false };
    body.iter()
        .filter(|ins| matches!(ins.mnemonic(), Mnemonic::Call | Mnemonic::Jmp) && ins.op0_kind() == OpKind::NearBranch64)
        .filter_map(|ins| code::function(image, ins.near_branch64() as usize))
        .any(|callee| {
            callee.iter().any(|ins| {
                ins.code() == Code::Mov_r32_imm32
                    && ins.op0_register() == Register::EDX
                    && (end..end + MOST_TRAILING).contains(&(ins.immediate(1) as usize))
            })
        })
}

/// The most bytes of `Colors`' own fields after its tokens.
const MOST_TRAILING: usize = 0x40;

/// The size `drop_slot` frees an `ArcInner<Colors>` at (`mov edx, size; mov
/// r8d, 8` in one of its callees), checked to hold `tokens_size` bytes of
/// tokens and a few fields after them.
fn arc_inner_size(image: &Image, drop_slot: usize, tokens_size: usize) -> Result<usize, String> {
    let body = code::function(image, drop_slot).ok_or("drop_resolved_slot is unmapped")?;
    let mut targets: Vec<usize> = body
        .iter()
        .filter(|ins| {
            matches!(ins.mnemonic(), Mnemonic::Call | Mnemonic::Jmp)
                && ins.op0_kind() == OpKind::NearBranch64
        })
        .map(|ins| ins.near_branch64() as usize)
        .filter(|&target| target != drop_slot)
        .collect();
    targets.sort_unstable();
    targets.dedup();
    let fits = ARC_HEADER_SIZE + tokens_size + 4..=ARC_HEADER_SIZE + tokens_size + MOST_TRAILING;
    let mut sizes: Vec<usize> = targets
        .into_iter()
        .filter_map(|target| {
            let bytes = image.read(target, 48)?;
            let insns: Vec<_> = code::instructions(bytes, target).collect();
            let aligned = insns.iter().any(|ins| {
                ins.code() == Code::Mov_r32_imm32 && ins.op0_register() == Register::R8D && ins.immediate(1) == 8
            });
            aligned.then(|| {
                insns
                    .iter()
                    .filter(|ins| ins.code() == Code::Mov_r32_imm32 && ins.op0_register() == Register::EDX)
                    .map(|ins| ins.immediate(1) as usize)
                    .find(|size| fits.contains(size))
            })?
        })
        .collect();
    sizes.sort_unstable();
    sizes.dedup();
    match sizes[..] {
        [size] => Ok(size),
        [] => Err(format!(
            "ArcInner<Colors> is not freed at a size that holds its {} tokens",
            tokens_size / 4
        )),
        _ => Err("ArcInner<Colors> is freed at several sizes".into()),
    }
}

fn token_lookups(image: &Image, first: &str) -> Vec<usize> {
    let names = image.find_data_all(&[first.as_bytes()]).pop().unwrap_or_default();
    let mut functions: Vec<usize> = image
        .lea_references(&names)
        .into_iter()
        .filter_map(|(_, site)| image.function(site).map(|(start, _)| start))
        .collect();
    functions.sort_unstable();
    functions.dedup();
    functions
}

/// Checks each token's offset against Phoenix's lookup of a `Colors` field
/// by its name: `lea r8, [name]; mov r9d, len; ...; add rsi, offset` (or
/// `sub rsi, -offset`) for each, the first at 0, until 2.0.101321; since
/// 2.0.101652 a `match` on the name's length and bytes (see
/// [`checked_in_match`]). Every token read there must agree, and at least
/// half must be read: one that agrees has as many tokens laid out before it
/// as sort before it, which leaves the ones between two of them their places
/// too. How many can be read is up to how the compiler spells each
/// comparison (681 of 752 in 2.0.101989), and is no reason to go without
/// themes.
fn verify_token_offsets(image: &Image, offsets: &BTreeMap<String, usize>, functions: &[usize]) -> Result<usize, String> {
    let (first, _) = offsets.iter().next().ok_or("no colour tokens")?;
    let mut best = 0;
    for &function in functions {
        let body = code::function(image, function).ok_or("colour lookup is unmapped")?;
        if !body.iter().any(|ins| {
            ins.code() == Code::Lea_r64_m && ins.is_ip_rel_memory_operand()
                && image.read(ins.ip_rel_memory_address() as usize, first.len()) == Some(first.as_bytes())
        }) {
            return Err("colour lookup changed".into());
        }
        let mut checked = 0;
        for (at, load) in body.iter().enumerate() {
            if load.code() != Code::Lea_r64_m || !load.is_ip_rel_memory_operand() {
                continue;
            }
            let Some(length) = body.get(at + 1).filter(|ins| {
                ins.code() == Code::Mov_r32_imm32 && ins.op0_register() == Register::R9D
            }) else {
                continue;
            };
            let Some(name) = image
                .read(load.ip_rel_memory_address() as usize, length.immediate32() as usize)
                .and_then(|bytes| std::str::from_utf8(bytes).ok())
            else {
                continue;
            };
            let Some(&expected) = offsets.get(name) else { continue };
            let found = body[at + 2..]
                .iter()
                .take(10)
                .take_while(|ins| ins.mnemonic() != Mnemonic::Jmp)
                .find_map(|ins| match (ins.mnemonic(), ins.op1_kind()) {
                    (Mnemonic::Add, OpKind::Immediate8to64 | OpKind::Immediate32to64) => Some(ins.immediate(1) as i64),
                    (Mnemonic::Sub, OpKind::Immediate8to64 | OpKind::Immediate32to64) => Some(-(ins.immediate(1) as i64)),
                    _ => None,
                })
                .or((name == first).then_some(0));
            let Some(found) = found else { continue };
            if found != expected as i64 {
                return Err(format!("colour token {name} is at {found:#x}, not {expected:#x}"));
            }
            checked += 1;
        }
        best = best.max(checked).max(checked_in_match(image, &body, offsets)?);
    }
    if best * 2 < offsets.len() {
        return Err(format!("colour tokens' offsets could not be checked ({best} of {})", offsets.len()));
    }
    Ok(best)
}

/// What a straight walk knows a register holds while a name is compared.
#[derive(Clone, Copy)]
enum Held {
    /// A constant, in its bytes.
    Bytes([u8; 16]),
    /// `len` bytes of the name, from `at`.
    Name { at: i64, len: usize },
}

/// What each register holds at a point of a straight walk. It is seldom
/// more than a few, so a list is quicker than a map.
#[derive(Default)]
struct Registers(Vec<(Register, Held)>);

impl Registers {
    fn get(&self, register: Register) -> Option<Held> {
        self.0.iter().find(|(held, _)| *held == register).map(|&(_, value)| value)
    }

    fn forget(&mut self, register: Register) {
        self.0.retain(|(held, _)| *held != register);
    }

    fn set(&mut self, register: Register, value: Held) {
        self.forget(register);
        self.0.push((register, value));
    }

    /// A call keeps only what its callee must restore.
    fn call(&mut self) {
        self.0.retain(|(register, _)| {
            !matches!(
                register,
                Register::RAX | Register::RCX | Register::RDX | Register::R8 | Register::R9 | Register::R10 | Register::R11
            ) && !(Register::ZMM0..=Register::ZMM5).contains(register)
        });
    }
}

/// The bytes of a name that comparisons have fixed so far. Every read of it
/// starts below 128 ([`name_operand`]) and is 16 bytes at most.
struct Compared {
    bytes: [Option<u8>; 144],
    len: usize,
    /// Two comparisons asked for different bytes in one place.
    clash: bool,
}

impl Compared {
    const NONE: Self = Self { bytes: [None; 144], len: 0, clash: false };

    fn add(&mut self, at: i64, bytes: &[u8]) {
        for (at, &byte) in (at as usize..).zip(bytes) {
            self.clash |= self.bytes[at].replace(byte).is_some_and(|before| before != byte);
            self.len = self.len.max(at + 1);
        }
    }

    /// The name, if every byte up to its last known one is known.
    fn name(&self) -> Option<String> {
        let bytes = self.bytes[..self.len].iter().copied().collect::<Option<Vec<u8>>>()?;
        String::from_utf8(bytes).ok().filter(|_| !self.clash && self.len != 0)
    }
}

/// `[base + disp]` with a base other than the stack, the frame or `rip`:
/// where the name being looked up is read.
fn name_operand(instruction: &iced_x86::Instruction, operand: u32) -> Option<(i64, usize)> {
    (instruction.op_kind(operand) == OpKind::Memory
        && !matches!(instruction.memory_base(), Register::None | Register::RIP | Register::RSP | Register::RBP)
        && instruction.memory_index() == Register::None)
        .then(|| (instruction.memory_displacement64() as i64, instruction.memory_size().size()))
        .filter(|&(at, len)| (0..128).contains(&at) && (1..=16).contains(&len))
}

fn immediate_bytes(value: u64) -> [u8; 16] {
    let mut bytes = [0; 16];
    bytes[..8].copy_from_slice(&value.to_le_bytes());
    bytes
}

/// The token `bytes` start with, if they start with only one.
fn only_token_starting<'a>(offsets: &'a BTreeMap<String, usize>, bytes: &[u8]) -> Option<&'a str> {
    let text = std::str::from_utf8(bytes).unwrap_or_else(|end| std::str::from_utf8(&bytes[..end.valid_up_to()]).unwrap_or_default());
    // Whatever `text` starts with sorts before it, and so does whatever
    // the part it shares with the token before it starts with.
    let mut rest = Bound::Included(text);
    let mut only = None;
    while let Some((token, _)) = offsets.range::<str, _>((Bound::Unbounded, rest)).next_back() {
        let shared = token.bytes().zip(text.bytes()).take_while(|(one, other)| one == other).count();
        rest = if shared < token.len() {
            // Tokens are plain ASCII, so any length of one ends a character.
            match text.get(..shared) {
                None | Some("") => break,
                Some(shared) => Bound::Included(shared),
            }
        } else if only.replace(token.as_str()).is_none() {
            Bound::Excluded(token)
        } else {
            return None;
        };
    }
    only
}

/// Checks token offsets in Phoenix's colour lookup as 2.0.101652 compiles
/// it: a `match` on the name, its arms each `add r, offset; jmp exit` (the
/// first token's straight to the exit, at 0), reached when the name equals
/// the arm's. Names are compared by `memcmp` with a literal, by SSE
/// `pcmpeqb` with 16-byte constants or by 8-byte `xor`s and `cmp`s; the
/// name is put together from what each comparison tests at each position
/// of it. Comparisons whose name cannot be read whole are skipped, as are
/// literals that more than one token starts with when the length is not
/// given. Returns how many tokens agreed; any that disagree is an error.
fn checked_in_match(
    image: &Image,
    body: &[iced_x86::Instruction],
    offsets: &BTreeMap<String, usize>,
) -> Result<usize, String> {
    use iced_x86::{FlowControl, InstructionInfoFactory};
    // The exit: where most `add r, imm; jmp exit` arms go.
    let mut exits: HashMap<u64, usize> = HashMap::new();
    for pair in body.windows(2) {
        if matches!(pair[0].mnemonic(), Mnemonic::Add | Mnemonic::Sub)
            && pair[0].op0_kind() == OpKind::Register
            && matches!(pair[0].op1_kind(), OpKind::Immediate8to64 | OpKind::Immediate32to64)
            && pair[1].mnemonic() == Mnemonic::Jmp
            && pair[1].op0_kind() == OpKind::NearBranch64
        {
            *exits.entry(pair[1].near_branch64()).or_default() += 1;
        }
    }
    let Some((&exit, _)) = exits.iter().max_by_key(|&(_, count)| count) else { return Ok(0) };
    let index = |ip: u64| body.binary_search_by_key(&ip, iced_x86::Instruction::ip).ok();
    // The offset the arm at `ip` adds: register moves, then the add.
    let offset_at = |ip: u64| -> Option<i64> {
        let start = index(ip)?;
        for at in start..(start + 4).min(body.len()) {
            let instruction = &body[at];
            if instruction.ip() == exit {
                return Some(0);
            }
            match instruction.mnemonic() {
                Mnemonic::Mov if instruction.op0_kind() == OpKind::Register => continue,
                Mnemonic::Add | Mnemonic::Sub
                    if instruction.op0_kind() == OpKind::Register
                        && matches!(instruction.op1_kind(), OpKind::Immediate8to64 | OpKind::Immediate32to64)
                        && body.get(at + 1).is_some_and(|next| {
                            next.mnemonic() == Mnemonic::Jmp
                                && next.op0_kind() == OpKind::NearBranch64
                                && next.near_branch64() == exit
                        }) =>
                {
                    let value = instruction.immediate(1) as i64;
                    return Some(if instruction.mnemonic() == Mnemonic::Add { value } else { -value });
                }
                _ => return None,
            }
        }
        None
    };
    let mut info = InstructionInfoFactory::new();
    let mut checked = std::collections::BTreeSet::new();
    for (branch, jump) in body.iter().enumerate() {
        let arm = match jump.mnemonic() {
            Mnemonic::Je => jump.near_branch64(),
            Mnemonic::Jne => match body.get(branch + 1) {
                Some(next) => next.ip(),
                None => continue,
            },
            _ => continue,
        };
        let Some(found) = offset_at(arm) else { continue };
        // What sets the flags: a whole-register `test` (of `memcmp`'s
        // result), a `cmp` or an `or`; never a `bool`'s `test al, al`.
        let Some(setter) = body[..branch].iter().rev().find(|instruction| {
            !matches!(
                instruction.mnemonic(),
                Mnemonic::Mov | Mnemonic::Movzx | Mnemonic::Lea | Mnemonic::Movaps | Mnemonic::Movdqa | Mnemonic::Movdqu
            )
        }) else {
            continue;
        };
        let whole_test = setter.mnemonic() == Mnemonic::Test
            && setter.op0_kind() == OpKind::Register
            && (setter.op0_register().is_gpr32() || setter.op0_register().is_gpr64());
        if !whole_test && !matches!(setter.mnemonic(), Mnemonic::Cmp | Mnemonic::Or) {
            continue;
        }
        // The straight run of code before the branch, back to the last
        // unconditional jump: registers keep what they held across the
        // conditional branches in it, but what is compared starts over.
        let mut start = branch;
        while start > 0 && branch - start < 60 && !matches!(
            body[start - 1].flow_control(),
            FlowControl::UnconditionalBranch | FlowControl::IndirectBranch | FlowControl::Return
        ) {
            start -= 1;
        }
        let mut held = Registers::default();
        let mut name = Compared::NONE;
        let mut literal: Option<usize> = None;
        let mut length: Option<usize> = None;
        let mut called = false;
        for instruction in &body[start..branch] {
            if instruction.flow_control() == FlowControl::ConditionalBranch {
                name = Compared::NONE;
                literal = None;
                length = None;
                called = false;
                continue;
            }
            if instruction.mnemonic() == Mnemonic::Call {
                held.call();
                called = true;
                continue;
            }
            let reg = |operand: u32| {
                (instruction.op_kind(operand) == OpKind::Register).then(|| instruction.op_register(operand).full_register())
            };
            let get = |operand: u32| reg(operand).and_then(|register| held.get(register));
            let mut set: Option<(Register, Held)> = None;
            let mnemonic = instruction.mnemonic();
            match mnemonic {
                Mnemonic::Lea if instruction.is_ip_rel_memory_operand() => {
                    literal = Some(instruction.ip_rel_memory_address() as usize);
                }
                Mnemonic::Mov
                    if reg(0).is_some_and(Register::is_gpr64)
                        && matches!(
                            instruction.op1_kind(),
                            OpKind::Immediate32 | OpKind::Immediate64 | OpKind::Immediate32to64
                        ) =>
                {
                    let register = reg(0).unwrap_or_default();
                    if register == Register::R8 {
                        length = usize::try_from(instruction.immediate(1)).ok();
                    }
                    set = Some((register, Held::Bytes(immediate_bytes(instruction.immediate(1)))));
                }
                Mnemonic::Add | Mnemonic::Sub | Mnemonic::Xor
                    if matches!(get(0), Some(Held::Bytes(_)))
                        && matches!(
                            instruction.op1_kind(),
                            OpKind::Immediate8to64 | OpKind::Immediate32to64 | OpKind::Immediate8to32 | OpKind::Immediate32
                        ) =>
                {
                    let Some(Held::Bytes(bytes)) = get(0) else { unreachable!() };
                    let value = u64::from_le_bytes(bytes[..8].try_into().unwrap_or_default());
                    let operand = instruction.immediate(1);
                    let value = match mnemonic {
                        Mnemonic::Add => value.wrapping_add(operand),
                        Mnemonic::Sub => value.wrapping_sub(operand),
                        _ => value ^ operand,
                    };
                    set = reg(0).map(|register| (register, Held::Bytes(immediate_bytes(value))));
                }
                Mnemonic::Xor | Mnemonic::Cmp => {
                    let immediate = matches!(
                        instruction.op1_kind(),
                        OpKind::Immediate8 | OpKind::Immediate16 | OpKind::Immediate32
                            | OpKind::Immediate8to16 | OpKind::Immediate8to32 | OpKind::Immediate8to64
                            | OpKind::Immediate32to64
                    )
                    .then(|| immediate_bytes(instruction.immediate(1)));
                    let pair = match (get(0), get(1), name_operand(instruction, 0), name_operand(instruction, 1)) {
                        // `xor/cmp loaded, imm`
                        (Some(Held::Name { at, len }), None, _, _) if immediate.is_some() => immediate.map(|bytes| (at, len, bytes)),
                        // `xor/cmp loaded, constant` either way round
                        (Some(Held::Name { at, len }), Some(Held::Bytes(bytes)), _, _)
                        | (Some(Held::Bytes(bytes)), Some(Held::Name { at, len }), _, _) => Some((at, len, bytes)),
                        // `xor/cmp constant, [name]`
                        (Some(Held::Bytes(bytes)), _, _, Some((at, len))) => Some((at, len, bytes)),
                        // `cmp [name], imm` / `cmp [name], constant`
                        (_, held, Some((at, len)), _) if mnemonic == Mnemonic::Cmp => match held {
                            Some(Held::Bytes(bytes)) => Some((at, len, bytes)),
                            _ => immediate.map(|bytes| (at, len, bytes)),
                        },
                        _ => None,
                    };
                    if let Some((at, len, bytes)) = pair.filter(|&(_, len, _)| len <= 8) {
                        name.add(at, &bytes[..len]);
                    }
                }
                Mnemonic::Movzx | Mnemonic::Mov if reg(0).is_some_and(Register::is_gpr64) => {
                    if let Some((at, len)) = name_operand(instruction, 1) {
                        set = reg(0).map(|register| (register, Held::Name { at, len }));
                    }
                }
                Mnemonic::Movdqu | Mnemonic::Movdqa | Mnemonic::Movups | Mnemonic::Movaps | Mnemonic::Movq | Mnemonic::Movd
                    if reg(0).is_some_and(Register::is_zmm) =>
                {
                    let target = reg(0).unwrap_or_default();
                    let value = if instruction.op1_kind() == OpKind::Memory && instruction.is_ip_rel_memory_operand() {
                        let len = instruction.memory_size().size().min(16);
                        image.read(instruction.ip_rel_memory_address() as usize, len).map(|read| {
                            let mut bytes = [0; 16];
                            bytes[..len].copy_from_slice(read);
                            Held::Bytes(bytes)
                        })
                    } else if let Some((at, len)) = name_operand(instruction, 1) {
                        Some(Held::Name { at, len })
                    } else if instruction.op1_kind() == OpKind::Register {
                        // From a general register (`movq xmm, r64`, which
                        // clears the upper half) or a copy of another.
                        match (get(1), instruction.op1_register().is_gpr()) {
                            (Some(Held::Bytes(bytes)), true) => {
                                let mut low = [0; 16];
                                let len = if mnemonic == Mnemonic::Movd { 4 } else { 8 };
                                low[..len].copy_from_slice(&bytes[..len]);
                                Some(Held::Bytes(low))
                            }
                            (other, _) => other,
                        }
                    } else {
                        None
                    };
                    set = value.map(|value| (target, value));
                }
                Mnemonic::Punpcklqdq => {
                    if let (Some(Held::Bytes(low)), Some(Held::Bytes(high))) = (get(0), get(1)) {
                        let mut bytes = low;
                        bytes[8..].copy_from_slice(&high[..8]);
                        set = reg(0).map(|register| (register, Held::Bytes(bytes)));
                    }
                }
                Mnemonic::Pcmpeqb if instruction.code() == Code::Pcmpeqb_xmm_xmmm128 => {
                    let other = if instruction.op1_kind() == OpKind::Memory && instruction.is_ip_rel_memory_operand() {
                        image.read(instruction.ip_rel_memory_address() as usize, 16).map(|read| {
                            let mut bytes = [0; 16];
                            bytes.copy_from_slice(read);
                            Held::Bytes(bytes)
                        })
                    } else {
                        get(1)
                    };
                    match (get(0), other) {
                        (Some(Held::Name { at, len }), Some(Held::Bytes(bytes)))
                        | (Some(Held::Bytes(bytes)), Some(Held::Name { at, len })) => name.add(at, &bytes[..len]),
                        _ => {}
                    }
                }
                _ => {}
            }
            // Whatever the instruction writes no longer holds what it did.
            if !held.0.is_empty() {
                code::each_written(&mut info, instruction, |register| held.forget(register));
            }
            if let Some((register, value)) = set {
                held.set(register, value);
            }
        }
        let token = if let Some(literal) = literal.filter(|_| called && whole_test) {
            match length {
                Some(length) => image
                    .read(literal, length)
                    .and_then(|bytes| std::str::from_utf8(bytes).ok())
                    .filter(|token| offsets.contains_key(*token)),
                None => {
                    let Some(bytes) = [96, 64, 48].into_iter().find_map(|len| image.read(literal, len)) else { continue };
                    only_token_starting(offsets, bytes)
                }
            }
        } else if literal.is_none() {
            name.name().and_then(|token| offsets.get_key_value(&token)).map(|(token, _)| token.as_str())
        } else {
            None
        };
        let Some(token) = token else { continue };
        let expected = offsets[token];
        if found != expected as i64 {
            return Err(format!("colour token {token} is at {found:#x}, not {expected:#x}"));
        }
        checked.insert(token.to_owned());
    }
    Ok(checked.len())
}

/// Hooks `resolve_palettes` and `App::set_global::<ManaTheme>`.
///
/// # Safety
/// Must be called before Phoenix's entry point while no thread runs these functions.
pub(crate) unsafe fn install(image: &Image, plan: Plan) -> Result<usize, String> {
    let token_count = plan.token_offsets.len();
    // SAFETY: forwarded from caller; detours match exact Win64 ABIs.
    let (resolve_tramp, set_global_tramp) = unsafe {
        let resolve = protoncord_hook::hook(
            image,
            plan.resolve_palettes,
            protoncord_hook::detour!(resolve_palettes_detour, 2),
        )?;
        let set_global = protoncord_hook::hook(
            image,
            plan.set_global,
            protoncord_hook::detour!(set_global_detour, 2),
        )?;
        (resolve, set_global)
    };
    let state = unsafe {
        use std::mem::transmute as f;
        State {
            resolve_orig: f::<usize, ResolvePalettesFn>(resolve_tramp),
            set_global_orig: f::<usize, SetGlobalFn>(set_global_tramp),
            drop_slot: f::<usize, DropSlotFn>(plan.drop_slot),
            try_global: f::<usize, TryGlobalFn>(plan.try_global),
            update_sat: f::<usize, UpdateSatFn>(plan.update_sat),
            refresh_windows: plan.refresh_windows.map(|addr| f::<usize, RefreshWindowsFn>(addr)),
            finish_update: plan
                .finish_update
                .map(|(addr, offset)| (f::<usize, FinishUpdateFn>(addr), offset)),
            rust_alloc: f::<usize, RustAllocFn>(plan.rust_alloc),
            theme_saturation: plan.theme.saturation,
            colors_size: plan.colors_size,
            arc_inner_size: plan.arc_inner_size,
            builtin_colors: plan.builtin_colors,
            token_offsets: plan.token_offsets,
            // The plan read them there, in read-only data of the image,
            // which stays mapped as long as the process runs.
            themes: std::slice::from_raw_parts(plan.themes.0 as *const u8, plan.themes.1),
            builtins: OnceLock::new(),
        }
    };
    STATE
        .set(state)
        .map_err(|_| "palette hook was installed twice".to_owned())?;
    recompile_active();
    Ok(token_count)
}

fn compile_tokens(
    tokens: &BTreeMap<String, u32>,
    token_offsets: &BTreeMap<String, usize>,
) -> Vec<(usize, u32)> {
    tokens
        .iter()
        .filter_map(|(name, &rgba)| token_offsets.get(name).map(|&offset| (offset, rgba)))
        .collect()
}

fn recompile_active() {
    let Some(state) = STATE.get() else { return };
    let mut active = ACTIVE.write().unwrap_or_else(PoisonError::into_inner);
    if let Some(palette) = active.as_mut() {
        palette.compiled = Arc::new(compile_tokens(&palette.tokens, &state.token_offsets));
    }
}

/// Replaces the active token overrides (empty map reverts to Discord's native
/// colours). Returns how many tokens matched this Phoenix build's palette.
pub(crate) fn set_active_colors(tokens: &BTreeMap<String, u32>) -> usize {
    let compiled = match STATE.get() {
        Some(state) => compile_tokens(tokens, &state.token_offsets),
        None => Vec::new(),
    };
    let matched = compiled.len();
    let mut slot = ACTIVE.write().unwrap_or_else(PoisonError::into_inner);
    if tokens.is_empty() {
        *slot = None;
    } else {
        *slot = Some(ActivePalette {
            tokens: tokens.clone(),
            compiled: Arc::new(compiled),
        });
    }
    matched
}

/// The colours of Phoenix's own theme `id` (`dark`, `darker`, `midnight` or
/// `light`), once the palette hook is installed.
pub(crate) fn builtin(id: &str) -> Option<&'static BTreeMap<String, u32>> {
    let state = STATE.get()?;
    state.builtins.get_or_init(|| builtin_colours(state.themes, state.token_offsets.len())).get(id)
}

/// Names this Phoenix build accepts, in token order.
pub(crate) fn token_names() -> impl Iterator<Item = &'static str> {
    STATE.get().into_iter().flat_map(|state| state.token_offsets.keys().map(String::as_str))
}

/// The tokens of `tokens` this Phoenix build does not have; none before the
/// palette hook is installed.
pub(crate) fn unknown_tokens<'a>(tokens: impl IntoIterator<Item = &'a String>) -> Vec<&'a str> {
    let Some(state) = STATE.get() else { return Vec::new() };
    tokens
        .into_iter()
        .filter(|token| !state.token_offsets.contains_key(token.as_str()))
        .map(String::as_str)
        .collect()
}

/// How saturated a theme has Phoenix's colours, 0 to 1, as `f32` bits, on
/// top of the account's own Saturation setting.
static SATURATION: AtomicU32 = AtomicU32::new(0x3f80_0000);

/// Sets the theme's saturation; returns whether it changed.
pub(crate) fn set_saturation(saturation: f32) -> bool {
    let saturation = if saturation.is_finite() { saturation.clamp(0.0, 1.0) } else { 1.0 };
    let bits = saturation.to_bits();
    SATURATION.swap(bits, Ordering::AcqRel) != bits
}

fn saturation() -> f32 {
    f32::from_bits(SATURATION.load(Ordering::Acquire))
}

/// `rgba` (`0xRRGGBBAA`) with its saturation scaled by `level`, keeping its
/// lightness and alpha.
fn desaturate(rgba: u32, level: f32) -> u32 {
    let [red, green, blue, alpha] = rgba.to_be_bytes();
    let [hue, saturation, lightness] =
        crate::backdrop::rgb_to_hsl([red, green, blue].map(|channel| f32::from(channel) / 255.0));
    let [red, green, blue] = crate::backdrop::hsl_to_rgb([hue, saturation * level, lightness])
        .map(|channel| (channel.clamp(0.0, 1.0) * 255.0).round() as u8);
    u32::from_be_bytes([red, green, blue, alpha])
}

/// How opaque Phoenix's main surfaces stay, 0 to 1, as `f32` bits; 1 leaves
/// them alone. A theme with a background image lowers it so the image shows.
static SURFACE_OPACITY: AtomicU32 = AtomicU32::new(0x3f80_0000);

/// Token prefixes of the surfaces a background shows through: the window,
/// sidebars, chat and panels. Modals, controls and text stay as they are.
const SURFACES: [&str; 14] = [
    "app-frame-background",
    "background-base-",
    "background-surface-",
    "background-secondary",
    "bg-base",
    "bg-surface",
    "chat-background",
    "channel-background",
    "home-background",
    "panel-bg",
    "standalone-channel-content-background",
    "tab-bar-background",
    "embed-background",
    "card-background",
];

/// Whether `token` colours one of the surfaces a background shows through.
pub(crate) fn is_surface(token: &str) -> bool {
    SURFACES.iter().any(|prefix| token.starts_with(prefix))
}

/// Sets the surface opacity; returns whether it changed.
pub(crate) fn set_surface_opacity(opacity: f32) -> bool {
    let bits = opacity.clamp(0.0, 1.0).to_bits();
    SURFACE_OPACITY.swap(bits, Ordering::AcqRel) != bits
}

/// Whether the surfaces are a step off their opacity, for `redraw_windows`.
static SURFACES_OFF: AtomicBool = AtomicBool::new(false);
/// That step: two levels of an opaque colour's alpha, too little to see.
const SURFACE_STEP: f32 = 1.0 / 128.0;

/// The surface opacity, and what it is a step off.
fn surface_opacities() -> [f32; 2] {
    let opacity = f32::from_bits(SURFACE_OPACITY.load(Ordering::Acquire));
    [opacity, if opacity < 0.5 { opacity + SURFACE_STEP } else { opacity - SURFACE_STEP }]
}

/// The alpha bytes an opaque surface colour was last given, on the surface
/// opacity and a step off it, as `0x1_00_00 | on << 8 | off`; 0 before any.
static LOWERED: AtomicU32 = AtomicU32::new(0);

/// The alphas an opaque surface colour is given, on the surface opacity
/// and a step off it: how the backdrop knows the fills lowered here.
pub(crate) fn surface_alphas() -> [f32; 2] {
    let lowered = LOWERED.load(Ordering::Acquire);
    if lowered == 0 {
        return surface_opacities().map(|opacity| (255.0 * opacity).round() / 255.0);
    }
    [(lowered >> 8) & 0xff, lowered & 0xff].map(|byte| byte as f32 / 255.0)
}

/// The alpha bytes an opaque surface gets on each of `opacities`: as near
/// to it as can be, but one no other colour in the palette has (`taken`),
/// and the two apart. The backdrop tells the surfaces it fades from
/// everything else by that alpha: a scrim or a card in a colour of the same
/// alpha would be taken for a lowered surface and made opaque.
fn lowered_alphas(opacities: [f32; 2], taken: &[bool; 256]) -> [u8; 2] {
    let near = |opacity: f32, not: Option<u8>| -> u8 {
        let want = (255.0 * opacity.clamp(0.0, 1.0)).round() as i32;
        (0..256)
            .flat_map(|distance| [want - distance, want + distance])
            .filter(|byte| (0..255).contains(byte))
            .map(|byte| byte as u8)
            .find(|&byte| !taken[usize::from(byte)] && Some(byte) != not)
            .unwrap_or(want.clamp(0, 254) as u8)
    };
    let on = near(opacities[0], None);
    [on, near(opacities[1], Some(on))]
}

/// Has Phoenix draw every window again, all of it. A redraw request draws
/// nothing while GPUI's scene is the same, and the theme update draws only
/// for colours that differ from the ones Phoenix has, so each call moves
/// the surfaces a step off their opacity, or back onto it.
pub(crate) fn redraw_windows() {
    SURFACES_OFF.fetch_xor(true, Ordering::AcqRel);
    request_reapply();
}

/// Puts the surfaces back on their opacity if `redraw_windows` left them a
/// step off.
pub(crate) fn settle_surfaces() {
    if SURFACES_OFF.swap(false, Ordering::AcqRel) {
        request_reapply();
    }
}

/// Phoenix's own colours for the whole interface as it last resolved
/// them, before any theme: what the Themes page draws its previews over.
static BASE: Mutex<Base> = Mutex::new(Base { colours: Vec::new(), interface: false });

/// Phoenix resolves more palettes than the interface's: a profile with
/// theme colours of its own gets one mixed with those. Only the palette of
/// the theme Phoenix sets for the whole application is the interface's.
struct Base {
    colours: Vec<u8>,
    /// Whether `colours` are the interface's, not just the first resolved.
    interface: bool,
}

impl Base {
    /// Takes `colours` if they are the `interface`'s, or if nothing is
    /// known of the interface's yet.
    fn note(&mut self, colours: &[u8], interface: bool) {
        if (interface || !self.interface) && (self.colours != colours || interface != self.interface) {
            self.colours = colours.to_vec();
            self.interface = interface;
        }
    }
}

fn remember_base(colors: &[u8], interface: bool) {
    BASE.lock().unwrap_or_else(PoisonError::into_inner).note(colors, interface);
}

/// Phoenix's own colour for `token` as `0xRRGGBBAA`, once it has resolved
/// its palette.
pub(crate) fn base_color(token: &str) -> Option<u32> {
    let offset = *STATE.get()?.token_offsets.get(token)?;
    let base = BASE.lock().unwrap_or_else(PoisonError::into_inner);
    let bytes = base.colours.get(offset..offset + 4)?;
    Some(u32::from_ne_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
}

/// Byte offsets of the surface tokens in `Colors`.
fn surface_offsets(state: &State) -> &'static [usize] {
    static OFFSETS: OnceLock<Vec<usize>> = OnceLock::new();
    OFFSETS.get_or_init(|| {
        let mut offsets: Vec<usize> = state
            .token_offsets
            .iter()
            .filter(|(name, _)| is_surface(name))
            .map(|(_, &offset)| offset)
            .collect();
        // Sorted, to be searched.
        offsets.sort_unstable();
        offsets.dedup();
        offsets
    })
}

fn current_overrides() -> Option<Arc<Vec<(usize, u32)>>> {
    let guard = ACTIVE.read().unwrap_or_else(PoisonError::into_inner);
    let palette = guard.as_ref()?;
    (!palette.compiled.is_empty()).then(|| Arc::clone(&palette.compiled))
}

/// Phoenix's `App`, recorded from its own `set_global::<ManaTheme>` call;
/// it lives for the whole process.
static APP: AtomicUsize = AtomicUsize::new(0);
/// Phoenix's main window procedure, while our UI-thread messages are wired in.
static WINDOW_PROC: AtomicUsize = AtomicUsize::new(0);
static REAPPLY_MESSAGE: OnceLock<u32> = OnceLock::new();
static REFRESH_MESSAGE: OnceLock<u32> = OnceLock::new();

fn ensure_wndproc(window: HWND) -> bool {
    if WINDOW_PROC.load(Ordering::Acquire) != 0 {
        return true;
    }
    // SAFETY: subclasses Phoenix's window; `reapply_proc` forwards every
    // other message to the procedure it replaced.
    let previous = unsafe {
        SetWindowLongPtrW(window, GWLP_WNDPROC, reapply_proc as *const () as isize)
    };
    if previous == 0 {
        return false;
    }
    WINDOW_PROC.store(previous as usize, Ordering::Release);
    true
}

/// Requests a GPUI `App::refresh_windows` + `flush_effects` on Phoenix's UI
/// thread from any thread so background updates (translations, composer menus,
/// decryption, plugin reloads, settings page transitions) invalidate cached
/// `AnyView`s immediately.
pub(crate) fn request_refresh_windows() -> bool {
    let window = crate::window::handle();
    let app = APP.load(Ordering::Acquire);
    if window.is_null() || app == 0 || STATE.get().and_then(|s| s.refresh_windows).is_none() {
        return false;
    }
    let message = *REFRESH_MESSAGE.get_or_init(|| {
        let name: Vec<u16> = "ProtonnCordRefreshWindows\0".encode_utf16().collect();
        // SAFETY: a NUL-terminated name.
        unsafe { RegisterWindowMessageW(name.as_ptr()) }
    });
    if message == 0 || !ensure_wndproc(window) {
        return false;
    }
    // SAFETY: posting to a live window of this process.
    unsafe { PostMessageW(window, message, 0, 0) != 0 }
}

/// Re-resolves Phoenix's palette soon, from any thread: a private message to
/// its main window runs the reapply on the UI thread, between events and
/// outside any render.
pub(crate) fn request_reapply() {
    let window = crate::window::handle();
    let app = APP.load(Ordering::Acquire);
    if window.is_null() || app == 0 {
        crate::window::refresh();
        return;
    }
    let message = *REAPPLY_MESSAGE.get_or_init(|| {
        let name: Vec<u16> = "ProtonnCordReapplyTheme\0".encode_utf16().collect();
        // SAFETY: a NUL-terminated name.
        unsafe { RegisterWindowMessageW(name.as_ptr()) }
    });
    if message == 0 || !ensure_wndproc(window) {
        return crate::window::refresh();
    }
    // SAFETY: posting to a live window of this process.
    unsafe { PostMessageW(window, message, 0, 0) };
}

unsafe extern "system" fn reapply_proc(window: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if REFRESH_MESSAGE.get() == Some(&message) {
        let _ = std::panic::catch_unwind(|| {
            refresh_windows_ui();
        });
        return 0;
    }
    if REAPPLY_MESSAGE.get() == Some(&message) {
        let app = APP.load(Ordering::Acquire) as *mut c_void;
        let _ = std::panic::catch_unwind(|| {
            if reapply(app) {
                crate::window::refresh();
            }
        });
        return 0;
    }
    let previous = WINDOW_PROC.load(Ordering::Acquire);
    // SAFETY: the procedure this one replaced, with the message as received.
    unsafe {
        CallWindowProcW(
            std::mem::transmute::<usize, WNDPROC>(previous),
            window,
            message,
            wparam,
            lparam,
        )
    }
}

/// Queues GPUI's `Effect::RefreshWindows` on `cx` (`&mut gpui::App`) so every
/// window and cached `AnyView` re-renders immediately. When called outside an
/// active `App::update` (`flushing_depth == 0`, e.g., from `WndProc`), flushes
/// pending effects immediately via `App::finish_update`.
pub(crate) fn refresh_windows(cx: *mut c_void) -> bool {
    let Some(state) = STATE.get() else {
        return false;
    };
    let Some(refresh) = state.refresh_windows else {
        return false;
    };
    if cx.is_null() {
        return false;
    }
    if REFRESHING.swap(true, Ordering::AcqRel) {
        return false;
    }
    struct Guard;
    impl Drop for Guard {
        fn drop(&mut self) {
            REFRESHING.store(false, Ordering::Release);
        }
    }
    let _guard = Guard;
    // SAFETY: called on the GPUI UI thread with a live `&mut App`.
    unsafe {
        if let Some((finish_update, depth_offset)) = state.finish_update {
            let depth_ptr = cx.cast::<u8>().add(depth_offset).cast::<usize>();
            if depth_ptr.read_unaligned() == 0 {
                depth_ptr.write_unaligned(1);
                refresh(cx);
                finish_update(cx);
                return true;
            }
        }
        refresh(cx);
    }
    true
}

/// Phoenix's `App`, once it has set its theme on it.
pub(crate) fn app() -> Option<*mut c_void> {
    let app = APP.load(Ordering::Acquire) as *mut c_void;
    (!app.is_null()).then_some(app)
}

/// Queues `Effect::RefreshWindows` using the captured `App` pointer on the UI
/// thread (for example, from `field::window_proc`).
pub(crate) fn refresh_windows_ui() -> bool {
    let app = APP.load(Ordering::Acquire) as *mut c_void;
    refresh_windows(app)
}

/// Triggers Phoenix's native theme-update pipeline on the GPUI main thread so
/// the newly active theme (or revert to default) takes effect immediately across
/// every window, view, and `gpui_base::theme::Theme`.
pub(crate) fn reapply(cx: *mut c_void) -> bool {
    let Some(state) = STATE.get() else {
        return false;
    };
    if cx.is_null() {
        return false;
    }
    if REAPPLYING.swap(true, Ordering::AcqRel) {
        return false;
    }
    struct Guard;
    impl Drop for Guard {
        fn drop(&mut self) {
            REAPPLYING.store(false, Ordering::Release);
        }
    }
    let _guard = Guard;
    // SAFETY: called on the GPUI main thread with a live `&mut App`; all
    // function pointers were verified against this Phoenix build.
    unsafe {
        let current = (state.try_global)(cx.cast_const());
        let saturation = if current.is_null() {
            1.0f32
        } else {
            current
                .add(state.theme_saturation)
                .cast::<f32>()
                .read_unaligned()
        };
        let saturation = if saturation.is_finite() {
            saturation
        } else {
            1.0f32
        };
        (state.update_sat)(cx, &saturation);
    }
    true
}

/// The palette reference that colours are read from for this one: the first
/// of a [layered](LAYERED_COLORS) one's two, for as long as that is another.
///
/// # Safety
/// The reference must be a live one.
unsafe fn read_from(mut tag: u64, mut ptr: usize) -> (u64, usize) {
    while tag == LAYERED_COLORS && ptr != 0 {
        // SAFETY: a live `Arc` of two references keeps them after its header.
        let [first_tag, first] = unsafe { ((ptr + ARC_HEADER_SIZE) as *const [u64; 2]).read() };
        (tag, ptr) = (first_tag, first as usize);
    }
    (tag, ptr)
}

/// The `Colors` of a palette reference, given where a built-in theme has
/// its own.
///
/// # Safety
/// The reference must be a live one.
unsafe fn colors_of(tag: u64, ptr: usize, builtin_colors: usize) -> Option<*const u8> {
    // SAFETY: the caller's guarantee.
    let (tag, ptr) = unsafe { read_from(tag, ptr) };
    if ptr == 0 {
        return None;
    }
    let colors = match tag {
        STATIC_COLORS => ptr,
        BUILTIN_COLORS => ptr + builtin_colors,
        OWN_COLORS => ptr + ARC_HEADER_SIZE,
        _ => return None,
    };
    Some(colors as *const u8)
}

fn lookup_wrapped(tag: u64, ptr: usize, colors_size: usize) -> Option<Vec<u8>> {
    // SAFETY: only given the references of a slot Phoenix keeps meanwhile.
    let (tag, ptr) = unsafe { read_from(tag, ptr) };
    if tag != OWN_COLORS || ptr == 0 {
        return None;
    }
    let mut table = WRAPPED.lock().unwrap_or_else(PoisonError::into_inner);
    let rec = table.get(&ptr)?;
    // SAFETY: `ptr` is a live `ArcInner<Colors>` (`tag == 2`).
    let src = unsafe { std::slice::from_raw_parts((ptr + ARC_HEADER_SIZE) as *const u8, colors_size) };
    let digest: [u8; 32] = Sha256::digest(src).into();
    if digest == rec.themed_digest && rec.pristine.len() == colors_size {
        Some(rec.pristine.clone())
    } else {
        table.remove(&ptr);
        None
    }
}

fn find_wrapped_in_slot(slot: &ResolvedColorsSlot, colors_size: usize) -> Option<Vec<u8>> {
    lookup_wrapped(slot.active_tag, slot.active_ptr, colors_size).or_else(|| {
        (slot.base_opt_tag >= 0)
            .then(|| lookup_wrapped(slot.base_opt_tag as u64, slot.base_opt_ptr, colors_size))
            .flatten()
    })
}

/// Allocates a fresh `Arc<Colors>` carrying `overrides` (or restoring Phoenix's
/// pristine base when reverting from our previous override) and installs it in
/// `slot.active`.
///
/// # Safety
/// `slot` must point to a valid, initialized `ResolvedColorsSlot`.
unsafe fn wrap_slot(slot: *mut ResolvedColorsSlot, input_pristine: Option<Vec<u8>>) {
    let Some(state) = STATE.get() else { return };
    if slot.is_null() {
        return;
    }
    // SAFETY: `slot` is valid and owned by the caller for this hook.
    let slot_ref = unsafe { &mut *slot };
    let overrides = current_overrides();
    let opacities = surface_opacities();
    let off = usize::from(SURFACES_OFF.load(Ordering::Acquire));
    let opacity = opacities[off];
    let see_through = opacity < 1.0;
    let saturation = saturation();
    let desaturated = saturation < 1.0;

    // Check whether either the input `ManaTheme` or the output slot holds an
    // `Arc<Colors>` we previously wrapped (even if Phoenix's LRU cache derived
    // a secondary `Arc` from it during `resolve_palettes`).
    let prev_pristine = input_pristine.or_else(|| find_wrapped_in_slot(slot_ref, state.colors_size));

    let (is_ours, pristine) = match prev_pristine {
        Some(base) => (true, base),
        None => {
            // SAFETY: the slot's own reference is live.
            let Some(src) = (unsafe { colors_of(slot_ref.active_tag, slot_ref.active_ptr, state.builtin_colors) })
            else {
                return;
            };
            // SAFETY: `src` points to a valid `Colors` of `state.colors_size` bytes.
            let base = unsafe { std::slice::from_raw_parts(src, state.colors_size) }.to_vec();
            if overrides.is_none() && !see_through && !desaturated {
                // Already a pristine native palette and no custom theme is active.
                remember_base(&base, false);
                return;
            }
            (false, base)
        }
    };
    remember_base(&pristine, false);

    // SAFETY: Phoenix's `__rust_alloc` returns an 8-byte aligned block of
    // `arc_inner_size` bytes that Phoenix's `Arc::<Colors>::drop_slow` frees.
    let alloc = unsafe { (state.rust_alloc)(state.arc_inner_size, 8) };
    if alloc.is_null() {
        return;
    }
    let themed_digest: Option<[u8; 32]> = unsafe {
        alloc.cast::<[usize; 2]>().write([1, 1]);
        let dst = alloc.add(ARC_HEADER_SIZE);
        std::ptr::copy_nonoverlapping(pristine.as_ptr(), dst, state.colors_size);
        if let Some(ref overrides) = overrides {
            for &(offset, rgba) in overrides.iter() {
                if offset + 4 <= state.colors_size {
                    dst.add(offset).cast::<u32>().write_unaligned(rgba);
                }
            }
        }
        if see_through {
            let surfaces = surface_offsets(state);
            let lower = |alpha: u32| ((alpha as f32 * opacity).round() as u32).min(0xff);
            // The alphas every other colour will have.
            let mut taken = [false; 256];
            for &offset in state.token_offsets.values() {
                if offset + 4 > state.colors_size {
                    continue;
                }
                let alpha = dst.add(offset).cast::<u32>().read_unaligned() & 0xff;
                match surfaces.binary_search(&offset) {
                    Err(_) => taken[alpha as usize] = true,
                    Ok(_) if alpha < 0xff => taken[lower(alpha) as usize] = true,
                    Ok(_) => {}
                }
            }
            let bytes = lowered_alphas(opacities, &taken);
            LOWERED.store(0x1_0000 | u32::from(bytes[0]) << 8 | u32::from(bytes[1]), Ordering::Release);
            for &offset in surfaces {
                if offset + 4 <= state.colors_size {
                    let colour = dst.add(offset).cast::<u32>();
                    let rgba = colour.read_unaligned();
                    let alpha = match rgba & 0xff {
                        0xff => u32::from(bytes[off]),
                        alpha => lower(alpha),
                    };
                    colour.write_unaligned((rgba & !0xff) | alpha);
                }
            }
        }
        if desaturated {
            // Every token, as the account's own Saturation setting does.
            for offset in state.token_offsets.values() {
                if offset + 4 <= state.colors_size {
                    let colour = dst.add(*offset).cast::<u32>();
                    colour.write_unaligned(desaturate(colour.read_unaligned(), saturation));
                }
            }
        }
        let digest = (overrides.is_some() || see_through || desaturated).then(|| {
            let written = std::slice::from_raw_parts(dst, state.colors_size);
            Sha256::digest(written).into()
        });
        if is_ours {
            // Drop both `active` and `base_opt` so no themed `Arc` lingers in `base_opt`,
            // while preserving `mix_fn` / `mix_data`.
            let mut old = ResolvedColorsSlot {
                active_tag: slot_ref.active_tag,
                active_ptr: slot_ref.active_ptr,
                base_opt_tag: slot_ref.base_opt_tag,
                base_opt_ptr: slot_ref.base_opt_ptr,
                mix_fn: 0,
                mix_data: 0,
            };
            (state.drop_slot)(&raw mut old);
            slot_ref.base_opt_tag = -1;
            slot_ref.base_opt_ptr = 0;
        } else if slot_ref.base_opt_tag == -1 {
            // Preserve Phoenix's un-overridden base in `base_opt`.
            slot_ref.base_opt_tag = slot_ref.active_tag as i64;
            slot_ref.base_opt_ptr = slot_ref.active_ptr;
        } else {
            // `base_opt` already holds Phoenix's pristine base; drop intermediate `active`.
            let mut old = ResolvedColorsSlot {
                active_tag: slot_ref.active_tag,
                active_ptr: slot_ref.active_ptr,
                base_opt_tag: -1,
                base_opt_ptr: 0,
                mix_fn: 0,
                mix_data: 0,
            };
            (state.drop_slot)(&raw mut old);
        }
        slot_ref.active_tag = OWN_COLORS;
        slot_ref.active_ptr = alloc as usize;
        digest
    };
    if let Some(themed_digest) = themed_digest {
        let mut table = WRAPPED.lock().unwrap_or_else(PoisonError::into_inner);
        if table.len() >= MAX_WRAPPED_RECORDS {
            table.clear();
        }
        table.insert(
            alloc as usize,
            WrappedRecord {
                themed_digest,
                pristine,
            },
        );
    }
}

unsafe extern "C" fn resolve_palettes_detour(
    out: *mut ResolvedColorsSlot,
    theme: *const c_void,
) -> *mut ResolvedColorsSlot {
    let Some(state) = STATE.get() else {
        return out;
    };
    let input_pristine = if !theme.is_null() {
        std::panic::catch_unwind(|| unsafe {
            let slot = &*theme
                .cast::<u8>()
                .add(MANA_THEME_SLOT_OFFSET)
                .cast::<ResolvedColorsSlot>();
            find_wrapped_in_slot(slot, state.colors_size)
        })
        .ok()
        .flatten()
    } else {
        None
    };
    // SAFETY: forwards exact ABI arguments to Phoenix's `resolve_palettes`.
    let result = unsafe { (state.resolve_orig)(out, theme) };
    let _ = std::panic::catch_unwind(|| unsafe { wrap_slot(result, input_pristine) });
    result
}

unsafe extern "C" fn set_global_detour(cx: *mut c_void, theme: *mut c_void) {
    if !cx.is_null() {
        APP.store(cx as usize, Ordering::Release);
    }
    let Some(state) = STATE.get() else { return };
    if !theme.is_null() {
        let _ = std::panic::catch_unwind(|| unsafe {
            let slot = theme
                .cast::<u8>()
                .add(MANA_THEME_SLOT_OFFSET)
                .cast::<ResolvedColorsSlot>();
            if (*slot).active_tag == STATIC_COLORS && (*slot).base_opt_tag == -1 {
                wrap_slot(slot, None);
            }
            // The theme of the whole application: its colours before any
            // theme of ours are the interface's own.
            let slot = &*slot;
            let own = find_wrapped_in_slot(slot, state.colors_size).or_else(|| {
                // SAFETY: as in `wrap_slot`: a live reference, to a valid
                // `Colors` of `colors_size` bytes.
                let colours = colors_of(slot.active_tag, slot.active_ptr, state.builtin_colors)?;
                Some(std::slice::from_raw_parts(colours, state.colors_size).to_vec())
            });
            if let Some(own) = own {
                remember_base(&own, true);
            }
        });
    }
    // SAFETY: forwards exact ABI arguments to Phoenix's `App::set_global::<ManaTheme>`.
    unsafe { (state.set_global_orig)(cx, theme) };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_tokens_and_each_built_in_themes_colours() {
        let colours = |base: u8| {
            (0..120)
                .map(|index| (format!("token-{index:03}"), serde_json::json!(format!("#{base:02x}{index:02x}00ff"))))
                .collect::<serde_json::Map<_, _>>()
        };
        let mut short = colours(3);
        short.remove("token-007");
        let themes = serde_json::json!({ "version": 1, "themes": [
            { "id": "dark", "colors": colours(1) },
            { "id": "light", "colors": colours(2) },
            // A theme without every token is not offered as a base.
            { "id": "partial", "colors": short },
        ] })
        .to_string();
        let offsets = token_offsets(themes.as_bytes()).unwrap();
        let builtins = builtin_colours(themes.as_bytes(), offsets.len());
        assert_eq!(offsets.len(), 120);
        assert_eq!(offsets["token-002"], 8);
        assert_eq!(builtins.keys().collect::<Vec<_>>(), ["dark", "light"]);
        assert_eq!(builtins["light"]["token-010"], 0x020a_00ff);
    }

    #[test]
    fn a_token_is_told_from_its_first_bytes_only_when_no_other_fits() {
        let offsets: BTreeMap<String, usize> =
            ["bg", "bg-mod", "bg-mod-strong", "border", "text", "text-link"].into_iter().map(|token| (token.to_owned(), 0)).collect();
        for (bytes, token) in [
            (&b"border-other"[..], Some("border")),
            (b"text\xff\x00", Some("text")),
            (b"text-links", None),
            (b"text-lin", Some("text")),
            (b"bg-mod-stronger", None),
            (b"bg-mist", Some("bg")),
            (b"b", None),
            (b"zebra", None),
            (b"", None),
            (b"\xff", None),
        ] {
            assert_eq!(only_token_starting(&offsets, bytes), token, "{}", bytes.escape_ascii());
        }
    }

    #[test]
    fn the_previews_base_is_the_interfaces_palette_not_a_profiles() {
        let mut base = Base { colours: Vec::new(), interface: false };
        // Until the application's theme is seen, the first palette resolved.
        base.note(&[1, 1, 1, 1], false);
        assert_eq!(base.colours, [1, 1, 1, 1]);
        base.note(&[2, 2, 2, 2], true);
        assert_eq!(base.colours, [2, 2, 2, 2]);
        // A profile's palette, resolved later, is not the interface's.
        base.note(&[3, 3, 3, 3], false);
        assert_eq!(base.colours, [2, 2, 2, 2]);
        // The account changes its theme.
        base.note(&[4, 4, 4, 4], true);
        assert_eq!(base.colours, [4, 4, 4, 4]);
    }

    #[test]
    fn desaturating_keeps_lightness_and_alpha() {
        assert_eq!(desaturate(0xff00_0080, 0.0), 0x8080_8080);
        assert_eq!(desaturate(0x5865_f2ff, 1.0), 0x5865_f2ff);
        let [red, green, blue, _] = desaturate(0x5865_f2ff, 0.0).to_be_bytes();
        assert!(red == green && green == blue);
    }

    #[test]
    fn a_lowered_surface_has_an_alpha_nothing_else_has() {
        let mut taken = [false; 256];
        // Nothing in the way: the opacity's own byte, and a step off it.
        assert_eq!(lowered_alphas([0.72, 0.72 - 1.0 / 128.0], &taken), [184, 182]);
        // A scrim at 0xb8 (Christmas Cat's): the surfaces take the next byte.
        taken[184] = true;
        let [on, off] = lowered_alphas([0.72, 0.72 - 1.0 / 128.0], &taken);
        assert!(on.abs_diff(184) == 1 && off == 182, "{on} {off}");
        // The two states never share a byte, even when the step rounds away.
        let [on, off] = lowered_alphas([0.5, 0.5], &[false; 256]);
        assert_ne!(on, off);
        // Fully opaque stays out of reach: 255 means a colour is not lowered.
        let mut full = [true; 256];
        full[10] = false;
        assert_eq!(lowered_alphas([1.0, 0.99], &full)[0], 10);
    }

    #[test]
    fn reads_builtin_colors_offset_in_inline_and_out_of_line_shapes() {
        // 2.0.102223 shape: cmp eax, 2; jne +6; add rbx, 0x10; jmp +4; add rbx, 0x70
        let inline = [0x83, 0xf8, 0x02, 0x75, 0x06, 0x48, 0x83, 0xc3, 0x10, 0xeb, 0x04, 0x48, 0x83, 0xc3, 0x70, 0xc3];
        assert_eq!(builtin_colors_in(&code::instructions(&inline, 0x1000).collect::<Vec<_>>()), Some(0x70));
        // 2.0.102228 shape: cmp eax, 2; jne +9; add rdi, 0x10; nop; nop; nop; jmp +4; add rdi, 0x70
        let out_of_line = [
            0x83, 0xf8, 0x02, 0x75, 0x09, 0x48, 0x83, 0xc7, 0x10, 0x90, 0x90, 0x90, 0xeb, 0x04, 0x48, 0x83, 0xc7, 0x70, 0xc3,
        ];
        assert_eq!(builtin_colors_in(&code::instructions(&out_of_line, 0x1000).collect::<Vec<_>>()), Some(0x70));
        // Built-in tag tested first: cmp eax, 1; jne +6; add r14, 0x70; jmp +4; add r14, 0x10
        let builtin_first = [0x83, 0xf8, 0x01, 0x75, 0x06, 0x49, 0x83, 0xc6, 0x70, 0xeb, 0x04, 0x49, 0x83, 0xc6, 0x10, 0xc3];
        assert_eq!(builtin_colors_in(&code::instructions(&builtin_first, 0x1000).collect::<Vec<_>>()), Some(0x70));
        // Larger offset (imm32): cmp eax, 2; jne +6; add rdi, 0x10; jmp +7; add rdi, 0x90
        let wide = [
            0x83, 0xf8, 0x02, 0x75, 0x06, 0x48, 0x83, 0xc7, 0x10, 0xeb, 0x07, 0x48, 0x81, 0xc7, 0x90, 0x00, 0x00, 0x00, 0xc3,
        ];
        assert_eq!(builtin_colors_in(&code::instructions(&wide, 0x1000).collect::<Vec<_>>()), Some(0x90));
    }

    #[test]
    fn a_layered_palettes_colours_are_its_firsts() {
        // Each an `Arc`: its two counts, then two references.
        let own = (OWN_COLORS, 0x2000);
        let inner = [1, 1, own.0, own.1 as u64, STATIC_COLORS, 0x1000];
        let outer = [1, 1, LAYERED_COLORS, &raw const inner as u64, STATIC_COLORS, 0x3000];
        let colors = |tag: u64, ptr: usize| unsafe { colors_of(tag, ptr, 0x70) }.map(|colors| colors as usize);
        for layered in [&raw const inner as usize, &raw const outer as usize] {
            assert_eq!(unsafe { read_from(LAYERED_COLORS, layered) }, own);
            assert_eq!(colors(LAYERED_COLORS, layered), Some(0x2010));
        }
        assert_eq!(colors(STATIC_COLORS, 0x1000), Some(0x1000));
        assert_eq!(colors(BUILTIN_COLORS, 0x1000), Some(0x1070));
        assert_eq!(colors(OWN_COLORS, 0x1000), Some(0x1010));
        assert_eq!(colors(LAYERED_COLORS, 0), None);
        assert_eq!(colors(4, 0x1000), None);
    }

    #[test]
    fn plans_the_palette_on_every_windows_build() {
        for exe in crate::windows_builds() {
            let image = Image::open(&exe, None).unwrap();
            let anchors = Anchors::new(
                &image,
                crate::startup::UiFeatures {
                    messaging: false,
                    translation: false,
                    theme: true,
                },
            );
            let found = find_sites(&anchors);
            let plan = plan(&image, &found.init, &found.sync, &found.update_sat, &found.lookups)
                .unwrap_or_else(|why| panic!("{}: {why}", exe.display()));
            assert!(plan.refresh_windows.is_some(), "{}: App::refresh_windows was not located", exe.display());
            assert!(plan.finish_update.is_some(), "{}: App::finish_update was not located", exe.display());
            // What is read of the theme's layout in the update is where
            // `resolve_palettes(out, &theme)` reads the saturation too.
            let resolve = code::function(&image, plan.resolve_palettes).unwrap();
            assert!(
                resolve.iter().enumerate().any(|(at, ins)| {
                    ins.code() == Code::Movss_xmm_xmmm32
                        && code::displacement(ins, ins.memory_base()) == Some(plan.theme.saturation)
                        && code::argument_in(&resolve, at, ins.memory_base()) == Some(Register::RDX)
                }),
                "{}: resolve_palettes reads no saturation at {:x?}",
                exe.display(),
                plan.theme
            );
            eprintln!("{}: {:x?}", exe.display(), plan.theme);
            // A built-in theme is freed at a size that holds its colours
            // where they were found, and little after them.
            let end = plan.builtin_colors + plan.colors_size;
            let freed = code::function(&image, plan.drop_slot)
                .unwrap()
                .iter()
                .filter(|ins| matches!(ins.mnemonic(), Mnemonic::Call | Mnemonic::Jmp) && ins.op0_kind() == OpKind::NearBranch64)
                .filter_map(|ins| code::function(&image, ins.near_branch64() as usize))
                .any(|body| {
                    body.iter().any(|ins| {
                        ins.code() == Code::Mov_r32_imm32
                            && ins.op0_register() == Register::EDX
                            && (end..end + MOST_TRAILING).contains(&(ins.immediate(1) as usize))
                    })
                });
            assert!(freed, "{}: no built-in theme with its colours up to {end:#x} is freed", exe.display());
            eprintln!("{}: a built-in theme has its colours at {:#x}", exe.display(), plan.builtin_colors);
            let init = found.init.clone().unwrap_or_default();
            let offsets = embedded_themes(&image, init).and_then(token_offsets).unwrap_or_default();
            let checked = verify_token_offsets(&image, &offsets, &found.lookups);
            // The plan asks for half; far fewer than now would mean the
            // lookup is compiled in a new way worth reading.
            assert!(checked.as_ref().is_ok_and(|&checked| checked * 4 >= offsets.len() * 3), "{}: {checked:?}", exe.display());
            eprintln!("{}: Colors is {:#x} bytes, tokens checked: {checked:?} of {}", exe.display(), plan.colors_size, offsets.len());
        }
    }
}
