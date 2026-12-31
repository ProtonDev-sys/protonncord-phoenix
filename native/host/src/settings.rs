//! Native ProtonnCord pages inside Discord Phoenix User Settings.
//!
//! Phoenix's internal "Phoenix" debug page (24) becomes the ProtonnCord
//! page: it is made visible, relabelled, given its own sidebar group, and
//! rendered with Phoenix's own GPUI and Mana builders.

pub(crate) mod field;
mod gpui;
pub(crate) mod native;
pub(crate) use gpui::{
    DivChildAny, RawAnyElement, SharedString, intern, phoenix_alloc, wrap_composer_panel, composer_row,
};
pub(crate) use gpui::{banded, empty_element, quest_home};
pub(crate) mod locate;
mod leyline;
mod overlay;
mod placed;
mod remembered;
pub(crate) mod shaped;
mod sidebar;
mod slider;
mod theme_editor;

use crate::plugins::{self, PluginReport};
pub(crate) use locate::{
    Anchors, StyleFields, visibility_patterns,
    all_needles, find_button_row, find_heading_row, find_section, find_style_debug, find_switch_row,
    find_upload_row, find_visibility, rc_setter, rust_alloc_in, style_fields,
};
pub(crate) use sidebar::{GROUP_LOAD as SIDEBAR_GROUP_LOAD, find_call as find_sidebar_call};

pub(crate) fn set_cached_developer_icon(icon: u16) {
    sidebar::set_cached_developer_icon(icon);
}

pub(crate) fn developer_icon() -> u16 {
    sidebar::developer_icon()
}

use crate::sites::Sites;
use protoncord_hook::Image;
use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet},
    ffi::c_void,
    path::{Path, PathBuf},
    sync::{
        Arc, LazyLock, Mutex, OnceLock, PoisonError, RwLock,
        atomic::{AtomicU8, AtomicUsize, Ordering},
    },
};

/// The ProtonnCord page: Phoenix's internal "Phoenix Dev" debug page, whose
/// number in the `SettingsPage` enum each build's label switch gives.
static PROTONNCORD_PAGE: AtomicU8 = AtomicU8::new(u8::MAX);

pub(crate) fn protonncord_page() -> u8 {
    PROTONNCORD_PAGE.load(Ordering::Acquire)
}

/// Where pages are in this build's `SettingsPage` enum, read from the
/// switch that gives each page its sidebar label. Discord adds pages
/// (2.0.101321 put "Phoenix" before "Developer"), which moves the rest.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Pages {
    pub(crate) protonncord: u8,
    pub(crate) developer: u8,
    pub(crate) appearance: u8,
    pub(crate) accessibility: u8,
}

pub(crate) use crate::theme::ThemeEntry;

#[derive(Clone, Default)]
pub(crate) struct Catalog {
    plugins_folder: Option<PathBuf>,
    themes_folder: Option<PathBuf>,
    pub(crate) plugins: Arc<Vec<PluginReport>>,
    pub(crate) themes: Vec<ThemeEntry>,
    /// The saved choice, which may refer to a missing or invalid theme.
    pub(crate) active_theme: Option<String>,
}

impl Catalog {
    fn set_theme_folder(&mut self, folder: &Path) {
        self.active_theme = crate::theme::saved_active(folder).unwrap_or_default();
        self.themes = self
            .active_theme
            .as_deref()
            .and_then(|id| crate::theme::load_saved(folder, id))
            .into_iter()
            .collect();
        self.themes_folder = Some(folder.to_owned());
    }

    fn theme_by_id(&self, id: &str) -> Option<&ThemeEntry> {
        self.themes.iter().find(|theme| theme.id == id)
    }

    fn selected_theme(&self) -> Option<&ThemeEntry> {
        self.theme_by_id(self.active_theme.as_deref()?)
            .filter(|theme| theme.error.is_none())
    }

    /// A switch-off event only clears the theme that owns the switch.
    fn toggle_theme(&mut self, id: &str, enabled: bool) -> Result<bool, String> {
        if enabled {
            let theme = self
                .theme_by_id(id)
                .ok_or("The theme is no longer installed.")?;
            if let Some(error) = &theme.error {
                return Err(format!("Could not apply {}: {error}", theme.name));
            }
        }
        if enabled == (self.active_theme.as_deref() == Some(id)) {
            return Ok(false);
        }
        let folder = self
            .themes_folder
            .as_deref()
            .ok_or("The themes folder is unavailable.")?;
        let choice = enabled.then_some(id);
        crate::theme::save_active(folder, choice)
            .map_err(|error| format!("Could not save the theme choice: {error}"))?;
        self.active_theme = choice.map(str::to_owned);
        Ok(true)
    }

    fn reload_themes(&mut self) -> Result<(), String> {
        let folder = self
            .themes_folder
            .as_deref()
            .ok_or("The themes folder is unavailable.")?;
        let mut themes = crate::theme::load(folder)
            .map_err(|error| format!("Could not refresh the themes folder: {error}"))?;
        themes.retain(|theme| !theme_editor::unpacking(&theme.id));
        // The theme being edited is as its editor has it.
        theme_editor::overlay(&mut themes, folder);
        let active = crate::theme::saved_active(folder)
            .map_err(|error| format!("Could not read the active theme choice: {error}"))?;
        self.themes = themes;
        self.active_theme = active;
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct ExtensionPage {
    pub(crate) title: String,
    #[serde(default)]
    pub(crate) description: String,
    #[serde(default)]
    pub(crate) items: Vec<PageItem>,
}

/// How a row of a plugin's settings page is drawn, besides what it is.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub(crate) struct Look {
    /// It folds away under the row above it, which opens and closes it.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub(crate) under: bool,
    /// A few words at a line of text's or a switch's end, in a tag.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub(crate) tag: String,
    /// What an empty input says is typed in it.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub(crate) hint: String,
    /// An input that is a search bar.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub(crate) search: bool,
    /// How an input is set, where it is not typed in.
    #[serde(skip_serializing_if = "shaped::Shape::is_line")]
    pub(crate) shape: shaped::Shape,
    /// For a list: the item in the menu of what it lists that puts that on
    /// the list and takes it off.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub(crate) menu: String,
}

/// A row of a plugin's settings page.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub(crate) enum PageItem {
    Text {
        title: String,
        #[serde(default)]
        subtitle: String,
        #[serde(flatten)]
        look: Look,
    },
    /// A heading that starts a group of rows.
    Section {
        title: String,
        #[serde(default)]
        subtitle: String,
    },
    Button {
        id: String,
        title: String,
        #[serde(default)]
        subtitle: String,
        label: String,
        #[serde(flatten)]
        look: Look,
    },
    Switch {
        id: String,
        title: String,
        #[serde(default)]
        subtitle: String,
        #[serde(default)]
        checked: bool,
        #[serde(flatten)]
        look: Look,
    },
    /// A line of text the user types, sent to the plugin when they leave
    /// it having changed it. A secret's text is never kept here.
    Input {
        id: String,
        title: String,
        #[serde(default)]
        subtitle: String,
        #[serde(default)]
        value: String,
        #[serde(default)]
        secret: bool,
        #[serde(flatten)]
        look: Look,
    },
    /// A few options, one chosen, as buttons.
    Choice {
        id: String,
        title: String,
        #[serde(default)]
        subtitle: String,
        options: Vec<String>,
        #[serde(default)]
        chosen: usize,
        #[serde(flatten)]
        look: Look,
    },
}

impl PageItem {
    /// How it is drawn; nothing for a heading, which is always the same.
    pub(crate) fn look(&self) -> Option<&Look> {
        match self {
            Self::Section { .. } => None,
            Self::Text { look, .. }
            | Self::Button { look, .. }
            | Self::Switch { look, .. }
            | Self::Input { look, .. }
            | Self::Choice { look, .. } => Some(look),
        }
    }

    /// The row with whom and what its words mention by name.
    pub(crate) fn with_names(&self) -> Cow<'_, Self> {
        let (Self::Text { title, subtitle, .. }
        | Self::Section { title, subtitle }
        | Self::Button { title, subtitle, .. }
        | Self::Switch { title, subtitle, .. }
        | Self::Input { title, subtitle, .. }
        | Self::Choice { title, subtitle, .. }) = self;
        let (Cow::Borrowed(_), Cow::Borrowed(_)) = (shaped::named(title), shaped::named(subtitle)) else {
            let mut item = self.clone();
            let (Self::Text { title, subtitle, .. }
            | Self::Section { title, subtitle }
            | Self::Button { title, subtitle, .. }
            | Self::Switch { title, subtitle, .. }
            | Self::Input { title, subtitle, .. }
            | Self::Choice { title, subtitle, .. }) = &mut item;
            *title = shaped::named(title).into_owned();
            *subtitle = shaped::named(subtitle).into_owned();
            return Cow::Owned(item);
        };
        Cow::Borrowed(self)
    }

    /// Whether it folds away under the row above it.
    pub(crate) fn is_under(&self) -> bool {
        self.look().is_some_and(|look| look.under)
    }
}

/// The key of plugin `plugin`'s input row `id`, on its page (`channel` 0)
/// or in its composer menu, among [`field`]'s text fields.
pub(crate) fn input_key(plugin: &str, channel: u64, id: &str) -> String {
    format!("item:{plugin}:{channel}:{id}")
}

/// The plugin, channel and row of an input's key.
fn input_of(key: &str) -> Option<(&str, u64, &str)> {
    let mut parts = key.strip_prefix("item:")?.splitn(3, ':');
    Some((parts.next()?, parts.next()?.parse().ok()?, parts.next()?))
}

/// Sends an input row's new text to its plugin: the row's ID, which it
/// answers by reading the text.
pub(crate) fn commit_input(key: &str, text: &str) {
    if shaped::write_cell(key, text) {
        return;
    }
    if let Some((plugin, channel, id)) = input_of(key) {
        HANDED.lock().unwrap_or_else(PoisonError::into_inner).remove(key);
        if !dispatch(plugin, id, channel, 0) && !(channel == 0 && write_later(plugin, id, text)) {
            set_action_error(Some("The plugin is not responding to its settings.".into()));
        }
    }
}

/// What was typed while a plugin was away, by the field's key, from when
/// the plugin is told until it reads it: by then it may have published the
/// text it had before.
static HANDED: LazyLock<Mutex<BTreeMap<String, String>>> = LazyLock::new(|| Mutex::new(BTreeMap::new()));

/// What the host last filled in on the page of each plugin that is not
/// running, by the field's key.
static FILLED: LazyLock<Mutex<BTreeMap<String, String>>> = LazyLock::new(|| Mutex::new(BTreeMap::new()));

/// Fills in the fields of a page whose plugin is not there to do it. One is
/// filled again only when what is remembered for it is something else: it
/// may be on its way to being changed.
pub(crate) fn fill_inputs(plugin: &str, items: &[PageItem]) {
    for item in items {
        if let PageItem::Input { id, value, look, .. } = item {
            let key = input_key(plugin, 0, id);
            if FILLED.lock().unwrap_or_else(PoisonError::into_inner).insert(key.clone(), value.clone()).as_ref() != Some(value) {
                show_text(&key, value, look);
            }
        }
    }
}

fn show_text(key: &str, value: &str, look: &Look) {
    field::set_text(key, value);
    if let shaped::Shape::Table(columns) = &look.shape {
        shaped::fill(key, value, columns.len());
    }
}

/// The account's friends, servers and conversations are known now: a page
/// that lists them is drawn again.
pub(crate) fn names_known() {
    native::redraw_soon();
}

/// Shows the text `items` give their input rows, as a plugin publishes
/// them; a field being typed in keeps what is typed.
pub(crate) fn show_inputs(plugin: &str, channel: u64, items: &[PageItem]) {
    for item in items {
        if let PageItem::Input { id, value, look, .. } = item {
            let key = input_key(plugin, channel, id);
            if !look.shape.is_line() && shaped::is_past(&key, value) {
                shaped::hold(&key, value);
                continue;
            }
            shaped::let_go(&key);
            show_text(&key, value, look);
            FILLED.lock().unwrap_or_else(PoisonError::into_inner).remove(&key);
        }
    }
    if channel == 0 {
        shaped::offer_in_menus(plugin, items);
    }
}

/// A slider the host draws was moved: one of a plugin's page, or one of the
/// theme editor.
pub(crate) fn slid(key: &'static str, along: f32, done: bool) {
    if input_of(key).is_some() {
        shaped::slid_along(key, along, done);
    } else {
        theme_editor::slid(key, along, done);
    }
}

/// The text in plugin `plugin`'s input row `id`, if it has that row.
pub(crate) fn input_text(plugin: &str, channel: u64, id: &str) -> Option<String> {
    let has = |items: &[PageItem]| items.iter().any(|item| matches!(item, PageItem::Input { id: own, .. } if own == id));
    let found = if channel == 0 {
        shown_page(plugin).is_some_and(|(page, _)| has(&page.items))
    } else {
        COMPOSER_MENUS
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&(plugin.to_owned(), channel))
            .is_some_and(|menu| has(&menu.items))
    };
    found.then(|| {
        let key = input_key(plugin, channel, id);
        let handed = HANDED.lock().unwrap_or_else(PoisonError::into_inner).remove(&key);
        handed.unwrap_or_else(|| field::text(&key))
    })
}

/// Delivers a plugin's UI event: item ID, channel and value. Returns at
/// once; the plugin runs on a worker thread.
pub(crate) type UiHandler = Arc<dyn Fn(&str, u64, u8) + Send + Sync>;

/// A plugin's composer button, per channel (0: the default).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ComposerState {
    pub(crate) state: u32,
    pub(crate) tooltip: String,
    /// Shown in DMs and group DMs only, never in a server's channels.
    pub(crate) dms_only: bool,
    pub(crate) notify_close: bool,
}

static HANDLERS: LazyLock<RwLock<BTreeMap<String, UiHandler>>> =
    LazyLock::new(|| RwLock::new(BTreeMap::new()));
static COMPOSERS: LazyLock<RwLock<BTreeMap<String, BTreeMap<u64, ComposerState>>>> =
    LazyLock::new(|| RwLock::new(BTreeMap::new()));
/// The icon each plugin's composer button shows, when it chose one: a path
/// from Phoenix's own icons.
static COMPOSER_ICONS: LazyLock<RwLock<BTreeMap<String, &'static str>>> =
    LazyLock::new(|| RwLock::new(BTreeMap::new()));
static COMPOSER_MENUS: LazyLock<RwLock<BTreeMap<(String, u64), ExtensionPage>>> =
    LazyLock::new(|| RwLock::new(BTreeMap::new()));
static OPEN_COMPOSER_MENU: LazyLock<Mutex<Option<(String, u64)>>> =
    LazyLock::new(|| Mutex::new(None));

pub(crate) fn set_handler(plugin: &str, handler: Option<UiHandler>) {
    let heard = handler.is_some();
    {
        let mut handlers = HANDLERS.write().unwrap_or_else(PoisonError::into_inner);
        match handler {
            Some(handler) => handlers.insert(plugin.to_owned(), handler),
            None => handlers.remove(plugin),
        };
    }
    // It can now be told what was switched while it was away.
    if heard {
        page_changed(plugin);
    }
}

/// Sends `plugin` a UI event, if it has a handler.
pub(crate) fn dispatch(plugin: &str, id: &str, channel: u64, value: u8) -> bool {
    let handler = HANDLERS
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .get(plugin)
        .cloned();
    handler.is_some_and(|handler| {
        handler(id, channel, value);
        true
    })
}

/// Sets `plugin`'s composer button for `channel`; `None` removes it.
pub(crate) fn set_composer(plugin: &str, channel: u64, state: Option<ComposerState>) {
    let mut composers = COMPOSERS.write().unwrap_or_else(PoisonError::into_inner);
    let states = composers.entry(plugin.to_owned()).or_default();
    let changed = match state {
        Some(state) => states.insert(channel, state.clone()).as_ref() != Some(&state),
        None => states.remove(&channel).is_some(),
    };
    if states.is_empty() {
        composers.remove(plugin);
    }
    drop(composers);
    if changed {
        crate::window::refresh();
    }
}

/// Each plugin's composer button in `channel`, falling back to its default.
pub(crate) fn composer_buttons(channel: u64) -> Vec<(String, ComposerState)> {
    // Asked once, and only when some plugin's button is for DMs alone.
    let mut in_server = None;
    COMPOSERS
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .iter()
        .filter_map(|(plugin, states)| {
            let state = composer_state(states, channel, || *in_server.get_or_insert_with(|| crate::channels::in_server(channel)))?;
            Some((plugin.clone(), state.clone()))
        })
        .collect()
}

/// A plugin's button in `channel`: the state it gave that channel, or its
/// default (channel 0), left out of a server's channel when it is for DMs
/// alone.
fn composer_state(
    states: &BTreeMap<u64, ComposerState>,
    channel: u64,
    in_server: impl FnOnce() -> bool,
) -> Option<&ComposerState> {
    let state = states.get(&channel).or_else(|| states.get(&0))?;
    (!state.dms_only || !in_server()).then_some(state)
}

/// Sets the icon of `plugin`'s composer buttons; `None` restores the lock.
pub(crate) fn set_composer_icon(plugin: &str, icon: Option<&'static str>) {
    let mut icons = COMPOSER_ICONS.write().unwrap_or_else(PoisonError::into_inner);
    let changed = match icon {
        Some(icon) => icons.insert(plugin.to_owned(), icon) != Some(icon),
        None => icons.remove(plugin).is_some(),
    };
    drop(icons);
    if changed {
        crate::window::refresh();
    }
}

/// The icon `plugin` chose for its composer buttons.
pub(crate) fn composer_icon(plugin: &str) -> Option<&'static str> {
    COMPOSER_ICONS.read().unwrap_or_else(PoisonError::into_inner).get(plugin).copied()
}

/// Sets or clears a plugin's interactive composer menu for `channel`.
pub(crate) fn set_composer_menu(plugin: &str, channel: u64, menu: Option<ExtensionPage>) {
    let mut menus = COMPOSER_MENUS
        .write()
        .unwrap_or_else(PoisonError::into_inner);
    let key = (plugin.to_owned(), channel);
    let changed = match menu {
        Some(menu) => menus.insert(key, menu.clone()).as_ref() != Some(&menu),
        None => menus.remove(&key).is_some(),
    };
    drop(menus);
    if changed {
        crate::window::refresh();
    }
}

/// Toggles the open composer menu for `(plugin, channel)`. Returns `true` if
/// it is now open, and the plugin should hear of the click.
///
/// A menu that is open but has nothing in it shows nothing, so a click then
/// opens it again rather than closing it. A plugin whose button only acts,
/// such as one that shows a dialog, hears of every click.
pub(crate) fn toggle_composer_menu(plugin: &str, channel: u64) -> bool {
    let mut open = OPEN_COMPOSER_MENU
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    let key = (plugin.to_owned(), channel);
    let shown = COMPOSER_MENUS
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .contains_key(&key);
    let previous = open.take();
    let opening = !shown || previous.as_ref() != Some(&key);
    if opening {
        gpui::menu_opens(plugin);
        *open = Some(key.clone());
    }
    drop(open);
    gpui::close_select();
    if let Some(previous) = previous.filter(|old| !opening || *old != key) {
        menu_closed(previous);
    }
    opening
}

// Dispatch outside the menu locks. Existing plugins opt in explicitly.
fn menu_closed((plugin, channel): (String, u64)) {
    let notify = COMPOSERS.read().unwrap_or_else(PoisonError::into_inner)
        .get(&plugin)
        .and_then(|states| states.get(&channel).or_else(|| states.get(&0)))
        .is_some_and(|button| button.notify_close);
    if notify {
        dispatch(&plugin, protoncord_phoenix_api::COMPOSER_CLOSED_EVENT_ID, channel, 0);
    }
}

/// The composer menu that is open, as its plugin and conversation.
pub(crate) fn opened_composer_menu() -> Option<(String, u64)> {
    OPEN_COMPOSER_MENU
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone()
}

/// Closes `plugin`'s composer menu for `channel`, if that is the one open.
pub(crate) fn close_composer_menu(plugin: &str, channel: u64) {
    let mut open = OPEN_COMPOSER_MENU
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    if open
        .as_ref()
        .is_some_and(|(p, ch)| p == plugin && *ch == channel)
    {
        let previous = open.take().expect("matched an open menu");
        drop(open);
        gpui::close_select();
        menu_closed(previous);
    }
}

/// Closes the composer menu that is open for a conversation other than
/// `channel`: it is over the conversation it belongs to, and would come
/// back unasked the next time that one is shown.
pub(crate) fn leave_composer_menu(channel: u64) {
    let mut open = OPEN_COMPOSER_MENU
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    if open.as_ref().is_some_and(|(_, ch)| *ch != channel) {
        let previous = open.take().expect("matched an open menu");
        drop(open);
        gpui::close_select();
        menu_closed(previous);
    }
}

/// The colour Phoenix draws `token` in now, `0xRRGGBBAA`: the active
/// theme's where it sets one, otherwise Phoenix's own.
pub(crate) fn colour(token: &str) -> Option<u32> {
    APPLIED
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .as_ref()
        .and_then(|look| look.colors.get(token).copied())
        .or_else(|| crate::palette::base_color(token))
}

/// If a plugin's composer menu is open for `channel`, returns `(plugin_id, menu)`.
pub(crate) fn open_composer_menu(channel: u64) -> Option<(String, Option<ExtensionPage>)> {
    let (plugin, open_channel) = OPEN_COMPOSER_MENU
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone()?;
    if open_channel != channel {
        return None;
    }
    let menu = COMPOSER_MENUS
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .get(&(plugin.clone(), channel))
        .cloned();
    Some((plugin, menu))
}

pub(crate) type SettingsProvider = Arc<RwLock<Option<ExtensionPage>>>;
static PAGES: LazyLock<RwLock<BTreeMap<String, SettingsProvider>>> =
    LazyLock::new(|| RwLock::new(BTreeMap::new()));

pub(crate) fn is_available() -> bool {
    PAGE_READY.get().is_some()
}

pub(crate) fn register_provider(id: &str, provider: SettingsProvider) {
    PAGES
        .write()
        .unwrap_or_else(PoisonError::into_inner)
        .insert(id.to_owned(), provider);
    page_changed(id);
}

/// A running plugin has published its page, changed its rows or set its
/// handler: the page is remembered for when the plugin is not running, and
/// the plugin is told of what was changed on it while it was away.
pub(crate) fn page_changed(id: &str) {
    let Some(page) = extension_page(id) else {
        return;
    };
    let heard = HANDLERS.read().unwrap_or_else(PoisonError::into_inner).contains_key(id);
    for (item, due) in remembered::published(id, &page, heard) {
        let value = match due {
            remembered::Due::Value(value) => value,
            remembered::Due::Text(text) => {
                let key = input_key(id, 0, &item);
                if let Some(look) = page.items.iter().find_map(|row| match row {
                    PageItem::Input { id, look, .. } if *id == item => Some(look),
                    _ => None,
                }) {
                    show_text(&key, &text, look);
                }
                HANDED.lock().unwrap_or_else(PoisonError::into_inner).insert(key, text);
                0
            }
        };
        dispatch(id, &item, 0, value);
    }
}

/// The settings page a plugin's manifest declares, for before it has run.
fn declared_page(id: &str) -> Option<ExtensionPage> {
    let catalog = CATALOG.read().unwrap_or_else(PoisonError::into_inner);
    catalog.plugins.iter().find(|plugin| plugin.id == id).and_then(|plugin| plugin.settings.clone())
}

/// A plugin's settings page as it is to be shown, and whether the plugin
/// is there to act on it: its own while it runs, otherwise the one it last
/// published, and before it has ever run the one its manifest declares,
/// with what can be set without it.
fn shown_page(id: &str) -> Option<(ExtensionPage, bool)> {
    match extension_page(id) {
        Some(page) => Some((page, true)),
        None => remembered::page(id).or_else(|| declared_page(id)).map(|page| {
            let items = settable(&page.items);
            (ExtensionPage { items, ..page }, false)
        }),
    }
}

/// The rows of a page that can be set while its plugin is not running, with
/// the headings over them. A button has nobody to press it for, a line of
/// text says how things stood, a search has nothing to look through, and a
/// secret is not kept for later.
fn settable(items: &[PageItem]) -> Vec<PageItem> {
    let sets = |item: &PageItem| match item {
        PageItem::Switch { .. } | PageItem::Choice { .. } => true,
        PageItem::Input { secret, look, .. } => !secret && !look.search,
        PageItem::Text { .. } | PageItem::Section { .. } | PageItem::Button { .. } => false,
    };
    let mut kept: Vec<PageItem> = Vec::new();
    // The heading, and the row others fold under, once something under
    // them is kept.
    let (mut heading, mut opens) = (None, None);
    for item in items {
        match item {
            PageItem::Section { .. } => (heading, opens) = (Some(item.clone()), None),
            _ if sets(item) => {
                kept.extend(heading.take());
                let opener = opens.take();
                if item.is_under() {
                    kept.extend(opener);
                }
                kept.push(item.clone());
            }
            PageItem::Text { title, .. } | PageItem::Button { title, .. } | PageItem::Input { title, .. } if !item.is_under() => {
                opens = Some(PageItem::Text { title: title.clone(), subtitle: String::new(), look: Look::default() });
            }
            _ => {}
        }
    }
    kept
}

/// Sets a switch of a page whose plugin is not running: the plugin is told
/// when it next runs. `false` if the page has no such switch.
fn switch_later(id: &str, item: &str, value: bool) -> bool {
    remembered::switched(id, declared_page(id).as_ref(), item, value)
}

/// Chooses an option of a page whose plugin is not running: the plugin is
/// told when it next runs. `false` if the page has no such choice.
fn choose_later(id: &str, item: &str, index: u8) -> bool {
    remembered::chose(id, declared_page(id).as_ref(), item, index)
}

/// Keeps `text` for a field of a page whose plugin is not running: the
/// plugin is told when it next runs. `false` if the page has no such field,
/// or it is a secret.
fn write_later(id: &str, item: &str, text: &str) -> bool {
    remembered::wrote(id, declared_page(id).as_ref(), item, text)
}

/// Removes an unloaded plugin's settings page, UI handler and composer
/// buttons. What the page held stays remembered.
pub(crate) fn unregister_provider(id: &str) {
    crate::menus::set_lists(id, Vec::new());
    PAGES
        .write()
        .unwrap_or_else(PoisonError::into_inner)
        .remove(id);
    set_handler(id, None);
    COMPOSERS
        .write()
        .unwrap_or_else(PoisonError::into_inner)
        .remove(id);
    COMPOSER_ICONS
        .write()
        .unwrap_or_else(PoisonError::into_inner)
        .remove(id);
    COMPOSER_MENUS
        .write()
        .unwrap_or_else(PoisonError::into_inner)
        .retain(|(plugin, _), _| plugin != id);
    let mut open = OPEN_COMPOSER_MENU
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    if open.as_ref().is_some_and(|(plugin, _)| plugin == id) {
        *open = None;
    }
}

fn extension_page(id: &str) -> Option<ExtensionPage> {
    let providers = PAGES.read().unwrap_or_else(PoisonError::into_inner);
    providers
        .get(id)?
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .clone()
}

static CATALOG: LazyLock<RwLock<Catalog>> = LazyLock::new(|| RwLock::new(Catalog::default()));

type SectionFn = unsafe extern "C" fn(
    sret: *mut gpui::RawAnyElement,
    host_state: *mut c_void,
    host_data: *mut c_void,
    host_vtable: *const c_void,
    window: *mut c_void,
    cx: *mut c_void,
) -> *mut gpui::RawAnyElement;

/// The renderer from 2.0.102034, with GPUI's wrapper inlined into it: see
/// [`locate::SectionArguments::Packed`]. `scope` is a `u16` in `edx`.
type PackedSectionFn = unsafe extern "C" fn(
    sret: *mut gpui::RawAnyElement,
    scope: usize,
    arguments: *const PackedSection,
) -> *mut gpui::RawAnyElement;

/// What [`PackedSectionFn`] is given in `r8`: [`SectionFn`]'s arguments
/// after `sret`, in order.
#[repr(C)]
struct PackedSection {
    host_state: *mut c_void,
    host_data: *mut c_void,
    host_vtable: *const c_void,
    window: *mut c_void,
    cx: *mut c_void,
}

static ORIGINAL_SECTION: OnceLock<SectionFn> = OnceLock::new();
static ORIGINAL_PACKED_SECTION: OnceLock<PackedSectionFn> = OnceLock::new();
static PAGE_OFFSET: AtomicUsize = AtomicUsize::new(0);
static PAGE_READY: OnceLock<()> = OnceLock::new();

/// Byte patches and hooks applied together: if one fails, the earlier ones
/// are undone so Phoenix keeps its stock settings.
pub(crate) struct Patches<'a> {
    image: &'a Image,
    applied: Vec<(usize, Vec<u8>)>,
}

impl Patches<'_> {
    /// # Safety
    /// As for [`Image::patch`].
    pub(super) unsafe fn apply(&mut self, address: usize, bytes: &[u8]) -> Result<(), String> {
        let original = self
            .image
            .read(address, bytes.len())
            .ok_or("patch target is unmapped")?
            .to_vec();
        // SAFETY: forwarded from the caller.
        unsafe { self.image.patch(address, bytes)? };
        self.applied.push((address, original));
        Ok(())
    }

    /// Hooks `function`, recording its entry so [`Patches::undo`] can
    /// restore it.
    ///
    /// # Safety
    /// As for [`protoncord_hook::hook`].
    pub(crate) unsafe fn hook(&mut self, function: usize, detour: impl Into<protoncord_hook::Detour>) -> Result<usize, String> {
        // A hook only rewrites the first instructions, so restoring a fixed
        // prefix of the function restores all of it.
        let length = self
            .image
            .function_code(function)
            .map_or(0, |code| code.len().min(32));
        let original = self
            .image
            .read(function, length)
            .ok_or("hook target is unmapped")?
            .to_vec();
        // SAFETY: forwarded from the caller.
        let trampoline = unsafe { protoncord_hook::hook(self.image, function, detour)? };
        self.applied.push((function, original));
        Ok(trampoline)
    }

    fn undo(&mut self) {
        for (address, original) in self.applied.drain(..).rev() {
            // SAFETY: restores bytes this journal replaced, under the same
            // conditions they were written.
            let _ = unsafe { self.image.patch(address, &original) };
        }
    }
}

/// Everything the settings integration changes, located and validated
/// without changing anything.
pub(crate) struct Plan {
    label: SidebarLabel,
    visibility: locate::Visibility,
    section: locate::Section,
    gpui: locate::Gpui,
    overlay: overlay::Overlay,
    sidebar: sidebar::Located,
    native: native::Located,
}

/// What the composer needs of a `Div`.
#[derive(Clone, Copy)]
pub(crate) struct DivInfo {
    pub(crate) new: usize,
    pub(crate) size: usize,
    /// Where its children are, and what adds an element to them, where the
    /// settings pages need it themselves.
    pub(crate) extend: Option<(usize, usize)>,
}

impl Plan {
    /// Discord's own dropdown and text field, as far as they were found.
    #[cfg(test)]
    pub(crate) fn native(&self) -> &native::Located {
        &self.native
    }

    /// The Developer link's icon in `image`: a wrench.
    #[cfg(test)]
    pub(crate) fn developer_icon(&self, image: &Image) -> Result<u16, String> {
        self.sidebar.developer_icon(image)
    }

    pub(crate) fn div_info(&self) -> DivInfo {
        DivInfo {
            new: self.gpui.div_new,
            size: self.gpui.div_size,
            extend: self.gpui.leyline.map(|leyline| (leyline.children, leyline.extend)),
        }
    }

    /// Optional controls have independent fallbacks. A missing slider
    /// should not mask a new failure in a dropdown on the next launch.
    pub(crate) fn control_checks(&self) -> [(&'static str, Result<(), &str>); 13] {
        fn found<T>(part: &Result<T, String>) -> Result<(), &str> {
            part.as_ref().map(|_| ()).map_err(String::as_str)
        }
        let overflow = self.gpui.overflow.map(|_| ()).ok_or("a Div's overflow is not found");
        [
            ("dialog layer", found(&self.overlay.deferred)),
            ("dialog mouse input", found(&self.overlay.hitbox_behavior)),
            ("field placement", found(&self.overlay.insert_hitbox)),
            ("dialog scrolling", found(&self.overlay.element_id).and(overflow)),
            ("button width", found(&self.overlay.full_width)),
            ("button size", found(&self.overlay.button_size)),
            ("dropdown", found(&self.native.select)),
            ("searchable dropdown", found(&self.native.long_select)),
            ("search field", found(&self.native.field)),
            ("field hint", found(&self.native.hint)),
            ("text field", found(&self.native.text)),
            ("colour picker", found(&self.native.picker)),
            ("slider", found(&self.native.slider)),
        ]
    }
}

pub(crate) fn control_status() -> Result<(), String> {
    let mut missing = native::fallbacks();
    if !gpui::dialog_support() || !placed::available() {
        missing.push("dialog controls");
    }
    if missing.is_empty() {
        Ok(())
    } else {
        Err(format!("Limited support for {} in this Discord build.", missing.join(", ")))
    }
}

/// The page renderer and the builders read from it and its rows.
fn builders_at(image: &Image, sites: &Sites) -> Result<(locate::Section, locate::Gpui), String> {
    let section = locate::section_at(image, sites.section.clone()?)?;
    let gpui = locate::gpui_at(
        image,
        &section,
        (sites.upload_row.clone()?, sites.upload_id.clone()?),
        (sites.button_row.clone()?, sites.button_row_id.clone()?),
        (sites.switch_section.clone()?, sites.switch_id.clone()?),
        (sites.heading_section.clone()?, sites.heading_id.clone()?),
        sites.style_debug.clone()?,
    )?;
    Ok((section, gpui))
}

/// Where a dialog's deferred element is made and where a `Div`'s hitbox is
/// inserted, searched for from the page builders at `sites`.
pub(crate) use locate::find_button_render;

/// The offset of a Mana `Button`'s size, from Phoenix's own buttons.
pub(crate) fn find_button_size(image: &Image, sites: &Sites) -> crate::sites::Site {
    builders_at(image, sites)
        .map_err(|error| format!("page builders unavailable: {error}"))
        .and_then(|(_, gpui)| overlay::find_button_size(image, &gpui))
}

pub(crate) fn find_overlay(image: &Image, sites: &Sites) -> (crate::sites::Site, crate::sites::Site) {
    match builders_at(image, sites) {
        Ok((_, gpui)) => (
            overlay::find_deferred(image, gpui.into_any),
            overlay::find_hitbox(image, gpui.into_any, gpui.div_new),
        ),
        Err(error) => {
            let error = format!("page builders unavailable: {error}");
            (Err(error.clone()), Err(error))
        }
    }
}

pub(crate) fn plan(image: &Image, sites: &Sites) -> Result<Plan, String> {
    let (section, gpui) = builders_at(image, sites)?;
    gpui::validate_layout(&gpui)?;
    let label = sidebar_label(image, sites.label.clone()?)?;
    Ok(Plan {
        visibility: locate::visibility_at(image, sites.visibility.clone()?, label.pages.protonncord)?,
        overlay: overlay::overlay_at(
            image,
            &gpui,
            &sites.deferred_any,
            &sites.hitbox_insert,
            (&sites.button_render, &sites.button_size),
        ),
        native: native::locate_at(
            image,
            gpui.div_size,
            &native::Rows {
                select: &sites.native_select_row,
                long_select: &sites.native_long_select_row,
                long_hint: &sites.native_long_hint_row,
                field: &sites.native_field_row,
                state_new: &sites.native_state_new,
                state_insert: &sites.native_state_insert,
                state_hint: &sites.native_state_hint,
                text: &sites.native_text_row,
                hint: &sites.native_hint_row,
                picker: &sites.native_picker_row,
                picker_new: &sites.native_picker_new,
                slider: &sites.native_slider_row,
                slider_new: &sites.native_slider_new,
            },
        ),
        gpui,
        sidebar: sidebar::locate_at(image, sites.sidebar_call.clone()?, label.pages)?,
        section,
        label,
    })
}

/// Applies `plan`. Runs from the early-bird LoadLibrary call, before
/// Phoenix's main thread reaches its entry point, so nothing races it.
pub(crate) fn install(image: &Image, plan: Plan) -> Result<(), String> {
    let Plan {
        label,
        visibility,
        section,
        gpui: found,
        overlay,
        sidebar,
        native: controls,
    } = plan;
    // Taken before the builders are: they place things only with it.
    let insert_hitbox = overlay.insert_hitbox.clone();
    gpui::install(found, overlay)?;
    native::install(controls);
    PAGE_OFFSET.store(section.page_offset, Ordering::Release);
    PROTONNCORD_PAGE.store(label.pages.protonncord, Ordering::Release);
    let mut patches = Patches {
        image,
        applied: Vec::new(),
    };
    // Byte patches first, then hooks, all through one journal: any failure
    // restores every change. The hooks stay inert until PAGE_READY is set.
    // SAFETY: each site was validated, Phoenix is not running yet, and each
    // detour has its target's exact ABI.
    let result = unsafe {
        patches
            .apply(visibility.entry, &visibility.value.to_le_bytes())
            .and_then(|()| patches.apply(label.site, &label.patch))
            .and_then(|()| {
                verify_sidebar_label(label.function, label.pages.protonncord)
                    .then_some(())
                    .ok_or_else(|| {
                        "Phoenix did not return the ProtonnCord sidebar label".to_owned()
                    })
            })
            .and_then(|()| patches.apply(sidebar.old_row_count(), &1usize.to_le_bytes()))
            .and_then(|()| match section.arguments {
                locate::SectionArguments::Registers => {
                    let trampoline =
                        patches.hook(section.function, protoncord_hook::detour!(section_detour, 6))?;
                    ORIGINAL_SECTION
                        .set(std::mem::transmute::<usize, SectionFn>(trampoline))
                        .map_err(|_| "settings render hook was installed twice".to_owned())
                }
                locate::SectionArguments::Packed => {
                    const _: () = assert!(locate::PACKED_ARGUMENTS == 3);
                    let trampoline =
                        patches.hook(section.function, protoncord_hook::detour!(packed_section_detour, 3))?;
                    ORIGINAL_PACKED_SECTION
                        .set(std::mem::transmute::<usize, PackedSectionFn>(trampoline))
                        .map_err(|_| "settings render hook was installed twice".to_owned())
                }
            })
            .and_then(|()| sidebar::install_hooks(&mut patches, sidebar))
    };
    if let Err(error) = result {
        patches.undo();
        return Err(error);
    }
    // By itself, after the journal's last chance to undo: the pages work
    // without it, with fields that take a click as a whole.
    // SAFETY: as above; the locator checked the function and its hitbox.
    let placing = insert_hitbox.and_then(|function| unsafe { placed::install(&mut patches, function) });
    if let Err(error) = placing {
        crate::log("settings", "WARN", &format!("pages do not know where their fields are: {error}"));
    }
    let _ = PAGE_READY.set(());
    Ok(())
}

unsafe fn verify_sidebar_label(function: usize, page: u8) -> bool {
    type LabelFn = unsafe extern "C" fn(*mut [usize; 3], u8) -> *mut [usize; 3];
    // SAFETY: sidebar_label verifies the sret ABI, the page's jump table
    // entry and the epilogue. The selected branch now only writes the label.
    let render = unsafe { std::mem::transmute::<usize, LabelFn>(function) };
    let mut result = [0; 3];
    let returned = unsafe { render(&raw mut result, page) };
    std::ptr::eq(returned, &result)
        && result == [0x18, SIDEBAR_TITLE.as_ptr() as usize, SIDEBAR_TITLE.len()]
}

const SIDEBAR_TITLE: &str = "ProtonnCord";

struct SidebarLabel {
    function: usize,
    site: usize,
    patch: [u8; 34],
    pages: Pages,
}

const fn original_prefix(name_len: u8) -> [u8; 24] {
    [
        0x48, 0x8d, 0x4c, 0x24, 0x30, // lea rcx,[rsp+30h]
        0x48, 0x89, 0x01, // mov [rcx],rax
        0x48, 0xc7, 0x41, 0x08, name_len, 0x00, 0x00, 0x00, // mov qword [rcx+8], name_len
        0x48, 0xc7, 0x41, 0x10, 0x01, 0x00, 0x00, 0x00, // mov qword [rcx+10h],1
    ]
}

fn label_localization_id(image: &Image, site: usize, name_len: u8) -> Option<usize> {
    const ZERO_WITH_AND: &[u8] = &[0x48, 0x83, 0x61, 0x18, 0x00];
    const ZERO_WITH_MOV: &[u8] = &[0x48, 0xc7, 0x41, 0x18, 0x00, 0x00, 0x00, 0x00];
    const SUFFIX: &[u8] = &[
        0x48, 0x89, 0x4c, 0x24, 0x20, // mov [rsp+20h],rcx
        0x48, 0x8d, 0x15, // lea rdx,[rip+localization_id]
    ];
    let prefix = original_prefix(name_len);
    if image.read(site, 3) != Some(&[0x48, 0x8d, 0x05])
        || image.read(site + 7, prefix.len()) != Some(&prefix)
    {
        return None;
    }
    let zero = site + 7 + prefix.len();
    let zero_len = [ZERO_WITH_AND, ZERO_WITH_MOV]
        .into_iter()
        .find(|bytes| image.read(zero, bytes.len()) == Some(*bytes))?
        .len();
    let suffix = zero + zero_len;
    (image.read(suffix, SUFFIX.len()) == Some(SUFFIX))
        .then(|| image.rel32(suffix + SUFFIX.len()))
        .flatten()
}

/// The page's label branch: `lea rax, [name]`, the tail above, then a load
/// of the localization ID, inside the User Settings page label switch.
pub(crate) fn find_label(anchors: &locate::Anchors) -> Result<usize, String> {
    let image = anchors.image;
    let mut sites: Vec<(u8, usize)> = anchors
        .labels()
        .iter()
        .flat_map(|&(name, id, len)| {
            anchors
                .loads_of(name)
                .filter(move |&site| {
                    label_localization_id(image, site, len) == Some(id)
                        && sidebar_label(image, site).is_ok()
                })
                .map(move |site| (len, site))
        })
        .collect();
    // "Phoenix Dev" where a build names the debug page so: 2.0.101321 also
    // has a "Phoenix" page of Discord's own, which is not ProtonnCord's.
    let longest = sites.iter().map(|&(len, _)| len).max();
    sites.retain(|&(len, _)| Some(len) == longest);
    sites.sort_unstable();
    sites.dedup();
    match sites[..] {
        [(_, site)] => Ok(site),
        _ => Err("Phoenix settings label loader has an unexpected layout".to_owned()),
    }
}

/// The ProtonnCord page's number in the build whose label branch is `site`.
#[cfg(test)]
pub(crate) fn page_of(image: &Image, site: usize) -> Result<u8, String> {
    sidebar_label(image, site).map(|label| label.pages.protonncord)
}

/// The jump table of the label switch: each page's branch, in page order.
fn label_branches(image: &Image, function: usize, end: usize, table: usize) -> Vec<usize> {
    (0..64usize)
        .map_while(|page| {
            let offset = image.read_u32(table + page * 4)? as i32;
            table
                .checked_add_signed(offset as isize)
                .filter(|target| (function..end).contains(target))
        })
        .collect()
}

/// The page whose label branch loads `name` as its sidebar label.
fn page_named(image: &Image, branches: &[usize], name: &[u8]) -> Result<u8, String> {
    let found: Vec<u8> = branches
        .iter()
        .enumerate()
        .filter(|&(_, &branch)| {
            image.read(branch, 3) == Some(&[0x48, 0x8d, 0x05])
                && image.read(branch + 15, 4) == Some(&[0x48, 0xc7, 0x41, 0x08])
                && image.read_u32(branch + 19) == Some(name.len() as u32)
                && image.rel32(branch + 3).and_then(|label| image.read(label, name.len())) == Some(name)
        })
        .filter_map(|(page, _)| u8::try_from(page).ok())
        .collect();
    match found[..] {
        [page] => Ok(page),
        _ => Err(format!(
            "found {} settings pages labelled {}, not 1",
            found.len(),
            String::from_utf8_lossy(name)
        )),
    }
}

fn sidebar_label(image: &Image, site: usize) -> Result<SidebarLabel, String> {
    let matches_label = [b"Phoenix Dev".as_slice(), b"Phoenix"].into_iter().any(|label| {
        image.rel32(site + 3).and_then(|name| image.read(name, label.len())) == Some(label)
            && label_localization_id(image, site, label.len() as u8)
                .is_some_and(|id| locate::is_label_id(image, id))
    });
    if !matches_label {
        return Err("Phoenix settings label loader changed".to_owned());
    }
    const ENTRY: &[u8] = &[
        0x56, 0x48, 0x83, 0xec, 0x50, 0x48, 0x89, 0xce, 0x0f, 0xb6, 0xc2, 0x48, 0x8d, 0x0d,
    ];
    const DISPATCH: &[u8] = &[0x48, 0x63, 0x04, 0x81, 0x48, 0x01, 0xc8, 0xff, 0xe0];
    const EPILOGUE: &[u8] = &[0x48, 0x89, 0xf0, 0x48, 0x83, 0xc4, 0x50, 0x5e, 0xc3];
    let (function, end) = image
        .function(site)
        .ok_or("Missing sidebar label function")?;
    let exit = end
        .checked_sub(EPILOGUE.len())
        .ok_or("Missing sidebar label epilogue")?;
    let dispatch = function + ENTRY.len() + 4;
    let relative = |at| {
        image
            .read(at, 4)
            .and_then(|bytes| bytes.try_into().ok())
            .map(i32::from_le_bytes)
    };
    let table = dispatch
        .checked_add_signed(relative(dispatch - 4).ok_or("Missing sidebar jump table")? as isize)
        .ok_or("Invalid sidebar jump table")?;
    if image.read(function, ENTRY.len()) != Some(ENTRY)
        || image.read(dispatch, DISPATCH.len()) != Some(DISPATCH)
        || image.read(exit, EPILOGUE.len()) != Some(EPILOGUE)
    {
        return Err("Phoenix sidebar label ABI changed".to_owned());
    }
    let branches = label_branches(image, function, end, table);
    let protonncord = match branches
        .iter()
        .enumerate()
        .filter(|&(_, &branch)| branch == site)
        .map(|(page, _)| page)
        .collect::<Vec<_>>()[..]
    {
        [page] => u8::try_from(page).map_err(|_| "the Phoenix page is out of range")?,
        _ => return Err("Phoenix sidebar label is not one page's".to_owned()),
    };
    let pages = Pages {
        protonncord,
        developer: page_named(image, &branches, b"Developer")?,
        appearance: page_named(image, &branches, b"Appearance")?,
        accessibility: page_named(image, &branches, b"Accessibility")?,
    };

    // Page 24 returns the same static SharedString that localization returns
    // on a cache miss. This branch skips the cached Phoenix translation.
    let mut patch = [
        0x48,
        0xc7,
        0x06,
        0x18,
        0,
        0,
        0, // mov qword [rsi], static string tag
        0x48,
        0xb8,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0, // mov rax, immutable label pointer
        0x48,
        0x89,
        0x46,
        0x08, // mov [rsi+8],rax
        0x48,
        0xc7,
        0x46,
        0x10,
        SIDEBAR_TITLE.len() as u8,
        0,
        0,
        0, // mov qword [rsi+16], label length
        0xe9,
        0,
        0,
        0,
        0, // jmp original return path
    ];
    let displacement = i32::try_from(exit as i64 - (site + patch.len()) as i64)
        .map_err(|_| "Sidebar label epilogue out of jump range")?;
    patch[9..17].copy_from_slice(&(SIDEBAR_TITLE.as_ptr() as usize).to_le_bytes());
    patch[30..].copy_from_slice(&displacement.to_le_bytes());
    Ok(SidebarLabel {
        function,
        site,
        patch,
        pages,
    })
}

/// Finds the sidebar icons that take a search of Phoenix's data, once the
/// settings pages are installed. Run off the UI thread, after startup: the
/// Developer link has angle brackets until this is done, and if it fails.
pub(crate) fn find_icons() {
    if !is_available() {
        return;
    }
    let start = std::time::Instant::now();
    match sidebar::find_icons() {
        Ok(()) => crate::log("settings", "INFO", &format!("found the Developer page's icon in {:.0?}", start.elapsed())),
        Err(error) => crate::log("settings", "WARN", &format!("the Developer page keeps the angle brackets: {error}")),
    }
}

pub(crate) fn verify_sidebar_entries() -> bool {
    is_available() && sidebar::verify_entries()
}

/// Where plugins and themes are dropped in.
pub(crate) fn set_folders(plugins: &Path, themes: &Path) {
    let mut catalog = CATALOG.write().unwrap_or_else(PoisonError::into_inner);
    catalog.plugins_folder = Some(plugins.to_owned());
    catalog.set_theme_folder(themes);
    let applied = update_active_colors(&catalog);
    drop(catalog);
    if applied {
        crate::theme::repaint(None);
    }
}

/// Applies the catalog's active theme, or Discord's colours if it names
/// none or one that is not installed.
fn update_active_colors(catalog: &Catalog) -> bool {
    // Callers repaint whenever this applies, which covers the surfaces too.
    apply_look(catalog);
    crate::startup::palette_status().is_ok()
}

/// The active theme's image could not be shown: the theme goes on without
/// it, and the Themes page says why.
pub(crate) fn background_failed() {
    let catalog = CATALOG.read().unwrap_or_else(PoisonError::into_inner);
    let changed = apply_look(&catalog);
    drop(catalog);
    if changed && crate::startup::palette_status().is_ok() {
        crate::theme::repaint(None);
    }
    crate::window::refresh();
}

/// A plugin's layer changed: Phoenix is drawn with the layers as they are.
pub(crate) fn layers_changed() {
    let catalog = CATALOG.read().unwrap_or_else(PoisonError::into_inner);
    let changed = apply_look(&catalog);
    drop(catalog);
    if changed && crate::startup::palette_status().is_ok() {
        crate::theme::repaint(None);
    }
}

/// Why a theme could not be chosen by name.
pub(crate) enum NotChosen {
    /// No theme has that ID or name.
    Missing,
    /// It cannot be used; the Themes page says why.
    Broken,
    /// The choice could not be saved.
    Failed(String),
}

/// Switches to the theme with this ID or name (ignoring case), or to
/// Discord's own colours for an empty one, as its switch on the Themes page
/// does.
pub(crate) fn choose_theme(name: &str) -> Result<(), NotChosen> {
    let name = name.trim();
    let mut catalog = CATALOG.write().unwrap_or_else(PoisonError::into_inner);
    let (id, enabled) = if name.is_empty() {
        match catalog.active_theme.clone() {
            Some(active) => (active, false),
            None => return Ok(()),
        }
    } else {
        let theme = catalog
            .themes
            .iter()
            .find(|theme| theme.id == name)
            .or_else(|| catalog.themes.iter().find(|theme| theme.name.eq_ignore_ascii_case(name)))
            .ok_or(NotChosen::Missing)?;
        if theme.error.is_some() {
            return Err(NotChosen::Broken);
        }
        (theme.id.clone(), true)
    };
    let applied = catalog.toggle_theme(&id, enabled).map_err(NotChosen::Failed)? && update_active_colors(&catalog);
    drop(catalog);
    if applied {
        crate::theme::repaint(None);
    }
    crate::window::refresh();
    Ok(())
}

/// The themes and what Phoenix is drawn with, as JSON for
/// `protoncord.theme`.
pub(crate) fn theme_report() -> String {
    let catalog = CATALOG.read().unwrap_or_else(PoisonError::into_inner);
    let themes: Vec<serde_json::Value> = catalog
        .themes
        .iter()
        .map(|theme| {
            serde_json::json!({
                "id": theme.id,
                "name": theme.name,
                "description": theme.description,
                "usable": theme.error.is_none(),
            })
        })
        .collect();
    let active = catalog.selected_theme().map(|theme| theme.id.clone());
    drop(catalog);
    let applied = APPLIED.lock().unwrap_or_else(PoisonError::into_inner);
    let (saturation, fonts, shapes, text_size) = applied
        .as_ref()
        .map(|look| (look.saturation, look.fonts.clone(), look.shapes, look.text_size))
        .unwrap_or((1.0, crate::fonts::Fonts::default(), crate::shapes::Shapes::default(), 1.0));
    drop(applied);
    serde_json::json!({
        "active": active,
        "themes": themes,
        "saturation": saturation,
        "fonts": { "text": fonts.text, "code": fonts.code, "headings": fonts.headings },
        "radius": shapes.radius.map(crate::shapes::Radius::to_json),
        "shadows": crate::shapes::Shadows::to_json(shapes.shadows),
        "text-size": text_size,
    })
    .to_string()
}

/// The colours, saturation and background last given to the palette and
/// the backdrop, to tell whether anything changed.
static APPLIED: Mutex<Option<crate::theme::Look>> = Mutex::new(None);

/// Gives the palette and the backdrop what the active theme asks for, or
/// Discord's own look. Returns whether any of it changed.
fn apply_look(catalog: &Catalog) -> bool {
    let look = crate::theme::Look::of(catalog.selected_theme(), &crate::theme::layers());
    let mut applied = APPLIED.lock().unwrap_or_else(PoisonError::into_inner);
    if applied.as_ref() == Some(&look) {
        return false;
    }
    let mut changed = crate::palette::set_surface_opacity(look.surfaces());
    changed |= crate::palette::set_saturation(look.saturation);
    if crate::fonts::set(&look.fonts) {
        changed = true;
        let name = |font: &Option<String>| font.clone().unwrap_or_else(|| "Phoenix's".into());
        crate::log(
            "theme",
            "INFO",
            &format!(
                "fonts: text {}, code {}, headings {}",
                name(&look.fonts.text),
                name(&look.fonts.code),
                name(&look.fonts.headings)
            ),
        );
    }
    changed |= crate::focus::set(look.focus, look.saturation);
    if crate::shapes::set(look.shapes) {
        changed = true;
        crate::log("theme", "INFO", &format!("radius {:?}, shadows {:?}", look.shapes.radius, look.shapes.shadows));
    }
    if crate::text_size::set(look.text_size) {
        changed = true;
        match crate::text_size::status() {
            Ok(()) => crate::log("theme", "INFO", &format!("text size {}", look.text_size)),
            Err(why) => crate::log("theme", "WARN", &format!("text size {} cannot be shown: {why}", look.text_size)),
        }
    }
    crate::backdrop::set(look.background.clone());
    crate::backdrop::set_recolour(look.recolour);
    if crate::startup::palette_status().is_ok() {
        crate::palette::set_active_colors(&look.colors);
    }
    changed |= applied.as_ref().is_none_or(|before| before.colors != look.colors || before.background != look.background);
    *applied = Some(look);
    changed
}

/// Shows `theme` in place of the one with its ID: what the theme editor
/// has, before the file says so.
fn show_theme(theme: ThemeEntry) {
    let mut catalog = CATALOG.write().unwrap_or_else(PoisonError::into_inner);
    match catalog.themes.iter_mut().find(|known| known.id == theme.id) {
        Some(known) => *known = theme,
        None => catalog.themes.push(theme),
    }
    let changed = apply_look(&catalog);
    drop(catalog);
    if changed && crate::startup::palette_status().is_ok() {
        crate::theme::repaint(None);
    }
    crate::window::refresh();
}

/// Applies the theme switch to the running palette when available.
fn set_theme_enabled(id: &str, enabled: bool, cx: Option<*mut c_void>) -> Result<(), String> {
    let mut catalog = CATALOG.write().unwrap_or_else(PoisonError::into_inner);
    let applied = catalog.toggle_theme(id, enabled)? && update_active_colors(&catalog);
    drop(catalog);
    if applied {
        crate::theme::repaint(cx);
    }
    Ok(())
}

/// The plugins as the plugin manager last left them.
pub(crate) fn set_plugins(mut plugins: Vec<PluginReport>) {
    // Every settings render takes a snapshot. Sort once per update and
    // share the reports until a switch needs an optimistic local change.
    gpui::sort_plugins(&mut plugins);
    CATALOG
        .write()
        .unwrap_or_else(PoisonError::into_inner)
        .plugins = Arc::new(plugins);
}

pub(crate) fn catalog() -> Catalog {
    CATALOG
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .clone()
}

/// Rereads the themes folder, so themes dropped in since Phoenix started
/// appear. Plugins need no refresh: the plugin manager follows its folder.
fn refresh_catalog_on_open(page: sidebar::Page) -> Result<(), String> {
    if page != sidebar::Page::Themes {
        return Ok(());
    }
    reload_theme_catalog()
}

/// Something in the themes folder: its name, its size and when it was last
/// written to.
type FolderEntry = (String, u64, Option<std::time::SystemTime>);

/// What the themes folder holds, cheaply: each entry's name with its
/// `theme.json` size and time, and the active choice's time.
fn themes_signature(folder: &Path) -> Vec<FolderEntry> {
    use std::os::windows::fs::MetadataExt;
    use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;

    let metadata = |entry: &std::fs::DirEntry| {
        let meta = entry.metadata()?;
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            std::fs::metadata(entry.path())
        } else {
            Ok(meta)
        }
    };
    let stamp = |meta: std::fs::Metadata| (meta.len(), meta.modified().ok());
    let mut signature: Vec<_> = std::fs::read_dir(folder)
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name != crate::theme::ACTIVE_FILE && !crate::theme::visible_root_entry(&name) {
                return None;
            }
            let (len, modified) = match metadata(&entry) {
                Ok(meta) if meta.is_dir() => {
                    // Every file, so editing a background image reloads it too.
                    std::fs::read_dir(entry.path())
                        .into_iter()
                        .flatten()
                        .filter_map(Result::ok)
                        .map(|file| metadata(&file).map(&stamp).unwrap_or((0, None)))
                        .fold((0, None), |(len, newest), (size, modified)| {
                            (len + size, newest.max(modified))
                        })
                }
                Ok(meta) => stamp(meta),
                Err(_) => (0, None),
            };
            Some((name, len, modified))
        })
        .collect();
    signature.sort();
    signature
}

/// A change notification for a folder and everything under it.
struct FolderChanges {
    folder: Vec<u16>,
    handle: windows_sys::Win32::Foundation::HANDLE,
}

impl FolderChanges {
    /// How long a watched folder goes unread. A folder that was replaced
    /// reports nothing more, so it is still read this often.
    const QUIET_MS: u32 = 10_000;

    fn new(folder: &Path) -> Self {
        use std::os::windows::ffi::OsStrExt;
        let mut changes = Self {
            folder: folder.as_os_str().encode_wide().chain([0]).collect(),
            handle: windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE,
        };
        changes.arm();
        changes
    }

    fn arm(&mut self) {
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_NOTIFY_CHANGE_DIR_NAME, FILE_NOTIFY_CHANGE_FILE_NAME,
            FILE_NOTIFY_CHANGE_LAST_WRITE, FILE_NOTIFY_CHANGE_SIZE, FindFirstChangeNotificationW,
        };
        // SAFETY: the path is NUL-terminated.
        self.handle = unsafe {
            FindFirstChangeNotificationW(
                self.folder.as_ptr(),
                1,
                FILE_NOTIFY_CHANGE_FILE_NAME
                    | FILE_NOTIFY_CHANGE_DIR_NAME
                    | FILE_NOTIFY_CHANGE_SIZE
                    | FILE_NOTIFY_CHANGE_LAST_WRITE,
            )
        };
    }

    fn disarm(&mut self) {
        // SAFETY: the handle is a change notification this owns.
        unsafe { windows_sys::Win32::Storage::FileSystem::FindCloseChangeNotification(self.handle) };
        self.handle = windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
    }

    /// Sleeps until the folder changes or it is time to read it anyway.
    /// Changes made from here on end the next wait.
    fn wait(&mut self) {
        use windows_sys::Win32::{
            Foundation::{INVALID_HANDLE_VALUE, WAIT_OBJECT_0},
            Storage::FileSystem::FindNextChangeNotification,
            System::Threading::WaitForSingleObject,
        };
        if self.handle.is_null() || self.handle == INVALID_HANDLE_VALUE {
            // The folder does not exist yet or cannot be watched.
            std::thread::sleep(std::time::Duration::from_millis(1000));
            return self.arm();
        }
        // SAFETY: the handle is a live change notification.
        if unsafe { WaitForSingleObject(self.handle, Self::QUIET_MS) } != WAIT_OBJECT_0 {
            self.disarm();
            return self.arm();
        }
        // A copy arrives as a burst of changes: let it finish.
        std::thread::sleep(std::time::Duration::from_millis(100));
        // SAFETY: as above.
        if unsafe { FindNextChangeNotification(self.handle) } == 0 {
            self.disarm();
        }
    }
}

/// Watches the themes folder and reloads the Themes page and the active
/// theme's colours when it changes, so no Refresh button is needed.
pub(crate) fn watch_themes() {
    let Some(folder) = themes_folder() else { return };
    let _ = std::thread::Builder::new()
        .name("protoncord-themes".into())
        .stack_size(128 * 1024)
        .spawn(move || {
            let mut changes = FolderChanges::new(&folder);
            let mut last = None;
            loop {
                let signature = themes_signature(&folder);
                if last.as_ref() != Some(&signature) {
                    let first = last.is_none();
                    theme_editor::unpack_dropped(&signature);
                    last = Some(signature);
                    if let Err(error) = reload_theme_catalog() {
                        crate::log("settings", "WARN", &error);
                    } else if !first {
                        crate::log("settings", "INFO", "themes folder changed");
                    }
                    crate::window::refresh();
                }
                changes.wait();
            }
        });
}

/// Rereads every theme; re-applies colours only if the active theme's changed.
fn reload_theme_catalog() -> Result<(), String> {
    let mut catalog = CATALOG.write().unwrap_or_else(PoisonError::into_inner);
    catalog.reload_themes()?;
    let changed = apply_look(&catalog);
    drop(catalog);
    if changed && crate::startup::palette_status().is_ok() {
        crate::theme::repaint(None);
    }
    Ok(())
}

pub(crate) fn plugins_folder() -> Option<PathBuf> {
    CATALOG
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .plugins_folder
        .clone()
}

pub(crate) fn themes_folder() -> Option<PathBuf> {
    CATALOG
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .themes_folder
        .clone()
}

/// Saves the switch's state to the plugin's manifest; the plugin manager
/// then loads or unloads it. Switching a plugin on approves `shown`, what
/// the user was just shown it could do; without it, what the plugin was
/// last seen to ask for, which is only right where that is nothing they
/// have not approved already.
pub(crate) fn set_plugin_enabled(id: &str, enabled: bool, shown: Option<&BTreeSet<String>>) -> Result<(), String> {
    let mut catalog = CATALOG.write().unwrap_or_else(PoisonError::into_inner);
    let plugin = Arc::make_mut(&mut catalog.plugins)
        .iter_mut()
        .find(|plugin| plugin.id == id && plugin.name.is_some())
        .ok_or_else(|| "The plugin is unavailable.".to_owned())?;
    plugins::switch(&plugin.directory, enabled, shown.unwrap_or(&plugin.requested))?;
    // Show the new state at once; the manager confirms it shortly.
    plugin.enabled = enabled;
    plugin.approved |= enabled;
    Ok(())
}

/// Switches one of the plugin's permissions on or off, as the user just did
/// on its page.
pub(crate) fn set_plugin_permission(id: &str, key: &str, allow: bool) -> Result<(), String> {
    let mut catalog = CATALOG.write().unwrap_or_else(PoisonError::into_inner);
    let plugin = Arc::make_mut(&mut catalog.plugins)
        .iter_mut()
        .find(|plugin| plugin.id == id && plugin.name.is_some())
        .ok_or_else(|| "The plugin is unavailable.".to_owned())?;
    plugins::permit(&plugin.directory, key, allow)?;
    // Show the new state at once; the manager confirms it shortly.
    if let Some(permission) = plugin.permissions.iter_mut().find(|permission| permission.key == key) {
        permission.allowed = allow;
    }
    Ok(())
}

unsafe extern "C" fn section_detour(
    sret: *mut gpui::RawAnyElement,
    host_state: *mut c_void,
    host_data: *mut c_void,
    host_vtable: *const c_void,
    window: *mut c_void,
    cx: *mut c_void,
) -> *mut gpui::RawAnyElement {
    // SAFETY: Phoenix's arguments to its settings page renderer.
    if unsafe { render_section(sret, host_state, window, cx) } {
        return sret;
    }
    let Some(original) = ORIGINAL_SECTION.get().copied() else {
        return sret;
    };
    // SAFETY: all arguments are forwarded to the verified original function.
    unsafe { original(sret, host_state, host_data, host_vtable, window, cx) }
}

unsafe extern "C" fn packed_section_detour(
    sret: *mut gpui::RawAnyElement,
    scope: usize,
    arguments: *const PackedSection,
) -> *mut gpui::RawAnyElement {
    // SAFETY: the renderer is given its arguments by reference, as the
    // locator checked; they outlive the call.
    if let Some(packed) = unsafe { arguments.as_ref() }
        && unsafe { render_section(sret, packed.host_state, packed.window, packed.cx) }
    {
        return sret;
    }
    let Some(original) = ORIGINAL_PACKED_SECTION.get().copied() else {
        return sret;
    };
    // SAFETY: all arguments are forwarded to the verified original function.
    unsafe { original(sret, scope, arguments) }
}

/// Draws the ProtonnCord page into `sret` when it is the page being shown,
/// and whether it did.
///
/// # Safety
/// The arguments are those Phoenix gives its settings page renderer.
unsafe fn render_section(sret: *mut gpui::RawAnyElement, host_state: *mut c_void, window: *mut c_void, cx: *mut c_void) -> bool {
    if PAGE_READY.get().is_none() || host_state.is_null() || sret.is_null() {
        return false;
    }
    // SAFETY: Phoenix supplies the live settings state. Consume navigation
    // here as well in case it renders the content before the sidebar.
    let (page, switched) = unsafe { sidebar::resolve_page(host_state.cast()) };
    if switched {
        crate::window::refresh();
    }
    if page != protonncord_page() {
        return false;
    }
    // Discord's own fields are made with the window and `App` of the page
    // being drawn.
    let _frame = native::frame(window, cx);
    std::panic::catch_unwind(|| gpui::render(sret)).unwrap_or(false)
}

static LAST_ACTION_ERROR: LazyLock<Mutex<Option<String>>> = LazyLock::new(|| Mutex::new(None));

pub(crate) fn set_action_error(error: Option<String>) {
    *LAST_ACTION_ERROR
        .lock()
        .unwrap_or_else(PoisonError::into_inner) = error;
}

pub(crate) fn action_error() -> Option<String> {
    LAST_ACTION_ERROR
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn a_page_of_a_plugin_that_is_off_has_what_can_be_set() {
        let page: ExtensionPage = serde_json::from_str(
            r#"{ "title": "Example", "items": [
                { "kind": "text", "title": "Nothing yet" },
                { "kind": "input", "id": "words", "title": "Words" },
                { "kind": "section", "title": "Try it" },
                { "kind": "button", "id": "go", "title": "Go", "label": "Go" },
                { "kind": "section", "title": "Account" },
                { "kind": "input", "id": "key", "title": "Key", "secret": true },
                { "kind": "input", "id": "find", "title": "", "search": true },
                { "kind": "switch", "id": "on", "title": "On" },
                { "kind": "button", "id": "more", "title": "More", "subtitle": "3 of them", "label": "Add" },
                { "kind": "switch", "id": "one", "title": "One", "under": true },
                { "kind": "button", "id": "drop", "title": "Drop", "label": "Drop", "under": true }
            ] }"#,
        )
        .unwrap();
        let titles = |items: &[PageItem]| -> Vec<String> {
            items
                .iter()
                .map(|item| match item {
                    PageItem::Text { title, subtitle, .. } | PageItem::Section { title, subtitle } => format!("{title}{subtitle}"),
                    PageItem::Button { title, .. } | PageItem::Switch { title, .. } | PageItem::Input { title, .. } | PageItem::Choice { title, .. } => title.clone(),
                })
                .collect()
        };
        // No heading over nothing, and the row that opens others only opens.
        assert_eq!(titles(&settable(&page.items)), ["Words", "Account", "On", "More", "One"]);
        assert!(settable(&page.items[2..4]).is_empty());
    }

    #[test]
    fn what_was_typed_while_a_plugin_was_away_is_what_it_reads_when_told() {
        let id = "test.typed-away";
        let page = |value: &str| -> ExtensionPage {
            serde_json::from_value(serde_json::json!({
                "title": "Example",
                "items": [{ "kind": "input", "id": "words", "title": "Words", "value": value }],
            }))
            .unwrap()
        };
        let provider: SettingsProvider = Arc::new(RwLock::new(Some(page("old"))));
        register_provider(id, provider.clone());
        unregister_provider(id);
        let key = input_key(id, 0, "words");
        field::set_text(&key, "new");
        commit_input(&key, "new");
        let (shown, running) = shown_page(id).unwrap();
        assert!(!running && matches!(&shown.items[0], PageItem::Input { value, .. } if value == "new"));
        // It comes back, saying what it had, and is told once.
        let told = Arc::new(Mutex::new(Vec::new()));
        let hears = told.clone();
        register_provider(id, provider);
        show_inputs(id, 0, &page("old").items);
        set_handler(id, Some(Arc::new(move |item: &str, _, _| hears.lock().unwrap().push(item.to_owned()))));
        show_inputs(id, 0, &page("old").items);
        page_changed(id);
        assert_eq!(*told.lock().unwrap(), ["words"]);
        assert_eq!(input_text(id, 0, "words").as_deref(), Some("new"));
        unregister_provider(id);
    }

    #[test]
    fn a_button_without_a_menu_hears_every_click() {
        let (plugin, channel) = ("test.composer-toggle", 0x7E57);
        assert!(toggle_composer_menu(plugin, channel));
        assert!(toggle_composer_menu(plugin, channel));
        let menu = ExtensionPage { title: "Menu".into(), description: String::new(), items: vec![] };
        set_composer_menu(plugin, channel, Some(menu));
        // Shown now: the next click closes it, and the one after opens it.
        assert!(!toggle_composer_menu(plugin, channel));
        assert!(toggle_composer_menu(plugin, channel));
        set_composer_menu(plugin, channel, None);
        close_composer_menu(plugin, channel);

        let (send, recv) = std::sync::mpsc::channel();
        set_handler(plugin, Some(Arc::new(move |id, channel, _| {
            if id == protoncord_phoenix_api::COMPOSER_CLOSED_EVENT_ID {
                send.send(channel).unwrap();
            }
        })));
        set_composer(plugin, 0, Some(ComposerState {
            state: 1, tooltip: String::new(), dms_only: true, notify_close: true,
        }));
        assert!(toggle_composer_menu(plugin, channel));
        leave_composer_menu(channel + 1);
        assert_eq!(recv.try_recv(), Ok(channel));
        close_composer_menu(plugin, channel);
        assert!(recv.try_recv().is_err());
        unregister_provider(plugin);
    }

    #[test]
    fn theme_signature_ignores_hidden_root_entries_but_tracks_assets_and_active_choice() {
        let root = std::env::temp_dir().join(format!("protoncord-theme-signature-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("visible")).unwrap();
        let original = themes_signature(&root);
        fs::create_dir_all(root.join(".scratch")).unwrap();
        fs::write(root.join(".scratch/cache"), b"temporary").unwrap();
        assert_eq!(themes_signature(&root), original);
        fs::write(root.join("visible/.background.png"), b"image").unwrap();
        let with_asset = themes_signature(&root);
        assert_ne!(with_asset, original);
        fs::write(root.join(crate::theme::ACTIVE_FILE), b"visible").unwrap();
        assert_ne!(themes_signature(&root), with_asset);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_change_ends_the_wait_and_a_missing_folder_is_watched_once_it_exists() {
        let root =
            std::env::temp_dir().join(format!("protoncord-theme-changes-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let mut changes = FolderChanges::new(&root);
        // Nothing to watch yet: this polls, and arms once the folder exists.
        fs::create_dir_all(root.join("theme")).unwrap();
        changes.wait();
        // A PC busy with other work can hold the write up for longer than the
        // folder goes unread, so a try that says nothing is made again.
        let mut waits = Vec::new();
        let woken = (0..5).any(|round| {
            let file = root.join("theme").join("theme.json");
            let writer = std::thread::spawn(move || {
                std::thread::sleep(std::time::Duration::from_millis(200));
                fs::write(file, format!("{{ \"round\": {round} }}")).unwrap();
            });
            let waiting = std::time::Instant::now();
            changes.wait();
            let waited = waiting.elapsed().as_millis();
            writer.join().unwrap();
            waits.push(waited);
            (200..5_000).contains(&waited)
        });
        assert!(woken, "waited {waits:?} ms");
        changes.disarm();
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn opening_plugin_pages_needs_no_theme_folder() {
        for page in [sidebar::Page::Plugins, sidebar::Page::Extension("example")] {
            refresh_catalog_on_open(page).unwrap();
        }
    }

    #[test]
    fn startup_reads_the_saved_theme_and_refresh_observes_disk_choices() {
        let root =
            std::env::temp_dir().join(format!("protoncord-theme-startup-{}", std::process::id()));
        let mut catalog = Catalog::default();
        catalog.set_theme_folder(&root);
        assert!(catalog.themes.is_empty());
        assert!(!root.exists());
        for id in ["first", "second"] {
            let folder = root.join(id);
            fs::create_dir_all(&folder).unwrap();
            fs::write(
                folder.join("theme.json"),
                serde_json::json!({"name": id, "colors": {"text": "#456"}}).to_string(),
            )
            .unwrap();
        }
        catalog.set_theme_folder(&root);
        assert!(catalog.themes.is_empty());
        crate::theme::save_active(&root, Some("second")).unwrap();
        catalog.set_theme_folder(&root);
        assert_eq!(catalog.themes.len(), 1);
        assert_eq!(catalog.selected_theme().unwrap().colors["text"], 0x445566ff);
        let snapshot = catalog.clone();
        assert!(Arc::ptr_eq(
            &catalog.themes[0].colors,
            &snapshot.themes[0].colors
        ));

        crate::theme::save_active(&root, Some("first")).unwrap();
        catalog.reload_themes().unwrap();
        assert_eq!(catalog.themes.len(), 2);
        assert_eq!(catalog.selected_theme().unwrap().id, "first");
        crate::theme::save_active(&root, None).unwrap();
        catalog.reload_themes().unwrap();
        assert!(catalog.selected_theme().is_none());

        for invalid in ["absent", "first/.", "../first", "first/../second", "SECOND"] {
            crate::theme::save_active(&root, Some(invalid)).unwrap();
            catalog.set_theme_folder(&root);
            assert!(catalog.selected_theme().is_none(), "{invalid}");
            catalog.reload_themes().unwrap();
            assert!(catalog.selected_theme().is_none(), "{invalid}");
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn theme_switches_and_refreshes_preserve_the_current_choice() {
        let root =
            std::env::temp_dir().join(format!("protoncord-theme-switch-{}", std::process::id()));
        fs::create_dir(&root).unwrap();
        for (id, color) in [("first", "#123"), ("second", "#456"), ("broken", "oops")] {
            let directory = root.join(id);
            fs::create_dir(&directory).unwrap();
            let manifest = serde_json::json!({"name": id, "colors": {"text": color}});
            fs::write(directory.join("theme.json"), manifest.to_string()).unwrap();
        }
        let mut catalog = Catalog {
            themes_folder: Some(root.clone()),
            ..Default::default()
        };
        catalog.reload_themes().unwrap();
        assert!(catalog.toggle_theme("first", true).unwrap());
        assert!(catalog.toggle_theme("second", true).unwrap());
        assert!(!catalog.toggle_theme("first", false).unwrap());
        assert!(catalog.toggle_theme("broken", true).is_err());
        assert!(catalog.toggle_theme("missing", true).is_err());
        assert_eq!(catalog.selected_theme().unwrap().colors["text"], 0x445566ff);
        assert_eq!(
            crate::theme::saved_active(&root).unwrap().as_deref(),
            Some("second")
        );

        // A failed folder read leaves the last working entries in memory.
        catalog.themes_folder = Some(root.join(".active"));
        assert!(catalog.reload_themes().is_err());
        assert_eq!(catalog.selected_theme().unwrap().id, "second");
        catalog.themes_folder = Some(root.clone());

        // Invalid edits and removal both select stock colours at apply time.
        fs::copy(
            root.join("broken/theme.json"),
            root.join("second/theme.json"),
        )
        .unwrap();
        catalog.reload_themes().unwrap();
        assert!(catalog.selected_theme().is_none());
        fs::remove_file(root.join("second/theme.json")).unwrap();
        catalog.reload_themes().unwrap();
        assert!(catalog.selected_theme().is_none());
        assert!(catalog.toggle_theme("second", false).unwrap());
        assert!(crate::theme::saved_active(&root).unwrap().is_none());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_composer_button_for_dms_alone_is_left_out_of_servers() {
        let button = |state, dms_only| ComposerState { state, tooltip: String::new(), dms_only, notify_close: false };
        let mut states = BTreeMap::new();
        states.insert(0, button(1, false));
        states.insert(7, button(2, false));
        // A default for every conversation shows in a server's channel too,
        // and the channel is then not looked up.
        assert_eq!(composer_state(&states, 5, || panic!("looked up")).map(|found| found.state), Some(1));
        // One for DMs alone shows in a DM and never in a server's channel.
        states.insert(0, button(1, true));
        assert_eq!(composer_state(&states, 5, || false).map(|found| found.state), Some(1));
        assert_eq!(composer_state(&states, 5, || true), None);
        // A state given to one channel for DMs alone is left out the same way.
        states.insert(8, button(3, true));
        assert_eq!(composer_state(&states, 8, || false).map(|found| found.state), Some(3));
        assert_eq!(composer_state(&states, 8, || true), None);
        // A channel's own state is used in place of the default.
        assert_eq!(composer_state(&states, 7, || panic!("looked up")).map(|found| found.state), Some(2));
        states.remove(&0);
        assert_eq!(composer_state(&states, 5, || false), None);
    }
}
