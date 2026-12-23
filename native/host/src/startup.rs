//! Changes Phoenix while it is still in the loader: the ProtonnCord
//! settings page, the forced-redraw token and the other features' hooks.
//!
//! This runs on Phoenix's main thread before its entry point, so it adds
//! directly to startup time. With cached sites it only decodes a handful of
//! functions. A healthy build normally needs just one full search.

use crate::{
    compatibility::{self, Build, Record, check, task},
    crash_guard,
    Logger, blocked_messages, composer, editing, palette, projection, quests, reveal, send,
    settings,
    sites::{self, Sites},
    spotify, translation, window,
};
use protoncord_hook::Image;
use std::{
    path::PathBuf,
    sync::{Mutex, OnceLock, PoisonError},
    time::{Duration, Instant},
};
use windows_sys::Win32::System::Memory::{GetProcessHeap, HeapCompact};

/// UI hooks are frozen before Phoenix starts. The folder watcher only changes plugin state.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct UiFeatures {
    pub(crate) messaging: bool,
    pub(crate) translation: bool,
    pub(crate) theme: bool,
}

impl UiFeatures {
    #[cfg(test)]
    pub(crate) fn include(&mut self, capabilities: &[String]) {
        for capability in capabilities {
            match capability.as_str() {
                "messaging" => self.messaging = true,
                "translation" => self.translation = true,
                _ => {}
            }
        }
    }

    /// Every UI hook. They are installed whether or not a plugin or theme
    /// uses them yet, so switching one on later never needs a restart; an
    /// unused hook passes Phoenix's own result through.
    const ALL: Self = Self {
        messaging: true,
        translation: true,
        theme: true,
    };

    pub(crate) fn needs_restart(self, capabilities: &[String]) -> bool {
        capabilities
            .iter()
            .any(|capability| match capability.as_str() {
                "messaging" => !self.messaging,
                "translation" => !self.translation,
                _ => false,
            })
    }
}

static SELECTED: OnceLock<UiFeatures> = OnceLock::new();

pub(crate) fn selected() -> UiFeatures {
    SELECTED.get().copied().unwrap_or_default()
}

pub(crate) fn palette_deferred() -> bool {
    matches!(REPORT.get(), Some(Ok(report)) if report.palette.is_none())
}

pub(crate) fn palette_status() -> Result<(), &'static str> {
    match REPORT.get() {
        Some(Ok(report)) => report
            .palette
            .as_ref()
            .ok_or("Restart Phoenix to apply the selected theme.")?
            .as_ref()
            .map(|_| ())
            .map_err(String::as_str),
        _ => Err("Theme startup preparation is unavailable."),
    }
}

struct Report {
    elapsed: Duration,
    /// How much of that went to finding and checking the sites, before
    /// anything was installed.
    planned: Duration,
    cache: CacheStatus,
    /// Searches of the whole image that neither the cache nor the index
    /// answered: none, on a start with a verified cache.
    searches: usize,
    settings: Result<(), String>,
    redraw: Result<(), String>,
    send: Result<(), String>,
    palette: Option<Result<usize, String>>,
    fonts: Option<Result<(), String>>,
    composer: Option<Result<(), String>>,
    reveal: Option<Result<(), String>>,
    projection: Option<Result<(), String>>,
    editing: Option<Result<(), String>>,
    quests: Result<(), String>,
    translation: Option<Result<(), String>>,
    spotify: Result<(), String>,
    blocked_messages: Result<(), String>,
    backdrop: Result<(), String>,
}

static REPORT: OnceLock<Result<Report, String>> = OnceLock::new();
static BUILD: OnceLock<Build> = OnceLock::new();
/// Formatted cache write prepared during startup and flushed on the host's
/// background worker thread so startup never blocks on filesystem writes.
static PENDING_CACHE: Mutex<Option<(PathBuf, String)>> = Mutex::new(None);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SiteKind {
    SettingsUi,
    WindowRedraw,
    SendGuard,
    QuestBar,
    Translation,
    /// The message menu, for plugins' items: Translate's menu hooks without
    /// its message rendering.
    Menus,
    Spotify,
    BlockedMessages,
    Render,
}

/// Reports whether a Phoenix startup site was installed, or why not.
pub(crate) fn site_status(site: SiteKind) -> Result<(), String> {
    match REPORT.get() {
        Some(Ok(report)) => match site {
            SiteKind::SettingsUi => report.settings.clone(),
            SiteKind::WindowRedraw => report.redraw.clone(),
            SiteKind::SendGuard => report.send.clone(),
            SiteKind::QuestBar => report.quests.clone().and(report.settings.clone()),
            SiteKind::Spotify => report.spotify.clone(),
            SiteKind::BlockedMessages => report.blocked_messages.clone(),
            // Changed text is drawn by the row projection; hiding also
            // needs the timeline filter, which renderers check for.
            SiteKind::Render => report
                .projection
                .clone()
                .unwrap_or_else(|| Err("message rows are not hooked".into())),
            SiteKind::Translation => report
                .translation
                .clone()
                .unwrap_or_else(|| Err("Restart Phoenix to enable translation.".into()))
                .and_then(|()| translation::translate_status())
                .and(report.settings.clone())
                .and(report.send.clone()),
            SiteKind::Menus => report
                .translation
                .clone()
                .unwrap_or_else(|| Err("Restart Phoenix to enable the message menu.".into()))
                .and(report.settings.clone()),
        },
        Some(Err(error)) => Err(error.clone()),
        None => Err("startup preparation did not run".to_owned()),
    }
}

/// Identify the running image once. A failure to read it or prepare the
/// host must not unwind into Phoenix or start a half-prepared plugin manager.
pub(crate) fn prepare() -> crash_guard::Mode {
    let result = std::panic::catch_unwind(|| {
        let image = Image::main_module()?;
        let build = BUILD.get_or_init(|| Build::of(&image, std::env::current_exe().ok().as_deref()));
        crate::timeline::step("identified");
        if crash_guard::begin(&image, &build.id) == crash_guard::Mode::Off {
            return Ok(None);
        }
        crate::timeline::step("guarded");
        // The test shell must precede any feature that uses it.
        crate::probe_open::install();
        run(image, build).map(Some)
    })
    .unwrap_or_else(|_| Err("startup preparation panicked".to_owned()));
    let report = match result {
        Ok(Some(report)) => Ok(report),
        Ok(None) => return crash_guard::Mode::Off,
        Err(error) => Err(error),
    };
    let mode = if report.is_ok() { crash_guard::Mode::On } else { crash_guard::Mode::Off };
    let _ = REPORT.set(report);
    mode
}

pub(crate) fn build_label() -> &'static str {
    BUILD.get().map_or("Discord Phoenix", |build| build.label.as_str())
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum CacheStatus {
    Verified,
    New,
    Rebuilt,
    Retry,
    Recovery,
    Uncached,
}

impl CacheStatus {
    fn label(self) -> &'static str {
        match self {
            Self::Verified => "Verified cache",
            Self::New => "First scan",
            Self::Rebuilt => "Cache rebuilt",
            Self::Retry => "Compatibility recheck",
            Self::Recovery => "Rechecked after a crash",
            Self::Uncached => "Uncached scan",
        }
    }
}

fn load_cached_developer_icon(local: &std::path::Path, key: &str) -> Option<u16> {
    let path = Record::Icon.path(local, key);
    let bytes = compatibility::read(&path, 256).ok()?;
    let mut lines = compatibility::verified(std::str::from_utf8(&bytes).ok()?)?.lines();
    if lines.next()? != key {
        return None;
    }
    let icon = lines.next()?.parse::<u16>().ok()?;
    (icon != 0 && lines.next().is_none()).then_some(icon)
}

pub(crate) fn save_developer_icon(icon: u16) {
    let (Some(build), Ok(local)) = (BUILD.get(), crate::local_directory()) else { return };
    if icon != 0 && build.cacheable {
        let text = compatibility::checked(&format!("{}\n{icon}\n", build.id));
        let _ = compatibility::write(&Record::Icon.path(&local, &build.id), text.as_bytes());
    }
}

/// One feature's [`check`], timed.
fn checked<T>(name: &'static str, work: impl FnOnce() -> Result<T, String> + std::panic::UnwindSafe) -> Result<T, String> {
    crate::timeline::part("check", name, || check(work))
}

/// The per-feature plans for one set of sites.
struct Plans {
    settings: Result<settings::Plan, String>,
    redraw: Result<window::Refresh, String>,
    send: Result<send::Plan, String>,
    palette: Option<Result<palette::Plan, String>>,
    fonts: Option<Result<crate::fonts::Plan, String>>,
    composer: Option<Result<composer::Plan, String>>,
    reveal: Option<Result<reveal::Plan, String>>,
    projection: Option<Result<projection::Plan, String>>,
    editing: Option<Result<usize, String>>,
    quests: Result<quests::Plan, String>,
    translation: Option<Result<translation::Plan, String>>,
    spotify: Result<spotify::Plan, String>,
    blocked_messages: Result<blocked_messages::Plan, String>,
    tweaks: Vec<Result<Vec<usize>, String>>,
}

impl Plans {
    fn new(image: &Image, sites: &Sites, ui: UiFeatures) -> Self {
        let plan_settings_and_composer = || {
            let settings = checked("settings", || settings::plan(image, sites));
            let composer = ui.messaging.then(|| match &settings {
                Ok(plan) => {
                    let (div_new, div_size) = plan.div_info();
                    checked("composer", || composer::plan(
                        image,
                        &sites.composer_render,
                        &sites.composer_when_apps,
                        &sites.composer_apps_closure,
                        &sites.composer_references,
                        &sites.composer_sticker_closure,
                        &sites.composer_send_closure,
                        &sites.composer_reply_mention,
                        &sites.style_debug,
                        div_new,
                        div_size,
                    ))
                }
                Err(error) => Err(format!("settings builders unavailable: {error}")),
            });
            (settings, composer)
        };
        let plan_projection = || {
            (ui.messaging || ui.translation).then(|| {
                checked("projection", || projection::plan(
                    image,
                    &sites.translation_row,
                    &sites.message_parse,
                    &sites.message_drop,
                    &sites.message_clone,
                    &sites.arc_message_new,
                    &sites.arc_prepared_new,
                    &sites.viewer_content,
                    ui.messaging,
                ))
            })
        };
        let plan_blocked = || {
            checked("blocked messages", || blocked_messages::plan(
                image,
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
            ))
        };
        let plan_palette = || {
            ui.theme.then(|| {
                checked("palette", || palette::plan(
                    image,
                    &sites.theme_init,
                    &sites.theme_sync,
                    &sites.theme_update_sat,
                    &sites.theme_lookups,
                ))
            })
        };
        let plan_translation = || {
            ui.translation.then(|| {
                checked("translation", || translation::plan(
                    image,
                    &sites.translation_menu,
                    &sites.translation_content,
                    &sites.translation_row,
                    [&sites.menu_user, &sites.menu_channel, &sites.menu_guild, &sites.menu_role, &sites.menu_profile_role],
                ))
            })
        };
        let plan_core = || {
            let redraw = sites
                .refresh_check
                .clone()
                .and_then(|site| checked("redraw", || window::refresh_plan(image, site)));
            let send = checked("send", || send::plan(
                image,
                &sites.send_body,
                &sites.send_rest,
                &sites.send_executor,
                &sites.send_serializer,
            ));
            let fonts = ui.theme.then(|| checked("fonts", || crate::fonts::plan(image, &sites.font_resolve)));
            let reveal = ui
                .messaging
                .then(|| checked("reveal", || reveal::plan(image, &sites.markdown_parse, &sites.markdown_old)));
            let editing = ui
                .messaging
                .then(|| checked("editing", || editing::plan(image, &sites.edit_text)));
            let quests = checked("quests", || quests::plan(
                image,
                &sites.quest_bar,
                &sites.bounty_bar,
                &sites.quest_home,
            ));
            let spotify = checked("spotify", || spotify::plan(image, &sites.spotify_pause, &sites.spotify_premium));
            (
                redraw,
                send,
                fonts,
                reveal,
                editing,
                quests,
                spotify,
            )
        };

        let (
            (settings, composer),
            projection,
            blocked_messages,
            palette,
            translation,
            (redraw, send, fonts, reveal, editing, quests, spotify),
            tweaks,
        ) = std::thread::scope(|scope| {
            let settings = task(scope, plan_settings_and_composer);
            let projection = task(scope, plan_projection);
            let blocked = task(scope, plan_blocked);
            let palette = task(scope, plan_palette);
            let translation = task(scope, plan_translation);
            let core = task(scope, plan_core);
            let tweaks = crate::tweaks::plan(image, &sites.tweaks);
            (settings(), projection(), blocked(), palette(), translation(), core(), tweaks)
        });
        Self {
            settings,
            redraw,
            send,
            palette,
            fonts,
            composer,
            reveal,
            projection,
            editing,
            quests,
            translation,
            spotify,
            blocked_messages,
            tweaks,
        }
    }
}

impl Plans {
    /// One list for both the runtime cache and the offline upgrade tests.
    /// Report the parent first. A check that could not run because its
    /// parent failed must never be counted as a pass.
    fn visit_checks(&self, mut visit: impl FnMut(&'static str, Result<(), &str>)) {
        fn done<T>(result: &Result<T, String>) -> Result<(), &str> {
            result.as_ref().map(|_| ()).map_err(String::as_str)
        }
        let available = |present: bool| present.then_some(()).ok_or("unavailable");
        visit("settings", done(&self.settings));
        visit("redraw", done(&self.redraw));
        visit("send", done(&self.send));
        visit("quests", done(&self.quests));
        visit("spotify", done(&self.spotify));
        visit("blocked messages", done(&self.blocked_messages));
        for (name, result) in [
            ("palette", self.palette.as_ref().map(done)),
            ("fonts", self.fonts.as_ref().map(done)),
            ("composer", self.composer.as_ref().map(done)),
            ("reveal", self.reveal.as_ref().map(done)),
            ("projection", self.projection.as_ref().map(done)),
            ("editing", self.editing.as_ref().map(done)),
            ("translation", self.translation.as_ref().map(done)),
        ] {
            if let Some(result) = result {
                visit(name, result);
            }
        }
        if let Ok(plan) = &self.settings {
            for (name, present) in plan.control_checks() {
                visit(name, available(present));
            }
        }
        if let Ok(plan) = &self.send {
            visit("send serializer", done(plan.serializer()));
        }
        if let Ok(plan) = &self.blocked_messages {
            visit("hidden replies", plan.reply_check());
            visit("grouped replies", plan.group_check());
        }
        if let Some(Ok(plan)) = &self.projection
            && let Some(viewer) = plan.viewer_check()
        {
            visit("media viewer", viewer);
        }
        if let Some(Ok(plan)) = &self.translation {
            visit("translate", plan.translate());
            let names = ["user menu", "channel menu", "server menu", "role menu", "profile role menu"];
            for (name, present) in names.into_iter().zip(plan.menu_checks()) {
                visit(name, available(present));
            }
        }
        for (title, result) in crate::tweaks::titles().zip(&self.tweaks) {
            visit(title, done(result));
        }
    }

    /// An unchanged unsupported feature should not cost a fresh search
    /// on every launch. The host build and selected UI are part of the key.
    fn checks(&self) -> String {
        let mut bits = String::with_capacity(96);
        self.visit_checks(|_, result| bits.push(if result.is_ok() { '1' } else { '0' }));
        bits
    }
}

#[cfg(test)]
pub(crate) fn plan_results(
    image: &Image,
    sites: &Sites,
    ui: UiFeatures,
    target: &str,
) -> Vec<(&'static str, Result<(), String>)> {
    // As a first start does, keeping what the checks search for.
    image.remember(protoncord_hook::Answers::default());
    let plans = Plans::new(image, sites, ui);
    let mut results = Vec::new();
    plans.visit_checks(|name, result| results.push((name, result.map_err(str::to_owned))));
    // The search index has already been dropped by Sites::find.
    if image.format() == protoncord_hook::Format::Pe && image.arch() == protoncord_hook::Arch::X86_64 {
        let text = sites::format(image, target, sites, &plans.checks()).expect("every Windows site must be cacheable");
        let mut cached = sites::parse(&text, image, target).expect("a saved cache should reload");
        image.remember(std::mem::take(&mut cached.answers));
        let searched = image.searches();
        // As often as shows what it costs on a machine with other work.
        let mut quickest = Duration::MAX;
        for _ in 0..10 {
            let start = Instant::now();
            let _decoded = crate::code::keep_decoded();
            assert!(checked_plans(image, &cached, ui).is_some(), "{target}: warm and cold checks disagree");
            quickest = quickest.min(start.elapsed());
        }
        let passed = results.iter().filter(|(_, result)| result.is_ok()).count();
        eprintln!(
            "{target}: {passed} of {} plan checks passed, cache verification {quickest:?}, {} answers in {} bytes",
            results.len(),
            image.answers().len(),
            text.len()
        );
        assert_eq!(image.searches(), searched, "{target}: a start with a cache searched the whole image");
        // Model a changed relationship with an in-bounds, but wrong,
        // location. Passing the record checksum alone must not suffice.
        if matches!(&plans.palette, Some(Ok(_))) {
            cached.sites.theme_lookups = vec![sites.theme_init.clone().unwrap()];
            assert!(checked_plans(image, &cached, ui).is_none(), "{target}: stale theme lookup accepted");
            cached.sites.theme_lookups.clone_from(&sites.theme_lookups);
        }
        if matches!(&plans.composer, Some(Ok(plan)) if plan.uses_registration()) {
            cached.sites.composer_references = vec![sites.composer_apps_closure.clone().unwrap()];
            assert!(checked_plans(image, &cached, ui).is_none(), "{target}: stale composer reference accepted");
        }
    }
    results
}

fn checked_plans(image: &Image, cached: &sites::Cached, ui: UiFeatures) -> Option<Plans> {
    let plans = Plans::new(image, &cached.sites, ui);
    (plans.checks() == cached.checks).then_some(plans)
}

fn install_ui<T, U>(
    plan: Option<Result<T, String>>,
    install: impl FnOnce(T) -> Result<U, String>,
) -> Option<Result<U, String>> {
    plan.map(|plan| plan.and_then(install))
}

/// Installs the feature `name` wholly or not at all, unless the crash guard
/// has it off, and notes what it changed for the guard.
///
/// # Safety
/// Phoenix's main thread has not reached its entry point: nothing runs the
/// code `install` patches.
pub(crate) unsafe fn guarded<T>(
    image: &Image,
    name: &'static str,
    install: impl FnOnce() -> Result<T, String>,
) -> Result<T, String> {
    if let Some(why) = crash_guard::refused(name).or_else(|| left_out(name)) {
        return Err(why);
    }
    crate::timeline::part("install", name, || {
        // SAFETY: the caller's guarantee, passed on.
        let (result, footprint) = unsafe { protoncord_hook::hook::transaction(install) };
        if result.is_ok() {
            crash_guard::installed(image, name, &footprint);
        }
        result
    })
}

/// Why a test has the feature `name` left out: as on a Discord build whose
/// place for it was not found. `PROTONCORD_TEST_WITHOUT` names features,
/// parted by commas, or is `all`.
fn left_out(name: &str) -> Option<String> {
    let without = std::env::var("PROTONCORD_TEST_WITHOUT").ok()?;
    (without == "all" || without.split(',').any(|one| one.trim() == name)).then(|| "left out by a test".to_owned())
}

/// What the record of a build's sites is for: the build, and the hooks
/// they were found for.
fn cache_key(build: &Build, ui: UiFeatures) -> String {
    format!("{}-{}{}{}", build.id, u8::from(ui.messaging), u8::from(ui.translation), u8::from(ui.theme))
}

/// Finds and checks in the Phoenix at `phoenix`, which is not running, all
/// that its first start would, and keeps it for that start.
pub(crate) fn look_at(phoenix: &std::path::Path) -> Result<(), String> {
    let image = Image::map(phoenix)?;
    let build = Build::of(&image, Some(phoenix));
    if !build.cacheable {
        return Err("the build cannot be told from another".into());
    }
    let local = crate::local_directory().map_err(|error| error.to_string())?;
    let (ui, path) = (UiFeatures::ALL, Record::Sites.path(&local, &build.id));
    let key = cache_key(&build, ui);
    if sites::load(&path, &image, &key).is_ok() {
        return Ok(());
    }
    let _index = sites::index(&image, ui);
    let sites = Sites::find(&image, ui);
    image.remember(protoncord_hook::Answers::default());
    let _decoded = crate::code::keep_decoded();
    let checks = Plans::new(&image, &sites, ui).checks();
    let text = sites::format(&image, &key, &sites, &checks).ok_or("what was found cannot be kept")?;
    compatibility::write(&path, text.as_bytes()).map_err(|error| error.to_string())
}

fn run(image: Image, build: &Build) -> Result<Report, String> {
    let start = Instant::now();
    let ui = UiFeatures::ALL;
    let _ = SELECTED.set(ui);
    let local = crate::local_directory().ok().filter(|_| build.cacheable);
    let path = local.as_ref().map(|root| Record::Sites.path(root, &build.id));
    let key = cache_key(build, ui);
    let mut cache = CacheStatus::Uncached;
    // Until everything is installed: the installs ask for the functions the
    // checks did.
    let mut decoded = None;
    let cached = path.as_ref().and_then(|path| {
        if crash_guard::recovering() {
            cache = CacheStatus::Recovery;
            return None;
        }
        match sites::load(path, &image, &key) {
            Ok(mut entry) => {
                // The checks and installs search the image too: what they
                // found last time is kept with the sites.
                image.remember(std::mem::take(&mut entry.answers));
                decoded = Some(crate::code::keep_decoded());
                let plans = checked_plans(&image, &entry, ui);
                cache = if plans.is_some() { CacheStatus::Verified } else { CacheStatus::Rebuilt };
                plans.map(|plans| (entry.sites, plans))
            }
            Err(miss) => {
                cache = match miss {
                    sites::Miss::New => CacheStatus::New,
                    sites::Miss::Invalid => CacheStatus::Rebuilt,
                    sites::Miss::Retry => CacheStatus::Retry,
                };
                None
            }
        }
    });
    let mut index = None;
    let (sites, plans) = if let Some(cached) = cached {
        if let Some(icon) = local.as_ref().and_then(|root| load_cached_developer_icon(root, &build.id)) {
            settings::set_cached_developer_icon(icon);
        }
        cached
    } else {
        // What a rejected cache remembered goes with it.
        image.forget();
        drop(decoded.take());
        // Held until everything is installed, so that every search is
        // answered from the one pass over the image.
        index = Some(sites::index(&image, ui));
        let sites = Sites::find(&image, ui);
        image.remember(protoncord_hook::Answers::default());
        decoded = Some(crate::code::keep_decoded());
        let plans = Plans::new(&image, &sites, ui);
        (sites, plans)
    };
    let checks = plans.checks();
    let planned = start.elapsed();
    crate::timeline::step("checked");

    // Every feature reading messages uses the layout the row renderer
    // showed, whether or not the projection hook itself goes in.
    if let Some(Ok(plan)) = &plans.projection {
        projection::set_message_layout(plan.layout.is_v2);
    }

    // SAFETY: Phoenix's main thread has not reached its entry point, so no
    // patched code is running. Keep trampoline pages writable for the batch
    // and restore RX + flush icache once at the end.
    let hook_batch = unsafe { protoncord_hook::hook::begin_batch() };
    // Each feature goes in wholly or not at all (see `guarded`), so one
    // that fails part way leaves nothing of itself in Phoenix.
    // SAFETY: as above, Phoenix is not running yet.
    let settings = plans
        .settings
        .and_then(|plan| unsafe { guarded(&image, "Settings pages", || settings::install(&image, plan)) });
    let redraw = plans.redraw.map(window::set_refresh);
    // SAFETY: as above, Phoenix is not running yet.
    let send = plans
        .send
        .and_then(|plan| unsafe { guarded(&image, "Message sending", || send::install(&image, plan)) });
    let palette = install_ui(plans.palette, |plan| unsafe {
        guarded(&image, "Theme colours", || palette::install(&image, plan))
    });
    let fonts = install_ui(plans.fonts, |plan| unsafe {
        guarded(&image, "Theme fonts", || crate::fonts::install(&image, &plan))
    });
    let composer = install_ui(plans.composer, |plan| unsafe {
        guarded(&image, "Composer button", || composer::install(&image, plan))
    });
    let reveal = install_ui(plans.reveal, |plan| unsafe {
        guarded(&image, "Message decryption", || reveal::install(&image, plan))
    });
    let projection = install_ui(plans.projection, |plan| unsafe {
        guarded(&image, "Attachments and embeds", || projection::install(&image, plan))
    });
    let editing = install_ui(plans.editing, |function| unsafe {
        guarded(&image, "Message editor", || editing::install(&image, function))
    });
    let quests = plans
        .quests
        .and_then(|site| unsafe { guarded(&image, "Quests", || quests::install(&image, site)) });
    let translation = install_ui(plans.translation, |plan| unsafe {
        guarded(&image, "Translation", || translation::install(&image, plan))
    });
    // SAFETY: as above, Phoenix is not running yet.
    let spotify = plans
        .spotify
        .and_then(|plan| unsafe { guarded(&image, "Spotify", || spotify::install(&image, plan)) });
    // SAFETY: as above, Phoenix is not running yet.
    let blocked_messages = plans
        .blocked_messages
        .and_then(|plan| unsafe { guarded(&image, "Blocked messages", || blocked_messages::install(&image, plan)) });
    // SAFETY: as above.
    let backdrop = unsafe { guarded(&image, "Theme backgrounds", || crate::backdrop::install(&image)) };
    // SAFETY: as above.
    unsafe { crate::tweaks::install(&image, plans.tweaks) };
    drop(hook_batch);
    // A cache that left something to search for is written again, whole.
    if (cache != CacheStatus::Verified || image.searches() > 0)
        && let Some(path) = path
        && let Some(text) = sites::format(&image, &key, &sites, &checks)
    {
        *PENDING_CACHE.lock().unwrap_or_else(PoisonError::into_inner) = Some((path, text));
    }
    drop((index, decoded));
    // The heap keeps what was freed for later, and nothing later needs as
    // much again. Before Phoenix starts, no one waits for the heap.
    // SAFETY: compacting moves nothing that is allocated.
    unsafe { HeapCompact(GetProcessHeap(), 0) };
    crate::timeline::step("installed");
    Ok(Report {
        elapsed: start.elapsed(),
        planned,
        cache,
        searches: image.searches(),
        settings,
        redraw,
        send,
        palette,
        fonts,
        composer,
        reveal,
        projection,
        editing,
        quests,
        translation,
        spotify,
        blocked_messages,
        backdrop,
    })
}

/// Persists any site cache prepared during `DllMain` on a background worker.
pub(crate) fn flush_cache() {
    let pending = PENDING_CACHE
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .take();
    if let Some((path, text)) = pending {
        if compatibility::write(&path, text.as_bytes()).is_err() {
            crate::log("startup", "WARN", "could not save the Phoenix compatibility cache");
        }
        crate::knowledge::save();
        if let (Ok(local), Some(build)) = (crate::local_directory(), BUILD.get()) {
            for record in [Record::Sites, Record::Icon, Record::Guard] {
                record.prune(&local, &build.id);
            }
        }
    }
}

/// What startup did, for the Developer page.
pub(crate) struct Hooks {
    /// How long preparing Phoenix took, on its main thread.
    pub(crate) elapsed: Duration,
    /// How this build's compatibility was checked.
    pub(crate) cache: &'static str,
    /// Each thing ProtonnCord changes in Phoenix, by name: installed, or
    /// why not. `None` for one that was not asked for at startup.
    pub(crate) hooks: Vec<(&'static str, Option<Result<(), String>>)>,
}

pub(crate) fn prepared() -> bool {
    matches!(REPORT.get(), Some(Ok(_)))
}

impl Hooks {
    pub(crate) fn summary(&self) -> String {
        let mut checked = 0;
        let mut missing = 0;
        for (_, result) in &self.hooks {
            if let Some(result) = result {
                checked += 1;
                missing += usize::from(result.is_err());
            }
        }
        match (checked, missing) {
            (0, _) => "No compatibility checks ran".to_owned(),
            (_, 0) => format!("All {checked} checks passed"),
            (_, 1) => "1 feature unavailable".to_owned(),
            _ => format!("{missing} features unavailable"),
        }
    }
}

/// Leave a small support report even when the settings page itself could
/// not be loaded. Only fixed feature names, never raw errors, paths or IDs.
fn summary_text(label: &str, found: Option<&Hooks>) -> String {
    use std::fmt::Write as _;
    let mut text = format!("{label}\nProtonnCord {}\n", env!("CARGO_PKG_VERSION"));
    if let Some(found) = found {
        let _ = writeln!(text, "{} · {:.1} ms", found.cache, found.elapsed.as_secs_f64() * 1000.0);
        let _ = writeln!(text, "{}", found.summary());
        for (name, status) in &found.hooks {
            if matches!(status, Some(Err(_))) {
                let _ = writeln!(text, "- {name}");
            }
        }
    } else {
        text.push_str("ProtonnCord is paused for this build. Secure Messaging is unavailable.\n");
    }
    text
}

pub(crate) fn write_summary(home: &std::path::Path) {
    let text = summary_text(build_label(), hooks().ok().as_ref());
    let _ = compatibility::write(&home.join("logs/compatibility.txt"), text.as_bytes());
}

fn notice(active: bool, settings: bool, send: bool, protected: bool, display: bool) -> Option<(&'static str, &'static str)> {
    if !active {
        Some(("ProtonnCord is paused", "Discord is running without plugins or Secure Messaging. Quit and reopen Discord after a compatibility update."))
    } else if !send && protected {
        Some(("Secure Messaging is unavailable", "Discord can send messages without encryption. Avoid sending private messages until ProtonnCord is updated."))
    } else if protected && !display {
        Some(("Secure Messaging display is unavailable", "Discord cannot show the lock or decrypted messages. Keep your keys and wait for a compatibility update before sending private messages."))
    } else if !settings {
        Some(("ProtonnCord settings are unavailable", "A Discord change affected the settings page. Automatic update checks are still on."))
    } else {
        None
    }
}

pub(crate) fn notify() {
    if std::env::var_os("PROTONCORD_HOME").is_some() {
        return;
    }
    if let Some((title, body)) = notice(
        prepared(),
        settings::is_available(),
        site_status(SiteKind::SendGuard).is_ok(),
        crate::policy::any_protected(),
        matches!(REPORT.get(), Some(Ok(report))
            if matches!(report.composer, Some(Ok(()))) && matches!(report.projection, Some(Ok(())))),
    ) {
        let _ = window::quiet_balloon(0x434f_4d50, "ProtonnCord", title, body);
    }
}

fn dependent(parent: &Option<Result<(), String>>, child: Option<Result<(), String>>) -> Option<Result<(), String>> {
    parent.clone().map(|result| result.and_then(|()| child.unwrap_or_else(|| Err("Not available in this Discord build".into()))))
}

/// What became of everything ProtonnCord looks for in this Phoenix.
pub(crate) fn hooks() -> Result<Hooks, String> {
    let report = match REPORT.get() {
        Some(Ok(report)) => report,
        Some(Err(error)) => return Err(error.clone()),
        None => return Err("startup preparation did not run".to_owned()),
    };
    let always = |result: &Result<(), String>| Some(result.clone());
    let degraded = send::degraded();
    let editing = if degraded.is_empty() { Ok(()) } else { Err(degraded.join(". ")) };
    // The other menus are hooked with the message menu, whose item builders
    // they use.
    let other_menu =
        |kind| report.translation.as_ref().map(|_| site_status(SiteKind::Menus).and_then(|()| translation::menu_status(kind)));
    Ok(Hooks {
        elapsed: report.elapsed,
        cache: report.cache.label(),
        hooks: vec![
            ("Settings pages", always(&report.settings)),
            ("Discord settings controls", Some(report.settings.clone().and_then(|()| settings::control_status()))),
            ("Settings redraw", always(&report.redraw)),
            ("Message sending", always(&report.send)),
            ("Protected drafts and edits", Some(report.send.clone().and(editing))),
            ("Theme colours", report.palette.clone().map(|tokens| tokens.map(drop))),
            ("Theme backgrounds", always(&report.backdrop)),
            ("Theme fonts", report.fonts.clone()),
            ("Composer button", report.composer.clone()),
            ("Message decryption", report.reveal.clone()),
            ("Attachments and embeds", report.projection.clone()),
            ("Media viewer", dependent(&report.projection, projection::viewer_status())),
            ("Message editor", report.editing.clone()),
            ("Translation", report.translation.as_ref().map(|_| site_status(SiteKind::Translation))),
            ("Message menu", report.translation.as_ref().map(|_| site_status(SiteKind::Menus))),
            ("User menu", other_menu(protoncord_phoenix_api::MENU_USER)),
            ("Channel menu", other_menu(protoncord_phoenix_api::MENU_CHANNEL)),
            ("Server menu", other_menu(protoncord_phoenix_api::MENU_GUILD)),
            ("Role menu", other_menu(protoncord_phoenix_api::MENU_ROLE)),
            ("Image items", other_menu(protoncord_phoenix_api::MENU_MEDIA)),
            ("Link items", other_menu(protoncord_phoenix_api::MENU_LINK)),
            ("Emoji items", other_menu(protoncord_phoenix_api::MENU_EMOJI)),
            ("Quests", Some(site_status(SiteKind::QuestBar))),
            ("Spotify", always(&report.spotify)),
            ("Blocked messages", always(&report.blocked_messages)),
            ("Hidden reply headers", dependent(&always(&report.blocked_messages), blocked_messages::reply_status().cloned())),
            ("Grouped replies", dependent(&always(&report.blocked_messages), blocked_messages::group_status().cloned())),
        ]
        .into_iter()
        .chain(crate::tweaks::report())
        .collect(),
    })
}

pub(crate) fn log(logger: &Logger) {
    logger.line(
        "startup",
        "INFO",
        &format!("selected startup UI features: {:?}", selected()),
    );
    let report = match REPORT.get() {
        Some(Ok(report)) => report,
        Some(Err(error)) => return logger.line("startup", "ERROR", error),
        None => return logger.line("startup", "WARN", &format!("ProtonnCord is paused for {}", build_label())),
    };
    logger.line(
        "startup",
        "INFO",
        &format!(
            "prepared {} in {:.1} ms ({}: {:.1} ms finding and checking, {:.1} ms installing, {} searches of the image)",
            build_label(),
            report.elapsed.as_secs_f64() * 1000.0,
            report.cache.label(),
            report.planned.as_secs_f64() * 1000.0,
            report.elapsed.saturating_sub(report.planned).as_secs_f64() * 1000.0,
            report.searches
        ),
    );
    for line in crate::timeline::lines() {
        logger.line("startup", "DEBUG", &line);
    }
    match &report.settings {
        Ok(()) => logger.line(
            "settings",
            "INFO",
            "native ProtonnCord settings page installed with Plugins, Themes and Diagnostics sidebar group",
        ),
        Err(error) => logger.line("settings", "ERROR", error),
    }
    match &report.send {
        Ok(()) => logger.line("send", "INFO", "send gates installed"),
        Err(error) => logger.line("send", "ERROR", &format!("send gates unavailable: {error}")),
    }
    for degraded in send::degraded() {
        logger.line("send", "WARN", &degraded);
    }
    match &report.palette {
        Some(Ok(tokens)) => logger.line(
            "theme",
            "INFO",
            &format!("live theme colour engine installed ({tokens} tokens)"),
        ),
        Some(Err(error)) => logger.line(
            "theme",
            "WARN",
            &format!("theme colour engine unavailable: {error}"),
        ),
        None => {}
    }
    match &report.composer {
        Some(Ok(())) => logger.line("composer", "INFO", "composer toolbar button hook installed"),
        Some(Err(error)) => logger.line(
            "composer",
            "WARN",
            &format!("composer toolbar button unavailable: {error}"),
        ),
        None => {}
    }
    match &report.reveal {
        Some(Ok(())) => logger.line(
            "reveal",
            "INFO",
            "direct markdown decryption hook installed",
        ),
        Some(Err(error)) => logger.line(
            "reveal",
            "WARN",
            &format!("direct markdown decryption unavailable (falling back to scanner): {error}"),
        ),
        None => {}
    }
    match &report.projection {
        Some(Ok(())) => logger.line(
            "projection",
            "INFO",
            "native message projection hook installed (attachments and embeds)",
        ),
        Some(Err(error)) => logger.line(
            "projection",
            "WARN",
            &format!("native message projection unavailable: {error}"),
        ),
        None => {}
    }
    if let Some(Err(error)) = blocked_messages::reply_status() {
        logger.line(
            "blocked-messages",
            "WARN",
            &format!("replies to hidden messages keep their header: {error}"),
        );
    }
    if let Some(Err(error)) = blocked_messages::group_status() {
        logger.line(
            "blocked-messages",
            "WARN",
            &format!("replies to hidden messages start a group of their own: {error}"),
        );
    }
    if let Some(Err(error)) = projection::viewer_status() {
        logger.line(
            "projection",
            "WARN",
            &format!("decrypted media cannot open in the media viewer: {error}"),
        );
    }
    match &report.editing {
        Some(Ok(())) => logger.line("editing", "INFO", "message editor hook installed"),
        Some(Err(error)) => logger.line(
            "editing",
            "WARN",
            &format!("encrypted messages open in the editor as their envelopes: {error}"),
        ),
        None => {}
    }
    match &report.backdrop {
        Ok(()) => logger.line("theme", "INFO", "theme background hook installed"),
        Err(error) => logger.line("theme", "WARN", &format!("theme backgrounds unavailable: {error}")),
    }
    if let Err(error) = &report.redraw {
        logger.line(
            "settings",
            "WARN",
            &format!("settings pages may not redraw on click: {error}"),
        );
    }
    for (site, name) in [
        (SiteKind::Translation, "translation"),
        (SiteKind::Menus, "menus"),
        (SiteKind::QuestBar, "quest-bar"),
        (SiteKind::Spotify, "spotify"),
        (SiteKind::BlockedMessages, "blocked-messages"),
    ] {
        if matches!(site, SiteKind::Translation | SiteKind::Menus) && report.translation.is_none() {
            continue;
        }
        match site_status(site) {
            Ok(()) => logger.line(name, "INFO", "native hook installed"),
            Err(error) => logger.line(name, "WARN", &error),
        }
    }
    for (title, status) in crate::tweaks::report() {
        match status {
            Some(Ok(())) => logger.line("tweaks", "INFO", &format!("{title}: installed")),
            Some(Err(error)) => logger.line("tweaks", "WARN", &format!("{title}: {error}")),
            None => logger.line("tweaks", "WARN", &format!("{title}: not prepared")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn icon_cache_rejects_other_builds_and_changed_ids() {
        let root = std::env::temp_dir().join(format!("pc-compat-icon-{}", std::process::id()));
        let path = Record::Icon.path(&root, "one");
        let text = compatibility::checked("one\n67\n");
        compatibility::write(&path, text.as_bytes()).unwrap();
        assert_eq!(load_cached_developer_icon(&root, "one"), Some(67));
        assert_eq!(load_cached_developer_icon(&root, "two"), None);
        for bad in [text.replace("\n67\n", "\n68\n"), compatibility::checked("two\n67\n"), compatibility::checked("one\n0\n")] {
            compatibility::write(&path, bad.as_bytes()).unwrap();
            assert_eq!(load_cached_developer_icon(&root, "one"), None);
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn diagnostics_do_not_claim_a_failed_dependency_is_available() {
        let failed = Some(Err("parent unavailable".to_owned()));
        assert_eq!(dependent(&failed, Some(Ok(()))), failed);
        assert!(matches!(dependent(&Some(Ok(())), None), Some(Err(_))));
        assert!(dependent(&None, None).is_none());
        assert_eq!(dependent(&Some(Ok(())), Some(Ok(()))), Some(Ok(())));
        let found = Hooks {
            elapsed: Duration::from_millis(7),
            cache: "Verified cache",
            hooks: vec![
                ("One", Some(Ok(()))),
                ("Two", Some(Err("do not include private details".into()))),
                ("Three", None),
            ],
        };
        let text = summary_text("Discord 2.0.10", Some(&found));
        assert!(text.contains("1 feature unavailable\n- Two\n"));
        assert!(!text.contains("private details"));
        assert!(!text.contains("Three"));
        assert!(summary_text("Discord", None).contains("paused"));
        assert!(notice(true, true, true, true, true).is_none());
        assert!(notice(true, true, false, false, false).is_none());
        assert!(notice(true, false, false, true, false).unwrap().1.contains("without encryption"));
        assert!(notice(false, false, false, true, false).unwrap().1.contains("without plugins"));
        for settings in [true, false] {
            assert!(notice(true, settings, true, true, false).unwrap().1.contains("Keep your keys"));
        }
        assert!(notice(true, false, true, false, false).unwrap().0.contains("settings"));
    }

    #[test]
    fn disabled_ui_skips_search_plan_and_install() {
        // The unit test executable contains none of the Phoenix UI sites.
        let image = Image::main_module().unwrap();
        let ui = UiFeatures::default();
        let sites = Sites::find(&image, ui);
        for site in [
            &sites.composer_render,
            &sites.markdown_parse,
            &sites.translation_menu,
            &sites.theme_init,
        ] {
            assert_eq!(site.as_ref().unwrap_err(), "not selected at startup");
        }
        let plans = Plans::new(&image, &sites, ui);
        let checks = plans.checks();
        let cache = sites::format(&image, "test", &sites, &checks).unwrap();
        let mut cached = sites::parse(&cache, &image, "test").unwrap();
        assert!(checked_plans(&image, &cached, ui).is_some());
        // One *new* failed check must invalidate the cache, even if some
        // other checks were already failing on this build.
        cached.checks.replace_range(0..1, "1");
        assert!(checked_plans(&image, &cached, ui).is_none());
        fn unexpected_install<T>(_: T) -> Result<(), String> {
            panic!("disabled UI reached its installer");
        }
        assert!(install_ui(plans.composer, unexpected_install).is_none());
        assert!(install_ui(plans.reveal, unexpected_install).is_none());
        assert!(install_ui(plans.translation, unexpected_install).is_none());
        assert!(install_ui(plans.palette, unexpected_install).is_none());
    }
}
