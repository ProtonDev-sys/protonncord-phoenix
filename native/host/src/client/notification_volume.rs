//! `notification-volume`: notification sounds play quieter, as Equicord's
//! NotificationVolume does. The value is a percentage of Phoenix's own
//! volume, from 0 to 100.
//!
//! Every notification sound, a message's or the overlay's, goes through one
//! function, `fn(&Request, cx)`, that logs `notification sound: playing`
//! and hands the request's volume, an `f32` the function reads with
//! `movss xmm6, [rdi + offset]` after `mov rdi, rcx`, to the sound player.
//! The tweak hooks it and scales that volume before Phoenix reads it.
//!
//! The preview in Settings > Notifications is another function, which logs
//! `preview` and plays at a constant volume:
//! `mov dword ptr [r8 + offset], 1.0`. The tweak writes the scaled volume
//! into that constant while it is on, so the preview sounds as the
//! notifications will, and hooks the preview to log that it played.

use super::ClientTweak;
use crate::{sites::Site, tweaks::Tweak};
use protoncord_hook::{Image, Pattern};
use std::sync::{
    Mutex, PoisonError,
    atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering},
};

/// The message the notification sound function logs. The preview's key,
/// `preview`, is kept just before it.
const PLAYING: &[u8] = b"notification sound: playing";
const PREVIEW: &[u8] = b"preview";
/// `mov rdi, rcx`.
const KEEPS_REQUEST: Pattern = Pattern::new("48 89 CF");
/// `movss xmm6, dword ptr [rdi + disp8]`: the request's volume.
const READS_VOLUME: Pattern = Pattern::new("F3 0F 10 77 ??");
/// `mov dword ptr [r8 + disp8], 1.0`: the preview's volume.
const PREVIEW_VOLUME: Pattern = Pattern::new("41 C7 40 ?? 00 00 80 3F");
/// Where the constant sits in that instruction.
const PREVIEW_CONSTANT: usize = 4;

pub(crate) const TWEAK: Tweak = Tweak {
    title: "Notification volume",
    sites: &["notification_sound", "notification_sound_preview", "notification_sound_preview_volume"],
    find,
    check,
    install,
};

pub(super) const CLIENT: ClientTweak = ClientTweak {
    name: protoncord_phoenix_api::TWEAK_NOTIFICATION_VOLUME,
    feature: "client.notification-volume",
    permission: "discord:notifications",
    tweak: &TWEAK,
    accepts,
    apply,
};

/// Whether a plugin asked, and the percentage.
static ON: AtomicBool = AtomicBool::new(false);
static PERCENT: AtomicU32 = AtomicU32::new(100);
/// Where the request keeps its volume.
static OFFSET: AtomicUsize = AtomicUsize::new(0);
static PLAY_ORIGINAL: AtomicUsize = AtomicUsize::new(0);
static PREVIEW_ORIGINAL: AtomicUsize = AtomicUsize::new(0);
/// The preview's constant, once installed.
static PREVIEW_SITE: Mutex<Option<usize>> = Mutex::new(None);

/// The functions loading `at`.
fn loaders(image: &Image, at: &[usize]) -> Vec<usize> {
    let mut found: Vec<usize> = image
        .lea_references(at)
        .into_iter()
        .filter_map(|(_, site)| image.function(site))
        .map(|(start, _)| start)
        .collect();
    found.sort_unstable();
    found.dedup();
    found
}

/// The notification sound function and the preview: the one loading the
/// message, and the one loading the key kept before it.
fn functions(image: &Image) -> Result<(usize, usize), String> {
    let messages = image.find_data(PLAYING);
    let keys: Vec<usize> = messages
        .iter()
        .filter_map(|&message| message.checked_sub(PREVIEW.len()))
        .filter(|&key| image.read(key, PREVIEW.len()) == Some(PREVIEW))
        .collect();
    let play = match loaders(image, &messages)[..] {
        [play] => play,
        ref found => return Err(format!("found {} functions that play a notification sound, not 1", found.len())),
    };
    let preview = match loaders(image, &keys)[..] {
        [preview] => preview,
        ref found => return Err(format!("found {} notification sound previews, not 1", found.len())),
    };
    Ok((play, preview))
}

/// Matches of `pattern` inside the function starting at `start`.
fn within(image: &Image, start: usize, pattern: Pattern) -> Vec<usize> {
    image.function_code(start).map(|code| pattern.find_in(code).into_iter().map(|at| start + at).collect()).unwrap_or_default()
}

/// The request's volume offset: the first read of it, after the function
/// keeps the request in `rdi`.
fn volume_offset(image: &Image, play: usize) -> Result<usize, String> {
    let kept = within(image, play, KEEPS_REQUEST).first().copied().ok_or("the notification sound function does not keep its request")?;
    let read = within(image, play, READS_VOLUME)
        .into_iter()
        .find(|&read| read > kept)
        .ok_or("the notification sound function does not read a volume")?;
    Ok(usize::from(image.read(read + 4, 1).ok_or("unreadable volume read")?[0]))
}

/// The preview's one constant volume.
fn preview_constant(image: &Image, preview: usize) -> Result<usize, String> {
    match within(image, preview, PREVIEW_VOLUME)[..] {
        [store] => Ok(store + PREVIEW_CONSTANT),
        ref found => Err(format!("found {} constant volumes in the notification sound preview, not 1", found.len())),
    }
}

fn find(image: &Image) -> Vec<Site> {
    match functions(image) {
        Ok((play, preview)) => vec![
            volume_offset(image, play).map(|_| play),
            Ok(preview),
            preview_constant(image, preview),
        ],
        Err(error) => vec![Err(error.clone()), Err(error.clone()), Err(error)],
    }
}

fn check(image: &Image, sites: &[usize]) -> Result<(), String> {
    let (play, preview) = functions(image)?;
    if [play, preview] != sites[..2] {
        return Err("the notification sound functions changed".into());
    }
    volume_offset(image, play)?;
    if preview_constant(image, preview)? != sites[2] {
        return Err("the notification sound preview's volume changed".into());
    }
    Ok(())
}

unsafe fn install(image: &Image, sites: &[usize]) -> Result<(), String> {
    OFFSET.store(volume_offset(image, sites[0])?, Ordering::Release);
    // SAFETY: the caller guarantees no thread runs the functions; each stub
    // keeps every register and stack argument for the original.
    unsafe {
        PLAY_ORIGINAL.store(protoncord_hook::hook(image, sites[0], play_stub as *const () as usize)?, Ordering::Release);
        PREVIEW_ORIGINAL.store(protoncord_hook::hook(image, sites[1], preview_stub as *const () as usize)?, Ordering::Release);
    }
    *PREVIEW_SITE.lock().unwrap_or_else(PoisonError::into_inner) = Some(sites[2]);
    Ok(())
}

/// Hands the request to [`scale`], then runs the notification sound
/// function with every register and stack argument as it was given.
#[unsafe(naked)]
unsafe extern "C" fn play_stub() {
    std::arch::naked_asm!(
        "push rcx",
        "push rdx",
        "push r8",
        "push r9",
        "sub rsp, 0x28",
        "call {scale}",
        "add rsp, 0x28",
        "pop r9",
        "pop r8",
        "pop rdx",
        "pop rcx",
        "jmp qword ptr [rip + {original}]",
        scale = sym scale,
        original = sym PLAY_ORIGINAL,
    )
}

/// Tells [`previewed`], then runs the preview as it was called.
#[unsafe(naked)]
unsafe extern "C" fn preview_stub() {
    std::arch::naked_asm!(
        "push rcx",
        "push rdx",
        "push r8",
        "push r9",
        "sub rsp, 0x28",
        "call {previewed}",
        "add rsp, 0x28",
        "pop r9",
        "pop r8",
        "pop rdx",
        "pop rcx",
        "jmp qword ptr [rip + {original}]",
        previewed = sym previewed,
        original = sym PREVIEW_ORIGINAL,
    )
}

/// Scales the volume of the request Phoenix is about to play.
unsafe extern "C" fn scale(request: *mut u8) {
    if !ON.load(Ordering::Acquire) || request.is_null() {
        return;
    }
    let percent = PERCENT.load(Ordering::Relaxed);
    let offset = OFFSET.load(Ordering::Acquire);
    // SAFETY: the request Phoenix passes the function, whose volume is the
    // `f32` it reads at `offset`; it plays from it once this returns.
    let volume = unsafe {
        let volume = request.add(offset).cast::<f32>();
        let scaled = volume.read_unaligned() * percent as f32 / 100.0;
        volume.write_unaligned(scaled);
        scaled
    };
    let _ = std::panic::catch_unwind(|| {
        crate::log("client", "INFO", &format!("a notification sound plays at {percent}% (volume {volume:.2})"));
    });
}

unsafe extern "C" fn previewed() {
    if !ON.load(Ordering::Acquire) {
        return;
    }
    let percent = PERCENT.load(Ordering::Relaxed);
    let _ = std::panic::catch_unwind(|| {
        crate::log("client", "INFO", &format!("the notification sound preview plays at {percent}%"));
    });
}

fn accepts(value: &str) -> bool {
    percent(value).is_some()
}

/// A whole percentage from 0 to 100.
fn percent(value: &str) -> Option<u32> {
    value.parse::<u32>().ok().filter(|percent| *percent <= 100)
}

fn apply(value: Option<&str>) {
    let percent = value.and_then(percent).unwrap_or(100);
    PERCENT.store(percent, Ordering::Relaxed);
    ON.store(value.is_some(), Ordering::Release);
    let Some(constant) = *PREVIEW_SITE.lock().unwrap_or_else(PoisonError::into_inner) else {
        return;
    };
    let volume = (percent as f32 / 100.0).to_le_bytes();
    let result = Image::main_module().and_then(|image| {
        // SAFETY: an aligned-or-not four-byte constant inside one
        // instruction; every value is a valid `f32`. The preview runs only
        // when the user clicks it.
        unsafe { image.patch(constant, &volume) }
    });
    match result {
        Err(error) => crate::log("client", "WARN", &format!("notification-volume could not change the preview: {error}")),
        Ok(()) => crate::log("client", "INFO", &format!("notification sounds play at {percent}%")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn takes_a_whole_percentage() {
        assert_eq!(percent("0"), Some(0));
        assert_eq!(percent("40"), Some(40));
        assert_eq!(percent("100"), Some(100));
        for bad in ["101", "-1", "50%", "", "half", "4.5"] {
            assert!(!accepts(bad), "{bad}");
        }
    }

    #[test]
    fn finds_the_notification_sound_on_every_windows_build() {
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
            let offset = volume_offset(&image, sites[0]).unwrap();
            eprintln!("{target}: play {:x}, preview {:x}, volume at +{offset:#x}", sites[0] - image.base(), sites[1] - image.base());
            assert_eq!(offset, 0x38, "{target}");
        }
    }
}
