//! Where each expensive search found its anchor in a Phoenix build.
//!
//! Finding the anchors scans hundreds of megabytes of code. Every later
//! step decodes single functions from these sites and re-validates what it
//! relies on, so the sites are cached per build, with what those later
//! steps' own searches of the image answered: a launch with a valid cache
//! does no scanning. A stale or damaged cache only fails that validation,
//! which falls back to a fresh search.

use crate::{
    blocked_messages, composer, editing, palette, projection, quests, reveal, send, settings,
    spotify, translation, window,
};
use protoncord_hook::{Answers, Image, image::IndexedCalls};
use std::{fmt::Write as _, io, path::Path, time::Duration};
use crate::compatibility::{self, check, task};

/// A search result: the address, or why it was not found.
pub(crate) type Site = Result<usize, String>;

#[derive(Clone, Debug)]
pub(crate) struct Sites {
    pub(crate) label: Site,
    pub(crate) visibility: Site,
    pub(crate) section: Site,
    pub(crate) upload_row: Site,
    pub(crate) upload_id: Site,
    pub(crate) switch_section: Site,
    pub(crate) switch_id: Site,
    pub(crate) heading_section: Site,
    pub(crate) heading_id: Site,
    pub(crate) style_debug: Site,
    pub(crate) button_row: Site,
    pub(crate) button_row_id: Site,
    pub(crate) sidebar_call: Site,
    pub(crate) refresh_check: Site,
    pub(crate) send_body: Site,
    pub(crate) send_rest: Site,
    pub(crate) send_executor: Site,
    pub(crate) send_serializer: Site,
    pub(crate) theme_init: Site,
    pub(crate) theme_sync: Site,
    pub(crate) theme_update_sat: Site,
    /// Variable-length candidate sets found with the full search index.
    /// The plan validates the actual instructions and relationships again.
    pub(crate) theme_lookups: Vec<usize>,
    pub(crate) composer_references: Vec<usize>,
    pub(crate) composer_render: Site,
    pub(crate) composer_when_apps: Site,
    pub(crate) composer_apps_closure: Site,
    pub(crate) composer_sticker_closure: Site,
    pub(crate) composer_send_closure: Site,
    pub(crate) composer_thread_send: Site,
    pub(crate) composer_reply_mention: Site,
    pub(crate) markdown_parse: Site,
    pub(crate) markdown_old: Site,
    pub(crate) quest_bar: Site,
    pub(crate) bounty_bar: Site,
    pub(crate) quest_home: Site,
    pub(crate) translation_menu: Site,
    pub(crate) translation_content: Site,
    pub(crate) translation_row: Site,
    /// The user, channel, server and role menus' builders, for plugins'
    /// items.
    pub(crate) menu_user: Site,
    pub(crate) menu_channel: Site,
    pub(crate) menu_guild: Site,
    pub(crate) menu_role: Site,
    pub(crate) menu_profile_role: Site,
    pub(crate) message_parse: Site,
    pub(crate) message_drop: Site,
    pub(crate) message_clone: Site,
    pub(crate) arc_message_new: Site,
    pub(crate) arc_prepared_new: Site,
    pub(crate) viewer_content: Site,
    pub(crate) edit_text: Site,
    pub(crate) spotify_pause: Site,
    pub(crate) spotify_premium: Site,
    pub(crate) blocked_spam_redaction: Site,
    pub(crate) blocked_build_timeline: Site,
    pub(crate) blocked_as_slices: Site,
    pub(crate) blocked_timeline_tick: Site,
    pub(crate) blocked_prepare_row: Site,
    pub(crate) blocked_rel_type: Site,
    pub(crate) blocked_is_ignored: Site,
    pub(crate) blocked_update_read_state: Site,
    pub(crate) blocked_update_last_msg: Site,
    pub(crate) blocked_update_dm_unread: Site,
    pub(crate) blocked_should_notify: Site,
    pub(crate) blocked_should_sound: Site,
    pub(crate) blocked_user_serialize: Site,
    pub(crate) blocked_reply_quote: Site,
    pub(crate) blocked_reply_call: Site,
    pub(crate) deferred_any: Site,
    pub(crate) hitbox_insert: Site,
    /// Mana's `Button` render, where its `full_width` flag is read.
    pub(crate) button_render: Site,
    /// The offset of a Mana `Button`'s size, past the image's base: not
    /// code.
    pub(crate) button_size: Site,
    pub(crate) font_resolve: Site,
    /// Discord's own dropdown and text field, as its pages build them, and
    /// what makes and fills a field's state.
    pub(crate) native_select_row: Site,
    pub(crate) native_long_select_row: Site,
    pub(crate) native_long_hint_row: Site,
    pub(crate) native_field_row: Site,
    pub(crate) native_state_new: Site,
    pub(crate) native_state_insert: Site,
    pub(crate) native_state_hint: Site,
    pub(crate) native_text_row: Site,
    pub(crate) native_hint_row: Site,
    pub(crate) native_picker_row: Site,
    pub(crate) native_picker_new: Site,
    pub(crate) native_slider_row: Site,
    pub(crate) native_slider_new: Site,
    /// Every tweak's sites, in the order of `tweaks::names`.
    pub(crate) tweaks: Vec<Site>,
}

// Rediscover previously missing or moved sites on the first launch after
// updating, even if the previous cache is still fresh.
const FORMAT: &str = "protoncord-sites 40";
const NAMES: [&str; 83] = [
    "label",
    "visibility",
    "section",
    "upload_row",
    "upload_id",
    "switch_section",
    "switch_id",
    "heading_section",
    "heading_id",
    "style_debug",
    "button_row",
    "button_row_id",
    "sidebar_call",
    "refresh_check",
    "send_body",
    "send_rest",
    "send_executor",
    "send_serializer",
    "theme_init",
    "theme_sync",
    "theme_update_sat",
    "composer_render",
    "composer_when_apps",
    "composer_apps_closure",
    "composer_sticker_closure",
    "composer_send_closure",
    "composer_thread_send",
    "composer_reply_mention",
    "markdown_parse",
    "markdown_old",
    "quest_bar",
    "bounty_bar",
    "quest_home",
    "translation_menu",
    "translation_content",
    "translation_row",
    "menu_user",
    "menu_channel",
    "menu_guild",
    "menu_role",
    "menu_profile_role",
    "message_parse",
    "message_drop",
    "message_clone",
    "arc_message_new",
    "arc_prepared_new",
    "viewer_content",
    "edit_text",
    "spotify_pause",
    "spotify_premium",
    "blocked_spam_redaction",
    "blocked_build_timeline",
    "blocked_as_slices",
    "blocked_timeline_tick",
    "blocked_prepare_row",
    "blocked_rel_type",
    "blocked_is_ignored",
    "blocked_update_read_state",
    "blocked_update_last_msg",
    "blocked_update_dm_unread",
    "blocked_should_notify",
    "blocked_should_sound",
    "blocked_user_serialize",
    "blocked_reply_quote",
    "blocked_reply_call",
    "deferred_any",
    "hitbox_insert",
    "button_render",
    "button_size",
    "font_resolve",
    "native_select_row",
    "native_long_select_row",
    "native_long_hint_row",
    "native_field_row",
    "native_state_new",
    "native_state_insert",
    "native_state_hint",
    "native_text_row",
    "native_hint_row",
    "native_picker_row",
    "native_picker_new",
    "native_slider_row",
    "native_slider_new",
];

/// The names of the sites every build has a line for, before the tweaks'.
#[cfg(test)]
pub(crate) fn fixed_names() -> &'static [&'static str] {
    &NAMES
}

fn group<T>(selected: bool, find: impl FnOnce() -> T + std::panic::UnwindSafe) -> Result<T, String> {
    if selected {
        check(|| Ok(find()))
    } else {
        Err("not selected at startup".into())
    }
}

fn selected_site<T>(group: &Result<T, String>, field: impl FnOnce(&T) -> &Site) -> Site {
    group.as_ref().map_err(Clone::clone).and_then(|sites| field(sites).clone())
}

fn pair(find: impl FnOnce() -> (Site, Site) + std::panic::UnwindSafe) -> (Site, Site) {
    group(true, find).unwrap_or_else(|error| (Err(error.clone()), Err(error)))
}

/// Scans for all code patterns, calls, RIP-relative LEAs, read-only
/// pointers and data strings in one parallel tiled pass over code and
/// read-only data. Searches are answered from that while it is held.
pub(crate) fn index(image: &Image, ui: crate::startup::UiFeatures) -> IndexedCalls<'_> {
    let mut patterns = vec![
        settings::SIDEBAR_GROUP_LOAD,
        window::CHECK,
        window::CHECK_FIRST,
        settings::native::NEW_ENTITY,
    ];
    patterns.extend(settings::visibility_patterns());
    if ui.messaging {
        patterns.push(editing::COMPONENTS_TEST);
        patterns.push(editing::COMPONENTS_TEST_V2);
    }
    patterns.extend(crate::tweaks::search_patterns());

    let mut needles = settings::all_needles(ui);
    needles.extend(crate::tweaks::search_needles());
    needles.extend([
        settings::native::STATE_NAME,
        settings::native::STATE_SOURCE,
        settings::native::PICKER_STATE,
        settings::native::SLIDER_STATE,
    ]);

    image.index_search(&patterns, &needles)
}

impl Sites {
    /// Searches the whole image, with the [`index`] held by the caller or
    /// one of its own.
    pub(crate) fn find(image: &Image, ui: crate::startup::UiFeatures) -> Self {
        let _index = (!image.is_indexed()).then(|| index(image, ui));
        let anchors = settings::Anchors::new(image, ui);

        let (
            (upload, switch, heading, theme, comp, markdown, translation, spotify, blocked, send_rest, send_executor),
            (label, visibility, section, style_debug, sidebar_call, refresh_check, send_body, quest_bar,
                bounty_bar, quest_home, button_render, font_resolve, viewer_content, edit_text),
            tweaks,
        ) = std::thread::scope(|scope| {
            let tweaks = task(scope, || crate::tweaks::find(image));
            let blocked = task(scope, || group(true, || blocked_messages::find(&anchors)));
            let comp = task(scope, || group(ui.messaging, || composer::find_sites(&anchors)));
            let translation = task(scope, || group(ui.translation, || translation::find(&anchors)));
            let spotify = task(scope, || group(true, || spotify::find(&anchors)));
            let theme = task(scope, || group(ui.theme, || palette::find_sites(&anchors)));
            let misc = task(scope, || (
                check(|| settings::find_label(&anchors)),
                check(|| settings::find_visibility(image)),
                check(|| settings::find_section(&anchors)),
                check(|| settings::find_style_debug(&anchors)),
                check(|| settings::find_sidebar_call(image)),
                check(|| window::find_refresh_check(image)),
                check(|| send::find_body(&anchors)),
                check(|| quests::find(&anchors, quests::ANCHOR)),
                check(|| quests::find(&anchors, quests::BOUNTY_ANCHOR)),
                check(|| quests::find_home(&anchors)),
                check(|| settings::find_button_render(&anchors)),
                group(ui.theme, || crate::fonts::find(&anchors)).flatten(),
                group(ui.messaging, || projection::find_viewer(&anchors)).flatten(),
                group(ui.messaging, || editing::find(image)).flatten(),
            ));
            let upload = check(|| settings::find_upload_row(&anchors));
            let switch = check(|| settings::find_switch_row(&anchors));
            let heading = check(|| settings::find_heading_row(&anchors));
            let markdown = group(ui.messaging, || reveal::find_markdown(&anchors));
            let send_rest = check(|| send::find_rest(&anchors));
            let send_executor = check(|| send::find_executor(image, &send_rest));
            (
                (upload, switch, heading, theme(), comp(), markdown, translation(), spotify(), blocked(), send_rest, send_executor),
                misc(),
                tweaks(),
            )
        });

        let row_site = match &translation {
            Ok(tr) => tr.row.clone(),
            Err(_) if ui.messaging => check(|| projection::find_row(&anchors)),
            Err(error) => Err(error.clone()),
        };
        let proj = group(ui.messaging, || {
            let content = match &translation {
                Ok(tr) => tr.content.clone(),
                Err(_) => projection::find_content(&anchors),
            };
            projection::find(&anchors, row_site.clone(), content)
        });
        let button = check(|| settings::find_button_row(&anchors, &upload, &style_debug));
        let mut sites = Self {
            label,
            visibility,
            section,
            upload_row: upload.as_ref().map(|&(row, _)| row).map_err(Clone::clone),
            upload_id: upload.map(|(_, id)| id),
            switch_section: switch
                .as_ref()
                .map(|&(section, _)| section)
                .map_err(Clone::clone),
            switch_id: switch.map(|(_, id)| id),
            heading_section: heading
                .as_ref()
                .map(|&(section, _)| section)
                .map_err(Clone::clone),
            heading_id: heading.map(|(_, id)| id),
            button_row: button.as_ref().map(|&(row, _)| row).map_err(Clone::clone),
            button_row_id: button.map(|(_, id)| id),
            style_debug,
            sidebar_call,
            refresh_check,
            send_body,
            send_serializer: check(|| send::find_serializer(&anchors, &send_executor)),
            send_rest,
            send_executor,
            theme_init: selected_site(&theme, |sites| &sites.init),
            theme_sync: selected_site(&theme, |sites| &sites.sync),
            theme_update_sat: selected_site(&theme, |sites| &sites.update_sat),
            theme_lookups: theme.as_ref().map(|sites| sites.lookups.clone()).unwrap_or_default(),
            composer_references: comp.as_ref().map(|sites| sites.apps_references.clone()).unwrap_or_default(),
            composer_render: selected_site(&comp, |sites| &sites.render),
            composer_when_apps: selected_site(&comp, |sites| &sites.when_apps),
            composer_apps_closure: selected_site(&comp, |sites| &sites.apps_closure),
            composer_sticker_closure: selected_site(&comp, |sites| &sites.sticker_closure),
            composer_send_closure: selected_site(&comp, |sites| &sites.send_closure),
            composer_thread_send: selected_site(&comp, |sites| &sites.thread_send),
            composer_reply_mention: selected_site(&comp, |sites| &sites.reply_mention),
            markdown_parse: selected_site(&markdown, |sites| &sites.0),
            markdown_old: selected_site(&markdown, |sites| &sites.1),
            quest_bar,
            bounty_bar,
            quest_home,
            translation_menu: selected_site(&translation, |sites| &sites.menu),
            translation_content: selected_site(&translation, |sites| &sites.content),
            translation_row: row_site,
            menu_user: selected_site(&translation, |sites| &sites.others[0]),
            menu_channel: selected_site(&translation, |sites| &sites.others[1]),
            menu_guild: selected_site(&translation, |sites| &sites.others[2]),
            menu_role: selected_site(&translation, |sites| &sites.others[3]),
            menu_profile_role: selected_site(&translation, |sites| &sites.others[4]),
            message_parse: selected_site(&proj, |sites| &sites.parse_message),
            message_drop: selected_site(&proj, |sites| &sites.drop_message),
            message_clone: selected_site(&proj, |sites| &sites.clone_message),
            arc_message_new: selected_site(&proj, |sites| &sites.arc_message_new),
            arc_prepared_new: selected_site(&proj, |sites| &sites.arc_prepared_new),
            viewer_content,
            edit_text,
            spotify_pause: selected_site(&spotify, |sites| &sites.auto_pause),
            spotify_premium: selected_site(&spotify, |sites| &sites.premium),
            blocked_spam_redaction: selected_site(&blocked, |sites| &sites.spam_redaction),
            blocked_build_timeline: selected_site(&blocked, |sites| &sites.build_timeline),
            blocked_as_slices: selected_site(&blocked, |sites| &sites.as_slices),
            blocked_timeline_tick: selected_site(&blocked, |sites| &sites.timeline_tick),
            blocked_prepare_row: selected_site(&blocked, |sites| &sites.prepare_row),
            blocked_rel_type: selected_site(&blocked, |sites| &sites.rel_type),
            blocked_is_ignored: selected_site(&blocked, |sites| &sites.is_ignored),
            blocked_update_read_state: selected_site(&blocked, |sites| &sites.update_read_state),
            blocked_update_last_msg: selected_site(&blocked, |sites| &sites.update_last_msg),
            blocked_update_dm_unread: selected_site(&blocked, |sites| &sites.update_dm_unread),
            blocked_should_notify: selected_site(&blocked, |sites| &sites.should_notify),
            blocked_should_sound: selected_site(&blocked, |sites| &sites.should_sound),
            blocked_user_serialize: selected_site(&blocked, |sites| &sites.user_serialize),
            blocked_reply_quote: selected_site(&blocked, |sites| &sites.reply_quote),
            blocked_reply_call: selected_site(&blocked, |sites| &sites.reply_call),
            deferred_any: Err("not searched for".into()),
            hitbox_insert: Err("not searched for".into()),
            button_render,
            button_size: Err("not searched for".into()),
            font_resolve,
            native_select_row: check(|| settings::native::find_select_row(&anchors)),
            native_long_select_row: check(|| settings::native::find_long_select_row(&anchors)),
            native_long_hint_row: check(|| settings::native::find_long_hint_row(&anchors)),
            native_field_row: check(|| settings::native::find_field_row(&anchors)),
            native_state_new: Err("not searched for".into()),
            native_state_insert: Err("not searched for".into()),
            native_state_hint: Err("not searched for".into()),
            native_text_row: check(|| settings::native::find_text_row(&anchors)),
            native_hint_row: check(|| settings::native::find_hint_row(&anchors)),
            native_picker_row: check(|| settings::native::find_picker_row(&anchors)),
            native_picker_new: Err("not searched for".into()),
            native_slider_row: check(|| settings::native::find_slider_row(&anchors)),
            native_slider_new: Err("not searched for".into()),
            tweaks,
        };
        (sites.native_state_new, sites.native_state_insert) = pair(|| settings::native::find_state(image));
        sites.native_state_hint = sites.native_state_new.clone().and_then(|made| check(|| settings::native::find_state_hint(image, made)));
        sites.native_picker_new = check(|| settings::native::find_picker_new(image));
        sites.native_slider_new = check(|| settings::native::find_slider_new(image));
        // These start from the page builders, which the sites above place.
        (sites.deferred_any, sites.hitbox_insert) = pair(|| settings::find_overlay(image, &sites));
        sites.button_size = check(|| settings::find_button_size(image, &sites));
        sites
    }

    fn fields(&self) -> [&Site; NAMES.len()] {
        [
            &self.label,
            &self.visibility,
            &self.section,
            &self.upload_row,
            &self.upload_id,
            &self.switch_section,
            &self.switch_id,
            &self.heading_section,
            &self.heading_id,
            &self.style_debug,
            &self.button_row,
            &self.button_row_id,
            &self.sidebar_call,
            &self.refresh_check,
            &self.send_body,
            &self.send_rest,
            &self.send_executor,
            &self.send_serializer,
            &self.theme_init,
            &self.theme_sync,
            &self.theme_update_sat,
            &self.composer_render,
            &self.composer_when_apps,
            &self.composer_apps_closure,
            &self.composer_sticker_closure,
            &self.composer_send_closure,
            &self.composer_thread_send,
            &self.composer_reply_mention,
            &self.markdown_parse,
            &self.markdown_old,
            &self.quest_bar,
            &self.bounty_bar,
            &self.quest_home,
            &self.translation_menu,
            &self.translation_content,
            &self.translation_row,
            &self.menu_user,
            &self.menu_channel,
            &self.menu_guild,
            &self.menu_role,
            &self.menu_profile_role,
            &self.message_parse,
            &self.message_drop,
            &self.message_clone,
            &self.arc_message_new,
            &self.arc_prepared_new,
            &self.viewer_content,
            &self.edit_text,
            &self.spotify_pause,
            &self.spotify_premium,
            &self.blocked_spam_redaction,
            &self.blocked_build_timeline,
            &self.blocked_as_slices,
            &self.blocked_timeline_tick,
            &self.blocked_prepare_row,
            &self.blocked_rel_type,
            &self.blocked_is_ignored,
            &self.blocked_update_read_state,
            &self.blocked_update_last_msg,
            &self.blocked_update_dm_unread,
            &self.blocked_should_notify,
            &self.blocked_should_sound,
            &self.blocked_user_serialize,
            &self.blocked_reply_quote,
            &self.blocked_reply_call,
            &self.deferred_any,
            &self.hitbox_insert,
            &self.button_render,
            &self.button_size,
            &self.font_resolve,
            &self.native_select_row,
            &self.native_long_select_row,
            &self.native_long_hint_row,
            &self.native_field_row,
            &self.native_state_new,
            &self.native_state_insert,
            &self.native_state_hint,
            &self.native_text_row,
            &self.native_hint_row,
            &self.native_picker_row,
            &self.native_picker_new,
            &self.native_slider_row,
            &self.native_slider_new,
        ]
    }

    fn from_fields(
        mut fields: impl Iterator<Item = Site>,
        theme_lookups: Vec<usize>,
        composer_references: Vec<usize>,
    ) -> Option<Self> {
        let mut next = || fields.next();
        Some(Self {
            label: next()?,
            visibility: next()?,
            section: next()?,
            upload_row: next()?,
            upload_id: next()?,
            switch_section: next()?,
            switch_id: next()?,
            heading_section: next()?,
            heading_id: next()?,
            style_debug: next()?,
            button_row: next()?,
            button_row_id: next()?,
            sidebar_call: next()?,
            refresh_check: next()?,
            send_body: next()?,
            send_rest: next()?,
            send_executor: next()?,
            send_serializer: next()?,
            theme_init: next()?,
            theme_sync: next()?,
            theme_update_sat: next()?,
            theme_lookups,
            composer_references,
            composer_render: next()?,
            composer_when_apps: next()?,
            composer_apps_closure: next()?,
            composer_sticker_closure: next()?,
            composer_send_closure: next()?,
            composer_thread_send: next()?,
            composer_reply_mention: next()?,
            markdown_parse: next()?,
            markdown_old: next()?,
            quest_bar: next()?,
            bounty_bar: next()?,
            quest_home: next()?,
            translation_menu: next()?,
            translation_content: next()?,
            translation_row: next()?,
            menu_user: next()?,
            menu_channel: next()?,
            menu_guild: next()?,
            menu_role: next()?,
            menu_profile_role: next()?,
            message_parse: next()?,
            message_drop: next()?,
            message_clone: next()?,
            arc_message_new: next()?,
            arc_prepared_new: next()?,
            viewer_content: next()?,
            edit_text: next()?,
            spotify_pause: next()?,
            spotify_premium: next()?,
            blocked_spam_redaction: next()?,
            blocked_build_timeline: next()?,
            blocked_as_slices: next()?,
            blocked_timeline_tick: next()?,
            blocked_prepare_row: next()?,
            blocked_rel_type: next()?,
            blocked_is_ignored: next()?,
            blocked_update_read_state: next()?,
            blocked_update_last_msg: next()?,
            blocked_update_dm_unread: next()?,
            blocked_should_notify: next()?,
            blocked_should_sound: next()?,
            blocked_user_serialize: next()?,
            blocked_reply_quote: next()?,
            blocked_reply_call: next()?,
            deferred_any: next()?,
            hitbox_insert: next()?,
            button_render: next()?,
            button_size: next()?,
            font_resolve: next()?,
            native_select_row: next()?,
            native_long_select_row: next()?,
            native_long_hint_row: next()?,
            native_field_row: next()?,
            native_state_new: next()?,
            native_state_insert: next()?,
            native_state_hint: next()?,
            native_text_row: next()?,
            native_hint_row: next()?,
            native_picker_row: next()?,
            native_picker_new: next()?,
            native_slider_row: next()?,
            native_slider_new: next()?,
            tweaks: fields.collect(),
        })
    }
}

const MAX_CACHE: usize = 256 * 1024;
const RETRY_AFTER: Duration = Duration::from_secs(24 * 60 * 60);

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub(crate) enum Miss {
    New,
    Invalid,
    Retry,
}

pub(crate) struct Cached {
    pub(crate) sites: Sites,
    pub(crate) checks: String,
    /// What the checks' and installs' own searches of the image answered.
    pub(crate) answers: Answers,
    incomplete: bool,
}

impl Cached {
    fn expired(&self, age: Option<Duration>) -> bool {
        self.incomplete && age.is_none_or(|age| age >= RETRY_AFTER)
    }
}

/// Cache hits still need every feature's normal checks. Missing sites and
/// failed checks are retried periodically, not on every single restart.
pub(crate) fn load(path: &Path, image: &Image, key: &str) -> Result<Cached, Miss> {
    let bytes = compatibility::read(path, MAX_CACHE).map_err(|error| match error.kind() {
        io::ErrorKind::NotFound => Miss::New,
        _ => Miss::Invalid,
    })?;
    let text = std::str::from_utf8(&bytes).map_err(|_| Miss::Invalid)?;
    let cached = parse(text, image, key).ok_or(Miss::Invalid)?;
    if cached.incomplete {
        let age = path.metadata().ok().and_then(|m| m.modified().ok()?.elapsed().ok());
        if cached.expired(age) {
            return Err(Miss::Retry);
        }
    }
    Ok(cached)
}

fn cache_address(image: &Image, name: &str, rva: usize) -> Option<usize> {
    let address = image.base().checked_add(rva)?;
    // Button size is a layout offset checked by the settings plan. Older
    // builds use a group of zeroes for the absent member list layout.
    // Real addresses must be in a section, not the header or a gap.
    let marker = rva == 0 && crate::member_rows::ROWS_TWEAK.sites.contains(&name);
    (rva < image.build().2 as usize && (marker || name == "button_size" || image.read(address, 1).is_some()))
        .then_some(address)
}

fn valid_markers(image: &Image, sites: &Sites) -> bool {
    let group = crate::member_rows::ROWS_TWEAK.sites;
    let markers = crate::tweaks::names().zip(&sites.tweaks)
        .filter(|(name, site)| group.contains(name) && site.as_ref().ok() == Some(&image.base()))
        .count();
    markers == 0 || markers == group.len()
}

/// Every candidate is saved as an image-relative offset. Never accept a
/// partial list, a duplicate or a location outside executable sections.
fn parse_locations(line: &str, name: &str, image: &Image) -> Option<Vec<usize>> {
    let mut parts = line.split(' ');
    if parts.next()? != name {
        return None;
    }
    let count = parts.next()?.parse::<usize>().ok()?;
    let mut locations = Vec::new();
    for part in parts {
        let address = image.base().checked_add(usize::from_str_radix(part, 16).ok()?)?;
        if !image.is_code(address) || locations.last().is_some_and(|last| *last >= address) {
            return None;
        }
        locations.push(address);
    }
    (locations.len() == count).then_some(locations)
}

pub(crate) fn parse(text: &str, image: &Image, key: &str) -> Option<Cached> {
    let mut lines = compatibility::verified(text)?.lines();
    if lines.next()? != FORMAT || lines.next()?.strip_prefix("build ")? != key {
        return None;
    }
    let checks = lines.next()?.strip_prefix("checks ")?;
    if checks.is_empty() || !checks.bytes().all(|b| matches!(b, b'0' | b'1')) {
        return None;
    }
    let theme_lookups = parse_locations(lines.next()?, "theme-lookups", image)?;
    let composer_references = parse_locations(lines.next()?, "composer-references", image)?;
    let mut incomplete = checks.contains('0');
    let mut values = Vec::new();
    for name in NAMES.iter().copied().chain(crate::tweaks::names()) {
        let value = lines.next()?.strip_prefix(name)?.strip_prefix(' ')?;
        values.push(match value {
            "-" => {
                incomplete = true;
                Err(format!("{name} is not in this Phoenix build"))
            }
            hex => Ok(cache_address(image, name, usize::from_str_radix(hex, 16).ok()?)?),
        });
    }
    let answers = Answers::parse(lines)?;
    let sites = Sites::from_fields(values.into_iter(), theme_lookups, composer_references)?;
    valid_markers(image, &sites).then(|| Cached { sites, checks: checks.to_owned(), answers, incomplete })
}

/// Formats a complete snapshot without touching disk, with what the image
/// has [`remembered`](Image::remember). The worker writes it after startup.
/// Never convert a bad address into a cached "not found".
pub(crate) fn format(image: &Image, key: &str, sites: &Sites, checks: &str) -> Option<String> {
    let mut text = format!("{FORMAT}\nbuild {key}\nchecks {checks}\n");
    for (name, locations) in [
        ("theme-lookups", &sites.theme_lookups),
        ("composer-references", &sites.composer_references),
    ] {
        write!(text, "{name} {}", locations.len()).ok()?;
        if !locations.is_sorted_by(|a, b| a < b) {
            return None;
        }
        for &address in locations {
            if !image.is_code(address) {
                return None;
            }
            write!(text, " {:x}", address.checked_sub(image.base())?).ok()?;
        }
        text.push('\n');
    }
    let names = NAMES.iter().copied().chain(crate::tweaks::names());
    let fields = sites.fields().into_iter().chain(&sites.tweaks);
    if sites.tweaks.len() != crate::tweaks::names().count() || !valid_markers(image, sites) {
        return None;
    }
    for (name, site) in names.zip(fields) {
        match site {
            Ok(address) => {
                let rva = address.checked_sub(image.base())?;
                cache_address(image, name, rva)?;
                writeln!(text, "{name} {rva:x}").ok()?;
            }
            Err(_) => writeln!(text, "{name} -").ok()?,
        }
    }
    text += &image.answers().text();
    let text = compatibility::checked(&text);
    (text.len() <= MAX_CACHE).then_some(text)
}

#[cfg(test)]
mod tests {
    use super::{NAMES, Sites};
    use protoncord_hook::Image;

    fn sample(image: &Image) -> Sites {
        let count = NAMES.len() + crate::tweaks::names().count();
        let section = image.sections().iter().find(|s| s.executable && s.len > count).unwrap();
        Sites::from_fields(
            (0..count).map(|offset| Ok(section.address + offset)),
            vec![section.address, section.address + 1],
            vec![section.address + 2],
        ).unwrap()
    }

    #[test]
    fn cache_rejects_damage_wrong_build_and_invalid_locations_before_planning() {
        let image = Image::main_module().unwrap();
        let mut sites = sample(&image);
        let text = super::format(&image, "stable", &sites, "11").unwrap();
        let parse = |text: &str| super::parse(text, &image, "stable");
        let backup = parse(&text).unwrap();
        assert_eq!(backup.sites.fields(), sites.fields());
        assert_eq!(backup.sites.tweaks, sites.tweaks);
        assert_eq!(backup.sites.theme_lookups, sites.theme_lookups);
        assert_eq!(backup.sites.composer_references, sites.composer_references);
        assert!(!backup.expired(None));
        assert!(super::parse(&text, &image, "canary").is_none());
        let label = format!("label {:x}", sites.label.clone().unwrap() - image.base());
        assert!(parse(&text.replace(&label, "label 2")).is_none());
        assert!(parse(&text[..text.len() - 1]).is_none());
        let payload = crate::compatibility::verified(&text).unwrap();
        let old = payload.replacen(super::FORMAT, "protoncord-sites 39", 1);
        assert!(parse(&crate::compatibility::checked(&old)).is_none());
        for wrong in ["wrong 1", "label 0", "label 2", "label ffffffffffffffff", "label xyz", "label 1\nextra 1"] {
            assert!(parse(&crate::compatibility::checked(&payload.replace(&label, wrong))).is_none());
        }
        let lookups = payload.lines().find(|line| line.starts_with("theme-lookups ")).unwrap();
        let first = sites.theme_lookups[0] - image.base();
        for bad in ["theme-lookups 1 0".to_owned(), format!("theme-lookups 2 {first:x}"), format!("theme-lookups 2 {first:x} {first:x}")] {
            assert!(parse(&crate::compatibility::checked(&payload.replace(lookups, &bad))).is_none());
        }
        sites.label = Ok(image.base() + image.build().2 as usize);
        assert!(super::format(&image, "stable", &sites, "11").is_none());
        sites.label = Ok(image.base() - 1);
        assert!(super::format(&image, "stable", &sites, "11").is_none());
    }

    #[test]
    fn old_member_list_markers_must_be_complete_and_confined_to_their_group() {
        let image = Image::main_module().unwrap();
        let mut sites = sample(&image);
        let group = crate::member_rows::ROWS_TWEAK.sites;
        let mut changed = 0;
        for (index, name) in crate::tweaks::names().enumerate() {
            if group.contains(&name) {
                sites.tweaks[index] = Ok(image.base());
                changed += 1;
                if changed < group.len() {
                    assert!(super::format(&image, "older", &sites, "11").is_none());
                }
            }
        }
        assert_eq!(changed, group.len());
        let text = super::format(&image, "older", &sites, "11").unwrap();
        assert_eq!(super::parse(&text, &image, "older").unwrap().sites.tweaks, sites.tweaks);
        sites.label = Ok(image.base());
        assert!(super::format(&image, "older", &sites, "11").is_none());
    }

    #[test]
    fn disk_cache_distinguishes_first_launch_damage_and_a_due_retry() {
        use super::Miss;
        use std::{fs, time::SystemTime};
        let image = Image::main_module().unwrap();
        let root = std::env::temp_dir().join(format!("pc-sites-cache-{}", std::process::id()));
        let path = root.join("sites.txt");
        let load = || super::load(&path, &image, "build");
        assert_eq!(load().err(), Some(Miss::New));
        let mut sites = sample(&image);
        let old = SystemTime::now() - super::RETRY_AFTER - std::time::Duration::from_secs(1);
        for incomplete in [false, true] {
            if incomplete {
                sites.viewer_content = Err("unavailable".into());
            }
            let text = super::format(&image, "build", &sites, "11").unwrap();
            crate::compatibility::write(&path, text.as_bytes()).unwrap();
            assert!(load().is_ok());
            assert_eq!(super::load(&path, &image, "other").err(), Some(Miss::Invalid));
            fs::File::options().write(true).open(&path).unwrap().set_modified(old).unwrap();
            assert_eq!(load().err(), incomplete.then_some(Miss::Retry));
        }
        fs::write(&path, b"truncated").unwrap();
        assert_eq!(load().err(), Some(Miss::Invalid));
        fs::write(&path, vec![b'x'; super::MAX_CACHE + 1]).unwrap();
        assert_eq!(load().err(), Some(Miss::Invalid));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn degraded_cache_retries_without_repeating_the_search_each_launch() {
        let image = Image::main_module().unwrap();
        let mut sites = sample(&image);
        for bits in ["01", "11"] {
            if bits == "11" {
                sites.label = Err("missing".into());
            }
            let text = super::format(&image, "build", &sites, bits).unwrap();
            let cached = super::parse(&text, &image, "build").unwrap();
            assert_eq!(cached.checks, bits);
            assert!(!cached.expired(Some(std::time::Duration::from_secs(60))));
            assert!(cached.expired(Some(super::RETRY_AFTER)));
            assert!(cached.expired(None));
        }
    }

    /// The send gates call Phoenix's functions on with the arguments they
    /// declare. One more in a new build, and the function reads it from
    /// wherever the gate left the stack: 2.0.100863's request builder then
    /// built requests without the account's authorization now and then.
    fn check_arguments(image: &Image, sites: &Sites, failures: &mut Vec<String>, target: &str) {
        for (name, site, passes) in [
            ("message body builder", &sites.send_body, 4),
            ("REST request builder", &sites.send_rest, 5),
            ("REST executor", &sites.send_executor, 4),
            ("request body serializer", &sites.send_serializer, 4),
        ] {
            let Some(site) = site.as_ref().ok() else { continue };
            match protoncord_hook::arguments::arguments(image, *site) {
                Some(takes) if takes <= passes => {}
                Some(takes) => failures.push(format!("{target}: {name} takes {takes} arguments, gate forwards {passes}")),
                None => failures.push(format!("{target}: cannot check the arguments of {name}")),
            }
        }
    }

    /// The installed build and an explicitly supplied candidate must pass
    /// every check. Archived builds exercise compatibility and cache
    /// round trips even when they predate one of Discord's features.
    #[test]
    fn locates_every_target_build() {
        use protoncord_hook::builds;
        let installed = builds::installed();
        let candidate = std::env::var_os("PROTONCORD_PHOENIX").map(std::path::PathBuf::from);
        let mut builds: Vec<_> = builds::all().into_iter().map(|(target, path)| {
            let required = target == "win-x64" && installed.is_none() && candidate.is_none();
            (target, path, required)
        }).collect();
        for (version, path) in builds::windows_history() {
            if !builds.iter().any(|(_, other, _)| *other == path) {
                builds.push((format!("win-x64/{version}"), path, false));
            }
        }
        for (name, path) in [("installed", installed), ("candidate", candidate)] {
            if let Some(path) = path {
                if let Some((_, _, required)) = builds.iter_mut().find(|(_, other, _)| *other == path) {
                    *required = true;
                } else {
                    builds.push((name.to_owned(), path, true));
                }
            }
        }
        if builds.is_empty() {
            eprintln!("no Phoenix images on disk, skipping the offline compatibility matrix");
            return;
        }
        let ui = crate::startup::UiFeatures { messaging: true, translation: true, theme: true };
        let mut reference = None;
        let mut failures = Vec::new();
        for (target, path, required) in &builds {
            let image = Image::open(path, None).unwrap_or_else(|error| panic!("{target}: {error}"));
            if *required {
                assert_eq!(image.format(), protoncord_hook::Format::Pe, "{target}: expected Windows PE");
                assert_eq!(image.arch(), protoncord_hook::Arch::X86_64, "{target}: expected Windows x64");
            }
            let start = std::time::Instant::now();
            let sites = Sites::find(&image, ui);
            let found: Vec<_> = sites
                .fields()
                .into_iter()
                .cloned()
                .chain(sites.tweaks.iter().cloned())
                .collect();
            eprintln!(
                "{target}: {} of {} sites in {:?}",
                found.iter().filter(|site| site.is_ok()).count(),
                found.len(),
                start.elapsed()
            );
            // To compare what is found with another build's functions.
            if std::env::var_os("PROTONCORD_LIST_SITES").is_some() {
                for (name, site) in NAMES.iter().copied().chain(crate::tweaks::names()).zip(&found) {
                    match site {
                        Ok(site) => eprintln!("site {target} {name} {:x}", site.wrapping_sub(image.base())),
                        Err(why) => eprintln!("site {target} {name} - {why}"),
                    }
                }
            }
            // Only the count of characters and the menus are left as they are
            // on an old build.
            let old_count = crate::message_limit::tests::counts_otherwise(path);
            let old_menus = !crate::translation::fold::tests::orders_menus(path);
            let menus = [&crate::translation::fold::TWEAK, &crate::translation::apps::TWEAK, &crate::translation::mention::TWEAK];
            let left = |title: &str| {
                old_count && title == crate::message_limit::COUNT.title || old_menus && menus.iter().any(|menu| title == menu.title)
            };
            for (feature, result) in crate::startup::plan_results(&image, &sites, ui, target) {
                if let Err(why) = result {
                    eprintln!("{target}: {feature} check fails: {why}");
                    if *required && !left(feature) {
                        failures.push(format!("{target}: {feature}: {why}"));
                    }
                }
            }
            if *required {
                check_arguments(&image, &sites, &mut failures, target);
                let names = NAMES.iter().copied().chain(crate::tweaks::names());
                failures.extend(
                    names.zip(&found)
                        .filter(|(name, _)| !(old_count && name.starts_with("encrypted_count")))
                        .filter(|(name, _)| !(old_menus && menus.iter().any(|menu| menu.sites.contains(name))))
                        .filter_map(|(name, site)| Some(format!("{target}: {name}: {}", site.as_ref().err()?))),
                );
            }
            if target == "win-x64" {
                // Only the locations matter here. The live plan comparison
                // above already checked the full feature signature.
                reference = Some((path, super::format(&image, target, &sites, "1").unwrap()));
            }
        }
        // Compare the reference with the Windows loader without opening
        // and scanning that 500 MB image a second time from disk.
        if let Some((path, opened)) = reference {
            use std::os::windows::ffi::OsStrExt;
            use windows_sys::Win32::System::LibraryLoader::{DONT_RESOLVE_DLL_REFERENCES, LoadLibraryExW};
            let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
            // SAFETY: maps and relocates the image without running any of it.
            let base = unsafe { LoadLibraryExW(wide.as_ptr(), std::ptr::null_mut(), DONT_RESOLVE_DLL_REFERENCES) };
            assert!(!base.is_null());
            // SAFETY: the module stays mapped until the image is dropped.
            let mapped = unsafe { Image::at(base as usize) }.unwrap();
            let sites = Sites::find(&mapped, ui);
            let restored = super::parse(&opened, &mapped, "win-x64").expect("cache must rebase").sites;
            let names = NAMES.iter().copied().chain(crate::tweaks::names());
            let fields = sites.fields().into_iter().chain(&sites.tweaks);
            let saved = restored.fields().into_iter().chain(&restored.tweaks);
            for ((name, site), previous) in names.zip(fields).zip(saved) {
                assert_eq!(site.as_ref().ok(), previous.as_ref().ok(), "{name}: mapped and offline disagree");
            }
            assert_eq!(sites.theme_lookups, restored.theme_lookups);
            assert_eq!(sites.composer_references, restored.composer_references);
            drop(mapped);
            // SAFETY: balances this test's own handle, after all borrows.
            unsafe { windows_sys::Win32::Foundation::FreeLibrary(base) };
        }
        assert!(failures.is_empty(), "the Windows x64 Phoenix that runs is not fully supported:\n{}", failures.join("\n"));
    }
}
