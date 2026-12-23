//! `open-in-app`: links to Spotify, Steam, the Epic Games Store, TIDAL,
//! Apple Music, VRChat and Telegram open in their apps instead of the
//! browser, as Vencord's OpenInApp does.
//!
//! Phoenix opens a link through its imports of `ShellExecuteW` and
//! `ShellExecuteExW`, sometimes from another thread. The tweak replaces
//! both: while a plugin asks, an `https` link that one of the chosen apps
//! has a link for is opened as that app's link (`spotify://track/...`,
//! `steam://openurl/...`), and anything else is opened as Phoenix asked.
//! The rules are the host's own: a plugin only names the apps.

use super::ClientTweak;
use crate::{sites::Site, tweaks::Tweak};
use protoncord_hook::Image;
use std::{
    sync::{
        RwLock,
        atomic::{AtomicUsize, Ordering},
    },
};

const IMPORTS: [(&str, &str); 2] = [("shell32.dll", "ShellExecuteW"), ("shell32.dll", "ShellExecuteExW")];

pub(crate) const TWEAK: Tweak = Tweak {
    title: "Open in app",
    sites: &["open_in_app_shell_execute", "open_in_app_shell_execute_ex"],
    find,
    check,
    install,
};

pub(super) const CLIENT: ClientTweak = ClientTweak {
    name: protoncord_phoenix_api::TWEAK_OPEN_IN_APP,
    feature: "client.open-in-app",
    permission: "discord:interface",
    tweak: &TWEAK,
    accepts,
    apply,
};

/// The apps a link may open in, as a plugin names them.
pub(crate) const APPS: [&str; 7] = ["spotify", "steam", "epic", "tidal", "itunes", "vrcx", "telegram"];

/// The chosen apps, as a bit for each of [`APPS`]; 0 while off.
static CHOSEN: RwLock<u32> = RwLock::new(0);
static ORIGINALS: [AtomicUsize; 2] = [AtomicUsize::new(0), AtomicUsize::new(0)];

type Execute = unsafe extern "system" fn(isize, *const u16, *const u16, *const u16, *const u16, i32) -> isize;
type ExecuteEx = unsafe extern "system" fn(*mut u8) -> i32;

fn find(image: &Image) -> Vec<Site> {
    IMPORTS.iter().map(|&(dll, name)| image.find_import(dll, name).ok_or_else(|| format!("Phoenix does not import {name}"))).collect()
}

fn check(image: &Image, sites: &[usize]) -> Result<(), String> {
    for (&(dll, name), &site) in IMPORTS.iter().zip(sites) {
        if image.find_import(dll, name) != Some(site) {
            return Err(format!("the import slot of {name} moved"));
        }
    }
    Ok(())
}

unsafe fn install(image: &Image, sites: &[usize]) -> Result<(), String> {
    let detours = [execute as *const () as usize, execute_ex as *const () as usize];
    for (index, (&site, detour)) in sites.iter().zip(detours).enumerate() {
        let original = image.read_usize(site).filter(|&address| address != 0).ok_or("an import is not bound")?;
        ORIGINALS[index].store(original, Ordering::Release);
        // SAFETY: the detour has the function's signature, and the slot is
        // written whole.
        unsafe { image.patch(site, &detour.to_le_bytes())? };
    }
    Ok(())
}

/// The apps a value names, as bits, or `None` if it names one this host
/// does not know, or none.
fn chosen(value: &str) -> Option<u32> {
    let mut bits = 0;
    for name in value.split(',').map(str::trim) {
        bits |= 1 << APPS.iter().position(|app| *app == name)?;
    }
    (bits != 0).then_some(bits)
}

fn accepts(value: &str) -> bool {
    chosen(value).is_some()
}

fn apply(value: Option<&str>) {
    *CHOSEN.write().unwrap_or_else(std::sync::PoisonError::into_inner) = value.and_then(chosen).unwrap_or(0);
}

/// A path segment or ID safe to put in another link: letters, digits and
/// `-_.%~`, not empty.
fn plain(text: &str) -> bool {
    !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_alphanumeric() || b"-_.%~".contains(&byte))
}

/// The app link for `url` among the apps in `chosen`, and the app's name.
pub(crate) fn rewrite(url: &str, chosen: u32) -> Option<(&'static str, String)> {
    let rest = url.strip_prefix("https://")?;
    // A link with spaces or quotes is not one Phoenix made from a URL.
    if rest.bytes().any(|byte| byte <= b' ' || byte == b'"' || byte >= 0x7f) {
        return None;
    }
    let (address, fragment_and_query) = match rest.find(['?', '#']) {
        Some(at) => rest.split_at(at),
        None => (rest, ""),
    };
    let (host, path) = address.split_once('/').unwrap_or((address, ""));
    let host = host.to_ascii_lowercase();
    let segments: Vec<&str> = path.split('/').filter(|segment| !segment.is_empty()).collect();
    let wants = |app: &str| APPS.iter().position(|known| *known == app).is_some_and(|bit| chosen & (1 << bit) != 0);
    let link = match host.as_str() {
        "open.spotify.com" if wants("spotify") => {
            let segments = match segments.first() {
                Some(first) if first.starts_with("intl-") => &segments[1..],
                _ => &segments[..],
            };
            match segments {
                [kind, id, ..]
                    if ["track", "album", "artist", "playlist", "user", "episode", "prerelease", "show"].contains(kind)
                        && plain(id) =>
                {
                    ("spotify", format!("spotify://{kind}/{id}"))
                }
                _ => return None,
            }
        }
        "steamcommunity.com" | "store.steampowered.com" | "help.steampowered.com" if wants("steam") && !segments.is_empty() => {
            ("steam", format!("steam://openurl/https://{host}/{path}{fragment_and_query}"))
        }
        "store.epicgames.com" if wants("epic") && !segments.is_empty() && segments.iter().all(|segment| plain(segment)) => {
            ("epic", format!("com.epicgames.launcher://store/{}", segments.join("/")))
        }
        "tidal.com" | "listen.tidal.com" if wants("tidal") => {
            let segments = match segments.first() {
                Some(&"browse") => &segments[1..],
                _ => &segments[..],
            };
            match segments {
                [kind, id, ..]
                    if ["track", "album", "artist", "playlist", "user", "video", "mix"].contains(kind)
                        && id.bytes().all(|byte| byte.is_ascii_hexdigit() || byte == b'-')
                        && !id.is_empty() =>
                {
                    ("tidal", format!("tidal://{kind}/{id}"))
                }
                _ => return None,
            }
        }
        "music.apple.com" | "geo.music.apple.com" if wants("itunes") => {
            let segments = match segments.first() {
                Some(country) if country.len() == 2 && country.bytes().all(|byte| byte.is_ascii_lowercase()) => &segments[1..],
                _ => &segments[..],
            };
            match segments {
                [kind, name, rest @ ..]
                    if ["album", "artist", "playlist", "song", "curator"].contains(kind) && plain(name) && rest.len() <= 1 =>
                {
                    let id = match rest {
                        [id] if plain(id) => format!("/{id}"),
                        [] => String::new(),
                        _ => return None,
                    };
                    ("itunes", format!("itunes://music.apple.com/us/{kind}/{name}{id}"))
                }
                _ => return None,
            }
        }
        "vrchat.com" if wants("vrcx") => match &segments[..] {
            ["home", kind, id] if ["user", "avatar", "world", "group"].contains(kind) && plain(id) => {
                ("vrcx", format!("vrcx://{kind}/{id}"))
            }
            _ => return None,
        },
        "t.me" if wants("telegram") => match &segments[..] {
            [name] if name.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'_') && fragment_and_query.is_empty() => {
                ("telegram", format!("tg://resolve?domain={name}"))
            }
            _ => return None,
        },
        _ => return None,
    };
    Some(link)
}

/// The wide string at `pointer`, at most 4096 units.
unsafe fn wide(pointer: *const u16) -> Option<String> {
    if pointer.is_null() {
        return None;
    }
    let mut length = 0;
    // SAFETY: the shell's arguments are NUL-terminated.
    unsafe {
        while *pointer.add(length) != 0 {
            length += 1;
            if length > 4096 {
                return None;
            }
        }
        String::from_utf16(std::slice::from_raw_parts(pointer, length)).ok()
    }
}

/// Whether Windows has an app for links such as `link`: with none it asks
/// the user to find one in its store.
fn has_app(link: &str) -> bool {
    use windows_sys::Win32::UI::Shell::{ASSOCF_IS_PROTOCOL, ASSOCSTR_PROGID, AssocQueryStringW};
    let scheme: Vec<u16> = link.split(':').next().unwrap_or_default().encode_utf16().chain(Some(0)).collect();
    let mut length = 0;
    // SAFETY: a NUL-terminated name; with no buffer, only the length is
    // written.
    let found = unsafe {
        AssocQueryStringW(ASSOCF_IS_PROTOCOL, ASSOCSTR_PROGID, scheme.as_ptr(), std::ptr::null(), std::ptr::null_mut(), &mut length)
    };
    found >= 0 && length > 1
}

/// The app link to open instead of `file`, NUL-terminated, if any.
unsafe fn instead(file: *const u16) -> Option<Vec<u16>> {
    let chosen = *CHOSEN.read().unwrap_or_else(std::sync::PoisonError::into_inner);
    if chosen == 0 {
        return None;
    }
    // SAFETY: the caller's NUL-terminated string.
    let url = unsafe { wide(file) }?;
    let (app, link) = rewrite(&url, chosen)?;
    // Without the app, the link opens in the browser as it would have.
    if !has_app(&link) {
        return None;
    }
    crate::log("client", "INFO", &format!("opened a link in its app: {app}"));
    Some(link.encode_utf16().chain(Some(0)).collect())
}

unsafe extern "system" fn execute(
    window: isize,
    verb: *const u16,
    file: *const u16,
    parameters: *const u16,
    directory: *const u16,
    show: i32,
) -> isize {
    // SAFETY: Phoenix's own argument.
    let link = std::panic::catch_unwind(|| unsafe { instead(file) }).ok().flatten();
    let file = link.as_ref().map_or(file, |link| link.as_ptr());
    // SAFETY: installed before the slot is used; Phoenix's own arguments,
    // or a NUL-terminated link that lives across the call.
    unsafe {
        std::mem::transmute::<usize, Execute>(ORIGINALS[0].load(Ordering::Acquire))(window, verb, file, parameters, directory, show)
    }
}

unsafe extern "system" fn execute_ex(info: *mut u8) -> i32 {
    // SAFETY: installed before the slot is used.
    let original = unsafe { std::mem::transmute::<usize, ExecuteEx>(ORIGINALS[1].load(Ordering::Acquire)) };
    if info.is_null() {
        // SAFETY: Phoenix's own argument.
        return unsafe { original(info) };
    }
    // SAFETY: SHELLEXECUTEINFOW keeps lpFile at 24.
    let slot = unsafe { info.add(24) as *mut *const u16 };
    // SAFETY: Phoenix's own structure and string.
    match std::panic::catch_unwind(|| unsafe { instead(*slot) }).ok().flatten() {
        // SAFETY: the structure is the caller's, written only for the call
        // and put back after it; the link lives across the call.
        Some(link) => unsafe {
            let before = *slot;
            *slot = link.as_ptr();
            let result = original(info);
            *slot = before;
            result
        },
        // SAFETY: Phoenix's own argument.
        None => unsafe { original(info) },
    }
}

#[cfg(test)]
mod tests {
    use super::{APPS, chosen, has_app, rewrite};

    const ALL: u32 = (1 << APPS.len()) - 1;

    #[test]
    fn an_app_is_asked_only_where_there_is_one() {
        assert!(has_app("https://discord.com"));
        assert!(!has_app("no-such-app-here://open"));
    }

    #[test]
    fn values_name_known_apps() {
        assert_eq!(chosen("spotify"), Some(1));
        assert_eq!(chosen("spotify, steam"), Some(3));
        assert_eq!(chosen(""), None);
        assert_eq!(chosen("spotify,winamp"), None);
    }

    #[test]
    fn links_become_app_links() {
        let cases = [
            ("https://open.spotify.com/track/4cOdK2wGLETKBW3PvgPWqT?si=abc", "spotify://track/4cOdK2wGLETKBW3PvgPWqT"),
            ("https://open.spotify.com/intl-de/album/1A2b3C", "spotify://album/1A2b3C"),
            ("https://store.steampowered.com/app/620/Portal_2/", "steam://openurl/https://store.steampowered.com/app/620/Portal_2/"),
            ("https://store.epicgames.com/en-US/p/fortnite", "com.epicgames.launcher://store/en-US/p/fortnite"),
            ("https://tidal.com/browse/track/12345", "tidal://track/12345"),
            ("https://music.apple.com/gb/album/some-album/1440857781?i=1", "itunes://music.apple.com/us/album/some-album/1440857781"),
            ("https://vrchat.com/home/world/wrld_abc-123", "vrcx://world/wrld_abc-123"),
            ("https://t.me/durov", "tg://resolve?domain=durov"),
        ];
        for (url, link) in cases {
            assert_eq!(rewrite(url, ALL).map(|(_, link)| link).as_deref(), Some(link), "{url}");
        }
    }

    #[test]
    fn only_chosen_apps_and_plain_links() {
        let url = "https://open.spotify.com/track/4cOdK2wGLETKBW3PvgPWqT";
        assert!(rewrite(url, chosen("steam").unwrap()).is_none());
        assert!(rewrite("http://open.spotify.com/track/abc", ALL).is_none());
        assert!(rewrite("https://open.spotify.com/track/a\"b", ALL).is_none());
        assert!(rewrite("https://open.spotify.com/track/a b", ALL).is_none());
        assert!(rewrite("https://open.spotify.com/", ALL).is_none());
        assert!(rewrite("https://open.spotify.com.example.org/track/abc", ALL).is_none());
        assert!(rewrite("https://example.org/track/abc", ALL).is_none());
        assert!(rewrite("https://t.me/joinchat/abc", ALL).is_none());
    }
}
