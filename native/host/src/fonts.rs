//! The fonts Phoenix draws its text in, as a theme or plugin chooses them.
//!
//! Phoenix names three families: `gg sans` for text, `gg sans mono` for
//! code, and `ABC Ginto Nord` (and `ABC Ginto Discord Nord`) for headings.
//! GPUI turns every font it draws into a font ID through
//! `TextSystem::resolve_font(&self, &Font) -> FontId`, so a hook there hands
//! GPUI a copy of the font with the chosen family in place of Phoenix's.
//! GPUI caches the copy under its own family, so changing the choice takes
//! effect on the next frame and switching back finds Phoenix's fonts still
//! cached.
//!
//! Since 2.0.101989 each window, and Discord's own layouts, keep the fonts
//! they were given and ask only for one they have not drawn before. They
//! start again when the text system's count of font changes moves on, as it
//! does when Phoenix loads a font, so a choice moves it on too.
//!
//! Only fonts installed in Windows are used: a family DirectWrite does not
//! know would have GPUI fall back to a font of its own choosing.

use crate::{code, settings::Anchors, sites::Site};
use iced_x86::{Code, Instruction, InstructionInfoFactory, Mnemonic, OpKind, Register};
use protoncord_hook::Image;
use std::{
    collections::{BTreeSet, HashMap},
    ffi::c_void,
    sync::{
        Mutex, OnceLock, PoisonError, RwLock,
        atomic::{AtomicBool, AtomicPtr, AtomicUsize, Ordering},
    },
};

/// GPUI's panic when no font resolves, which only `resolve_font` raises.
/// Rust stores it as a format template: a length byte, then the text.
pub(crate) const RESOLVE_PANIC: &[u8] = b"\x18failed to resolve font '";

/// Phoenix's families and the slot that replaces each.
const PHOENIX: [(&str, usize); 4] = [
    ("gg sans", TEXT),
    ("gg sans mono", CODE),
    ("ABC Ginto Nord", HEADINGS),
    ("ABC Ginto Discord Nord", HEADINGS),
];
const TEXT: usize = 0;
const CODE: usize = 1;
const HEADINGS: usize = 2;

/// The longest family name taken; Windows allows 31 characters for most.
const MAX_FAMILY: usize = 64;

/// The fonts a look asks for; `None` keeps Phoenix's.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Fonts {
    pub(crate) text: Option<String>,
    pub(crate) code: Option<String>,
    pub(crate) headings: Option<String>,
}

impl Fonts {
    fn slots(&self) -> [Option<&str>; 3] {
        [self.text.as_deref(), self.code.as_deref(), self.headings.as_deref()]
    }

    /// Each chosen family that Windows does not have.
    pub(crate) fn missing(&self) -> Vec<&str> {
        let mut missing: Vec<&str> = self.slots().into_iter().flatten().filter(|family| !installed(family)).collect();
        missing.dedup();
        missing
    }

    /// Only the families Windows has; the rest stay Phoenix's.
    pub(crate) fn installed(mut self) -> Self {
        for slot in [&mut self.text, &mut self.code, &mut self.headings] {
            if slot.as_deref().is_some_and(|family| !installed(family)) {
                *slot = None;
            }
        }
        self
    }

    /// Fills each slot `self` leaves open from `under`.
    pub(crate) fn over(self, under: &Fonts) -> Self {
        Self {
            text: self.text.or_else(|| under.text.clone()),
            code: self.code.or_else(|| under.code.clone()),
            headings: self.headings.or_else(|| under.headings.clone()),
        }
    }
}

/// A family name as a theme or plugin gives it: trimmed, not empty, not
/// overlong and free of control characters.
pub(crate) fn family(name: &str) -> Result<Option<String>, String> {
    let name = name.trim();
    if name.is_empty() {
        return Ok(None);
    }
    if name.len() > MAX_FAMILY || name.chars().any(char::is_control) {
        return Err(format!("{:?} is not a font name", name.chars().take(MAX_FAMILY).collect::<String>()));
    }
    Ok(Some(name.to_owned()))
}

/// Whether Windows has a font family of that name.
pub(crate) fn installed(family: &str) -> bool {
    use windows::{
        Win32::Graphics::DirectWrite::{DWRITE_FACTORY_TYPE_SHARED, DWriteCreateFactory, IDWriteFactory},
        core::{BOOL, HSTRING},
    };
    // SAFETY: plain DirectWrite calls on objects this function owns.
    unsafe {
        let Ok(factory) = DWriteCreateFactory::<IDWriteFactory>(DWRITE_FACTORY_TYPE_SHARED) else {
            return false;
        };
        let mut collection = None;
        // Checking for updates finds fonts installed while Phoenix runs.
        if factory.GetSystemFontCollection(&mut collection, true).is_err() {
            return false;
        }
        let Some(collection) = collection else { return false };
        let (mut index, mut exists) = (0, BOOL(0));
        collection.FindFamilyName(&HSTRING::from(family), &mut index, &mut exists).is_ok() && exists.as_bool()
    }
}

/// Every font family Windows has, by name.
pub(crate) fn families() -> Vec<String> {
    use windows::{
        Win32::Graphics::DirectWrite::{DWRITE_FACTORY_TYPE_SHARED, DWriteCreateFactory, IDWriteFactory},
        core::{BOOL, HSTRING},
    };
    let mut names = Vec::new();
    // SAFETY: plain DirectWrite calls on objects this function owns; each
    // name is read into a buffer one longer than DirectWrite says it is.
    unsafe {
        let Ok(factory) = DWriteCreateFactory::<IDWriteFactory>(DWRITE_FACTORY_TYPE_SHARED) else {
            return names;
        };
        let mut collection = None;
        if factory.GetSystemFontCollection(&mut collection, true).is_err() {
            return names;
        }
        let Some(collection) = collection else { return names };
        let english = HSTRING::from("en-us");
        for index in 0..collection.GetFontFamilyCount() {
            let Ok(family) = collection.GetFontFamily(index) else { continue };
            let Ok(strings) = family.GetFamilyNames() else { continue };
            // Its English name, which is the one a theme is written with.
            let (mut at, mut exists) = (0, BOOL(0));
            let found = strings.FindLocaleName(&english, &mut at, &mut exists).is_ok() && exists.as_bool();
            let at = if found { at } else { 0 };
            let Ok(length) = strings.GetStringLength(at) else { continue };
            let mut name = vec![0u16; length as usize + 1];
            if strings.GetString(at, &mut name).is_ok() {
                names.push(String::from_utf16_lossy(&name[..length as usize]));
            }
        }
    }
    names.retain(|name| !name.trim().is_empty() && name.len() <= MAX_FAMILY);
    names.sort_by_key(|name| name.to_lowercase());
    names.dedup();
    names
}

/// `gpui::Font`: its family first (a `SharedString`, 24 bytes), then the
/// features, fallbacks, weight and style, 48 bytes in all.
#[repr(C)]
#[derive(Clone, Copy)]
struct Font {
    tag: u8,
    padding: [u8; 7],
    pointer: *const u8,
    length: usize,
    rest: [usize; 3],
}

/// `SharedString` tags below this are short strings stored inline, the tag
/// being their length.
const STATIC_STR: u8 = 0x18;
const ARC_STR: u8 = 0x19;

impl Font {
    /// The family's text.
    ///
    /// # Safety
    /// `self` must be a live `gpui::Font`.
    unsafe fn family(&self) -> Option<&[u8]> {
        let (pointer, length) = match self.tag {
            // Inline: the bytes follow the tag.
            length if length < STATIC_STR => ((&raw const *self).cast::<u8>().wrapping_add(1), usize::from(length)),
            STATIC_STR => (self.pointer, self.length),
            // ArcInner<str>: two counts, then the bytes.
            ARC_STR => (self.pointer.wrapping_add(16), self.length),
            _ => return None,
        };
        // SAFETY: a live font's family is readable for its length.
        (!pointer.is_null()).then(|| unsafe { std::slice::from_raw_parts(pointer, length) })
    }
}

type ResolveFn = unsafe extern "C" fn(*mut c_void, *const Font) -> usize;

static ORIGINAL: OnceLock<ResolveFn> = OnceLock::new();
/// Phoenix's one `TextSystem`, once it has resolved a font.
static SYSTEM: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
static CHANGES: OnceLock<Changes> = OnceLock::new();
/// The chosen family for each slot, as `'static` text a `SharedString` can
/// point at.
static CHOSEN: RwLock<[Option<&'static str>; 3]> = RwLock::new([None; 3]);
static ANY: AtomicBool = AtomicBool::new(false);
/// Every family name handed to Phoenix. GPUI keeps fonts it cached, so a
/// name is never freed; each distinct name is kept once.
static NAMES: Mutex<BTreeSet<&'static str>> = Mutex::new(BTreeSet::new());

fn intern(name: &str) -> &'static str {
    let mut names = NAMES.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(&known) = names.get(name) {
        return known;
    }
    let leaked: &'static str = Box::leak(name.to_owned().into_boxed_str());
    names.insert(leaked);
    leaked
}

/// Uses `fonts` from the next frame. Returns whether anything changed.
pub(crate) fn set(fonts: &Fonts) -> bool {
    let chosen = fonts.slots().map(|slot| slot.map(intern));
    let mut current = CHOSEN.write().unwrap_or_else(PoisonError::into_inner);
    if *current == chosen {
        return false;
    }
    *current = chosen;
    ANY.store(chosen.iter().any(Option::is_some), Ordering::Release);
    drop(current);
    ask_again();
    true
}

/// Has Phoenix ask for the fonts it has already drawn with again.
fn ask_again() {
    let (Some(changes), system) = (CHANGES.get(), SYSTEM.load(Ordering::Acquire)) else { return };
    // Nothing is drawn yet, so nothing is kept.
    if system.is_null() {
        return;
    }
    // SAFETY: Phoenix keeps its text system for as long as it runs, and the
    // plan checked how its own code reaches the count, which is an atomic.
    unsafe {
        let shared = system.wrapping_byte_add(changes.pointer).cast::<*mut c_void>().read();
        (*shared.wrapping_byte_add(changes.count).cast::<AtomicUsize>()).fetch_add(1, Ordering::AcqRel);
    }
}

/// The family chosen in place of Phoenix's for text, if one is.
pub(crate) fn chosen_text() -> Option<&'static str> {
    CHOSEN.read().unwrap_or_else(PoisonError::into_inner)[TEXT]
}

/// The family to draw `font` in instead, if one is chosen for its slot.
fn replacement(font: &Font) -> Option<&'static str> {
    // SAFETY: GPUI passes a live font.
    let family = unsafe { font.family() }?;
    let (_, slot) = PHOENIX.iter().find(|(name, _)| name.as_bytes() == family)?;
    CHOSEN.read().unwrap_or_else(PoisonError::into_inner)[*slot]
}

unsafe extern "C" fn resolve_detour(system: *mut c_void, font: *const Font) -> usize {
    // SAFETY: the hook is installed only after ORIGINAL is set.
    let original = unsafe { *ORIGINAL.get().unwrap_unchecked() };
    SYSTEM.store(system, Ordering::Release);
    if ANY.load(Ordering::Acquire) && !font.is_null() {
        // SAFETY: GPUI passes a live font.
        let found = std::panic::catch_unwind(|| replacement(unsafe { &*font })).ok().flatten();
        if let Some(family) = found {
            // A bitwise copy: GPUI clones what it keeps, adding its own
            // references, and the copy is never dropped.
            let mut copy = unsafe { font.read() };
            copy.tag = STATIC_STR;
            copy.padding = [0; 7];
            copy.pointer = family.as_ptr();
            copy.length = family.len();
            // SAFETY: the copy is a valid font for the length of the call.
            return unsafe { original(system, &copy) };
        }
    }
    // SAFETY: forwarding GPUI's own arguments.
    unsafe { original(system, font) }
}

/// Finds `TextSystem::resolve_font`: the one caller of the function that
/// raises its panic.
pub(crate) fn find(anchors: &Anchors) -> Site {
    let panics = anchors.functions_loading(RESOLVE_PANIC);
    let image = anchors.image;
    let mut callers: Vec<usize> = image
        .call_references(&panics)
        .into_iter()
        .filter_map(|(_, site)| image.function(site).map(|(start, _)| start))
        .collect();
    callers.sort_unstable();
    callers.dedup();
    match callers.as_slice() {
        [one] => Ok(*one),
        [] => Err("this Phoenix build has no known TextSystem::resolve_font".into()),
        many => Err(format!("TextSystem::resolve_font: {} candidates", many.len())),
    }
}

/// What to hook, and how to have Phoenix ask it again.
#[derive(Debug)]
pub(crate) struct Plan {
    resolve: usize,
    /// On a build whose windows keep the fonts they were given.
    changes: Option<Changes>,
}

/// Where a `TextSystem` counts how often its fonts changed: the offset of
/// its pointer to what it shares with the platform, and the count's there.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Changes {
    pointer: usize,
    count: usize,
}

/// `ArcInner`'s two counts, before what it holds.
const ARC_HEADER: usize = 16;

/// Checks a found or cached `resolve_font` before hooking it: it calls the
/// function raising the panic, and its font cache holds 48-byte fonts (the
/// entry is 64 bytes, its value at -16 from the entry's end).
pub(crate) fn plan(image: &Image, site: &Site) -> Result<Plan, String> {
    let function = site.clone()?;
    let body = code::function(image, function).ok_or("resolve_font is not a function")?;
    let raises = code::calls(&body)
        .iter()
        .any(|call| code::loads_text(image, call.target, RESOLVE_PANIC).is_some());
    if !raises {
        return Err("resolve_font no longer raises its panic".into());
    }
    let entry = body.iter().any(|instruction| {
        instruction.code() == Code::Lea_r64_m
            && instruction.memory_displacement64() as i64 == -0x40
            && instruction.memory_index() == iced_x86::Register::None
    });
    let value = body.iter().any(|instruction| {
        instruction.code() == Code::Cmp_rm32_imm8
            && instruction.op0_kind() == OpKind::Memory
            && instruction.memory_displacement64() as i64 == -0x10
            && instruction.immediate8() == 2
    });
    if !(entry && value) {
        return Err("GPUI's Font is no longer 48 bytes".into());
    }
    let changes = match find_window(image, function, &body)? {
        None => None,
        Some(window) => {
            let body = code::function(image, window).ok_or("WindowTextSystem::resolve_font is not a function")?;
            Some(find_changes(&body).ok_or("WindowTextSystem::resolve_font no longer compares the font changes")?)
        }
    };
    Ok(Plan { resolve: function, changes })
}

/// Reads how `WindowTextSystem::resolve_font(&self, ..)` tells that the
/// fonts changed: before it calls anything, it compares the count behind its
/// `Arc<TextSystem>` with the one it keeps itself.
fn find_changes(body: &[Instruction]) -> Option<Changes> {
    let mut info = InstructionInfoFactory::new();
    // The fields each register was loaded through, from the window's own.
    let mut paths = HashMap::from([(Register::RCX, Vec::new())]);
    for instruction in body {
        if instruction.mnemonic() == Mnemonic::Call {
            return None;
        }
        let read = |operand: u32| match instruction.op_kind(operand) {
            OpKind::Register => paths.get(&instruction.op_register(operand)).cloned(),
            OpKind::Memory => {
                let mut path = paths.get(&instruction.memory_base())?.clone();
                path.push(code::displacement(instruction, instruction.memory_base())?);
                Some(path)
            }
            _ => None,
        };
        if instruction.mnemonic() == Mnemonic::Cmp
            && let (Some(one), Some(other)) = (read(0), read(1))
            && let ([_, pointer, count], [_]) | ([_], [_, pointer, count]) = (one.as_slice(), other.as_slice())
        {
            return Some(Changes { pointer: pointer.checked_sub(ARC_HEADER)?, count: *count });
        }
        let loaded = (instruction.mnemonic() == Mnemonic::Mov && instruction.op0_kind() == OpKind::Register)
            .then(|| read(1))
            .flatten();
        code::each_written(&mut info, instruction, |written| {
            paths.remove(&written);
        });
        if let Some(path) = loaded {
            paths.insert(instruction.op0_register(), path);
        }
    }
    None
}

/// Finds `WindowTextSystem::resolve_font`: the caller of `resolve_font` that
/// starts as it does, hashing the font and comparing it with those in a map.
fn find_window(image: &Image, resolve: usize, body: &[Instruction]) -> Result<Option<usize>, String> {
    let lookup = |body: &[Instruction]| match code::calls(body).as_slice() {
        [hash, equal, ..] => Some((hash.target, equal.target)),
        _ => None,
    };
    let own = lookup(body).ok_or("resolve_font no longer looks the font up")?;
    let mut callers: Vec<usize> = image
        .call_references(&[resolve])
        .into_iter()
        .filter_map(|(_, site)| image.function(site).map(|(start, _)| start))
        .collect();
    callers.sort_unstable();
    callers.dedup();
    callers.retain(|&caller| code::function(image, caller).is_some_and(|body| lookup(&body) == Some(own)));
    match callers.as_slice() {
        [] => Ok(None),
        [one] => Ok(Some(*one)),
        many => Err(format!("WindowTextSystem::resolve_font: {} candidates", many.len())),
    }
}

/// Hooks `resolve_font`.
///
/// # Safety
/// Must be called before Phoenix's entry point while no thread runs it.
pub(crate) unsafe fn install(image: &Image, plan: &Plan) -> Result<(), String> {
    // SAFETY: forwarded from the caller; the detour has resolve_font's ABI.
    let original = unsafe { protoncord_hook::hook(image, plan.resolve, protoncord_hook::detour!(resolve_detour, 2))? };
    // SAFETY: the trampoline calls the original with the same ABI.
    let original = unsafe { std::mem::transmute::<usize, ResolveFn>(original) };
    if let Some(changes) = plan.changes {
        let _ = CHANGES.set(changes);
    }
    ORIGINAL.set(original).map_err(|_| "the font hook was installed twice".to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn font(family: &'static str) -> Font {
        Font { tag: STATIC_STR, padding: [0; 7], pointer: family.as_ptr(), length: family.len(), rest: [0; 3] }
    }

    #[test]
    fn reads_each_kind_of_family() {
        let plain = font("gg sans");
        assert_eq!(unsafe { plain.family() }, Some(&b"gg sans"[..]));
        let mut inline = font("");
        inline.tag = 7;
        inline.padding = *b"gg sans";
        assert_eq!(unsafe { inline.family() }, Some(&b"gg sans"[..]));
        let arc: &'static [u8] = Box::leak(b"\x01\0\0\0\0\0\0\0\x01\0\0\0\0\0\0\0gg sans mono".to_vec().into_boxed_slice());
        let shared = Font { tag: ARC_STR, padding: [0; 7], pointer: arc.as_ptr(), length: 12, rest: [0; 3] };
        assert_eq!(unsafe { shared.family() }, Some(&b"gg sans mono"[..]));
    }

    #[test]
    fn swaps_only_the_chosen_slots() {
        set(&Fonts { code: Some("Cascadia Code".into()), ..Fonts::default() });
        assert_eq!(replacement(&font("gg sans mono")), Some("Cascadia Code"));
        assert_eq!(replacement(&font("gg sans")), None);
        assert_eq!(replacement(&font("Segoe UI")), None);
        assert!(set(&Fonts::default()));
        assert!(!ANY.load(Ordering::Acquire));
        assert_eq!(replacement(&font("gg sans mono")), None);
    }

    /// `WindowTextSystem::resolve_font`'s first instructions in 2.0.101989,
    /// up to the comparison.
    #[test]
    fn reads_where_the_font_changes_are_counted() {
        let code: &[u8] = &[
            0x48, 0x8b, 0x81, 0x48, 0x01, 0x00, 0x00, // mov rax, [rcx+148h]
            0x48, 0x8b, 0x40, 0x20, // mov rax, [rax+20h]
            0x48, 0x8b, 0x78, 0x10, // mov rdi, [rax+10h]
            0x48, 0x83, 0xb9, 0x68, 0x01, 0x00, 0x00, 0x00, // cmp qword [rcx+168h], 0
            0x49, 0x89, 0xcc, // mov r12, rcx
            0x48, 0x3b, 0xb9, 0xa8, 0x01, 0x00, 0x00, // cmp rdi, [rcx+1a8h]
        ];
        let body: Vec<Instruction> = code::instructions(code, 0x1000).collect();
        assert_eq!(find_changes(&body), Some(Changes { pointer: 0x10, count: 0x10 }));
        assert_eq!(find_changes(&body[..4]), None);
        assert_eq!(find_changes(&body[1..]), None);
    }

    #[test]
    fn checks_family_names() {
        assert_eq!(family("  Inter "), Ok(Some("Inter".into())));
        assert_eq!(family(""), Ok(None));
        assert!(family(&"x".repeat(65)).is_err());
        assert!(family("a\nb").is_err());
    }

    #[test]
    fn a_layer_fills_only_its_open_slots() {
        let theme = Fonts { text: Some("Inter".into()), code: Some("Consolas".into()), headings: None };
        let plugin = Fonts { text: Some("Comic Sans MS".into()), ..Fonts::default() };
        assert_eq!(
            plugin.over(&theme),
            Fonts { text: Some("Comic Sans MS".into()), code: Some("Consolas".into()), headings: None }
        );
    }

    /// The hook must be found and pass its checks in the Windows x64 build on
    /// disk (see `protoncord_hook::builds`); other x64 targets are reported.
    #[test]
    fn plans_on_every_x64_build() {
        let ui = crate::startup::UiFeatures { messaging: false, translation: false, theme: true };
        let others = protoncord_hook::builds::all().into_iter().filter(|(target, _)| target.ends_with("x64") && target != "win-x64");
        let windows = crate::windows_builds().into_iter().map(|path| ("win-x64".to_owned(), path));
        for (target, path) in others.chain(windows) {
            let image = Image::open(&path, None).unwrap_or_else(|error| panic!("{target}: {error}"));
            let anchors = Anchors::new(&image, ui);
            let planned = plan(&image, &find(&anchors));
            eprintln!("{target} {}: {:x?}", path.display(), planned.as_ref().map(|plan| plan.changes));
            assert!(target != "win-x64" || planned.is_ok(), "{target}: {planned:?}");
        }
    }
}
