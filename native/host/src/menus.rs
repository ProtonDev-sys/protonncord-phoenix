//! `protoncord.menus`: items plugins add to Phoenix's menus, and what each
//! click was on. The menu hooks in `translation::phoenix` (the message menu
//! Translate uses, and the user, channel and server menus) ask here which
//! items to add when a menu is built, and pass a click back with what the
//! menu was opened on.
//!
//! Every plugin's items come after Phoenix's own, in the order the plugins
//! first set them, below a separator of their own; [`order`] then says what
//! of the menu stays in sight.

pub(crate) mod order;

use protoncord_phoenix_api::{
    MENU_CHANNEL, MENU_EMOJI, MENU_GUILD, MENU_ITEM_NEEDS_ATTACHMENT, MENU_ITEM_NEEDS_EMBEDS, MENU_ITEM_NEEDS_MANAGE,
    MENU_ITEM_NEEDS_STICKER, MENU_ITEM_NEEDS_SUPPRESSED_EMBEDS, MENU_ITEM_NEEDS_TEXT, MENU_LINK, MENU_MEDIA,
    MENU_MESSAGE, MENU_ROLE, MENU_USER,
};
use serde_json::{Map, Value, json};
use std::{
    collections::{BTreeMap, HashSet},
    ffi::c_void,
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicU32, Ordering},
    },
};
use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEMORY_BASIC_INFORMATION, PAGE_GUARD, PAGE_NOACCESS, VirtualQuery};

/// The flags an item may have, all about the message it is on.
const ITEM_FLAGS: u32 = MENU_ITEM_NEEDS_TEXT
    | MENU_ITEM_NEEDS_STICKER
    | MENU_ITEM_NEEDS_ATTACHMENT
    | MENU_ITEM_NEEDS_MANAGE
    | MENU_ITEM_NEEDS_EMBEDS
    | MENU_ITEM_NEEDS_SUPPRESSED_EMBEDS;
/// Discord's `SUPPRESS_EMBEDS` message flag.
const SUPPRESS_EMBEDS: u32 = 1 << 2;

/// A bit for each kind of menu this build can add to: the message menu, and
/// the others whose hooks were installed (see `support`).
static SUPPORTED: AtomicU32 = AtomicU32::new(1 << MENU_MESSAGE);

/// Lets plugins add to menus of this kind: its hook was installed.
pub(crate) fn support(menu: u32) {
    SUPPORTED.fetch_or(1 << menu, Ordering::AcqRel);
}

/// Whether this build shows plugins' items in menus of this kind. Items for
/// any other kind are kept all the same, and show nowhere until it does.
pub(crate) fn supported(menu: u32) -> bool {
    SUPPORTED.load(Ordering::Acquire) & 1 << menu != 0
}

/// What a plugin's page calls menus of this kind when this build has no
/// place for its items there.
pub(crate) fn name(menu: u32) -> &'static str {
    match menu {
        MENU_MESSAGE => "message menu",
        MENU_USER => "user menu",
        MENU_CHANNEL => "channel menu",
        MENU_GUILD => "server menu",
        MENU_MEDIA => "image menu",
        MENU_LINK => "link menu",
        MENU_EMOJI => "emoji menu",
        MENU_ROLE => "role menu",
        _ => "menus",
    }
}
/// The most characters of an item's label.
pub(crate) const MAX_LABEL: usize = 64;
/// The most bytes of a message's text given to a plugin.
const MAX_CONTENT: usize = 64 * 1024;

/// One item a plugin adds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Item {
    pub(crate) menu: u32,
    pub(crate) flags: u32,
    pub(crate) id: String,
    pub(crate) label: String,
    /// The `MENU_ICON_*` beside it.
    pub(crate) icon: u32,
}

impl Item {
    /// The item with the `MENU_ICON_*` beside it. An icon the host does not
    /// know shows none.
    pub(crate) fn with_icon(self, icon: u32) -> Self {
        Self { icon, ..self }
    }

    /// The item as the plugin set it, if it is one a menu can show: on this
    /// build or, for a kind it has no place for (see [`supported`]), on one
    /// that does.
    pub(crate) fn new(menu: u32, flags: u32, id: &str, label: &str) -> Option<Self> {
        let id_ok = (1..=64).contains(&id.len()) && id.bytes().all(|byte| byte.is_ascii_graphic());
        let label = label.trim();
        let label_ok = (1..=MAX_LABEL).contains(&label.chars().count()) && !label.chars().any(char::is_control);
        // Only a message has text, stickers, attachments or embeds to need.
        let flags_ok = flags & !ITEM_FLAGS == 0 && (menu == MENU_MESSAGE || flags == 0);
        if !id_ok || !label_ok || !(MENU_MESSAGE..=MENU_ROLE).contains(&menu) || !flags_ok {
            return None;
        }
        Some(Self { menu, flags, id: id.to_owned(), label: label.to_owned(), icon: 0 })
    }
}

/// What a click is told about the plugin: the item's menu and ID, and what
/// the menu was opened on.
pub(crate) type Handler = Arc<dyn Fn(u32, &str, &Target) + Send + Sync>;

struct Registration {
    owner: u64,
    items: Vec<Item>,
    handler: Option<Handler>,
}

impl Registration {
    fn handler_for(&self, menu: u32, id: &str, target: &Target) -> Option<Handler> {
        let has = target.has();
        if self.items.iter().any(|item| item.menu == menu && item.id == id && item.flags & ITEM_FLAGS & !has == 0) {
            self.handler.clone()
        } else {
            None
        }
    }
}

static REGISTRATIONS: Mutex<Vec<Registration>> = Mutex::new(Vec::new());
/// A bit for each kind of menu some plugin has items for, so building a
/// menu no plugin adds to costs nothing.
static KINDS: AtomicU32 = AtomicU32::new(0);

/// A list on a plugin's page that names an item for the menus of what it
/// lists: the item is the host's, ticked where the menu is of something on
/// the list. See `settings::shaped`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct List {
    /// The list's row on the page.
    pub(crate) row: String,
    pub(crate) label: String,
    pub(crate) menus: Vec<u32>,
    pub(crate) ids: HashSet<u64>,
}

/// The lists of each plugin, by its ID.
static LISTS: Mutex<BTreeMap<String, Vec<List>>> = Mutex::new(BTreeMap::new());
/// As [`KINDS`], for them.
static LIST_KINDS: AtomicU32 = AtomicU32::new(0);
/// The icon of an item that is on, among the `MENU_ICON_*`.
pub(crate) const TICK: u32 = u32::MAX;

/// Sets the lists of `plugin`'s page that have menu items; none takes the
/// items away.
pub(crate) fn set_lists(plugin: &str, lists: Vec<List>) {
    let mut all = LISTS.lock().unwrap_or_else(PoisonError::into_inner);
    if lists.is_empty() {
        all.remove(plugin);
    } else {
        all.insert(plugin.to_owned(), lists);
    }
    let kinds = all.values().flatten().flat_map(|list| &list.menus).fold(0, |kinds, menu| kinds | 1 << menu);
    LIST_KINDS.store(kinds, Ordering::Release);
}

impl Target {
    /// What a menu of this kind is of, where a list can hold it.
    fn listed_as(&self, menu: u32) -> Option<u64> {
        match menu {
            MENU_USER => self.user,
            MENU_CHANNEL => self.channel,
            MENU_GUILD => self.guild,
            _ => None,
        }
    }
}

fn registrations() -> std::sync::MutexGuard<'static, Vec<Registration>> {
    REGISTRATIONS.lock().unwrap_or_else(PoisonError::into_inner)
}

fn update(registrations: &mut Vec<Registration>) {
    registrations.retain(|registration| !registration.items.is_empty() || registration.handler.is_some());
    let kinds = registrations
        .iter()
        .flat_map(|registration| &registration.items)
        .fold(0, |kinds, item| kinds | 1 << item.menu);
    KINDS.store(kinds, Ordering::Release);
}

fn with_owner(owner: u64, change: impl FnOnce(&mut Registration)) {
    let mut registrations = registrations();
    if let Some(registration) = registrations.iter_mut().find(|registration| registration.owner == owner) {
        change(registration);
    } else {
        let mut registration = Registration { owner, items: Vec::new(), handler: None };
        change(&mut registration);
        registrations.push(registration);
    }
    update(&mut registrations);
}

pub(crate) fn set_items(owner: u64, items: Vec<Item>) {
    with_owner(owner, |registration| registration.items = items);
}

pub(crate) fn set_handler(owner: u64, handler: Option<Handler>) {
    with_owner(owner, |registration| registration.handler = handler);
}

pub(crate) fn revoke(owner: u64) {
    let mut registrations = registrations();
    registrations.retain(|registration| registration.owner != owner);
    update(&mut registrations);
}

/// Whether any plugin adds to menus of this kind: with items of its own,
/// or a message's with items its projected row has.
pub(crate) fn wanted(menu: u32) -> bool {
    (KINDS.load(Ordering::Acquire) | LIST_KINDS.load(Ordering::Acquire)) & 1 << menu != 0 || (menu == MENU_MESSAGE && crate::projection::has_row_items())
}

/// One item to add to a menu being built.
pub(crate) struct Shown {
    /// The kind of menu the plugin set it for.
    pub(crate) menu: u32,
    pub(crate) owner: u64,
    pub(crate) id: String,
    pub(crate) label: String,
    pub(crate) icon: u32,
    /// The message's projected row added it: a click goes to the projecting
    /// plugin (`projection::click_row`), not to a menu handler.
    pub(crate) row: bool,
    /// A list on a plugin's page added it: a click puts what the menu is of
    /// on the list, or takes it off.
    pub(crate) list: Option<Listing>,
}

/// What clicking a list's item does: the plugin and row whose list it is,
/// and whether what the menu is of goes on it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Listing {
    pub(crate) plugin: String,
    pub(crate) id: u64,
    pub(crate) on: bool,
}

/// Leaves out each item its plugin has listed already: one that is there for
/// either of two needs is given under each, and a message may meet both.
fn once_each(shown: &mut Vec<Shown>) {
    let mut at = 0;
    while at < shown.len() {
        let same = |before: &Shown| (before.owner, before.menu, &before.label) == (shown[at].owner, shown[at].menu, &shown[at].label);
        if shown[..at].iter().any(same) {
            shown.remove(at);
        } else {
            at += 1;
        }
    }
}

/// The items to add to a menu opened on `target` that takes items of these
/// kinds, in order. Image and link items need an image or a link, and an
/// item may need the message's text, a sticker, an attachment, a message
/// the user may manage, or embeds shown or suppressed.
pub(crate) fn items(kinds: &[u32], target: &Target) -> Vec<Shown> {
    let has = target.has();
    let needs_met = move |flags: u32| flags & ITEM_FLAGS & !has == 0;
    let shows = |menu: u32| {
        kinds.contains(&menu)
            && match menu {
                MENU_MEDIA => target.media.is_some(),
                MENU_LINK => target.link.is_some(),
                MENU_EMOJI => target.emoji.is_some(),
                _ => true,
            }
    };
    let mut shown: Vec<Shown> = registrations()
        .iter()
        .flat_map(|registration| {
            registration
                .items
                .iter()
                .filter(move |item| shows(item.menu) && needs_met(item.flags))
                .map(|item| Shown {
                    menu: item.menu,
                    owner: registration.owner,
                    id: item.id.clone(),
                    label: item.label.clone(),
                    icon: item.icon,
                    row: false,
                    list: None,
                })
        })
        .collect();
    once_each(&mut shown);
    if kinds.contains(&MENU_MESSAGE)
        && let Some(message) = &target.message
    {
        shown.extend(crate::projection::row_items(message.channel_id, message.id).into_iter().map(|(id, label)| Shown {
            menu: MENU_MESSAGE,
            owner: 0,
            id,
            label,
            icon: 0,
            row: true,
            list: None,
        }));
    }
    let lists = LISTS.lock().unwrap_or_else(PoisonError::into_inner);
    for (plugin, list) in lists.iter().flat_map(|(plugin, lists)| lists.iter().map(move |list| (plugin, list))) {
        let of = list.menus.iter().filter(|&&menu| kinds.contains(&menu)).find_map(|&menu| Some((menu, target.listed_as(menu)?)));
        if let Some((menu, id)) = of {
            let on = list.ids.contains(&id);
            shown.push(Shown {
                menu,
                owner: 0,
                id: list.row.clone(),
                label: list.label.clone(),
                icon: if on { TICK } else { 0 },
                row: false,
                list: Some(Listing { plugin: plugin.clone(), id, on: !on }),
            });
        }
    }
    shown
}

/// An item of a list was clicked. Called on Phoenix's UI thread.
pub(crate) fn click_list(row: &str, listing: &Listing) {
    crate::settings::shaped::clicked_in_menu(&listing.plugin, row, listing.id, listing.on);
}

/// Tells the plugin that owns the item that it was clicked. Called on
/// Phoenix's UI thread; the plugin is told on a thread of its own.
pub(crate) fn click(owner: u64, menu: u32, id: &str, target: &Arc<Target>) {
    let handler = registrations()
        .iter()
        .find(|registration| registration.owner == owner)
        .and_then(|registration| registration.handler_for(menu, id, target));
    let Some(handler) = handler else { return };
    let (id, target) = (id.to_owned(), Arc::clone(target));
    let _ = std::thread::Builder::new().name("protoncord-menu-click".into()).spawn(move || {
        handler(menu, &id, &target);
    });
}

/// What a menu was opened on.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Target {
    pub(crate) message: Option<MessageTarget>,
    /// The user a user menu was opened on.
    pub(crate) user: Option<u64>,
    /// The channel or category a channel menu was opened on.
    pub(crate) channel: Option<u64>,
    /// The server a server menu was opened on.
    pub(crate) guild: Option<u64>,
    /// The image or attachment a message's menu was opened on, where the
    /// message is the plugin's to read.
    pub(crate) media: Option<MediaTarget>,
    /// The link a message's menu was opened on, where the message is the
    /// plugin's to read.
    pub(crate) link: Option<String>,
    /// The server emoji a message's menu was opened on, where the message
    /// is the plugin's to read.
    pub(crate) emoji: Option<EmojiTarget>,
    /// The server role a role menu was opened on.
    pub(crate) role: Option<RoleTarget>,
}

/// A server emoji in a message.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct EmojiTarget {
    pub(crate) id: u64,
    /// Its name, from the message's text: Phoenix's menu has only the ID.
    pub(crate) name: Option<String>,
    pub(crate) animated: bool,
}

/// The name of the server emoji `id` as the text writes it, `<:name:id>` or
/// `<a:name:id>`.
pub(crate) fn emoji_name(content: &str, id: u64) -> Option<String> {
    let tail = format!(":{id}>");
    content.match_indices(&tail).find_map(|(end, _)| {
        let start = content[..end].rfind('<')?;
        let inner = &content[start + 1..end];
        let name = inner.strip_prefix("a:").or_else(|| inner.strip_prefix(':'))?;
        let valid = (2..=32).contains(&name.len()) && name.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'_');
        valid.then(|| name.to_owned())
    })
}

/// A server role, as its menu knows it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct RoleTarget {
    pub(crate) id: u64,
    /// Its server, `None` where the client state has not loaded the role.
    pub(crate) guild_id: Option<u64>,
    /// Its name and colour (`0xRRGGBB`, 0 for none), where Phoenix's client
    /// state has the role.
    pub(crate) name: Option<String>,
    pub(crate) color: Option<u32>,
}

/// An image or attachment in a message.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct MediaTarget {
    pub(crate) url: String,
    pub(crate) content_type: Option<String>,
    /// The attachment's ID, if it is one (not an embed's image).
    pub(crate) attachment_id: Option<u64>,
}

impl Target {
    /// What a user, channel or server menu was opened on: its ID.
    pub(crate) fn on(menu: u32, id: u64) -> Self {
        match menu {
            MENU_USER => Self { user: Some(id), ..Self::default() },
            MENU_CHANNEL => Self { channel: Some(id), ..Self::default() },
            MENU_GUILD => Self { guild: Some(id), ..Self::default() },
            _ => Self::default(),
        }
    }

    /// The `MENU_ITEM_NEEDS_*` flags the message meets.
    fn has(&self) -> u32 {
        let Some(message) = &self.message else { return 0 };
        let flag = |met: bool, flag: u32| if met { flag } else { 0 };
        flag(message.content.as_deref().is_some_and(|text| !text.is_empty()), MENU_ITEM_NEEDS_TEXT)
            | flag(!message.stickers.is_empty(), MENU_ITEM_NEEDS_STICKER)
            | flag(!message.attachments.is_empty(), MENU_ITEM_NEEDS_ATTACHMENT)
            | flag(message.manage, MENU_ITEM_NEEDS_MANAGE)
            | flag(message.embeds > 0 && message.flags & SUPPRESS_EMBEDS == 0, MENU_ITEM_NEEDS_EMBEDS)
            | flag(message.flags & SUPPRESS_EMBEDS != 0, MENU_ITEM_NEEDS_SUPPRESSED_EMBEDS)
    }

    /// The JSON object a plugin is given. Without `read_selected` a
    /// message is only where it is.
    pub(crate) fn json(&self, read_selected: bool) -> String {
        let mut object = Map::new();
        if let Some(message) = &self.message {
            object.insert("message".into(), message.json(read_selected));
        }
        for (name, id) in [("user", self.user), ("channel", self.channel), ("guild", self.guild)] {
            if let Some(id) = id {
                object.insert(name.into(), json!({ "id": id.to_string() }));
            }
        }
        // What the message holds is the plugin's to read only with
        // `read_selected`, as its text is.
        if read_selected {
            if let Some(media) = &self.media {
                object.insert(
                    "media".into(),
                    json!({
                        "url": media.url,
                        "content_type": media.content_type,
                        "attachment_id": media.attachment_id.map(|id| id.to_string()),
                    }),
                );
            }
            if let Some(link) = &self.link {
                object.insert("link".into(), json!({ "url": link }));
            }
            if let Some(emoji) = &self.emoji {
                object.insert(
                    "emoji".into(),
                    json!({ "id": emoji.id.to_string(), "name": emoji.name, "animated": emoji.animated }),
                );
            }
        }
        if let Some(role) = &self.role {
            let mut fields = Map::new();
            fields.insert("id".into(), role.id.to_string().into());
            fields.insert("guild_id".into(), role.guild_id.map(|guild| guild.to_string()).into());
            // Its name and colour, as the user sees them, with what the user
            // selected.
            if read_selected {
                fields.insert("name".into(), role.name.clone().into());
                let color = role.color.filter(|&color| color != 0).map(|color| format!("#{color:06x}"));
                fields.insert("color".into(), color.into());
            }
            object.insert("role".into(), Value::Object(fields));
        }
        Value::Object(object).to_string()
    }
}

/// A message, as far as its menu knows it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct MessageTarget {
    pub(crate) id: u64,
    pub(crate) channel_id: u64,
    pub(crate) author_id: u64,
    pub(crate) username: Option<String>,
    pub(crate) global_name: Option<String>,
    /// `None` where it is not the plugin's to read, such as a conversation
    /// Secure Messaging protects.
    pub(crate) content: Option<String>,
    pub(crate) kind: u8,
    pub(crate) flags: u32,
    /// Its stickers, by ID and name.
    pub(crate) stickers: Vec<(u64, String)>,
    /// Its attachments, empty where its text is not the plugin's to read.
    pub(crate) attachments: Vec<AttachmentTarget>,
    /// The signed-in account wrote it, or may manage messages where it is.
    pub(crate) manage: bool,
    /// How many embeds it has.
    pub(crate) embeds: usize,
}

/// One of a message's attachments.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct AttachmentTarget {
    pub(crate) id: u64,
    pub(crate) filename: String,
    pub(crate) url: String,
    pub(crate) content_type: Option<String>,
    pub(crate) size: u64,
}

impl MessageTarget {
    fn json(&self, read_selected: bool) -> Value {
        let mut object = Map::new();
        object.insert("id".into(), self.id.to_string().into());
        object.insert("channel_id".into(), self.channel_id.to_string().into());
        if read_selected {
            if self.author_id != 0 {
                object.insert(
                    "author".into(),
                    json!({
                        "id": self.author_id.to_string(),
                        "username": self.username,
                        "global_name": self.global_name,
                    }),
                );
            }
            if let Some(content) = &self.content {
                object.insert("content".into(), content.clone().into());
            }
            object.insert("timestamp".into(), timestamp(self.id).into());
            object.insert("type".into(), self.kind.into());
            object.insert("flags".into(), self.flags.into());
            let stickers: Vec<Value> =
                self.stickers.iter().map(|(id, name)| json!({ "id": id.to_string(), "name": name })).collect();
            object.insert("stickers".into(), stickers.into());
            let attachments: Vec<Value> = self
                .attachments
                .iter()
                .map(|attachment| {
                    json!({
                        "id": attachment.id.to_string(),
                        "filename": attachment.filename,
                        "url": attachment.url,
                        "content_type": attachment.content_type,
                        "size": attachment.size,
                    })
                })
                .collect();
            object.insert("attachments".into(), attachments.into());
        }
        Value::Object(object)
    }
}

/// When a snowflake was made, as ISO 8601 in UTC with milliseconds.
pub(crate) fn timestamp(id: u64) -> String {
    let millis = (id >> 22) + 1_420_070_400_000;
    let (seconds, millis) = (millis / 1000, millis % 1000);
    let (days, rest) = (seconds / 86_400, seconds % 86_400);
    // Howard Hinnant's days-to-civil.
    let z = days as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{millis:03}Z",
        rest / 3600,
        rest / 60 % 60,
        rest % 60
    )
}

/// Whether `length` bytes at `pointer` are committed memory that can be
/// read: for fields whose layout was learned rather than checked.
pub(crate) fn readable(pointer: usize, length: usize) -> bool {
    if pointer == 0 || length == 0 {
        return pointer != 0;
    }
    let Some(end) = pointer.checked_add(length) else { return false };
    let mut at = pointer;
    while at < end {
        let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: queries only; `info` is a valid output.
        if unsafe { VirtualQuery(at as *const c_void, &mut info, size_of::<MEMORY_BASIC_INFORMATION>()) } == 0 {
            return false;
        }
        if info.State != MEM_COMMIT || info.Protect & (PAGE_GUARD | PAGE_NOACCESS) != 0 || info.Protect == 0 {
            return false;
        }
        at = info.BaseAddress as usize + info.RegionSize;
    }
    true
}

/// The text of an `Arc<str>` stored as its inner pointer and length, if it
/// is readable UTF-8 of at most `max` bytes.
///
/// # Safety
/// `pair` must be readable for 16 bytes.
pub(crate) unsafe fn arc_str(pair: *const [usize; 2], max: usize) -> Option<String> {
    // SAFETY: guaranteed by the caller.
    let [arc, length] = unsafe { pair.read() };
    if arc == 0 || length > max || !readable(arc, 16 + length) {
        return None;
    }
    // SAFETY: the range was checked to be committed memory.
    let bytes = unsafe { std::slice::from_raw_parts((arc + 16) as *const u8, length) };
    std::str::from_utf8(bytes).ok().map(str::to_owned)
}

/// Discord allows ten embeds on a message; a length past this is not one.
const MAX_EMBEDS: usize = 64;
// `Attachment`, from its serializer in 2208 and 2498 (`"Attachment"`
// followed by its field names), and the 0x230 bytes a `Vec<Attachment>`
// steps by. `filename` and `url` are `Arc<str>`, `content_type` an
// `Option<String>`.
const ATTACHMENT_SIZE: usize = 0x230;
const ATTACHMENT_CONTENT_TYPE: usize = 0x88;
const ATTACHMENT_FILENAME: usize = 0x1d0;
const ATTACHMENT_URL: usize = 0x1e0;
const ATTACHMENT_ID: usize = 0x1f0;
const ATTACHMENT_SIZE_FIELD: usize = 0x210;
/// Discord allows ten attachments on a message.
const MAX_ATTACHMENTS: usize = 10;

/// Whether a conversation's messages are not a plugin's to read: Secure
/// Messaging protects it for any signed-in account (its rows open with
/// any of their keys), or that is not known.
pub(crate) fn protected(account: u64, channel_id: u64) -> bool {
    account == 0 || crate::policy::try_channel_protected(channel_id) != Some(false)
}

/// Discord's `ADMINISTRATOR` and `MANAGE_MESSAGES` permissions.
const ADMINISTRATOR: u64 = 1 << 3;
const MANAGE_MESSAGES: u64 = 1 << 13;

/// Whether what Phoenix knows of `author` in a server lets them manage its
/// messages: they own the server, or their roles give Administrator or
/// Manage Messages. A member Phoenix has not loaded does not.
fn manages(author: &crate::members::Author) -> bool {
    author.owner
        || author.member.as_ref().is_some_and(|member| member.permissions & (ADMINISTRATOR | MANAGE_MESSAGES) != 0)
}

/// Whether the account may manage the messages of `channel`, as its roles
/// in the channel's server say. The channel's own permission overrides are
/// not read, and a DM has no one who may.
fn may_manage(account: u64, channel: u64) -> bool {
    crate::members::server_of(channel)
        .and_then(|server| crate::members::author(server, account))
        .is_some_and(|author| manages(&author))
}

/// Text of a `String` kept as capacity, pointer and length, if it is
/// readable UTF-8 of 1 to `max` bytes. An absent `Option<String>` has a
/// capacity no `String` can have: -1 in Phoenix's menu options, the top
/// bit alone in an `Attachment`.
///
/// # Safety
/// `string` must be readable for 24 bytes.
pub(crate) unsafe fn plain_str(string: *const [usize; 3], max: usize) -> Option<String> {
    // SAFETY: guaranteed by the caller.
    let [capacity, pointer, length] = unsafe { string.read() };
    if capacity > isize::MAX as usize || length == 0 || length > max || length > capacity || !readable(pointer, length) {
        return None;
    }
    // SAFETY: the range was checked to be committed memory.
    let bytes = unsafe { std::slice::from_raw_parts(pointer as *const u8, length) };
    std::str::from_utf8(bytes).ok().map(str::to_owned)
}

/// The attachments of the message at `message`, as far as they read
/// soundly.
///
/// # Safety
/// `message` must be readable for a whole `Message`.
pub(crate) unsafe fn attachments(message: *const u8) -> Vec<AttachmentTarget> {
    let layout = crate::projection::message_layout();
    // SAFETY: guaranteed by the caller.
    let [capacity, pointer, length] = unsafe { message.add(layout.attachments).cast::<[usize; 3]>().read() };
    if length == 0 || length > MAX_ATTACHMENTS || length > capacity || !readable(pointer, length * ATTACHMENT_SIZE) {
        return Vec::new();
    }
    (0..length)
        .filter_map(|index| {
            let item = (pointer + index * ATTACHMENT_SIZE) as *const u8;
            // SAFETY: the element was checked readable above.
            unsafe {
                let id = item.add(ATTACHMENT_ID).cast::<u64>().read();
                let url = arc_str(item.add(ATTACHMENT_URL).cast(), 4096)?;
                (id != 0 && url.starts_with("https://")).then(|| AttachmentTarget {
                    id,
                    filename: arc_str(item.add(ATTACHMENT_FILENAME).cast(), 1024).unwrap_or_default(),
                    url,
                    content_type: plain_str(item.add(ATTACHMENT_CONTENT_TYPE).cast(), 256),
                    size: item.add(ATTACHMENT_SIZE_FIELD).cast::<u64>().read(),
                })
            }
        })
        .collect()
}

/// What a message's menu tells a plugin about the message.
///
/// # Safety
/// `message` must be a live `Message`.
pub(crate) unsafe fn message_target(message: *const u8, account: u64) -> Option<Target> {
    let layout = crate::projection::message_layout();
    if message.is_null() || !readable(message as usize, layout.message_size) {
        return None;
    }
    // SAFETY: the message was checked to be readable for its whole size.
    unsafe {
        let id = message.add(layout.message_id).cast::<u64>().read();
        let channel_id = message.add(layout.channel_id).cast::<u64>().read();
        if id == 0 || channel_id == 0 {
            return None;
        }
        // A conversation Secure Messaging protects holds envelopes, not
        // what was written; its text is not the plugin's to read.
        let protected = protected(account, channel_id);
        let content = if protected { None } else { arc_str(message.add(layout.content).cast(), MAX_CONTENT) };
        let author = message.add(layout.author).cast::<usize>().read();
        let (author_id, username, global_name) = if readable(author, layout.user_global_name + 16) {
            let user = author as *const u8;
            (
                user.add(layout.user_id).cast::<u64>().read(),
                arc_str(user.add(layout.user_name).cast(), 64),
                arc_str(user.add(layout.user_global_name).cast(), 128),
            )
        } else {
            (0, None, None)
        };
        Some(Target {
            user: None,
            channel: None,
            guild: None,
            media: None,
            link: None,
            emoji: None,
            role: None,
            message: Some(MessageTarget {
                id,
                channel_id,
                author_id,
                username,
                global_name,
                content,
                kind: message.add(layout.kind).read(),
                flags: message.add(layout.flags).cast::<u32>().read(),
                stickers: crate::render::stickers(message)
                    .into_iter()
                    .map(|sticker| (sticker.id, sticker.name))
                    .collect(),
                // A protected conversation's attachments are sealed.
                attachments: if protected { Vec::new() } else { attachments(message) },
                manage: account != 0 && (author_id == account || may_manage(account, channel_id)),
                embeds: Some(message.add(layout.embeds + 0x10).cast::<usize>().read())
                    .filter(|&length| length <= MAX_EMBEDS)
                    .unwrap_or(0),
            }),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn already_open_menu_cannot_dispatch_a_withdrawn_item() {
        let target = Target::default();
        let mut registration = Registration {
            owner: 1,
            items: vec![Item::new(MENU_MESSAGE, 0, "copy", "Copy").unwrap()],
            handler: Some(Arc::new(|_, _, _| {})),
        };
        assert!(registration.handler_for(MENU_MESSAGE, "copy", &target).is_some());
        registration.items[0].flags = MENU_ITEM_NEEDS_TEXT;
        assert!(registration.handler_for(MENU_MESSAGE, "copy", &target).is_none());
        registration.items.clear();
        assert!(registration.handler_for(MENU_MESSAGE, "copy", &target).is_none());
    }

    #[test]
    fn snowflakes_tell_their_time() {
        // Discord's own example snowflake.
        assert_eq!(timestamp(175_928_847_299_117_063), "2016-04-30T11:18:25.796Z");
        assert_eq!(timestamp(0), "2015-01-01T00:00:00.000Z");
    }

    #[test]
    fn items_are_checked() {
        assert!(Item::new(MENU_MESSAGE, 0, "copy", "Copy").is_some());
        assert_eq!(Item::new(MENU_MESSAGE, 0, "", "Copy"), None);
        assert_eq!(Item::new(MENU_MESSAGE, 0, "has space", "Copy"), None);
        assert_eq!(Item::new(MENU_MESSAGE, 0, "copy", ""), None);
        assert_eq!(Item::new(MENU_MESSAGE, 0, "copy", "a\nb"), None);
        assert_eq!(Item::new(MENU_MESSAGE, 64, "copy", "Copy"), None);
        assert_eq!(Item::new(99, 0, "copy", "Copy"), None);
        assert_eq!(Item::new(MENU_ROLE + 1, 0, "copy", "Copy"), None);
        // A kind of menu this build has no place for keeps its items, for a
        // build that has.
        assert!(!supported(MENU_EMOJI));
        assert!(Item::new(MENU_EMOJI, 0, "copy", "Copy").is_some());
        assert_eq!(name(MENU_EMOJI), "emoji menu");
        // Only a message has text to need.
        support(MENU_USER);
        assert!(Item::new(MENU_USER, 0, "copy", "Copy").is_some());
        assert_eq!(Item::new(MENU_USER, MENU_ITEM_NEEDS_TEXT, "copy", "Copy"), None);
    }

    #[test]
    fn an_item_listed_under_two_needs_shows_once() {
        let item = |owner, id: &str, label: &str| Shown { menu: MENU_MESSAGE, owner, id: id.into(), label: label.into(), icon: 0, row: false, list: None };
        let mut shown = vec![item(1, "files", "Hide Media"), item(2, "hide", "Hide Media"), item(1, "embeds", "Hide Media"), item(1, "show", "Show Media")];
        once_each(&mut shown);
        assert_eq!(shown.iter().map(|shown| shown.id.as_str()).collect::<Vec<_>>(), ["files", "hide", "show"]);
    }

    #[test]
    fn user_channel_and_server_menus_give_their_id() {
        for (menu, name) in [(MENU_USER, "user"), (MENU_CHANNEL, "channel"), (MENU_GUILD, "guild")] {
            let target = Target::on(menu, 175_928_847_299_117_063);
            for read_selected in [false, true] {
                let object: Value = serde_json::from_str(&target.json(read_selected)).unwrap();
                assert_eq!(object, json!({ name: { "id": "175928847299117063" } }));
            }
            assert_eq!(target.has(), 0);
        }
        assert_eq!(Target::on(MENU_MESSAGE, 1), Target::default());
    }

    #[test]
    fn a_role_gives_its_name_and_colour_only_with_read_selected() {
        let role = RoleTarget { id: 2, guild_id: Some(1), name: Some("Mods".into()), color: Some(0xe9_1e63) };
        let target = Target { role: Some(role.clone()), ..Target::default() };
        let bare: Value = serde_json::from_str(&target.json(false)).unwrap();
        assert_eq!(bare, json!({"role": {"id": "2", "guild_id": "1"}}));
        let full: Value = serde_json::from_str(&target.json(true)).unwrap();
        assert_eq!(full, json!({"role": {"id": "2", "guild_id": "1", "name": "Mods", "color": "#e91e63"}}));
        // A role without a colour, or one the client state does not have.
        let plain = Target { role: Some(RoleTarget { color: Some(0), ..role }), ..Target::default() };
        assert_eq!(serde_json::from_str::<Value>(&plain.json(true)).unwrap()["role"]["color"], Value::Null);
        let unknown = Target { role: Some(RoleTarget { id: 2, guild_id: None, name: None, color: None }), ..Target::default() };
        let unknown: Value = serde_json::from_str(&unknown.json(true)).unwrap();
        assert_eq!(unknown, json!({"role": {"id": "2", "guild_id": null, "name": null, "color": null}}));
        // Role items are not about a message.
        support(MENU_ROLE);
        assert!(Item::new(MENU_ROLE, 0, "copy", "Copy").is_some());
        assert_eq!(Item::new(MENU_ROLE, MENU_ITEM_NEEDS_TEXT, "copy", "Copy"), None);
    }

    #[test]
    fn a_message_without_read_selected_is_only_where_it_is() {
        let target = Target {
            message: Some(MessageTarget {
                id: 175_928_847_299_117_063,
                channel_id: 2,
                author_id: 3,
                username: Some("someone".into()),
                global_name: None,
                content: Some("hello".into()),
                kind: 0,
                flags: 4,
                stickers: Vec::new(),
                attachments: Vec::new(),
                manage: false,
                embeds: 0,
            }),
            ..Target::default()
        };
        let bare: Value = serde_json::from_str(&target.json(false)).unwrap();
        assert_eq!(bare, json!({"message": {"id": "175928847299117063", "channel_id": "2"}}));
        let full: Value = serde_json::from_str(&target.json(true)).unwrap();
        assert_eq!(full["message"]["content"], "hello");
        assert_eq!(full["message"]["author"]["username"], "someone");
        assert_eq!(full["message"]["timestamp"], "2016-04-30T11:18:25.796Z");
        assert_eq!(full["message"]["flags"], 4);
    }

    #[test]
    fn items_follow_registration_order_and_need_text_when_asked() {
        let owners = [0xfeed_0001, 0xfeed_0002];
        set_items(owners[1], vec![Item::new(MENU_MESSAGE, MENU_ITEM_NEEDS_TEXT, "b", "B").unwrap()]);
        set_items(owners[0], vec![Item::new(MENU_MESSAGE, 0, "a", "A").unwrap()]);
        assert!(wanted(MENU_MESSAGE));
        let with_text = Target {
            message: Some(MessageTarget { id: 1, channel_id: 1, content: Some("x".into()), ..Default::default() }),
            ..Target::default()
        };
        let ids: Vec<String> = items(&[MENU_MESSAGE], &with_text)
            .into_iter()
            .filter(|shown| owners.contains(&shown.owner))
            .map(|shown| shown.id)
            .collect();
        assert_eq!(ids, ["b", "a"]);
        let without = Target { message: Some(MessageTarget { id: 1, channel_id: 1, ..Default::default() }), ..Target::default() };
        assert!(items(&[MENU_MESSAGE], &without).iter().all(|shown| shown.id != "b"));
        revoke(owners[0]);
        revoke(owners[1]);
    }

    #[test]
    fn an_emoji_is_named_from_the_text_and_its_items_need_one() {
        assert_eq!(emoji_name("hi <:wave_2:123> and <a:spin:45>", 123).as_deref(), Some("wave_2"));
        assert_eq!(emoji_name("<a:spin:45>", 45).as_deref(), Some("spin"));
        assert_eq!(emoji_name("<:x:123>", 12), None);
        assert_eq!(emoji_name("<:no spaces:7>", 7), None);
        assert_eq!(emoji_name("<b:name:7>", 7), None);
        let owner = 0xfeed_0007;
        set_items(owner, vec![Item { menu: MENU_EMOJI, flags: 0, id: "md".into(), label: "Copy".into(), icon: 0 }]);
        let message = MessageTarget { id: 1, channel_id: 2, content: Some("<:wave:9>".into()), ..Default::default() };
        let mut target = Target { message: Some(message), ..Target::default() };
        let shown = |target: &Target| items(&[MENU_MESSAGE, MENU_EMOJI], target).iter().any(|shown| shown.owner == owner);
        assert!(!shown(&target));
        target.emoji = Some(EmojiTarget { id: 9, name: Some("wave".into()), animated: false });
        assert!(shown(&target));
        let json: Value = serde_json::from_str(&target.json(true)).unwrap();
        assert_eq!(json["emoji"], json!({"id": "9", "name": "wave", "animated": false}));
        // Like the text, only with read_selected.
        let json: Value = serde_json::from_str(&target.json(false)).unwrap();
        assert!(json.get("emoji").is_none());
        revoke(owner);
    }

    #[test]
    fn sticker_items_show_only_on_a_message_with_a_sticker() {
        let owner = 0xfeed_0005;
        assert_eq!(Item::new(MENU_USER, MENU_ITEM_NEEDS_STICKER, "block", "Block"), None);
        set_items(owner, vec![Item::new(MENU_MESSAGE, MENU_ITEM_NEEDS_STICKER, "block", "Block").unwrap()]);
        let shown = |message: MessageTarget| {
            items(&[MENU_MESSAGE], &Target { message: Some(message), ..Target::default() })
                .iter()
                .any(|shown| shown.owner == owner)
        };
        let plain = MessageTarget { id: 1, channel_id: 1, content: Some("x".into()), ..Default::default() };
        assert!(!shown(plain.clone()));
        let sticker = MessageTarget { stickers: vec![(7, "Wave".into())], ..plain };
        assert!(shown(sticker.clone()));
        // Given with read_selected, as the text is.
        let target = Target { message: Some(sticker), ..Target::default() };
        let json: Value = serde_json::from_str(&target.json(true)).unwrap();
        assert_eq!(json["message"]["stickers"], json!([{"id": "7", "name": "Wave"}]));
        let json: Value = serde_json::from_str(&target.json(false)).unwrap();
        assert!(json["message"].get("stickers").is_none());
        revoke(owner);
    }

    /// An `ArcInner<str>`'s bytes: two counts, then the text.
    fn arc_inner(text: &str) -> Vec<u8> {
        let mut inner = vec![1u8; 16];
        inner.extend_from_slice(text.as_bytes());
        inner
    }

    #[test]
    fn attachments_are_read_from_the_message() {
        let (name, url, kind) = (arc_inner("notes.txt"), arc_inner("https://cdn.discordapp.com/attachments/1/2/notes.txt"), "text/plain");
        let mut item = vec![0u8; ATTACHMENT_SIZE];
        let put = |item: &mut Vec<u8>, at: usize, words: &[usize]| {
            for (index, word) in words.iter().enumerate() {
                item[at + index * 8..at + index * 8 + 8].copy_from_slice(&word.to_le_bytes());
            }
        };
        put(&mut item, ATTACHMENT_FILENAME, &[name.as_ptr() as usize, 9]);
        put(&mut item, ATTACHMENT_URL, &[url.as_ptr() as usize, url.len() - 16]);
        put(&mut item, ATTACHMENT_CONTENT_TYPE, &[kind.len(), kind.as_ptr() as usize, kind.len()]);
        put(&mut item, ATTACHMENT_ID, &[42]);
        put(&mut item, ATTACHMENT_SIZE_FIELD, &[1234]);
        let layout = crate::projection::message_layout();
        let mut message = vec![0u8; layout.message_size];
        put(&mut message, layout.attachments, &[1, item.as_ptr() as usize, 1]);
        let read = unsafe { attachments(message.as_ptr()) };
        assert_eq!(
            read,
            [AttachmentTarget {
                id: 42,
                filename: "notes.txt".into(),
                url: "https://cdn.discordapp.com/attachments/1/2/notes.txt".into(),
                content_type: Some("text/plain".into()),
                size: 1234,
            }]
        );
        // No content type: the top bit alone as the capacity.
        put(&mut item, ATTACHMENT_CONTENT_TYPE, &[1 << 63, 0, 0]);
        assert_eq!(unsafe { attachments(message.as_ptr()) }[0].content_type, None);
        // More than a message can have: nothing.
        put(&mut message, layout.attachments, &[20, item.as_ptr() as usize, 20]);
        assert!(unsafe { attachments(message.as_ptr()) }.is_empty());
    }

    #[test]
    fn attachment_items_show_only_on_a_message_with_one() {
        let owner = 0xfeed_0006;
        set_items(owner, vec![Item::new(MENU_MESSAGE, MENU_ITEM_NEEDS_ATTACHMENT, "copy", "Copy").unwrap()]);
        let shown = |message: MessageTarget| {
            items(&[MENU_MESSAGE], &Target { message: Some(message), ..Target::default() })
                .iter()
                .any(|shown| shown.owner == owner)
        };
        let plain = MessageTarget { id: 1, channel_id: 1, ..Default::default() };
        assert!(!shown(plain.clone()));
        let attachment = AttachmentTarget { id: 5, filename: "a.txt".into(), url: "https://x/a.txt".into(), ..Default::default() };
        let with = MessageTarget { attachments: vec![attachment], ..plain };
        assert!(shown(with.clone()));
        let json: Value = serde_json::from_str(&Target { message: Some(with), ..Target::default() }.json(true)).unwrap();
        assert_eq!(
            json["message"]["attachments"],
            json!([{"id": "5", "filename": "a.txt", "url": "https://x/a.txt", "content_type": null, "size": 0}])
        );
        revoke(owner);
    }

    #[test]
    fn embed_items_show_only_on_messages_managed_with_embeds_shown_or_suppressed() {
        let owner = 0xfeed_0008;
        set_items(
            owner,
            vec![
                Item::new(MENU_MESSAGE, MENU_ITEM_NEEDS_MANAGE | MENU_ITEM_NEEDS_EMBEDS, "hide", "Hide").unwrap(),
                Item::new(MENU_MESSAGE, MENU_ITEM_NEEDS_MANAGE | MENU_ITEM_NEEDS_SUPPRESSED_EMBEDS, "show", "Show").unwrap(),
            ],
        );
        assert_eq!(Item::new(MENU_USER, MENU_ITEM_NEEDS_MANAGE, "x", "X"), None);
        let shown = |message: MessageTarget| -> Vec<String> {
            items(&[MENU_MESSAGE], &Target { message: Some(message), ..Target::default() })
                .into_iter()
                .filter(|shown| shown.owner == owner)
                .map(|shown| shown.id)
                .collect()
        };
        let plain = MessageTarget { id: 1, channel_id: 1, manage: true, ..Default::default() };
        assert!(shown(plain.clone()).is_empty());
        let embeds = MessageTarget { embeds: 1, ..plain.clone() };
        assert_eq!(shown(embeds.clone()), ["hide"]);
        let suppressed = MessageTarget { flags: SUPPRESS_EMBEDS | 1 << 12, ..plain };
        assert_eq!(shown(suppressed.clone()), ["show"]);
        // Embeds still listed on a suppressed message are not shown ones.
        assert_eq!(shown(MessageTarget { embeds: 1, ..suppressed.clone() }), ["show"]);
        // A message the user may not manage: neither.
        assert!(shown(MessageTarget { manage: false, ..embeds }).is_empty());
        assert!(shown(MessageTarget { manage: false, ..suppressed }).is_empty());
        revoke(owner);
    }

    #[test]
    fn owners_administrators_and_message_managers_manage() {
        use crate::members::{Author, Member};
        let with = |permissions: u64| Author { owner: false, member: Some(Member { roles: Vec::new(), permissions }) };
        assert!(manages(&Author { owner: true, member: None }));
        assert!(manages(&with(MANAGE_MESSAGES | 1)));
        assert!(manages(&with(ADMINISTRATOR)));
        assert!(!manages(&with(1 << 11)));
        assert!(!manages(&Author { owner: false, member: None }));
    }

    #[test]
    fn image_and_link_items_show_only_on_an_image_or_a_link() {
        support(MENU_MEDIA);
        support(MENU_LINK);
        let owner = 0xfeed_0003;
        set_items(
            owner,
            vec![
                Item::new(MENU_MESSAGE, 0, "m", "M").unwrap(),
                Item::new(MENU_MEDIA, 0, "i", "I").unwrap(),
                Item::new(MENU_LINK, 0, "l", "L").unwrap(),
            ],
        );
        let kinds = [MENU_MESSAGE, MENU_MEDIA, MENU_LINK];
        let shown = |target: &Target| -> Vec<(u32, String)> {
            items(&kinds, target).into_iter().filter(|shown| shown.owner == owner).map(|shown| (shown.menu, shown.id)).collect()
        };
        let message = Some(MessageTarget { id: 1, channel_id: 2, ..Default::default() });
        let plain = Target { message: message.clone(), ..Target::default() };
        assert_eq!(shown(&plain), [(MENU_MESSAGE, "m".to_owned())]);
        let image = Target {
            message: message.clone(),
            media: Some(MediaTarget { url: "https://cdn.example/a.png".into(), content_type: Some("image/png".into()), attachment_id: Some(5) }),
            ..Target::default()
        };
        assert_eq!(shown(&image), [(MENU_MESSAGE, "m".to_owned()), (MENU_MEDIA, "i".to_owned())]);
        let link = Target { message, link: Some("https://example.com/".into()), ..Target::default() };
        assert_eq!(shown(&link), [(MENU_MESSAGE, "m".to_owned()), (MENU_LINK, "l".to_owned())]);
        // A user's menu takes none of them.
        assert!(items(&[MENU_USER], &link).iter().all(|shown| shown.owner != owner));
        revoke(owner);

        // What the message holds needs `read_selected`, as its text does.
        let bare: Value = serde_json::from_str(&image.json(false)).unwrap();
        assert!(bare.get("media").is_none());
        let full: Value = serde_json::from_str(&image.json(true)).unwrap();
        assert_eq!(full["media"], json!({"url": "https://cdn.example/a.png", "content_type": "image/png", "attachment_id": "5"}));
        let full: Value = serde_json::from_str(&link.json(true)).unwrap();
        assert_eq!(full["link"], json!({"url": "https://example.com/"}));
        assert!(serde_json::from_str::<Value>(&link.json(false)).unwrap().get("link").is_none());
    }

    #[test]
    fn plain_strings_are_read_and_absent_ones_are_none() {
        let text = String::from("https://example.com/");
        let string = [text.capacity(), text.as_ptr() as usize, text.len()];
        // SAFETY: a live String's parts.
        unsafe {
            assert_eq!(plain_str(&string, 100).as_deref(), Some("https://example.com/"));
            assert_eq!(plain_str(&string, 5), None);
            assert_eq!(plain_str(&[usize::MAX, text.as_ptr() as usize, text.len()], 100), None);
            assert_eq!(plain_str(&[1 << 63, text.as_ptr() as usize, text.len()], 100), None);
            assert_eq!(plain_str(&[0, 0, 0], 100), None);
        }
    }
}
