//! `no-masked-paste`: pasting a link over selected text in the message box
//! pastes the link, not a masked link `[text](link)`, as Vencord's
//! NoMaskedUrlPaste does.
//!
//! On a paste over a selection Phoenix asks one function for the masked
//! link: `fn(out: &mut Option<String>, selection, pasted) -> out`. It
//! answers `None` (`-1` in the first word) when the pasted text is not a
//! link, or the selection is one too, and Phoenix then pastes the text as it
//! is; otherwise it formats `[{}]({})`. While a plugin asks, the tweak
//! answers `None` without asking the function.
//!
//! Anchor: the only function loading the format template `[{}]({})` (in
//! Rust's compact form, `01 "[" c0 02 "](" c0 01 ")"`, not followed by a
//! third argument), which writes `-1` through a pointer.

use super::ClientTweak;
use crate::{code, sites::Site, tweaks::Tweak};
use protoncord_hook::{Image, Pattern};
use std::sync::atomic::{AtomicU8, AtomicUsize, Ordering};

/// `[{}]({})` as Rust keeps a format template: each literal after its
/// length, each argument as `0xc0`.
const TEMPLATE: &[u8] = &[0x01, b'[', 0xc0, 0x02, b']', b'(', 0xc0, 0x01, b')'];
/// An argument marker: a template that goes on after `)` is another one.
const ARGUMENT: u8 = 0xc0;
/// `mov qword ptr [r64], -1`: the answer `None`.
const WRITES_NONE: Pattern = Pattern::new("48 C7 ?? FF FF FF FF");

pub(crate) const TWEAK: Tweak = Tweak {
    title: "No masked link paste",
    sites: &["masked_link_paste"],
    find,
    check,
    install,
};

pub(super) const CLIENT: ClientTweak = ClientTweak {
    name: protoncord_phoenix_api::TWEAK_NO_MASKED_PASTE,
    feature: "client.no-masked-paste",
    permission: "discord:interface",
    tweak: &TWEAK,
    accepts: super::no_value,
    apply,
};

/// 1 while a plugin asks.
static ON: AtomicU8 = AtomicU8::new(0);
static ORIGINAL: AtomicUsize = AtomicUsize::new(0);

/// Whether the function at `start` loads the template and can answer
/// `None`.
fn is_masker(image: &Image, start: usize, templates: &[usize]) -> bool {
    image.function(start).is_some_and(|(begin, _)| begin == start)
        && code::function_loads(image, start).is_some_and(|loads| loads.iter().any(|(_, target)| templates.contains(target)))
        && image.function_code(start).is_some_and(|code| !WRITES_NONE.find_in(code).is_empty())
}

fn templates(image: &Image) -> Vec<usize> {
    image
        .find_data(TEMPLATE)
        .into_iter()
        .filter(|&at| image.read(at + TEMPLATE.len(), 1).is_some_and(|next| next[0] != ARGUMENT))
        .collect()
}

fn find(image: &Image) -> Vec<Site> {
    let templates = templates(image);
    let mut found: Vec<usize> = image
        .lea_references(&templates)
        .into_iter()
        .filter_map(|(_, site)| image.function(site).map(|(start, _)| start))
        .filter(|&start| is_masker(image, start, &templates))
        .collect();
    found.sort_unstable();
    found.dedup();
    vec![match found[..] {
        [one] => Ok(one),
        _ => Err(format!("found {} functions that mask a pasted link, not 1", found.len())),
    }]
}

fn check(image: &Image, sites: &[usize]) -> Result<(), String> {
    if !is_masker(image, sites[0], &templates(image)) {
        return Err("the masked link paste changed".into());
    }
    Ok(())
}

unsafe fn install(image: &Image, sites: &[usize]) -> Result<(), String> {
    // SAFETY: the caller guarantees no thread runs the function; the stub
    // passes every argument on untouched when it does not answer itself.
    let original = unsafe { protoncord_hook::hook(image, sites[0], mask_entry as *const () as usize)? };
    ORIGINAL.store(original, Ordering::Release);
    Ok(())
}

/// While a plugin asks: answers `None` in `*rcx` and returns `rcx`, as the
/// function does for text that is not a link. Its other arguments are
/// borrowed, so nothing is left to drop. Otherwise runs the function.
#[unsafe(naked)]
unsafe extern "C" fn mask_entry() {
    std::arch::naked_asm!(
        "cmp byte ptr [rip + {on}], 0",
        "je 2f",
        "push rcx",
        "sub rsp, 0x20",
        "call {kept}",
        "add rsp, 0x20",
        "pop rcx",
        "mov qword ptr [rcx], -1",
        "mov rax, rcx",
        "ret",
        "2:",
        "jmp qword ptr [rip + {original}]",
        on = sym ON,
        kept = sym kept_plain,
        original = sym ORIGINAL,
    )
}

extern "C" fn kept_plain() {
    let _ = std::panic::catch_unwind(|| crate::log("client", "INFO", "a link pasted over a selection was pasted as it is"));
}

fn apply(value: Option<&str>) {
    ON.store(u8::from(value.is_some()), Ordering::Release);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_masked_link_paste_on_every_windows_build() {
        let builds = protoncord_hook::builds::all().into_iter().filter(|(target, _)| target == "win-x64").chain(
            std::env::var_os("LOCALAPPDATA")
                .map(|local| std::path::PathBuf::from(local).join(r"DiscordPhoenix\app\Discord.exe"))
                .filter(|path| path.is_file())
                .map(|path| ("installed".to_owned(), path)),
        );
        for (target, path) in builds {
            let image = Image::open(&path, None).unwrap_or_else(|error| panic!("{target}: {error}"));
            let sites: Vec<usize> = find(&image).into_iter().collect::<Result<_, _>>().unwrap_or_else(|error| panic!("{target}: {error}"));
            check(&image, &sites).unwrap_or_else(|error| panic!("{target}: {error}"));
            eprintln!("{target}: masked link paste {:x}", sites[0] - image.base());
        }
    }
}
