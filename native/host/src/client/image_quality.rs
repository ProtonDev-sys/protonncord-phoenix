//! `image-quality`: images in chat load at full resolution, or as the
//! original file, as Vencord's FixImagesQuality does.
//!
//! Phoenix asks Discord's media proxy for each attachment and embedded
//! image at the size it draws it: `?format=webp&width=...&height=...`. One
//! function builds that address, `fn(out: &mut String, url: &str, size:
//! &Option<(u32, u32)>, bounds: &Bounds, scale: f32, ...)`, from the
//! proxy link, the image's own size, the box it is drawn in (two `f64`s)
//! and the screen's scale. It is the only function loading both the
//! literal `format=webp` that is kept just before `quality=lossless` and
//! the literal `animated=true`, in 0.1.0.2208 and 0.1.0.2498. Since
//! 2.0.101652 it writes those texts with immediates instead, and copies
//! `quality=lossless` from a constant of its own. When the size
//! it works out is the image's own, it leaves `width` and `height` out.
//!
//! `full`: the detour gives it a box the image's own size (at most 2000 by
//! 1200 pixels' worth, scaled down to that beyond) and a scale of 1, so
//! Phoenix asks for the image at that size: whole for most images.
//! `original`: an attachment's address is then changed to the file itself
//! on `cdn.discordapp.com`, without the proxy's options. Both only shrink
//! the address, so it is changed in place.

use super::ClientTweak;
use crate::{sites::Site, tweaks::Tweak};
use iced_x86::{Code, Register};
use protoncord_hook::Image;
use std::sync::{
    Mutex, PoisonError,
    atomic::{AtomicU8, AtomicUsize, Ordering},
};

/// The literal the builder loads as `format=webp`, kept just before
/// `quality=lossless`, which it also loads.
const WEBP_LOSSLESS: &[u8] = b"format=webpquality=lossless";
const ANIMATED: &[u8] = b"animated=true";
/// The first eight bytes of `format=webp` and `animated=true`, as the
/// builder writes them since 2.0.101652 (`mov r64, imm64`).
const FORMAT_HEAD: &[u8; 8] = b"format=w";
const ANIMATED_HEAD: &[u8; 8] = b"animated";
/// The 16-byte constant it copies since then.
const QUALITY: &[u8] = b"quality=lossless";

/// Vencord's limit for images in chat: 2000 by 1200 pixels' worth.
const LIMIT: u64 = 2000 * 1200;

pub(crate) const TWEAK: Tweak = Tweak {
    title: "Image quality",
    sites: &["image_quality_media_url"],
    find,
    check,
    install,
};

pub(super) const CLIENT: ClientTweak = ClientTweak {
    name: protoncord_phoenix_api::TWEAK_IMAGE_QUALITY,
    feature: "client.image-quality",
    permission: "discord:interface",
    tweak: &TWEAK,
    accepts,
    apply,
};

const OFF: u8 = 0;
const FULL: u8 = 1;
const ORIGINAL: u8 = 2;

static MODE: AtomicU8 = AtomicU8::new(OFF);
static ORIGINAL_BUILD: AtomicUsize = AtomicUsize::new(0);
/// The changes logged since the mode was last set, each once.
static LOGGED: Mutex<Vec<String>> = Mutex::new(Vec::new());
/// The most kinds of change logged between two settings.
const MOST_LOGGED: usize = 32;

fn mode(value: &str) -> Option<u8> {
    match value {
        "full" => Some(FULL),
        "original" => Some(ORIGINAL),
        _ => None,
    }
}

fn accepts(value: &str) -> bool {
    mode(value).is_some()
}

fn apply(value: Option<&str>) {
    MODE.store(value.and_then(mode).unwrap_or(OFF), Ordering::Release);
    LOGGED.lock().unwrap_or_else(PoisonError::into_inner).clear();
}

/// The functions loading any of `targets`.
fn loaders(image: &Image, targets: &[usize]) -> Vec<usize> {
    let mut found: Vec<usize> = image
        .lea_references(targets)
        .into_iter()
        .filter_map(|(_, site)| image.function(site))
        .map(|(start, _)| start)
        .collect();
    found.sort_unstable();
    found.dedup();
    found
}

/// The functions that write `format=webp` and `animated=true` with
/// immediates and copy the constant `quality=lossless`: the builder since
/// 2.0.101652, where `String::from` of a short literal is inlined.
fn inline_builders(image: &Image) -> Vec<usize> {
    let quality = image.find_data(QUALITY);
    let text = |head: &[u8; 8]| u64::from_le_bytes(*head);
    let mut found: Vec<usize> = image
        .find_code_bytes(ANIMATED_HEAD)
        .into_iter()
        .filter_map(|at| image.function(at))
        .map(|(start, _)| start)
        .collect();
    found.sort_unstable();
    found.dedup();
    found.retain(|&start| {
        let Some(body) = crate::code::function(image, start) else {
            return false;
        };
        let writes = |head: &[u8; 8]| body.iter().any(|ins| ins.code() == Code::Mov_r64_imm64 && ins.immediate64() == text(head));
        writes(FORMAT_HEAD)
            && writes(ANIMATED_HEAD)
            && body.iter().any(|ins| ins.is_ip_rel_memory_operand() && quality.contains(&(ins.ip_rel_memory_address() as usize)))
    });
    found
}

/// The address builder: the one function loading both literals, or
/// writing them.
fn builder(image: &Image) -> Result<usize, String> {
    let webp: Vec<usize> = image.find_data(WEBP_LOSSLESS);
    let animated = loaders(image, &image.find_data(ANIMATED));
    let mut found: Vec<usize> = loaders(image, &webp).into_iter().filter(|function| animated.contains(function)).collect();
    found.extend(inline_builders(image));
    found.sort_unstable();
    found.dedup();
    match found[..] {
        [builder] => Ok(builder),
        _ => Err(format!("found {} media address builders, not 1", found.len())),
    }
}

fn find(image: &Image) -> Vec<Site> {
    vec![builder(image)]
}

/// The code at the cached site: the cache is of this very build, so a
/// search again would only find the same builder.
fn check(image: &Image, sites: &[usize]) -> Result<(), String> {
    if !keeps_size(image, sites[0]) {
        return Err("the media address builder no longer keeps the image's size".into());
    }
    Ok(())
}

/// Whether the builder keeps its fourth argument, the image's own size,
/// early on (`mov r15, r9` until 2.0.100863, `mov r14, r9` since), and
/// reads it as an `Option<(u32, u32)>`: its tag and the two.
fn keeps_size(image: &Image, builder: usize) -> bool {
    let Some(body) = crate::code::function(image, builder) else {
        return false;
    };
    let Some(kept) = body.iter().take(24).find_map(|ins| {
        (ins.code() == Code::Mov_r64_rm64 || ins.code() == Code::Mov_rm64_r64)
            .then(|| (ins.op0_register(), ins.op1_register()))
            .filter(|&(to, from)| {
                from == Register::R9
                    && matches!(to, Register::RBX | Register::RSI | Register::RDI | Register::R12 | Register::R13 | Register::R14 | Register::R15)
            })
            .map(|(to, _)| to)
    }) else {
        return false;
    };
    [0, 4, 8].iter().all(|&field| {
        body.iter().any(|ins| ins.code() == Code::Mov_r32_rm32 && ins.memory_base() == kept && ins.memory_index() == Register::None && ins.memory_displacement64() == field)
    })
}

unsafe fn install(image: &Image, sites: &[usize]) -> Result<(), String> {
    // SAFETY: the caller guarantees no thread runs the builder; the detour
    // has its ABI and passes every register and stack argument on.
    let original = unsafe { protoncord_hook::hook(image, sites[0], protoncord_hook::Detour::of(build as unsafe extern "C-unwind" fn(_, _, _, _, _, _, _, _, _, _, _, _) -> _))? };
    ORIGINAL_BUILD.store(original, Ordering::Release);
    Ok(())
}

/// What an address is, as far as the tweak cares.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    /// An attachment on `media.discordapp.net`.
    Attachment,
    /// An embed's image on `images-ext-N.discordapp.net`.
    External,
}

fn kind(url: &str) -> Option<Kind> {
    let rest = url.strip_prefix("https://")?;
    let (host, path) = rest.split_once('/')?;
    if host == "media.discordapp.net" && (path.starts_with("attachments/") || path.starts_with("ephemeral-attachments/")) {
        return Some(Kind::Attachment);
    }
    let number = host.strip_prefix("images-ext-")?.strip_suffix(".discordapp.net")?;
    (!number.is_empty() && number.bytes().all(|byte| byte.is_ascii_digit()) && path.starts_with("external/")).then_some(Kind::External)
}

/// The size to ask for an image of `width` by `height`: its own, or scaled
/// down to [`LIMIT`] pixels' worth.
fn capped(width: u32, height: u32) -> (f64, f64) {
    let pixels = u64::from(width) * u64::from(height);
    if pixels <= LIMIT {
        return (f64::from(width), f64::from(height));
    }
    let scale = (pixels as f64 / LIMIT as f64).sqrt();
    ((f64::from(width) / scale).round().max(1.0), (f64::from(height) / scale).round().max(1.0))
}

/// Whether a proxy address asks for a size of its own.
fn asks_size(url: &str) -> bool {
    url.split_once('?').is_some_and(|(_, query)| query.split('&').any(|pair| pair.starts_with("width=") || pair.starts_with("height=")))
}

/// The original file of an attachment's proxy address: on
/// `cdn.discordapp.com`, without the proxy's options.
fn original_file(url: &str) -> Option<String> {
    let rest = url.strip_prefix("https://media.discordapp.net/")?;
    let (path, query) = rest.split_once('?').unwrap_or((rest, ""));
    let kept: Vec<&str> = query
        .split('&')
        .filter(|pair| !pair.is_empty())
        .filter(|pair| {
            let name = pair.split('=').next().unwrap_or_default();
            !matches!(name, "format" | "width" | "height" | "quality" | "animated")
        })
        .collect();
    let mut link = format!("https://cdn.discordapp.com/{path}");
    if !kept.is_empty() {
        link.push('?');
        link.push_str(&kept.join("&"));
    }
    Some(link)
}

/// `width` and `height` of an image's own size, if Phoenix knows it.
unsafe fn own_size(size: usize) -> Option<(u32, u32)> {
    if size == 0 {
        return None;
    }
    // SAFETY: the builder's `&Option<(u32, u32)>`: a tag, then the two.
    let (tag, width, height) = unsafe {
        let words = size as *const u32;
        (words.read(), words.add(1).read(), words.add(2).read())
    };
    (tag != 0 && width > 0 && height > 0).then_some((width, height))
}

/// The `&str` Phoenix passed.
unsafe fn text<'a>(pointer: usize, length: usize) -> Option<&'a str> {
    if pointer == 0 || length > 64 * 1024 {
        return None;
    }
    // SAFETY: Phoenix's borrowed `&str`.
    std::str::from_utf8(unsafe { std::slice::from_raw_parts(pointer as *const u8, length) }).ok()
}

/// Writes `text` over the `String` at `out` when it is no longer.
unsafe fn shrink(out: usize, text: &str) -> bool {
    // SAFETY: the builder's output `String`: capacity, pointer, length.
    unsafe {
        let words = out as *mut usize;
        let (capacity, pointer, length) = (words.read(), words.add(1).read(), words.add(2).read());
        if pointer == 0 || text.len() > capacity || text.len() > length {
            return false;
        }
        std::ptr::copy(text.as_ptr(), pointer as *mut u8, text.len());
        words.add(2).write(text.len());
    }
    true
}

/// Logs a change the first time it is made. Only sizes and kinds, never
/// an address.
fn note(what: String) {
    let mut logged = LOGGED.lock().unwrap_or_else(PoisonError::into_inner);
    if logged.len() < MOST_LOGGED && !logged.contains(&what) {
        crate::log("client", "INFO", &format!("image-quality: {what}"));
        logged.push(what);
    }
}

type BuildFn = unsafe extern "C-unwind" fn(
    usize, usize, usize, usize, usize, usize, usize, usize, usize, usize, usize, usize,
) -> usize;

/// The builder's arguments: the output, the proxy link, the image's own
/// size, the box and the scale, then whatever else the build passes on
/// the stack, forwarded as it is.
#[allow(clippy::too_many_arguments)]
unsafe extern "C-unwind" fn build(
    out: usize, url: usize, length: usize, size: usize, bounds: usize, scale: usize,
    a7: usize, a8: usize, a9: usize, a10: usize, a11: usize, a12: usize,
) -> usize {
    // SAFETY: installed before Phoenix ran.
    let original: BuildFn = unsafe { std::mem::transmute(ORIGINAL_BUILD.load(Ordering::Acquire)) };
    let mode = MODE.load(Ordering::Acquire);
    // SAFETY: Phoenix's own arguments.
    let wanted = (mode != OFF && bounds != 0)
        .then(|| unsafe { text(url, length).and_then(kind).zip(own_size(size)) })
        .flatten();
    let Some((kind, (width, height))) = wanted else {
        // SAFETY: Phoenix's own arguments, passed on.
        return unsafe { original(out, url, length, size, bounds, scale, a7, a8, a9, a10, a11, a12) };
    };
    // The box: the image's size, with the rest of Phoenix's box as it was.
    let mut own = [0u8; 24];
    // SAFETY: the box is two `f64`s and two flags; 24 bytes are read.
    unsafe { std::ptr::copy_nonoverlapping(bounds as *const u8, own.as_mut_ptr(), own.len()) };
    let (box_width, box_height) = capped(width, height);
    own[..8].copy_from_slice(&box_width.to_le_bytes());
    own[8..16].copy_from_slice(&box_height.to_le_bytes());
    let one = (scale & !0xffff_ffff) | 1.0f32.to_bits() as usize;
    // SAFETY: Phoenix's arguments, with a box that lives across the call.
    let result = unsafe { original(out, url, length, size, own.as_ptr() as usize, one, a7, a8, a9, a10, a11, a12) };
    let _ = std::panic::catch_unwind(|| {
        // SAFETY: the builder's output, written by the call above.
        let built = unsafe {
            let words = out as *const usize;
            text(words.add(1).read(), words.add(2).read())
        };
        let Some(built) = built else { return };
        let what = match kind {
            Kind::Attachment => "an attachment",
            Kind::External => "an embedded image",
        };
        if mode == ORIGINAL && kind == Kind::Attachment {
            // SAFETY: as above; the original is never longer.
            if let Some(link) = original_file(built)
                && unsafe { shrink(out, &link) }
            {
                note(format!("{what} of {width} by {height} loads as its original file"));
            }
        } else if asks_size(built) {
            note(format!("{what} of {width} by {height} is asked for at most 2000 by 1200 pixels' worth"));
        } else {
            note(format!("{what} of {width} by {height} is asked for whole"));
        }
    });
    result
}

#[cfg(test)]
mod tests {
    use super::{Kind, asks_size, capped, kind, mode, original_file as original};

    #[test]
    fn sizes_asked() {
        assert!(asks_size("https://media.discordapp.net/attachments/1/2/a.png?format=webp&width=640&height=480"));
        assert!(!asks_size("https://media.discordapp.net/attachments/1/2/a.png?format=webp"));
        assert!(!asks_size("https://media.discordapp.net/attachments/1/2/width=3.png"));
    }

    #[test]
    fn values() {
        assert!(mode("full").is_some());
        assert!(mode("original").is_some());
        assert!(mode("").is_none());
        assert!(mode("FULL").is_none());
    }

    #[test]
    fn only_the_media_proxy() {
        assert_eq!(kind("https://media.discordapp.net/attachments/1/2/a.png?ex=1&is=2&hm=3"), Some(Kind::Attachment));
        assert_eq!(kind("https://media.discordapp.net/ephemeral-attachments/1/2/a.png"), Some(Kind::Attachment));
        assert_eq!(kind("https://images-ext-1.discordapp.net/external/abc/https/example.org/a.png"), Some(Kind::External));
        assert_eq!(kind("https://images-ext-12.discordapp.net/external/abc"), Some(Kind::External));
        assert_eq!(kind("https://cdn.discordapp.com/attachments/1/2/a.png"), None);
        assert_eq!(kind("https://media.discordapp.net/stickers/1.webp"), None);
        assert_eq!(kind("https://images-ext-x.discordapp.net/external/abc"), None);
        assert_eq!(kind("https://images-ext-1.discordapp.net.example.org/external/abc"), None);
        assert_eq!(kind("http://media.discordapp.net/attachments/1/2/a.png"), None);
    }

    #[test]
    fn large_images_are_scaled_to_the_limit() {
        assert_eq!(capped(800, 600), (800.0, 600.0));
        assert_eq!(capped(2000, 1200), (2000.0, 1200.0));
        let (width, height) = capped(8000, 6000);
        assert!((width * height - 2_400_000.0).abs() < 4000.0, "{width} x {height}");
        assert!((width / height - 8000.0 / 6000.0).abs() < 0.01);
        assert_eq!(capped(100_000, 1), (100_000.0, 1.0));
        let (width, height) = capped(1, 100_000_000);
        assert!(width >= 1.0 && height > 1.0);
    }

    #[test]
    fn originals_drop_the_proxy_options_and_keep_the_signature() {
        assert_eq!(
            original("https://media.discordapp.net/attachments/1/2/a.png?ex=6&is=7&hm=8&format=webp&quality=lossless&width=640&height=480").as_deref(),
            Some("https://cdn.discordapp.com/attachments/1/2/a.png?ex=6&is=7&hm=8")
        );
        assert_eq!(
            original("https://media.discordapp.net/attachments/1/2/a.gif?format=webp&animated=true").as_deref(),
            Some("https://cdn.discordapp.com/attachments/1/2/a.gif")
        );
        assert_eq!(original("https://images-ext-1.discordapp.net/external/a").as_deref(), None);
        let link = "https://media.discordapp.net/attachments/1/2/a.png?ex=6&format=webp";
        assert!(original(link).unwrap().len() <= link.len());
    }

    /// Runs the locator and check, offline, on the installed Phoenix and on
    /// the Windows x64 builds kept for offline checks. Skips what is not on
    /// this PC.
    #[test]
    fn finds_the_media_address_builder_on_every_windows_build() {
        let installed = std::env::var_os("PROTONCORD_PHOENIX").map(std::path::PathBuf::from).or_else(|| {
            protoncord_hook::location::installed()
        });
        let builds = installed
            .filter(|path| path.is_file())
            .map(|path| ("installed".to_owned(), path))
            .into_iter()
            .chain(protoncord_hook::builds::all().into_iter().filter(|(target, _)| target == "win-x64"));
        for (target, path) in builds {
            let image = protoncord_hook::Image::open(&path, None).unwrap_or_else(|error| panic!("{target}: {error}"));
            let sites: Vec<usize> =
                super::find(&image).into_iter().collect::<Result<_, _>>().unwrap_or_else(|error| panic!("{target}: {error}"));
            eprintln!("{target}: {:x?}", sites.iter().map(|site| site - image.base()).collect::<Vec<_>>());
            super::check(&image, &sites).unwrap_or_else(|error| panic!("{target}: {error}"));
        }
    }
}
