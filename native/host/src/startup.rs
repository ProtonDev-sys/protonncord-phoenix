//! Changes Phoenix while it is still in the loader: the ProtonnCord
//! settings page, the forced-redraw token and the other features' hooks.
//!
//! This runs on Phoenix's main thread before its entry point, so it adds
//! directly to startup time. With cached sites it only decodes a handful of
//! functions; a full search happens once per Phoenix build.

use crate::{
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
    cached: bool,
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
static BUILD_KEY: OnceLock<String> = OnceLock::new();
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

/// Called from DllMain.
pub(crate) fn prepare() {
    let result = std::panic::catch_unwind(run)
        .map_err(|_| "startup preparation panicked".to_owned())
        .and_then(|result| result);
    let _ = REPORT.set(result);
}

fn cache_path(ui: UiFeatures) -> Option<PathBuf> {
    Some(crate::local_directory().ok()?.join("cache").join(format!(
        "phoenix-sites-ui-{}{}{}.txt",
        u8::from(ui.messaging),
        u8::from(ui.translation),
        u8::from(ui.theme)
    )))
}

fn icon_cache_path() -> Option<PathBuf> {
    Some(
        crate::local_directory()
            .ok()?
            .join("cache")
            .join("phoenix-icon.txt"),
    )
}

fn load_cached_developer_icon(key: &str) -> Option<u16> {
    let path = icon_cache_path()?;
    let text = std::fs::read_to_string(path).ok()?;
    let mut lines = text.lines();
    if lines.next()? != key {
        return None;
    }
    let icon = lines.next()?.trim().parse::<u16>().ok()?;
    (icon != 0).then_some(icon)
}

/// Persists the Developer page icon index keyed by the current Phoenix build
/// so future startups skip the full-image icon search.
pub(crate) fn save_developer_icon(icon: u16) {
    if icon == 0 {
        return;
    }
    let (Some(key), Some(path)) = (BUILD_KEY.get(), icon_cache_path()) else {
        return;
    };
    sites::write(&path, &format!("{key}\n{icon}\n"));
}

/// The per-feature plans for one set of sites.
struct Plans {
    settings: Result<settings::Plan, String>,
    redraw: Result<usize, String>,
    send: Result<send::Plan, String>,
    palette: Option<Result<palette::Plan, String>>,
    fonts: Option<Result<usize, String>>,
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
            let settings = settings::plan(image, sites);
            let composer = ui.messaging.then(|| match &settings {
                Ok(plan) => {
                    let (div_new, div_size) = plan.div_info();
                    composer::plan(
                        image,
                        &sites.composer_render,
                        &sites.composer_when_apps,
                        &sites.composer_apps_closure,
                        &sites.composer_sticker_closure,
                        &sites.composer_send_closure,
                        &sites.composer_reply_mention,
                        &sites.style_debug,
                        div_new,
                        div_size,
                    )
                }
                Err(error) => Err(format!("settings builders unavailable: {error}")),
            });
            (settings, composer)
        };
        let plan_projection = || {
            (ui.messaging || ui.translation).then(|| {
                projection::plan(
                    image,
                    &sites.translation_row,
                    &sites.message_parse,
                    &sites.message_drop,
                    &sites.message_clone,
                    &sites.arc_message_new,
                    &sites.arc_prepared_new,
                    &sites.viewer_content,
                    ui.messaging,
                )
            })
        };
        let plan_blocked = || {
            blocked_messages::plan(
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
            )
        };
        let plan_core = || {
            let redraw = sites
                .refresh_check
                .clone()
                .and_then(|site| window::refresh_token_offset(image, site));
            let send = send::plan(
                image,
                &sites.send_body,
                &sites.send_rest,
                &sites.send_executor,
                &sites.send_serializer,
            );
            let palette = ui.theme.then(|| {
                palette::plan(
                    image,
                    &sites.theme_init,
                    &sites.theme_sync,
                    &sites.theme_update_sat,
                )
            });
            let fonts = ui.theme.then(|| crate::fonts::plan(image, &sites.font_resolve));
            let reveal = ui
                .messaging
                .then(|| reveal::plan(image, &sites.markdown_parse, &sites.markdown_old));
            let editing = ui
                .messaging
                .then(|| editing::plan(image, &sites.edit_text));
            let quests = quests::plan(
                image,
                &sites.quest_bar,
                &sites.bounty_bar,
                &sites.quest_home,
            );
            let translation = ui.translation.then(|| {
                translation::plan(
                    image,
                    &sites.translation_menu,
                    &sites.translation_content,
                    &sites.translation_row,
                    [&sites.menu_user, &sites.menu_channel, &sites.menu_guild, &sites.menu_role, &sites.menu_profile_role],
                )
            });
            let spotify = spotify::plan(image, &sites.spotify_pause, &sites.spotify_premium);
            (
                redraw,
                send,
                palette,
                fonts,
                reveal,
                editing,
                quests,
                translation,
                spotify,
            )
        };

        let (
            (settings, composer),
            projection,
            blocked_messages,
            (redraw, send, palette, fonts, reveal, editing, quests, translation, spotify),
            tweaks,
        ) = if protoncord_hook::image::parallel_enabled() {
            std::thread::scope(|scope| {
                let h_settings = scope.spawn(plan_settings_and_composer);
                let h_projection = scope.spawn(plan_projection);
                let h_blocked = scope.spawn(plan_blocked);
                let h_core = scope.spawn(plan_core);
                let tweaks = crate::tweaks::plan(image, &sites.tweaks);
                (
                    h_settings.join().unwrap(),
                    h_projection.join().unwrap(),
                    h_blocked.join().unwrap(),
                    h_core.join().unwrap(),
                    tweaks,
                )
            })
        } else {
            (
                plan_settings_and_composer(),
                plan_projection(),
                plan_blocked(),
                plan_core(),
                crate::tweaks::plan(image, &sites.tweaks),
            )
        };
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

/// Each feature's plan for `sites`: what startup checks before installing,
/// for the tests that read every target's Phoenix.
#[cfg(test)]
pub(crate) fn plan_results(image: &Image, sites: &Sites, ui: UiFeatures) -> Vec<(String, Result<(), String>)> {
    fn done<T>(result: &Result<T, String>) -> Result<(), String> {
        result.as_ref().map(|_| ()).map_err(Clone::clone)
    }
    let plans = Plans::new(image, sites, ui);
    let mut results = vec![
        ("settings".to_owned(), done(&plans.settings)),
        ("redraw".to_owned(), done(&plans.redraw)),
        ("send".to_owned(), done(&plans.send)),
        (
            "send serializer".to_owned(),
            match &plans.send {
                Ok(plan) => done(plan.serializer()),
                Err(error) => Err(error.clone()),
            },
        ),
        ("quests".to_owned(), done(&plans.quests)),
        ("spotify".to_owned(), done(&plans.spotify)),
        ("blocked messages".to_owned(), done(&plans.blocked_messages)),
    ];
    let optional = [
        ("palette", plans.palette.as_ref().map(done)),
        ("composer", plans.composer.as_ref().map(done)),
        ("reveal", plans.reveal.as_ref().map(done)),
        ("projection", plans.projection.as_ref().map(done)),
        ("editing", plans.editing.as_ref().map(done)),
        ("translation", plans.translation.as_ref().map(done)),
        (
            "translate",
            plans
                .translation
                .as_ref()
                .map(|plan| plan.as_ref().map_err(Clone::clone).and_then(|plan| plan.translate())),
        ),
    ];
    results.extend(optional.into_iter().filter_map(|(name, result)| Some((name.to_owned(), result?))));
    let names = crate::tweaks::report().into_iter().map(|(title, _)| title);
    results.extend(names.zip(&plans.tweaks).map(|(name, result)| (name.to_owned(), done(result))));
    results
}

/// Whether a plan failed although every site it needs was found: the code
/// at a cached site no longer matches, so the cache is stale.
fn stale(sites: &Sites, plans: &Plans) -> bool {
    let found = |site: &sites::Site| site.is_ok();
    let settings_sites = [
        &sites.label,
        &sites.visibility,
        &sites.section,
        &sites.upload_row,
        &sites.upload_id,
        &sites.switch_section,
        &sites.switch_id,
        &sites.style_debug,
        &sites.sidebar_call,
    ];
    let theme_sites = [
        &sites.theme_init,
        &sites.theme_sync,
        &sites.theme_update_sat,
    ];
    let composer_sites = [
        &sites.composer_render,
        &sites.composer_when_apps,
        &sites.composer_apps_closure,
        &sites.composer_sticker_closure,
        &sites.composer_send_closure,
        &sites.composer_reply_mention,
    ];
    (plans.redraw.is_err() && found(&sites.refresh_check))
        || (plans.send.is_err()
            && found(&sites.send_body)
            && found(&sites.send_rest)
            && found(&sites.send_executor))
        || (matches!(&plans.send, Ok(plan) if plan.serializer_failed()) && found(&sites.send_serializer))
        || (plans.settings.is_err() && settings_sites.into_iter().all(found))
        || matches!(&plans.settings, Ok(plan) if plan.overlay_changed(sites))
        || (plans.palette.as_ref().is_some_and(Result::is_err)
            && theme_sites.into_iter().all(found))
        || (plans.fonts.as_ref().is_some_and(Result::is_err) && found(&sites.font_resolve))
        || (plans.composer.as_ref().is_some_and(Result::is_err)
            && composer_sites.into_iter().all(found))
        || (plans.reveal.as_ref().is_some_and(Result::is_err)
            && found(&sites.markdown_parse)
            && found(&sites.markdown_old))
        || (plans.projection.as_ref().is_some_and(Result::is_err)
            && found(&sites.translation_row)
            && found(&sites.message_parse)
            && found(&sites.message_drop)
            && found(&sites.message_clone)
            && found(&sites.arc_message_new)
            && found(&sites.arc_prepared_new))
        || (matches!(&plans.projection, Some(Ok(plan)) if plan.viewer_failed())
            && found(&sites.viewer_content))
        || (plans.editing.as_ref().is_some_and(Result::is_err) && found(&sites.edit_text))
        || (plans.quests.is_err()
            && [&sites.quest_bar, &sites.bounty_bar, &sites.quest_home]
                .into_iter()
                .all(found))
        || (plans.translation.as_ref().is_some_and(Result::is_err)
            && [
                &sites.translation_menu,
                &sites.translation_content,
                &sites.translation_row,
            ]
            .into_iter()
            .all(found))
        || matches!(&plans.translation, Some(Ok(plan))
            if plan.others_changed([&sites.menu_user, &sites.menu_channel, &sites.menu_guild, &sites.menu_role, &sites.menu_profile_role]))
        || (plans.spotify.is_err() && found(&sites.spotify_pause) && found(&sites.spotify_premium))
        || (plans.blocked_messages.is_err()
            && [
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
            ]
            .into_iter()
            .all(found))
        || matches!(&plans.blocked_messages, Ok(plan)
            if plan.reply_changed([&sites.blocked_reply_quote, &sites.blocked_reply_call]))
        || crate::tweaks::stale(&sites.tweaks, &plans.tweaks)
}

fn install_ui<T, U>(
    plan: Option<Result<T, String>>,
    install: impl FnOnce(T) -> Result<U, String>,
) -> Option<Result<U, String>> {
    plan.map(|plan| plan.and_then(install))
}

/// Decides, from how Discord last ended with ProtonnCord running, whether
/// ProtonnCord installs anything in this process (see [`crash_guard`]).
pub(crate) fn guard() -> crash_guard::Mode {
    match Image::main_module() {
        Ok(image) => crash_guard::begin(&image, &sites::build_key(&image)),
        Err(_) => crash_guard::Mode::On,
    }
}

/// Installs the feature `name` wholly or not at all, unless the crash guard
/// has it off, and notes what it changed for the guard.
///
/// # Safety
/// Phoenix's main thread has not reached its entry point: nothing runs the
/// code `install` patches.
pub(crate) unsafe fn guarded<T>(
    image: &Image,
    name: &str,
    install: impl FnOnce() -> Result<T, String>,
) -> Result<T, String> {
    if let Some(why) = crash_guard::refused(name) {
        return Err(why);
    }
    // SAFETY: the caller's guarantee, passed on.
    let (result, footprint) = unsafe { protoncord_hook::hook::transaction(install) };
    if result.is_ok() {
        crash_guard::installed(image, name, &footprint);
    }
    result
}

fn run() -> Result<Report, String> {
    let start = Instant::now();
    let ui = UiFeatures::ALL;
    let _ = SELECTED.set(ui);
    let image = Image::main_module()?;
    let key = sites::build_key(&image);
    let _ = BUILD_KEY.set(key.clone());
    if let Some(icon) = load_cached_developer_icon(&key) {
        settings::set_cached_developer_icon(icon);
    }
    let path = cache_path(ui);
    let cached = path
        .as_deref()
        .and_then(|path| sites::load(path, &image, &key));

    let (sites, plans, from_cache) = match cached {
        Some(sites) => {
            let plans = Plans::new(&image, &sites, ui);
            if stale(&sites, &plans) {
                let sites = Sites::find(&image, ui);
                let plans = Plans::new(&image, &sites, ui);
                (sites, plans, false)
            } else {
                (sites, plans, true)
            }
        }
        None => {
            let sites = Sites::find(&image, ui);
            let plans = Plans::new(&image, &sites, ui);
            (sites, plans, false)
        }
    };
    let planned = start.elapsed();
    if !from_cache && let Some(path) = path {
        let formatted = sites::format(&image, &key, &sites);
        *PENDING_CACHE.lock().unwrap_or_else(PoisonError::into_inner) = Some((path, formatted));
    }

    // Every feature reading messages uses the layout the row renderer
    // showed, whether or not the projection hook itself goes in.
    if let Some(Ok(plan)) = &plans.projection {
        projection::set_message_layout(plan.layout.is_v2);
    }

    // SAFETY: Phoenix's main thread has not reached its entry point, so no
    // patched code is running. Keep trampoline pages writable for the batch
    // and restore RX + flush icache once at the end.
    let _hook_batch = unsafe { protoncord_hook::hook::begin_batch() };
    // Each feature goes in wholly or not at all (see `guarded`), so one
    // that fails part way leaves nothing of itself in Phoenix.
    // SAFETY: as above, Phoenix is not running yet.
    let settings = plans
        .settings
        .and_then(|plan| unsafe { guarded(&image, "Settings pages", || settings::install(&image, plan)) });
    let redraw = plans.redraw.map(window::set_refresh_token_offset);
    // SAFETY: as above, Phoenix is not running yet.
    let send = plans
        .send
        .and_then(|plan| unsafe { guarded(&image, "Message sending", || send::install(&image, plan)) });
    let palette = install_ui(plans.palette, |plan| unsafe {
        guarded(&image, "Theme colours", || palette::install(&image, plan))
    });
    let fonts = install_ui(plans.fonts, |function| unsafe {
        guarded(&image, "Theme fonts", || crate::fonts::install(&image, function))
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
    let _ = unsafe { guarded(&image, "Fast restart", || crate::fast_restart::install(&image)) };
    // SAFETY: as above.
    unsafe { crate::tweaks::install(&image, plans.tweaks) };
    Ok(Report {
        elapsed: start.elapsed(),
        planned,
        cached: from_cache,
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
        sites::write(&path, &text);
        crate::knowledge::save();
    }
}

/// What startup did, for the Developer page.
pub(crate) struct Hooks {
    /// How long preparing Phoenix took, on its main thread.
    pub(crate) elapsed: Duration,
    /// Whether the sites were read from the cache rather than searched for.
    pub(crate) cached: bool,
    /// Each thing ProtonnCord changes in Phoenix, by name: installed, or
    /// why not. `None` for one that was not asked for at startup.
    pub(crate) hooks: Vec<(&'static str, Option<Result<(), String>>)>,
}

/// What became of everything ProtonnCord looks for in this Phoenix.
pub(crate) fn hooks() -> Result<Hooks, String> {
    let report = match REPORT.get() {
        Some(Ok(report)) => report,
        Some(Err(error)) => return Err(error.clone()),
        None => return Err("startup preparation did not run".to_owned()),
    };
    let always = |result: &Result<(), String>| Some(result.clone());
    let viewer = projection::viewer_status().and_then(Result::err);
    // The other menus are hooked with the message menu, whose item builders
    // they use.
    let other_menu =
        |kind| report.translation.clone().map(|menu| menu.and_then(|()| translation::menu_status(kind)));
    Ok(Hooks {
        elapsed: report.elapsed,
        cached: report.cached,
        hooks: vec![
            ("Settings pages", always(&report.settings)),
            ("Settings redraw", always(&report.redraw)),
            ("Message sending", always(&report.send)),
            ("Theme colours", report.palette.clone().map(|tokens| tokens.map(drop))),
            ("Theme backgrounds", always(&report.backdrop)),
            ("Theme fonts", report.fonts.clone()),
            ("Composer button", report.composer.clone()),
            ("Message decryption", report.reveal.clone()),
            ("Attachments and embeds", report.projection.clone()),
            ("Media viewer", report.projection.as_ref().map(|_| viewer.map_or(Ok(()), Err))),
            ("Message editor", report.editing.clone()),
            ("Translation", report.translation.clone().map(|menu| menu.and_then(|()| translation::translate_status()))),
            ("Message menu", report.translation.clone()),
            ("User menu", other_menu(protoncord_phoenix_api::MENU_USER)),
            ("Channel menu", other_menu(protoncord_phoenix_api::MENU_CHANNEL)),
            ("Server menu", other_menu(protoncord_phoenix_api::MENU_GUILD)),
            ("Role menu", other_menu(protoncord_phoenix_api::MENU_ROLE)),
            ("Image items", other_menu(protoncord_phoenix_api::MENU_MEDIA)),
            ("Link items", other_menu(protoncord_phoenix_api::MENU_LINK)),
            ("Emoji items", other_menu(protoncord_phoenix_api::MENU_EMOJI)),
            ("Quests", always(&report.quests)),
            ("Spotify", always(&report.spotify)),
            ("Blocked messages", always(&report.blocked_messages)),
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
        None => return logger.line("startup", "ERROR", "startup preparation did not run"),
    };
    logger.line(
        "startup",
        "INFO",
        &format!(
            "prepared Phoenix in {:.1} ms ({}: {:.1} ms finding and checking, {:.1} ms installing)",
            report.elapsed.as_secs_f64() * 1000.0,
            if report.cached {
                "cached sites"
            } else {
                "full search"
            },
            report.planned.as_secs_f64() * 1000.0,
            report.elapsed.saturating_sub(report.planned).as_secs_f64() * 1000.0
        ),
    );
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
        fn unexpected_install<T>(_: T) -> Result<(), String> {
            panic!("disabled UI reached its installer");
        }
        assert!(install_ui(plans.composer, unexpected_install).is_none());
        assert!(install_ui(plans.reveal, unexpected_install).is_none());
        assert!(install_ui(plans.translation, unexpected_install).is_none());
        assert!(install_ui(plans.palette, unexpected_install).is_none());
    }
}
