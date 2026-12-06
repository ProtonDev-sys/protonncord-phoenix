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
];

/// What became of each tweak at startup.
static REPORT: OnceLock<Vec<Result<(), String>>> = OnceLock::new();

/// Every tweak's site names, in order.
pub(crate) fn names() -> impl Iterator<Item = &'static str> {
    TWEAKS.iter().flat_map(|tweak| tweak.sites.iter().copied())
}

/// Searches for every tweak's sites, in the order of [`names`].
pub(crate) fn find(image: &Image) -> Vec<Site> {
    TWEAKS
        .iter()
        .flat_map(|tweak| {
            let mut found = (tweak.find)(image);
            found.resize_with(tweak.sites.len(), || Err("its finder returned too few sites".into()));
            found.truncate(tweak.sites.len());
            found
        })
        .collect()
}

/// Each tweak's sites, checked: the addresses, or why it cannot be made.
pub(crate) fn plan(image: &Image, sites: &[Site]) -> Vec<Result<Vec<usize>, String>> {
    let mut rest = sites;
    TWEAKS
        .iter()
        .map(|tweak| {
            let (own, next) = rest.split_at(tweak.sites.len().min(rest.len()));
            rest = next;
            let addresses: Vec<usize> = own.iter().cloned().collect::<Result<_, _>>()?;
            if addresses.len() != tweak.sites.len() {
                return Err("its sites are missing from the cache".into());
            }
            (tweak.check)(image, &addresses)?;
            Ok(addresses)
        })
        .collect()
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
        .map(|(tweak, plan)| plan.and_then(|sites| unsafe { (tweak.install)(image, &sites) }))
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
