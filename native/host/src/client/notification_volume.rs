//! `notification-volume`: notification sounds play quieter, as Equicord's
//! NotificationVolume does. The value is a percentage of Phoenix's own
//! volume, from 0 to 100.
//!
//! Every notification sound, a message's or the overlay's, goes through one
//! function, `fn(&Request, cx)`, that logs `notification sound: playing`
//! and hands the request's volume, an `f32` the function reads with
//! `movss xmm6, [rdi + offset]` after `mov rdi, rcx`, to the sound player.
//! It takes those two arguments only and returns nothing; on 2208 and 2498
//! one caller builds the request on its stack for the call, and the other
//! passes on one it was given, so the request may outlive the call. The
//! tweak's detour scales that volume, calls the function, and puts the
//! volume back as it was, so a request played again is scaled from its own
//! volume each time and none is left changed. It changes nothing in memory
//! Phoenix cannot write.
//!
//! The preview in Settings > Notifications is another function, which logs
//! `preview` and plays at a constant volume:
//! `mov dword ptr [r8 + offset], 1.0`. The tweak writes the scaled volume
//! into that constant while it is on, so the preview sounds as the
//! notifications will, and hooks the preview to log that it played.

use super::ClientTweak;
use crate::{sites::Site, tweaks::Tweak};
use protoncord_hook::{Image, Pattern};
use std::ffi::c_void;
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
/// `1.0`, as an `f32`'s bits: the preview's volume.
const FULL_VOLUME: u32 = 0x3f80_0000;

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

/// The preview's one constant volume: where the `1.0` is in its one `mov
/// dword ptr [reg + offset], 1.0` (into `r8`'s request until 2.0.100863,
/// `rcx`'s since).
fn preview_constant(image: &Image, preview: usize) -> Result<usize, String> {
    let body = crate::code::function(image, preview).unwrap_or_default();
    let stores: Vec<usize> = body
        .iter()
        .filter(|ins| {
            ins.code() == iced_x86::Code::Mov_rm32_imm32
                && ins.op0_kind() == iced_x86::OpKind::Memory
                && ins.memory_base().is_gpr64()
                && !matches!(ins.memory_base(), iced_x86::Register::RSP | iced_x86::Register::RBP)
                && ins.immediate32() == FULL_VOLUME
        })
        // The immediate ends the instruction.
        .map(|ins| ins.next_ip() as usize - 4)
        .collect();
    match stores[..] {
        [constant] if image.read(constant, 4) == Some(&FULL_VOLUME.to_le_bytes()) => Ok(constant),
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
    let &[play, preview, constant] = sites else {
        return Err("notification volume needs three sites".into());
    };
    let loads_play = crate::code::loads_text(image, play, PLAYING).is_some();
    let loads_preview = crate::code::function_loads(image, preview).is_some_and(|loads| {
        loads.into_iter().any(|(_, target)| {
            image.read(target, PREVIEW.len()) == Some(PREVIEW)
                && image.read(target + PREVIEW.len(), PLAYING.len()) == Some(PLAYING)
        })
    });
    if !loads_play || !loads_preview {
        return Err("the notification sound functions changed".into());
    }
    volume_offset(image, play)?;
    if preview_constant(image, preview)? != constant {
        return Err("the notification sound preview's volume changed".into());
    }
    Ok(())
}

unsafe fn install(image: &Image, sites: &[usize]) -> Result<(), String> {
    OFFSET.store(volume_offset(image, sites[0])?, Ordering::Release);
    // SAFETY: the caller guarantees no thread runs the functions. `play`
    // takes and passes on the function's two arguments; the preview's stub
    // keeps every register and stack argument for the original.
    unsafe {
        PLAY_ORIGINAL.store(protoncord_hook::hook(image, sites[0], protoncord_hook::Detour::of(play as unsafe extern "C-unwind" fn(_, _) -> _))?, Ordering::Release);
        PREVIEW_ORIGINAL.store(protoncord_hook::hook(image, sites[1], preview_stub as *const () as usize)?, Ordering::Release);
    }
    *PREVIEW_SITE.lock().unwrap_or_else(PoisonError::into_inner) = Some(sites[2]);
    Ok(())
}

/// The notification sound function: `fn(&Request, cx)`. It may unwind.
type PlayFn = unsafe extern "C-unwind" fn(*mut u8, *mut c_void);

/// Plays the request at the scaled volume, then puts its volume back.
unsafe extern "C-unwind" fn play(request: *mut u8, cx: *mut c_void) {
    let scaled = std::panic::catch_unwind(|| scale(request)).ok().flatten();
    // SAFETY: the original function, installed before Phoenix ran, called
    // with the arguments Phoenix gave.
    unsafe {
        let original: PlayFn = std::mem::transmute(PLAY_ORIGINAL.load(Ordering::Acquire));
        original(request, cx);
    }
    if let Some(scaled) = scaled {
        // SAFETY: the request was borrowed for the call and is still the
        // caller's; the volume was checked writable before.
        unsafe { scaled.undo() };
    }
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

/// A volume [`scale_volume`] changed, to put back after the sound.
struct Scaled {
    at: *mut f32,
    original: f32,
    scaled: f32,
}

impl Scaled {
    /// Puts the original volume back, unless something else changed it
    /// since.
    ///
    /// # Safety
    /// `at` must still be the volume [`scale_volume`] changed.
    unsafe fn undo(&self) {
        // SAFETY: as the caller guarantees; it was writable when scaled.
        unsafe {
            if self.at.read_unaligned().to_bits() == self.scaled.to_bits() {
                self.at.write_unaligned(self.original);
            }
        }
    }
}

/// Scales the volume at `at` to `percent` of itself, when it is memory
/// Phoenix can write.
///
/// # Safety
/// `at` must be readable for four bytes if it is committed memory.
unsafe fn scale_volume(at: *mut f32, percent: u32) -> Option<Scaled> {
    if at.is_null() || !crate::events::writable(at.cast(), size_of::<f32>()) {
        return None;
    }
    // SAFETY: committed, writable memory the caller vouches for.
    unsafe {
        let original = at.read_unaligned();
        let scaled = original * percent as f32 / 100.0;
        at.write_unaligned(scaled);
        Some(Scaled { at, original, scaled })
    }
}

/// Scales the volume of the request Phoenix is about to play.
fn scale(request: *mut u8) -> Option<Scaled> {
    if !ON.load(Ordering::Acquire) || request.is_null() {
        return None;
    }
    let percent = PERCENT.load(Ordering::Relaxed);
    let offset = OFFSET.load(Ordering::Acquire);
    // SAFETY: the request Phoenix passes the function, whose volume is the
    // `f32` it reads at `offset`.
    let Some(scaled) = (unsafe { scale_volume(request.add(offset).cast::<f32>(), percent) }) else {
        crate::log("client", "WARN", "a notification sound's volume cannot be changed; it plays as it is");
        return None;
    };
    crate::log("client", "INFO", &format!("a notification sound plays at {percent}% (volume {:.2})", scaled.scaled));
    Some(scaled)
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

    /// Kept in read-only data.
    static READ_ONLY: f32 = 0.8;

    #[test]
    fn a_request_played_again_is_scaled_from_its_own_volume() {
        let mut volume = Box::new(0.8f32);
        let at: *mut f32 = &mut *volume;
        for _ in 0..3 {
            // SAFETY: a live, writable `f32`.
            let scaled = unsafe { scale_volume(at, 50) }.expect("heap memory is writable");
            assert_eq!(unsafe { at.read() }, 0.4);
            unsafe { scaled.undo() };
            assert_eq!(unsafe { at.read() }, 0.8);
        }
        // A volume Phoenix changed during the sound is left as it is.
        let scaled = unsafe { scale_volume(at, 50) }.unwrap();
        unsafe { at.write(0.3) };
        unsafe { scaled.undo() };
        assert_eq!(*volume, 0.3);
    }

    #[test]
    fn read_only_memory_is_left() {
        let at = (&raw const READ_ONLY).cast_mut();
        // SAFETY: readable; it is not written, as it cannot be.
        assert!(unsafe { scale_volume(at, 50) }.is_none());
        assert!(unsafe { scale_volume(std::ptr::null_mut(), 50) }.is_none());
        assert_eq!(READ_ONLY, 0.8);
    }

    #[test]
    fn finds_the_notification_sound_on_every_windows_build() {
        let builds = protoncord_hook::builds::all().into_iter().filter(|(target, _)| target == "win-x64").chain(
            protoncord_hook::location::installed()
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
