//! Small changes to Phoenix that plugins switch on: each a few sites found
//! once per build and cached with the others, checked and installed before
//! Phoenix's entry point, and doing nothing until a plugin asks.
//!
//! A tweak names its sites, finds them, checks the code at them and
//! installs. Adding one means adding it to [`TWEAKS`]; the site cache, the
//! Developer page and the log pick it up from there.

use crate::sites::Site;
use protoncord_hook::Image;
use std::sync::OnceLock;

pub(crate) struct Tweak {
    /// What the Developer page and the log call it.
    pub(crate) title: &'static str,
    /// Its sites' names in the cache, unique among all tweaks.
    pub(crate) sites: &'static [&'static str],
    /// Searches the image; returns one result per name in `sites`.
    pub(crate) find: fn(&Image) -> Vec<Site>,
    /// Checks that the code at the sites is what the tweak expects.
    pub(crate) check: fn(&Image, &[usize]) -> Result<(), String>,
    /// Installs the tweak at checked sites. Called once, before Phoenix's
    /// entry point, while no thread runs the code at them.
    pub(crate) install: unsafe fn(&Image, &[usize]) -> Result<(), String>,
}

const TWEAKS: &[&Tweak] = &[
    &crate::metrics::TWEAK,
    &crate::client::NO_F1_TWEAK,
    &crate::client::TITLE_TWEAK,
    &crate::client::ALWAYS_TRUST_TWEAK,
    &crate::client::NO_SYSTEM_BADGE_TWEAK,
    &crate::client::NO_MIDDLE_CLICK_OPEN_TWEAK,
    &crate::events::TWEAK,
    &crate::commands::TWEAK,
    &crate::client::CUSTOM_IDLE_TWEAK,
    &crate::client::DISABLE_CALL_IDLE_TWEAK,
    &crate::client::MULTI_VOICE_TWEAK,
    &crate::client::NO_RPC_TWEAK,
    &crate::client::PLATFORM_TWEAK,
    &crate::client::OPEN_IN_APP_TWEAK,
    &crate::client::NOTIFICATION_VOLUME_TWEAK,
    &crate::client::NO_PENDING_COUNT_TWEAK,
    &crate::client::IMAGE_QUALITY_TWEAK,
    &crate::client::YOUTUBE_ADBLOCK_TWEAK,
    &crate::client::NO_MASKED_PASTE_TWEAK,
    &crate::client::LONG_MESSAGES_TWEAK,
    &crate::client::EXPERIMENTS_TWEAK,
    &crate::client::EXPAND_ROLES_TWEAK,

    &crate::expressions::EMOJI_AUTOCOMPLETE_TWEAK,
    &crate::reactions::TWEAK,
    &crate::picks::GIF_PICK_TWEAK,
    &crate::picks::STICKER_PICK_TWEAK,
    &crate::chat::TWEAK,
    &crate::chat::PANE,
    &crate::spotify_sync::TWEAK,
    &crate::header::TWEAK,
    &crate::text_size::TWEAK,
    &crate::profiles::TWEAK,
    &crate::navigation::TWEAK,
    &crate::presence::TWEAK,
    &crate::members::TWEAK,
    &crate::member_rows::TWEAK,
    &crate::member_rows::ROWS_TWEAK,
    &crate::member_rows::SUBTITLE_TWEAK,
    &crate::sounds::TWEAK,
    &crate::lists::TWEAK,
    &crate::hover_bar::TWEAK,
    &crate::quick_reactions::TWEAK,
    &crate::spans::TWEAK,
    &crate::send_wait::TWEAK,
];

/// What became of each tweak at startup.
static REPORT: OnceLock<Vec<Result<(), String>>> = OnceLock::new();

/// Every tweak's site names, in order.
pub(crate) fn names() -> impl Iterator<Item = &'static str> {
    TWEAKS.iter().flat_map(|tweak| tweak.sites.iter().copied())
}

/// Static read-only data needles used across tweaks, pre-scanned in a single
/// pass by [`Sites::find`].
pub(crate) fn search_needles() -> Vec<&'static [u8]> {
    const CLSID_TASKBAR_LIST: [u8; 16] = [
        0x44, 0xf3, 0xfd, 0x56, 0x6d, 0xfd, 0xd0, 0x11, 0x95, 0x8a, 0x00, 0x60, 0x97, 0xc9, 0xa0,
        0x90,
    ];
    const REACTION_KEY_TEMPLATE: [u8; 13] =
        [b'a', b'_', 1, b'<', 0xc0, 1, b':', 0xc0, 1, b':', 0xc0, 1, b'>'];
    let mut needles: Vec<&'static [u8]> = vec![
        b"libdiscord.masked_link.trusted",
        b"call_idle_disconnect",
        crate::client::MULTI_VOICE_JOIN,
        b"TOGGLE_HELP",
        &CLSID_TASKBAR_LIST,
        b"notification sound: playing",
        b"Discord Client",
        b"COMMAND_SHRUG_DESCRIPTION",
        b"unknown command /\xc0",
        b"getBuiltInCommands",
        b"new_nick",
        b"delete_messages",
        b"markup/src\\emoji\\search.rs",
        b"\x05name-\xc0\x00\trole-dot-",
        b"mentionable",
        b"unicode_emoji",
        b"permissions",
        b"position",
        b"owner_id",
        b"discovery_splash",
        b"home_header",
        b"ops\\monitoring.rs",
        b"history: opened for a jump",
        b"PresenceUpdatestatussinceactivitiesafk",
        b"op 3 presence update",
        b"UserProfileuseruser_profilebadges",
        b"useruser_profilebadges",
        b"profile.roles-toggle",
        &REACTION_KEY_TEMPLATE,
        b"\x1a/me/player/play?device_id=\xc0",
        b".SystemUIFont",
    ];
    needles.extend(crate::events::event_needles());
    needles
}

/// Static code patterns used across tweaks, pre-scanned in a single pass by
/// [`Sites::find`].
pub(crate) fn search_patterns() -> Vec<protoncord_hook::Pattern> {
    let mut patterns = vec![crate::client::NO_F1_KEY_TEST, crate::members::ID_HASH];
    patterns.extend(crate::client::MULTI_VOICE_LOCKS);
    patterns
}

/// Searches for every tweak's sites, in the order of [`names`].
pub(crate) fn find(image: &Image) -> Vec<Site> {
    let mut results: Vec<Vec<Site>> = vec![Vec::new(); TWEAKS.len()];
    let results_ptr = results.as_mut_ptr() as usize;
    let next = std::sync::atomic::AtomicUsize::new(0);
    let workers = if protoncord_hook::image::parallel_enabled() {
        std::thread::available_parallelism()
            .map(|n| n.get().min(TWEAKS.len()))
            .unwrap_or(1)
    } else {
        1
    };
    if workers <= 1 {
        for (index, tweak) in TWEAKS.iter().enumerate() {
            let mut found = (tweak.find)(image);
            found.resize_with(tweak.sites.len(), || {
                Err("its finder returned too few sites".into())
            });
            found.truncate(tweak.sites.len());
            results[index] = found;
        }
    } else {
        std::thread::scope(|scope| {
            for _ in 0..workers {
                scope.spawn(|| {
                    loop {
                        let index = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        if index >= TWEAKS.len() {
                            break;
                        }
                        let tweak = TWEAKS[index];
                        let mut found = (tweak.find)(image);
                        found.resize_with(tweak.sites.len(), || {
                            Err("its finder returned too few sites".into())
                        });
                        found.truncate(tweak.sites.len());
                        // SAFETY: each `index` is claimed by at most one worker.
                        unsafe {
                            *(results_ptr as *mut Vec<Site>).add(index) = found;
                        }
                    }
                });
            }
        });
    }
    results.into_iter().flatten().collect()
}

/// Each tweak's sites, checked: the addresses, or why it cannot be made.
pub(crate) fn plan(image: &Image, sites: &[Site]) -> Vec<Result<Vec<usize>, String>> {
    let mut slices: Vec<&[Site]> = Vec::with_capacity(TWEAKS.len());
    let mut rest = sites;
    for tweak in TWEAKS {
        let (own, next) = rest.split_at(tweak.sites.len().min(rest.len()));
        slices.push(own);
        rest = next;
    }
    let check_one = |index: usize| -> Result<Vec<usize>, String> {
        let tweak = TWEAKS[index];
        let own = slices[index];
        let addresses: Vec<usize> = own.iter().cloned().collect::<Result<_, _>>()?;
        if addresses.len() != tweak.sites.len() {
            return Err("its sites are missing from the cache".into());
        }
        (tweak.check)(image, &addresses)?;
        Ok(addresses)
    };
    if !protoncord_hook::image::parallel_enabled() || TWEAKS.len() <= 1 {
        return (0..TWEAKS.len()).map(check_one).collect();
    }
    let workers = std::thread::available_parallelism()
        .map(|n| n.get().min(4).min(TWEAKS.len()))
        .unwrap_or(1);
    if workers <= 1 {
        return (0..TWEAKS.len()).map(check_one).collect();
    }
    let mut results: Vec<Result<Vec<usize>, String>> =
        (0..TWEAKS.len()).map(|_| Err(String::new())).collect();
    let results_ptr = results.as_mut_ptr() as usize;
    let next = std::sync::atomic::AtomicUsize::new(0);
    std::thread::scope(|scope| {
        for _ in 0..workers {
            scope.spawn(|| {
                loop {
                    let index = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    if index >= TWEAKS.len() {
                        break;
                    }
                    let outcome = check_one(index);
                    // SAFETY: each `index` is claimed by at most one worker.
                    unsafe {
                        *(results_ptr as *mut Result<Vec<usize>, String>).add(index) = outcome;
                    }
                }
            });
        }
    });
    results
}

/// Whether a tweak failed its check although all its sites were found: the
/// code at a cached site no longer matches.
pub(crate) fn stale(sites: &[Site], plans: &[Result<Vec<usize>, String>]) -> bool {
    let mut rest = sites;
    TWEAKS.iter().zip(plans).any(|(tweak, plan)| {
        let (own, next) = rest.split_at(tweak.sites.len().min(rest.len()));
        rest = next;
        plan.is_err() && own.len() == tweak.sites.len() && own.iter().all(Result::is_ok)
    })
}

/// # Safety
/// Must be called once, before Phoenix's entry point, while no thread runs
/// the code at the sites.
pub(crate) unsafe fn install(image: &Image, plans: Vec<Result<Vec<usize>, String>>) {
    let report = TWEAKS
        .iter()
        .zip(plans)
        // SAFETY: the caller's guarantee, passed on.
        .map(|(tweak, plan)| {
            plan.and_then(|sites| unsafe {
                crate::startup::guarded(image, tweak.title, || (tweak.install)(image, &sites))
            })
        })
        .collect();
    let _ = REPORT.set(report);
}

/// Whether the tweak titled `title` was installed, or why not.
pub(crate) fn status(title: &str) -> Result<(), String> {
    let report = REPORT.get().ok_or("startup preparation did not run")?;
    TWEAKS
        .iter()
        .zip(report)
        .find(|(tweak, _)| tweak.title == title)
        .map(|(_, result)| result.clone())
        .unwrap_or_else(|| Err(format!("no tweak is titled {title}")))
}

/// Every tweak by title, with what became of it.
pub(crate) fn report() -> Vec<(&'static str, Option<Result<(), String>>)> {
    let report = REPORT.get();
    TWEAKS
        .iter()
        .enumerate()
        .map(|(index, tweak)| (tweak.title, report.and_then(|report| report.get(index).cloned())))
        .collect()
}

#[cfg(test)]
mod tests {
    use protoncord_hook::Image;

    /// Each build's failing tweaks, and why; `PROTONCORD_TWEAKS_STRICT`
    /// fails the test on any.
    #[test]
    fn plans_every_tweak_on_every_windows_build() {
        let mut failed = Vec::new();
        for exe in crate::windows_builds() {
            let image = Image::open(&exe, None).unwrap();
            let _calls = image.index_search(&super::search_patterns(), &super::search_needles());
            let sites = super::find(&image);
            let plans = super::plan(&image, &sites);
            for (tweak, plan) in super::TWEAKS.iter().zip(plans) {
                if let Err(why) = plan {
                    eprintln!("{}: {}: {why}", exe.display(), tweak.title);
                    failed.push(tweak.title);
                }
            }
        }
        assert!(failed.is_empty() || std::env::var_os("PROTONCORD_TWEAKS_STRICT").is_none(), "{failed:?}");
    }

    /// How long each tweak's check takes on the installed Phoenix, as a
    /// start with cached sites runs it: on a freshly opened image, with no
    /// search done.
    #[test]
    #[ignore = "reads the installed Phoenix twice; run with --ignored --nocapture"]
    fn times_each_tweak_check_on_the_installed_build() {
        let Some(exe) = protoncord_hook::builds::installed() else { return };
        let rvas: Vec<Result<usize, String>> = {
            let image = Image::open(&exe, None).unwrap();
            let _calls = image.index_search(&super::search_patterns(), &super::search_needles());
            super::find(&image).into_iter().map(|site| site.map(|address| address - image.base())).collect()
        };
        let image = Image::open(&exe, None).unwrap();
        let mut rest: &[Result<usize, String>] = &rvas;
        let mut times = Vec::new();
        let all = std::time::Instant::now();
        for tweak in super::TWEAKS {
            let (own, next) = rest.split_at(tweak.sites.len());
            rest = next;
            let Ok(addresses) = own.iter().map(|site| site.clone().map(|rva| rva + image.base())).collect::<Result<Vec<_>, _>>() else {
                continue;
            };
            let start = std::time::Instant::now();
            let result = (tweak.check)(&image, &addresses);
            times.push((start.elapsed(), tweak.title, result.err()));
        }
        let total = all.elapsed();
        times.sort_by(|a, b| b.0.cmp(&a.0));
        for (time, title, error) in &times {
            eprintln!("{time:>12.1?} {title} {}", error.as_deref().unwrap_or(""));
        }
        eprintln!("all checks, one after another: {total:.1?}");
    }

    #[test]
    fn site_names_are_unique_and_distinct_from_the_fixed_ones() {
        let mut names: Vec<&str> = super::names().collect();
        let count = names.len();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), count, "a tweak site name is used twice");
        for name in names {
            assert!(!crate::sites::fixed_names().contains(&name), "{name} is also a fixed site");
        }
    }
}
