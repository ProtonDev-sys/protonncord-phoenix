//! Where each expensive search found its anchor in a Phoenix build.
//!
//! Finding the anchors scans hundreds of megabytes of code. Every later
//! step decodes single functions from these sites and re-validates what it
//! relies on, so the sites are cached per build: a launch with a valid cache
//! does no scanning. A stale or damaged cache only fails that validation,
//! which falls back to a fresh search.

use crate::{
    blocked_messages, composer, editing, gate, palette, projection, quests, reveal, send, settings,
    spotify, translation, window,
};
use protoncord_hook::Image;
use std::{fmt::Write as _, fs, path::Path};

/// A search result: the address, or why it was not found.
pub(crate) type Site = Result<usize, String>;

#[derive(Clone, Debug)]
pub(crate) struct Sites {
    pub(crate) gate: Site,
    pub(crate) label: Site,
    pub(crate) visibility: Site,
    pub(crate) section: Site,
    pub(crate) upload_row: Site,
    pub(crate) upload_id: Site,
    pub(crate) switch_section: Site,
    pub(crate) switch_id: Site,
    pub(crate) style_debug: Site,
    pub(crate) sidebar_call: Site,
    pub(crate) refresh_check: Site,
    pub(crate) send_body: Site,
    pub(crate) send_rest: Site,
    pub(crate) send_executor: Site,
    pub(crate) send_serializer: Site,
    pub(crate) theme_init: Site,
    pub(crate) theme_sync: Site,
    pub(crate) theme_update_sat: Site,
    pub(crate) composer_render: Site,
    pub(crate) composer_when_apps: Site,
    pub(crate) composer_apps_closure: Site,
    pub(crate) composer_sticker_closure: Site,
    pub(crate) composer_send_closure: Site,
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

const FORMAT: &str = "protoncord-sites 30";
const NAMES: [&str; 79] = [
    "gate",
    "label",
    "visibility",
    "section",
    "upload_row",
    "upload_id",
    "switch_section",
    "switch_id",
    "style_debug",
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

fn selected_site<T>(group: Option<&T>, field: impl FnOnce(&T) -> &Site) -> Site {
    group
        .map(field)
        .cloned()
        .unwrap_or_else(|| Err("not selected at startup".into()))
}

impl Sites {
    /// Searches the whole image.
    pub(crate) fn find(image: &Image, ui: crate::startup::UiFeatures) -> Self {
        // Pre-scan all code patterns, calls, RIP-relative LEAs, read-only
        // pointers and data strings in one parallel tiled pass over code and
        // read-only data.
        let mut patterns = vec![
            gate::SELECTOR,
            settings::VISIBILITY_SWITCH,
            settings::VISIBILITY_SWITCH_R9,
            settings::SIDEBAR_GROUP_LOAD,
            window::CHECK,
            settings::native::NEW_ENTITY,
        ];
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

        let _calls = image.index_search(&patterns, &needles);
        let anchors = settings::Anchors::new(image, ui);

        let parallel = protoncord_hook::image::parallel_enabled();
        let (
            (upload, switch, theme, comp, markdown, translation, spotify, blocked, send_rest, send_executor),
            (gate_site, label, visibility, section, style_debug, sidebar_call, refresh_check, send_body, quest_bar, bounty_bar, quest_home, button_render, font_resolve, viewer_content, edit_text),
            tweaks,
        ) = if parallel {
            std::thread::scope(|scope| {
                let tweaks_h = scope.spawn(|| crate::tweaks::find(image));
                let blocked_h = scope.spawn(|| blocked_messages::find(&anchors));
                let comp_h = scope.spawn(|| ui.messaging.then(|| composer::find_sites(&anchors)));
                let tr_h = scope.spawn(|| ui.translation.then(|| translation::find(&anchors)));
                let spotify_h = scope.spawn(|| spotify::find(&anchors));
                let theme_h = scope.spawn(|| ui.theme.then(|| palette::find_sites(&anchors)));
                let misc_h = scope.spawn(|| {
                    (
                        gate::find(image),
                        settings::find_label(&anchors),
                        settings::find_visibility(image),
                        settings::find_section(&anchors),
                        settings::find_style_debug(&anchors),
                        settings::find_sidebar_call(image),
                        window::find_refresh_check(image),
                        send::find_body(&anchors),
                        quests::find(&anchors, quests::ANCHOR),
                        quests::find(&anchors, quests::BOUNTY_ANCHOR),
                        quests::find_home(&anchors),
                        settings::find_button_render(&anchors),
                        if ui.theme {
                            crate::fonts::find(&anchors)
                        } else {
                            Err("not selected at startup".into())
                        },
                        if ui.messaging {
                            projection::find_viewer(&anchors)
                        } else {
                            Err("not selected at startup".into())
                        },
                        if ui.messaging {
                            editing::find(image)
                        } else {
                            Err("not selected at startup".into())
                        },
                    )
                });
                let upload = settings::find_upload_row(&anchors);
                let switch = settings::find_switch_row(&anchors);
                let markdown = ui.messaging.then(|| reveal::find_markdown(&anchors));
                let send_rest = send::find_rest(&anchors);
                let send_executor = send::find_executor(image, &send_rest);
                (
                    (
                        upload,
                        switch,
                        theme_h.join().unwrap(),
                        comp_h.join().unwrap(),
                        markdown,
                        tr_h.join().unwrap(),
                        spotify_h.join().unwrap(),
                        blocked_h.join().unwrap(),
                        send_rest,
                        send_executor,
                    ),
                    misc_h.join().unwrap(),
                    tweaks_h.join().unwrap(),
                )
            })
        } else {
            let upload = settings::find_upload_row(&anchors);
            let switch = settings::find_switch_row(&anchors);
            let theme = ui.theme.then(|| palette::find_sites(&anchors));
            let comp = ui.messaging.then(|| composer::find_sites(&anchors));
            let markdown = ui.messaging.then(|| reveal::find_markdown(&anchors));
            let translation = ui.translation.then(|| translation::find(&anchors));
            let spotify = spotify::find(&anchors);
            let blocked = blocked_messages::find(&anchors);
            let send_rest = send::find_rest(&anchors);
            let send_executor = send::find_executor(image, &send_rest);
            let misc = (
                gate::find(image),
                settings::find_label(&anchors),
                settings::find_visibility(image),
                settings::find_section(&anchors),
                settings::find_style_debug(&anchors),
                settings::find_sidebar_call(image),
                window::find_refresh_check(image),
                send::find_body(&anchors),
                quests::find(&anchors, quests::ANCHOR),
                quests::find(&anchors, quests::BOUNTY_ANCHOR),
                quests::find_home(&anchors),
                settings::find_button_render(&anchors),
                if ui.theme {
                    crate::fonts::find(&anchors)
                } else {
                    Err("not selected at startup".into())
                },
                if ui.messaging {
                    projection::find_viewer(&anchors)
                } else {
                    Err("not selected at startup".into())
                },
                if ui.messaging {
                    editing::find(image)
                } else {
                    Err("not selected at startup".into())
                },
            );
            let tweaks = crate::tweaks::find(image);
            (
                (upload, switch, theme, comp, markdown, translation, spotify, blocked, send_rest, send_executor),
                misc,
                tweaks,
            )
        };

        let row_site = if let Some(ref tr) = translation {
            tr.row.clone()
        } else if ui.messaging {
            projection::find_row(&anchors)
        } else {
            Err("not selected at startup".into())
        };
        let proj = ui.messaging.then(|| {
            let content = match translation {
                Some(ref tr) => tr.content.clone(),
                None => projection::find_content(&anchors),
            };
            projection::find(&anchors, row_site.clone(), content)
        });
        let mut sites = Self {
            gate: gate_site,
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
            style_debug,
            sidebar_call,
            refresh_check,
            send_body,
            send_serializer: send::find_serializer(&anchors, &send_executor),
            send_rest,
            send_executor,
            theme_init: selected_site(theme.as_ref(), |sites| &sites.init),
            theme_sync: selected_site(theme.as_ref(), |sites| &sites.sync),
            theme_update_sat: selected_site(theme.as_ref(), |sites| &sites.update_sat),
            composer_render: selected_site(comp.as_ref(), |sites| &sites.render),
            composer_when_apps: selected_site(comp.as_ref(), |sites| &sites.when_apps),
            composer_apps_closure: selected_site(comp.as_ref(), |sites| &sites.apps_closure),
            composer_sticker_closure: selected_site(comp.as_ref(), |sites| &sites.sticker_closure),
            composer_send_closure: selected_site(comp.as_ref(), |sites| &sites.send_closure),
            composer_reply_mention: selected_site(comp.as_ref(), |sites| &sites.reply_mention),
            markdown_parse: selected_site(markdown.as_ref(), |sites| &sites.0),
            markdown_old: selected_site(markdown.as_ref(), |sites| &sites.1),
            quest_bar,
            bounty_bar,
            quest_home,
            translation_menu: selected_site(translation.as_ref(), |sites| &sites.menu),
            translation_content: selected_site(translation.as_ref(), |sites| &sites.content),
            translation_row: row_site,
            menu_user: selected_site(translation.as_ref(), |sites| &sites.others[0]),
            menu_channel: selected_site(translation.as_ref(), |sites| &sites.others[1]),
            menu_guild: selected_site(translation.as_ref(), |sites| &sites.others[2]),
            menu_role: selected_site(translation.as_ref(), |sites| &sites.others[3]),
            menu_profile_role: selected_site(translation.as_ref(), |sites| &sites.others[4]),
            message_parse: selected_site(proj.as_ref(), |sites| &sites.parse_message),
            message_drop: selected_site(proj.as_ref(), |sites| &sites.drop_message),
            message_clone: selected_site(proj.as_ref(), |sites| &sites.clone_message),
            arc_message_new: selected_site(proj.as_ref(), |sites| &sites.arc_message_new),
            arc_prepared_new: selected_site(proj.as_ref(), |sites| &sites.arc_prepared_new),
            viewer_content,
            edit_text,
            spotify_pause: spotify.auto_pause,
            spotify_premium: spotify.premium,
            blocked_spam_redaction: blocked.spam_redaction,
            blocked_build_timeline: blocked.build_timeline,
            blocked_as_slices: blocked.as_slices,
            blocked_timeline_tick: blocked.timeline_tick,
            blocked_prepare_row: blocked.prepare_row,
            blocked_rel_type: blocked.rel_type,
            blocked_is_ignored: blocked.is_ignored,
            blocked_update_read_state: blocked.update_read_state,
            blocked_update_last_msg: blocked.update_last_msg,
            blocked_update_dm_unread: blocked.update_dm_unread,
            blocked_should_notify: blocked.should_notify,
            blocked_should_sound: blocked.should_sound,
            blocked_user_serialize: blocked.user_serialize,
            blocked_reply_quote: blocked.reply_quote,
            blocked_reply_call: blocked.reply_call,
            deferred_any: Err("not searched for".into()),
            hitbox_insert: Err("not searched for".into()),
            button_render,
            button_size: Err("not searched for".into()),
            font_resolve,
            native_select_row: settings::native::find_select_row(&anchors),
            native_long_select_row: settings::native::find_long_select_row(&anchors),
            native_long_hint_row: settings::native::find_long_hint_row(&anchors),
            native_field_row: settings::native::find_field_row(&anchors),
            native_state_new: Err("not searched for".into()),
            native_state_insert: Err("not searched for".into()),
            native_state_hint: Err("not searched for".into()),
            native_text_row: settings::native::find_text_row(&anchors),
            native_hint_row: settings::native::find_hint_row(&anchors),
            native_picker_row: settings::native::find_picker_row(&anchors),
            native_picker_new: Err("not searched for".into()),
            native_slider_row: settings::native::find_slider_row(&anchors),
            native_slider_new: Err("not searched for".into()),
            tweaks,
        };
        (sites.native_state_new, sites.native_state_insert) = settings::native::find_state(image);
        sites.native_state_hint = sites.native_state_new.clone().and_then(|made| settings::native::find_state_hint(image, made));
        sites.native_picker_new = settings::native::find_picker_new(image);
        sites.native_slider_new = settings::native::find_slider_new(image);
        // These start from the page builders, which the sites above place.
        (sites.deferred_any, sites.hitbox_insert) = settings::find_overlay(image, &sites);
        sites.button_size = settings::find_button_size(image, &sites);
        sites
    }

    fn fields(&self) -> [&Site; NAMES.len()] {
        [
            &self.gate,
            &self.label,
            &self.visibility,
            &self.section,
            &self.upload_row,
            &self.upload_id,
            &self.switch_section,
            &self.switch_id,
            &self.style_debug,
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

    fn from_fields(mut fields: impl Iterator<Item = Site>) -> Option<Self> {
        let mut next = || fields.next();
        Some(Self {
            gate: next()?,
            label: next()?,
            visibility: next()?,
            section: next()?,
            upload_row: next()?,
            upload_id: next()?,
            switch_section: next()?,
            switch_id: next()?,
            style_debug: next()?,
            sidebar_call: next()?,
            refresh_check: next()?,
            send_body: next()?,
            send_rest: next()?,
            send_executor: next()?,
            send_serializer: next()?,
            theme_init: next()?,
            theme_sync: next()?,
            theme_update_sat: next()?,
            composer_render: next()?,
            composer_when_apps: next()?,
            composer_apps_closure: next()?,
            composer_sticker_closure: next()?,
            composer_send_closure: next()?,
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

/// The size and modification time of the file at `path`.
fn file_identity(path: std::io::Result<std::path::PathBuf>) -> String {
    path.and_then(fs::metadata)
        .map(|metadata| {
            let modified = metadata
                .modified()
                .ok()
                .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
                .map_or(0, |time| time.as_nanos());
            format!("{:x}-{modified:x}", metadata.len())
        })
        .unwrap_or_default()
}

/// What identifies a Phoenix build and the ProtonCord host searching it:
/// Phoenix's PE header fields and executable file, and the host DLL file.
/// A new host re-searches, so a locator fixed in a newer ProtonCord is not
/// hidden by a cached "not found".
pub(crate) fn build_key(image: &Image) -> String {
    let (timestamp, checksum, size) = image.build();
    let phoenix = file_identity(std::env::current_exe());
    let host = file_identity(
        crate::module_path().ok_or_else(|| std::io::Error::other("host path unavailable")),
    );
    format!("{timestamp:08x}-{checksum:08x}-{size:x}-{phoenix}-{host}")
}

/// Cached sites for this build, if the cache file describes it.
pub(crate) fn load(path: &Path, image: &Image, key: &str) -> Option<Sites> {
    let text = fs::read_to_string(path).ok()?;
    let mut lines = text.lines();
    if lines.next()? != FORMAT || lines.next()?.strip_prefix("build ")? != key {
        return None;
    }
    let names: Vec<&str> = NAMES.iter().copied().chain(crate::tweaks::names()).collect();
    let values = names.iter().zip(&mut lines).map(|(name, line)| {
        let value = line.strip_prefix(name)?.strip_prefix(' ')?;
        Some(match value {
            "-" => Err(format!("{name} is not in this Phoenix build")),
            hex => Ok(image
                .base()
                .checked_add(usize::from_str_radix(hex, 16).ok()?)?),
        })
    });
    let values: Option<Vec<Site>> = values.collect();
    if lines.next().is_some() || values.as_ref().is_none_or(|values| values.len() != names.len()) {
        return None;
    }
    Sites::from_fields(values?.into_iter())
}

/// Formats `sites` as a cache file for this build without touching the
/// filesystem, so the write can be deferred off the loader path.
pub(crate) fn format(image: &Image, key: &str, sites: &Sites) -> String {
    let mut text = format!("{FORMAT}\nbuild {key}\n");
    let names = NAMES.iter().copied().chain(crate::tweaks::names());
    let fields = sites.fields().into_iter().chain(&sites.tweaks);
    for (name, site) in names.zip(fields) {
        let _ = match site {
            Ok(address) => match address.checked_sub(image.base()) {
                Some(rva) => writeln!(text, "{name} {rva:x}"),
                None => writeln!(text, "{name} -"),
            },
            Err(_) => writeln!(text, "{name} -"),
        };
    }
    text
}

/// Persists formatted site cache contents to `path`. Failure only costs the
/// next launch a scan.
pub(crate) fn write(path: &Path, text: &str) {
    if let Some(directory) = path.parent() {
        let _ = fs::create_dir_all(directory);
    }
    // Write beside the target and rename, so a reader never sees half a file.
    let partial = path.with_extension(format!("{}.partial", std::process::id()));
    if fs::write(&partial, text).is_ok() && fs::rename(&partial, path).is_err() {
        let _ = fs::remove_file(&partial);
    }
}

#[cfg(test)]
mod tests {
    use super::{NAMES, Sites};
    use protoncord_hook::Image;

    /// The send gates call Phoenix's functions on with the arguments they
    /// declare. One more in a new build, and the function reads it from
    /// wherever the gate left the stack: 2.0.100863's request builder then
    /// built requests without the account's authorization now and then.
    #[test]
    fn the_send_gates_pass_on_every_argument_of_the_installed_phoenix() {
        let Some(path) = protoncord_hook::builds::installed() else { return };
        let image = Image::open(&path, None).expect("the installed Phoenix");
        let ui = crate::startup::UiFeatures { messaging: true, translation: true, theme: true };
        let sites = Sites::find(&image, ui);
        for (name, site, passes) in [
            ("message body builder", &sites.send_body, 4),
            ("REST request builder", &sites.send_rest, 5),
            ("REST executor", &sites.send_executor, 4),
            ("request body serializer", &sites.send_serializer, 4),
        ] {
            let site = site.clone().unwrap_or_else(|why| panic!("{name}: {why}"));
            let takes = protoncord_hook::arguments::arguments(&image, site)
                .unwrap_or_else(|| panic!("the arguments of the {name} cannot be read"));
            eprintln!("the {name} takes {takes} arguments; its gate passes on {passes}");
            assert!(takes <= passes, "the {name} takes {takes} arguments and its gate passes on {passes}");
        }
    }

    /// Runs the whole search against the Phoenix of every target kept on disk
    /// (see `protoncord_hook::builds`), and the installed Phoenix, and prints
    /// which sites each finds and which features' checks pass. The installed
    /// Phoenix, which is what runs, must find every site and pass every
    /// check, and where none is installed the Windows x64 build kept
    /// offline must; the other offline builds are reported, and
    /// docs/platforms.md says what each lacks. The builds kept offline are
    /// older than what is installed, and have none of the controls Discord
    /// has made since. Reading the newest offline must find what the
    /// Windows loader's mapping does.
    #[test]
    fn locates_every_target_build() {
        let mut builds = protoncord_hook::builds::all();
        let installed = protoncord_hook::builds::installed();
        let runs = if installed.is_some() { "installed" } else { "win-x64" };
        builds.extend(installed.map(|path| ("installed".to_owned(), path)));
        let ui = crate::startup::UiFeatures { messaging: true, translation: true, theme: true };
        let mut rows: Vec<(String, Vec<Result<usize, String>>)> = Vec::new();
        let mut failures = Vec::new();
        for (target, path) in &builds {
            let image = Image::open(path, None).unwrap_or_else(|error| panic!("{target}: {error}"));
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
            let required = target == runs;
            for (feature, result) in crate::startup::plan_results(&image, &sites, ui) {
                if let Err(why) = result {
                    eprintln!("{target}: {feature} check fails: {why}");
                    if required {
                        failures.push(format!("{target}: {feature}: {why}"));
                    }
                }
            }
            if required {
                let names = NAMES.iter().copied().chain(crate::tweaks::names());
                failures.extend(
                    names
                        .zip(&found)
                        .filter_map(|(name, site)| Some(format!("{target}: {name}: {}", site.as_ref().err()?))),
                );
            }
            rows.push((target.clone(), found.into_iter().map(|site| site.map(|address| address.wrapping_sub(image.base()))).collect()));
        }
        let names: Vec<&str> = NAMES.iter().copied().chain(crate::tweaks::names()).collect();
        for (index, name) in names.iter().enumerate() {
            let cells: Vec<String> = rows
                .iter()
                .map(|(target, sites)| match sites.get(index) {
                    Some(Ok(rva)) => format!("{target}:ok {rva:x}"),
                    Some(Err(why)) => format!("{target}:MISSING ({})", why.chars().take(70).collect::<String>()),
                    None => format!("{target}:-"),
                })
                .collect();
            eprintln!("{name:<28} {}", cells.join(" | "));
        }
        // Read offline, the Windows x64 build finds exactly what it does
        // mapped by the Windows loader, at the same RVAs.
        if let Some((_, path)) = builds.iter().find(|(target, _)| target == "win-x64") {
            use std::os::windows::ffi::OsStrExt;
            use windows_sys::Win32::System::LibraryLoader::{DONT_RESOLVE_DLL_REFERENCES, LoadLibraryExW};
            let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
            // SAFETY: maps and relocates the image without running any of it.
            let base = unsafe { LoadLibraryExW(wide.as_ptr(), std::ptr::null_mut(), DONT_RESOLVE_DLL_REFERENCES) };
            assert!(!base.is_null());
            // SAFETY: the module stays mapped for the rest of the test.
            let mapped = unsafe { Image::at(base as usize) }.unwrap();
            let opened = Image::open(path, None).unwrap();
            let rvas = |image: &Image| -> Vec<Result<usize, String>> {
                let sites = Sites::find(image, ui);
                sites
                    .fields()
                    .into_iter()
                    .cloned()
                    .chain(sites.tweaks.iter().cloned())
                    .map(|site| site.map(|address| address.wrapping_sub(image.base())))
                    .collect()
            };
            let (mapped, opened) = (rvas(&mapped), rvas(&opened));
            for ((name, mapped), opened) in names.iter().zip(&mapped).zip(&opened) {
                assert_eq!(
                    mapped.as_ref().ok(),
                    opened.as_ref().ok(),
                    "{name}: mapped {mapped:x?}, read offline {opened:x?}"
                );
            }
        }
        assert!(failures.is_empty(), "the Windows x64 Phoenix that runs is not fully supported:\n{}", failures.join("\n"));
    }
}
