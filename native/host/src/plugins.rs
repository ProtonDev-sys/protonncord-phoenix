//! Native plugins: discovered in the plugins folder and kept in sync with it
//! while Phoenix runs.
//!
//! A dedicated manager owner thread reconciles the loaded set with the plugins
//! folder whenever the folder changes: plugins that are added or enabled load,
//! ones that are removed or disabled unload, and ones whose files change
//! reload. Each plugin loads from a private copy of its DLLs, so its folder is
//! never locked and a new build can be dropped over the old one.
//!
//! Every registration belongs to the plugin instance's [`Generation`]. On
//! unload or replacement, the host tombstones the generation to stop admitting
//! new calls and callbacks, revokes registrations, cancels and drains
//! in-flight work, and only then runs `stop`, `destroy`, and `FreeLibrary`
//! with bounded timeouts. Only `PC_OK` from `stop` confirms plugin activity
//! has ended; a drain timeout, a failed/panicking `stop`, or any hung
//! lifecycle call pins the instance, context, and module until process exit
//! and marks the plugin `faulted`, while reconciliation continues for all
//! other plugins.

mod account;
mod actions;
mod audio;
mod check;
mod extensions;
mod features;
mod generation;
mod messaging;
mod secrets;
mod storage;
mod system;
mod tasks;
mod theme;
mod uploads;

use self::{
    features::{InterfaceLookup, LiveInterface},
    generation::{
        Generation, catch_boundary, catch_host_status, catch_plugin_status, catch_plugin_void,
    },
    storage::PluginStorage,
    tasks::TaskScheduler,
};
pub(crate) use self::check::{Check, run as run_checks};
/// What a running plugin does without on this Discord build, for its page.
pub(crate) use self::features::missing as runs_without;
#[cfg(test)]
pub(crate) use self::features::{forget_missing, note_missing};
use crate::{Logger, send, settings, window};
use protoncord_phoenix_api::{
    ABI_MAJOR, ABI_MINOR, ABI_VERSION, BUFFER_TOO_SMALL, COMPOSER_DANGER, COMPOSER_DMS_ONLY, COMPOSER_HIDDEN, DENIED,
    DestroyFn, DropFn, ERROR, EXTENSION_INTERFACE_VERSION, FEATURES_INTERFACE_VERSION,
    FeatureVisitorFn, FeaturesApiV1, HostApiV1, INVALID_ARGUMENT, INVALID_STATE, InitFn,
    KeyVisitorFn, LogLevel, MESSAGING_INTERFACE_VERSION, MessagingApiV1, NOT_FOUND, OK,
    PLUGIN_PANICKED, PcBytes, PcHandle, PcOp, PcStr, PluginDescriptorV1,
    QUESTS_INTERFACE_VERSION, QueryV1, QuestsApiV1, SECRETS_INTERFACE_VERSION,
    SPOTIFY_INTERFACE_VERSION, SpotifyApiV1,
    BLOCKED_MESSAGES_INTERFACE_VERSION, BlockedMessagesApiV1,
    SETTINGS_INTERFACE_VERSION, SETTINGS_ITEM_BUTTON, SETTINGS_ITEM_CHOICE, SETTINGS_ITEM_INPUT, SETTINGS_ITEM_SECTION,
    SETTINGS_ITEM_SEARCH, SETTINGS_ITEM_SWITCH, SETTINGS_ITEM_TEXT, SETTINGS_ITEM_UNDER, MAX_CHOICES, TextSinkV1,
    STORAGE_INTERFACE_VERSION, SecretsApiV1, SettingsApiV1, SettingsItemV1, StartFn, Status,
    StopFn, StorageApiV1, TASKS_INTERFACE_VERSION, TaskFn, TasksApiV1, TimerSpecV1,
    TranslationApiV1, UNSUPPORTED, UiEventFn, WINDOW_INTERFACE_VERSION, WindowApiV1,
    DESKTOP_INTERFACE_VERSION, DEVICES_INTERFACE_VERSION, DesktopApiV1, DevicesApiV1,
    NET_INTERFACE_VERSION, NetApiV1, REQUESTS_INTERFACE_VERSION, RequestsApiV1, SEND_INTERFACE_VERSION, SendApiV1,
    CLIENT_INTERFACE_VERSION, ClientApiV1,
    EXPRESSIONS_INTERFACE_VERSION, ExpressionsApiV1,
    CHAT_INTERFACE_VERSION, ChatApiV1,
    RENDER_INTERFACE_VERSION, RenderApiV1,
    THEME_INTERFACE_VERSION, ThemeApiV1,
    MENUS_INTERFACE_VERSION, MenusApiV1, CELL_END, ROW_END,
    EVENTS_INTERFACE_VERSION, EventsApiV1,
    COMMANDS_INTERFACE_VERSION, CommandsApiV1,
    HEADER_INTERFACE_VERSION, HeaderApiV1,
    PROFILES_INTERFACE_VERSION, ProfilesApiV1,
    NAVIGATION_INTERFACE_VERSION, NavigationApiV1,
    PRESENCE_INTERFACE_VERSION, PresenceApiV1,
    SOUND_INTERFACE_VERSION, SoundApiV1,
    CHANNELS_INTERFACE_VERSION, ChannelsApiV1,
    UPLOADS_INTERFACE_VERSION, UploadsApiV1,
    ACTIONS_INTERFACE_VERSION, ActionsApiV1,
    AUDIO_INTERFACE_VERSION, AudioApiV1,
    ACCOUNT_INTERFACE_VERSION, AccountApiV1,
    MEMBER_LIST_INTERFACE_VERSION, MemberListApiV1,
    LISTS_INTERFACE_VERSION, ListsApiV1,
    OVERLAY_INTERFACE_VERSION, OverlayApiV1,
    SHORTCUTS_INTERFACE_VERSION, ShortcutsApiV1, COMPOSER_INTERFACE_VERSION, ComposerApiV1,
};
use protoncord_sandbox::{
    grants::{self, Scopes},
    outside::{LIFECYCLE_LIMIT, Options, Sandbox},
};
use serde::{Deserialize, Serialize};
use std::{
    cell::{Cell, RefCell},
    collections::{BTreeMap, BTreeSet},
    ffi::c_void,
    fs,
    hash::{Hash, Hasher},
    io,
    mem::{size_of, transmute},
    os::windows::{ffi::OsStrExt, io::AsRawHandle},
    path::{Component, Path, PathBuf},
    ptr::{null, null_mut},
    slice,
    sync::{
        Arc, Condvar, LazyLock, Mutex, OnceLock, PoisonError,
        atomic::{AtomicU64, AtomicUsize, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::{
        CloseHandle, HANDLE, HMODULE, HWND, INVALID_HANDLE_VALUE, WAIT_OBJECT_0, WAIT_TIMEOUT,
    },
    Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, CreateFileW, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OVERLAPPED,
        FILE_LIST_DIRECTORY, FILE_NOTIFY_CHANGE_DIR_NAME, FILE_NOTIFY_CHANGE_FILE_NAME,
        FILE_NOTIFY_CHANGE_LAST_WRITE, FILE_NOTIFY_CHANGE_SIZE, FILE_SHARE_DELETE, FILE_SHARE_READ,
        FILE_SHARE_WRITE, GetFileInformationByHandle, OPEN_EXISTING, ReadDirectoryChangesW,
    },
    System::{
        IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED},
        Threading::{
            CreateEventW, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, ResetEvent,
            WaitForSingleObject,
        },
    },
    UI::WindowsAndMessaging::GetWindowThreadProcessId,
};

const MAX_TEXT: usize = 64 * 1024;
const MAX_BYTES: usize = 16 * 1024 * 1024;
/// How long the folder must stay quiet before reconciling, so a folder being
/// copied in is loaded once, complete.
const SETTLE: Duration = Duration::from_millis(400);
/// Hard cap on the settle loop so continuous writes cannot postpone
/// reconciliation indefinitely.
const MAX_SETTLE: Duration = Duration::from_secs(2);
/// How often the watcher wakes to verify the watched directory's identity so
/// renaming and recreating the plugins folder cannot silently orphan it.
const WATCHER_HEALTH_CHECK_MS: u32 = 10_000;
/// How long unloading waits for in-flight callbacks and destructors before
/// pinning a misbehaving DLL as faulted.
const DRAIN_TIMEOUT: Duration = Duration::from_secs(5);
/// How long a single plugin lifecycle call (`query`, `init`, `start`, `stop`,
/// or `destroy`) or off-manager loader call (`LoadLibraryExW` / `FreeLibrary`)
/// may run before the host treats it as hung, pins the module, and continues
/// reconciling other plugins. Well past the sandbox's own 4.5-second limit,
/// after which it ends the plugin's process and the call fails: on a busy
/// PC ending a process can take seconds, and a manager that gave up first
/// would pin, until Phoenix restarts, a plugin it could have tried again.
const LIFECYCLE_TIMEOUT: Duration = Duration::from_secs(8);
/// Backoff range when retrying after a watcher notification failure.
const WATCHER_REARM_BASE_DELAY: Duration = Duration::from_millis(500);
const WATCHER_REARM_MAX_DELAY: Duration = Duration::from_secs(5);
/// Backoff range when retrying reconciliation after a transient scan error.
const SCAN_RETRY_BASE_DELAY: Duration = Duration::from_millis(500);
const SCAN_RETRY_MAX_DELAY: Duration = Duration::from_secs(5);
/// The most memory one plugin's process may use.
const PLUGIN_MEMORY: usize = 1 << 30;
/// The host's own folder among the plugins' data folders, which no plugin
/// may claim by calling itself that.
const HOST_DATA: &str = grants::HOST_FOLDER;

/// Milliseconds since the host started, never zero.
fn now_ms() -> u64 {
    static STARTED: LazyLock<Instant> = LazyLock::new(Instant::now);
    STARTED.elapsed().as_millis() as u64 + 1
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    id: String,
    name: String,
    version: String,
    library: String,
    /// Programs installed beside the library for something else to run,
    /// such as the server an AI tool starts. The host never runs them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    programs: Vec<String>,
    abi_major: u16,
    min_abi_minor: u16,
    #[serde(default = "enabled_by_default")]
    enabled: bool,
    /// The interfaces it uses. They allow nothing by themselves.
    #[serde(default)]
    capabilities: Vec<String>,
    /// One sentence shown on the plugin's card in settings.
    #[serde(default)]
    description: String,
    #[serde(default)]
    authors: Vec<String>,
    /// What it asks to be allowed, from the one list every plugin draws
    /// from, with the hosts, files and devices it names.
    #[serde(default, skip_serializing_if = "Scopes::is_empty")]
    permissions: Scopes,
    /// The settings page it publishes, as far as that is always the same:
    /// its title, description and rows, with each switch as it starts out.
    /// The host shows it for a plugin that has not run yet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    settings: Option<settings::ExtensionPage>,
    /// What kind of plugin it is, for filtering the Plugins page: one to
    /// three of [`PLUGIN_TAGS`].
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    tags: Vec<String>,
}

/// The tags a plugin may have: Equicord's plugin tags, so a ported plugin
/// keeps the ones it had.
pub(crate) const PLUGIN_TAGS: &[&str] = &[
    "Accessibility",
    "Activity",
    "Appearance",
    "Chat",
    "Commands",
    "Console",
    "Customisation",
    "Developers",
    "Emotes",
    "Friends",
    "Fun",
    "Media",
    "Notifications",
    "Organisation",
    "Privacy",
    "Reactions",
    "Roles",
    "Servers",
    "Shortcuts",
    "Utility",
    "Voice",
];
const MAX_TAGS: usize = 3;

impl Manifest {
    /// Everything it asks for, which is what the user approves.
    fn requested(&self) -> BTreeSet<String> {
        grants::requested(&self.permissions)
    }
}

fn enabled_by_default() -> bool {
    true
}

/// The start of the file in a renamed plugin's data folder that records it
/// took over the folder of its old ID, which ends the name.
const TAKEN_OVER: &str = ".taken-over-from-";

/// Renames `from` to `to`, waiting a little for what had its files open to
/// let go of them.
fn renamed_soon(from: &Path, to: &Path) -> io::Result<()> {
    let mut renamed = fs::rename(from, to);
    for _ in 0..20 {
        if renamed.is_ok() {
            break;
        }
        thread::sleep(Duration::from_millis(100));
        renamed = fs::rename(from, to);
    }
    renamed
}

/// The seconds since 1970, to name a folder set aside.
fn stamp_now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |since| since.as_secs())
}

/// Where plugins live, keep their data, and are loaded from.
#[derive(Clone)]
pub(crate) struct Paths {
    pub(crate) plugins: PathBuf,
    pub(crate) data: PathBuf,
    /// Private copies of loaded plugin DLLs, one folder per process.
    pub(crate) shadow: PathBuf,
    /// The program each plugin's process runs, installed beside the host.
    pub(crate) runner: PathBuf,
}

/// A plugin as settings shows it.
#[derive(Clone, Debug)]
pub(crate) struct PluginReport {
    /// The folder the plugin was dropped in, which can have any name.
    pub(crate) directory: PathBuf,
    /// Whether its manifest asks for it to load.
    pub(crate) enabled: bool,
    pub(crate) id: String,
    pub(crate) name: Option<String>,
    pub(crate) version: Option<String>,
    pub(crate) description: String,
    pub(crate) authors: Vec<String>,
    /// What kind of plugin it is, from [`TAGS`].
    pub(crate) tags: Vec<String>,
    pub(crate) state: &'static str,
    pub(crate) error: Option<String>,
    /// What it asks to be allowed, each as the user has it: on or off.
    pub(crate) permissions: Vec<grants::Permission>,
    /// What it asks for, as shown when the user switches it on.
    pub(crate) requested: BTreeSet<String>,
    /// Whether the user has turned it on with all of that shown.
    pub(crate) approved: bool,
    /// The settings page its manifest declares, for before it has run.
    pub(crate) settings: Option<settings::ExtensionPage>,
}

impl PluginReport {
    fn from_manifest(directory: &Path, manifest: &Manifest, state: &'static str) -> Self {
        Self {
            directory: directory.to_owned(),
            enabled: manifest.enabled,
            id: manifest.id.clone(),
            name: Some(manifest.name.clone()),
            version: Some(manifest.version.clone()),
            description: manifest.description.clone(),
            authors: manifest.authors.clone(),
            tags: manifest.tags.clone(),
            state,
            error: None,
            permissions: grants::describe(&manifest.permissions),
            requested: manifest.requested(),
            approved: false,
            settings: manifest.settings.clone(),
        }
    }

    fn failed(directory: &Path, id: String, error: String) -> Self {
        Self {
            directory: directory.to_owned(),
            enabled: false,
            id,
            name: None,
            version: None,
            description: String::new(),
            authors: Vec::new(),
            tags: Vec::new(),
            state: "failed",
            error: Some(error),
            permissions: Vec::new(),
            requested: BTreeSet::new(),
            approved: false,
            settings: None,
        }
    }
}

/// Owns a heap allocation behind a raw pointer so moving the wrapper between
/// structs never retags the allocation under `Box`'s aliasing rules while
/// plugins retain pointers into it.
///
/// Deliberately does NOT free on `Drop`: if a manager or owner thread unwinds
/// unexpectedly, pinned or live plugin code may still dereference the memory,
/// so the fallback is to retain the allocation for the process lifetime. Clean
/// teardown frees it explicitly via [`RawBox::release`].
struct RawBox<T> {
    ptr: *mut T,
}

impl<T> RawBox<T> {
    fn new(value: T) -> Self {
        Self {
            ptr: Box::into_raw(Box::new(value)),
        }
    }

    fn as_ptr(&self) -> *const T {
        self.ptr
    }

    fn as_mut_ptr(&self) -> *mut T {
        self.ptr
    }

    fn as_ref(&self) -> &T {
        // SAFETY: `ptr` comes from `Box::into_raw` and remains live until
        // explicit [`Self::release`], with all post-init mutation mediated
        // through interior mutability.
        unsafe { &*self.ptr }
    }

    /// Explicitly frees the allocation after teardown has confirmed no plugin
    /// code, callback, or `DllMain` detach path can ever dereference it again.
    unsafe fn release(self) {
        // SAFETY: caller guarantees no reference or raw pointer to `self.ptr`
        // will ever be dereferenced again.
        unsafe { drop(Box::from_raw(self.ptr)) };
    }
}

// SAFETY: `RawBox<T>` has the same ownership semantics as `Box<T>` without
// retagging the heap pointer on move.
unsafe impl<T: Send> Send for RawBox<T> {}
unsafe impl<T: Sync> Sync for RawBox<T> {}

struct PluginContext {
    id: String,
    data_dir: PathBuf,
    capabilities: BTreeSet<String>,
    logger: Arc<Logger>,
    generation: Arc<Generation>,
    window_handle: HWND,
    window: WindowApiV1,
    settings: SettingsApiV1,
    features: FeaturesApiV1,
    tasks: TasksApiV1,
    storage: StorageApiV1,
    secrets: SecretsApiV1,
    messaging: MessagingApiV1,
    translation: TranslationApiV1,
    quests: QuestsApiV1,
    spotify: SpotifyApiV1,
    blocked_messages: BlockedMessagesApiV1,
    net: NetApiV1,
    desktop: DesktopApiV1,
    devices: DevicesApiV1,
    requests: RequestsApiV1,
    send: SendApiV1,
    client: ClientApiV1,
    expressions: ExpressionsApiV1,
    render: RenderApiV1,
    theme: ThemeApiV1,
    menus: MenusApiV1,
    events: EventsApiV1,
    commands: CommandsApiV1,
    header: HeaderApiV1,
    profiles: ProfilesApiV1,
    navigation: NavigationApiV1,
    presence: PresenceApiV1,
    sound: SoundApiV1,
    channels: ChannelsApiV1,
    uploads: UploadsApiV1,
    chat: ChatApiV1,
    actions: ActionsApiV1,
    audio: AudioApiV1,
    account: AccountApiV1,
    member_list: MemberListApiV1,
    lists: ListsApiV1,
    overlay: OverlayApiV1,
    shortcuts: ShortcutsApiV1,
    composer: ComposerApiV1,
    settings_page: settings::SettingsProvider,
    scheduler: &'static TaskScheduler,
    store: PluginStorage,
    /// What the user allowed of what it asks for, set once before the
    /// plugin's code first runs.
    granted: OnceLock<Granted>,
    /// When the user last clicked something of the plugin's, by `now_ms`;
    /// zero for never.
    clicked: Arc<AtomicU64>,
    /// How many dialogs the host is showing for it.
    dialogs: AtomicUsize,
}

/// What a plugin was approved for, and the name its windows carry.
#[derive(Default)]
struct Granted {
    name: String,
    scopes: Scopes,
}

// SAFETY: the context lives until its plugin is drained and destroyed (or until
// exit if pinned as faulted). All shared fields are synchronized and
// `window_handle` is an opaque Win32 HWND.
unsafe impl Send for PluginContext {}
unsafe impl Sync for PluginContext {}

impl PluginContext {
    fn begin_drain(&self) {
        self.generation.begin_drain();
        extensions::revoke(self.generation.id());
    }

    /// A plugin that was approved for nothing more is allowed nothing more.
    fn granted(&self) -> &Granted {
        static NOTHING: LazyLock<Granted> = LazyLock::new(Granted::default);
        self.granted.get().unwrap_or(&NOTHING)
    }

    /// Says once, in the log and on the plugin's page, that the plugin runs
    /// without `feature` because this Discord build lacks what it needs.
    fn runs_without(&self, feature: &'static str, reason: &str) {
        if !features::note_missing(&self.id, feature) {
            return;
        }
        let name = match self.granted().name.as_str() {
            "" => self.id.as_str(),
            name => name,
        };
        self.logger.line(
            &self.id,
            "WARN",
            &format!("{name}: {feature} is not available on this Discord build ({reason}); the plugin runs without it"),
        );
        // Its page says so too.
        window::refresh();
    }

    fn new(
        id: String,
        data_dir: PathBuf,
        capabilities: BTreeSet<String>,
        logger: Arc<Logger>,
        window_handle: HWND,
        scheduler: &'static TaskScheduler,
    ) -> (RawBox<Self>, RawBox<HostApiV1>) {
        let store = PluginStorage::new(data_dir.join("storage"));
        let context = RawBox::new(Self {
            id,
            data_dir,
            capabilities,
            logger,
            generation: Generation::new(),
            window_handle,
            window: WindowApiV1 {
                struct_size: size_of::<WindowApiV1>() as u32,
                version: WINDOW_INTERFACE_VERSION,
                context: null_mut(),
                set_border_color: host_window_set_border_color,
                reset_border_color: host_window_reset_border_color,
            },
            settings: SettingsApiV1 {
                struct_size: size_of::<SettingsApiV1>() as u32,
                version: SETTINGS_INTERFACE_VERSION,
                context: null_mut(),
                publish_page: host_publish_settings,
                set_items: host_settings_set_items,
                set_handler: host_settings_set_handler,
                set_composer: host_settings_set_composer,
                set_composer_menu: host_settings_set_composer_menu,
                set_composer_icon: host_settings_set_composer_icon,
                input_text: host_settings_input_text,
            },
            features: FeaturesApiV1 {
                struct_size: size_of::<FeaturesApiV1>() as u32,
                version: FEATURES_INTERFACE_VERSION,
                context: null_mut(),
                list: host_features_list,
                get: host_features_get,
            },
            tasks: TasksApiV1 {
                struct_size: size_of::<TasksApiV1>() as u32,
                version: TASKS_INTERFACE_VERSION,
                context: null_mut(),
                spawn: host_tasks_spawn,
                timer: host_tasks_timer,
                cancel: host_tasks_cancel,
            },
            storage: StorageApiV1 {
                struct_size: size_of::<StorageApiV1>() as u32,
                version: STORAGE_INTERFACE_VERSION,
                context: null_mut(),
                begin: host_storage_begin,
                get: host_storage_get,
                put: host_storage_put,
                delete_key: host_storage_delete_key,
                list_prefix: host_storage_list_prefix,
                commit: host_storage_commit,
                abort: host_storage_abort,
            },
            secrets: SecretsApiV1 {
                struct_size: size_of::<SecretsApiV1>() as u32,
                version: SECRETS_INTERFACE_VERSION,
                context: null_mut(),
                protect: host_secrets_protect,
                unprotect: host_secrets_unprotect,
            },
            messaging: MessagingApiV1 {
                struct_size: size_of::<MessagingApiV1>() as u32,
                version: MESSAGING_INTERFACE_VERSION,
                context: null_mut(),
                account: messaging::account,
                recipients: messaging::recipients,
                set_protected: messaging::set_protected,
                is_protected: messaging::is_protected,
                set_encryptor: messaging::set_encryptor,
                post: messaging::post,
                fetch: messaging::fetch,
                reveal: messaging::reveal,
                post_file: messaging::post_file,
                download_attachment: messaging::download_attachment,
                channel_info: messaging::channel_info,
                set_decryptor: messaging::set_decryptor,
                set_projector: messaging::set_projector,
                serve_media: messaging::serve_media,
                set_file_sealer: messaging::set_file_sealer,
                invalidate_projections: messaging::invalidate_projections,
                set_editor: messaging::set_editor,
                set_forwarder: messaging::set_forwarder,
                open_sealed: messaging::open_sealed,
                serve_opened: messaging::serve_opened,
                discard_opened: messaging::discard_opened,
                reproject: messaging::reproject,
                set_notification_preview: messaging::set_notification_preview,
                recipients_as: messaging::recipients_as,
                channel_info_as: messaging::channel_info_as,
                post_as: messaging::post_as,
                attachments: messaging::attachments,
                set_file_preparer: messaging::set_file_preparer,
                set_edit_sealer: messaging::set_edit_sealer,
            },
            translation: TranslationApiV1 {
                struct_size: size_of::<TranslationApiV1>() as u32,
                version: EXTENSION_INTERFACE_VERSION,
                context: null_mut(),
                set_handler: extensions::set_translator,
                active: extensions::translation_active,
                finish: extensions::finish_translation,
            },
            quests: QuestsApiV1 {
                struct_size: size_of::<QuestsApiV1>() as u32,
                version: QUESTS_INTERFACE_VERSION,
                context: null_mut(),
                hide_bar: extensions::hide_quest_bar,
                account: extensions::quest_account,
                request: extensions::quest_request,
                configure: extensions::configure_quests,
                publish: extensions::publish_quests,
                notify: extensions::notify_quests,
            },
            spotify: SpotifyApiV1 {
                struct_size: size_of::<SpotifyApiV1>() as u32,
                version: SPOTIFY_INTERFACE_VERSION,
                context: null_mut(),
                configure: extensions::configure_spotify,
            },
            blocked_messages: BlockedMessagesApiV1 {
                struct_size: size_of::<BlockedMessagesApiV1>() as u32,
                version: BLOCKED_MESSAGES_INTERFACE_VERSION,
                context: null_mut(),
                configure: extensions::configure_blocked_messages,
            },
            net: NetApiV1 {
                struct_size: size_of::<NetApiV1>() as u32,
                version: NET_INTERFACE_VERSION,
                context: null_mut(),
                request: system::net_request,
            },
            desktop: DesktopApiV1 {
                struct_size: size_of::<DesktopApiV1>() as u32,
                version: DESKTOP_INTERFACE_VERSION,
                context: null_mut(),
                clipboard_text: system::desktop_clipboard_text,
                edit_file: system::desktop_edit_file,
                show: system::desktop_show,
                ask: system::desktop_ask,
                save_file: system::desktop_save_file,
                read_file: system::desktop_read_file,
                protect: system::desktop_protect,
                unprotect: system::desktop_unprotect,
                set_clipboard_text: system::desktop_set_clipboard_text,
                open_link: system::desktop_open_link,
                run: system::desktop_run,
                start: system::desktop_start,
                write: system::desktop_write,
                read: system::desktop_read,
                end: system::desktop_end,
                ask_permission: system::desktop_ask_permission,
                give_back: system::desktop_give_back,
            },
            devices: DevicesApiV1 {
                struct_size: size_of::<DevicesApiV1>() as u32,
                version: DEVICES_INTERFACE_VERSION,
                context: null_mut(),
                security_key: system::devices_security_key,
                usb_open: system::devices_usb_open,
                usb_describe: system::devices_usb_describe,
                usb_write: system::devices_usb_write,
                usb_read: system::devices_usb_read,
                usb_reset: system::devices_usb_reset,
                usb_close: system::devices_usb_close,
            },
            requests: RequestsApiV1 {
                struct_size: size_of::<RequestsApiV1>() as u32,
                version: REQUESTS_INTERFACE_VERSION,
                context: null_mut(),
                set_rules: extensions::set_request_rules,
                set_flags: extensions::set_request_flags,
            },
            send: SendApiV1 {
                struct_size: size_of::<SendApiV1>() as u32,
                version: SEND_INTERFACE_VERSION,
                context: null_mut(),
                set_hook: extensions::set_send_hook,
                insert_text: extensions::insert_text,
                set_ahead: extensions::set_send_ahead,
            },
            client: ClientApiV1 {
                struct_size: size_of::<ClientApiV1>() as u32,
                version: CLIENT_INTERFACE_VERSION,
                context: null_mut(),
                set: extensions::client_set,
                clear: extensions::client_clear,
            },
            menus: MenusApiV1 {
                struct_size: size_of::<MenusApiV1>() as u32,
                version: MENUS_INTERFACE_VERSION,
                context: null_mut(),
                set_items: extensions::set_menu_items,
                set_handler: extensions::set_menu_handler,
            },
            expressions: ExpressionsApiV1 {
                struct_size: size_of::<ExpressionsApiV1>() as u32,
                version: EXPRESSIONS_INTERFACE_VERSION,
                context: null_mut(),
                set_rules: extensions::expressions_set_rules,
                react: extensions::expressions_react,
                favorites: extensions::expressions_favorites,
                server: extensions::expressions_server,
            },
            chat: ChatApiV1 {
                struct_size: size_of::<ChatApiV1>() as u32,
                version: CHAT_INTERFACE_VERSION,
                context: null_mut(),
                edit_message: extensions::chat_edit_message,
                jump: extensions::chat_jump,
                history: extensions::chat_history,
                search: extensions::chat_search,
                show_local: extensions::chat_show_local,
                update_local: extensions::chat_update_local,
                hide_local: extensions::chat_hide_local,
            },
            render: RenderApiV1 {
                struct_size: size_of::<RenderApiV1>() as u32,
                version: RENDER_INTERFACE_VERSION,
                context: null_mut(),
                set_renderer: extensions::set_renderer,
                refresh: extensions::refresh_render,
            },
            theme: ThemeApiV1 {
                struct_size: size_of::<ThemeApiV1>() as u32,
                version: THEME_INTERFACE_VERSION,
                context: null_mut(),
                read: theme::read,
                select: theme::select,
                color: theme::color,
                set_layer: theme::set_layer,
            },
            events: EventsApiV1 {
                struct_size: size_of::<EventsApiV1>() as u32,
                version: EVENTS_INTERFACE_VERSION,
                context: null_mut(),
                subscribe: extensions::subscribe_events,
                notify: extensions::notify,
                lookup: extensions::lookup_named,
                list: extensions::list_named,
                set_notification_rules: extensions::set_notification_rules,
            },
            commands: CommandsApiV1 {
                struct_size: size_of::<CommandsApiV1>() as u32,
                version: COMMANDS_INTERFACE_VERSION,
                context: null_mut(),
                set: extensions::set_commands,
            },
            header: HeaderApiV1 {
                struct_size: size_of::<HeaderApiV1>() as u32,
                version: HEADER_INTERFACE_VERSION,
                context: null_mut(),
                set_decorator: extensions::set_decorator,
                refresh: extensions::refresh_header,
            },
            profiles: ProfilesApiV1 {
                struct_size: size_of::<ProfilesApiV1>() as u32,
                version: PROFILES_INTERFACE_VERSION,
                context: null_mut(),
                set_hook: extensions::set_profile_hook,
                get: extensions::get_profile,
            },
            navigation: NavigationApiV1 {
                struct_size: size_of::<NavigationApiV1>() as u32,
                version: NAVIGATION_INTERFACE_VERSION,
                context: null_mut(),
                current: extensions::navigation_current,
                watch: extensions::navigation_watch,
                set_start_channel: extensions::navigation_set_start_channel,
            },
            presence: PresenceApiV1 {
                struct_size: size_of::<PresenceApiV1>() as u32,
                version: PRESENCE_INTERFACE_VERSION,
                context: null_mut(),
                set_hook: extensions::set_presence_hook,
                refresh: extensions::refresh_presence,
                get: extensions::get_presence,
            },
            uploads: UploadsApiV1 {
                struct_size: size_of::<UploadsApiV1>() as u32,
                version: UPLOADS_INTERFACE_VERSION,
                context: null_mut(),
                set_hook: uploads::set_hook,
            },
            sound: SoundApiV1 {
                struct_size: size_of::<SoundApiV1>() as u32,
                version: SOUND_INTERFACE_VERSION,
                context: null_mut(),
                play: extensions::play_sound,
                stop: extensions::stop_sounds,
                add_key_sound: extensions::add_key_sound,
                clear_key_sounds: extensions::clear_key_sounds,
            },
            channels: ChannelsApiV1 {
                struct_size: size_of::<ChannelsApiV1>() as u32,
                version: CHANNELS_INTERFACE_VERSION,
                context: null_mut(),
                guild: extensions::channels_guild,
                member: extensions::channels_member,
                guilds: extensions::channels_guilds,
                channel: extensions::channels_channel,
            },
            actions: ActionsApiV1 {
                struct_size: size_of::<ActionsApiV1>() as u32,
                version: ACTIONS_INTERFACE_VERSION,
                context: null_mut(),
                post: actions::post,
                pin: actions::pin,
                members: actions::members,
                friend_invites: actions::friend_invites,
                now_playing: actions::now_playing,
                request: actions::request,
            },
            audio: AudioApiV1 {
                struct_size: size_of::<AudioApiV1>() as u32,
                version: AUDIO_INTERFACE_VERSION,
                context: null_mut(),
                set_sound: audio::set_sound,
                choose_file: audio::choose_file,
                use_sound: audio::use_sound,
            },
            account: AccountApiV1 {
                struct_size: size_of::<AccountApiV1>() as u32,
                version: ACCOUNT_INTERFACE_VERSION,
                context: null_mut(),
                sessions: account::sessions,
            },
            member_list: MemberListApiV1 {
                struct_size: size_of::<MemberListApiV1>() as u32,
                version: MEMBER_LIST_INTERFACE_VERSION,
                context: null_mut(),
                set_decorator: extensions::set_member_decorator,
                refresh: extensions::refresh_member_list,
            },
            lists: ListsApiV1 {
                struct_size: size_of::<ListsApiV1>() as u32,
                version: LISTS_INTERFACE_VERSION,
                context: null_mut(),
                set_channel_namer: extensions::set_channel_namer,
                refresh: extensions::refresh_lists,
            },
            overlay: OverlayApiV1 {
                struct_size: size_of::<OverlayApiV1>() as u32,
                version: OVERLAY_INTERFACE_VERSION,
                context: null_mut(),
                show: extensions::overlay_show,
                draw: extensions::overlay_draw,
                hide: extensions::overlay_hide,
                add_image: extensions::overlay_add_image,
                remove_image: extensions::overlay_remove_image,
                set_handler: extensions::overlay_set_handler,
                window: extensions::overlay_window,
            },
            shortcuts: ShortcutsApiV1 {
                struct_size: size_of::<ShortcutsApiV1>() as u32,
                version: SHORTCUTS_INTERFACE_VERSION,
                context: null_mut(),
                set: extensions::shortcuts_set,
                set_handler: extensions::shortcuts_set_handler,
            },
            composer: ComposerApiV1 {
                struct_size: size_of::<ComposerApiV1>() as u32,
                version: COMPOSER_INTERFACE_VERSION,
                context: null_mut(),
                set_handler: extensions::composer_set_handler,
                set_keys: extensions::composer_set_keys,
                edit: extensions::composer_edit,
                read: extensions::composer_read,
            },
            settings_page: Arc::default(),
            scheduler,
            store,
            granted: OnceLock::new(),
            clicked: Arc::default(),
            dialogs: AtomicUsize::new(0),
        });
        let raw = context.as_mut_ptr();
        let pointer = raw.cast::<c_void>();
        // SAFETY: `raw` is a fresh `Box::into_raw` allocation not yet exposed
        // to any other thread or plugin. Writing self-pointers through raw
        // field pointers preserves provenance without creating an aliasing
        // `&mut PluginContext` reference.
        unsafe {
            (&raw mut (*raw).window.context).write(pointer);
            (&raw mut (*raw).settings.context).write(pointer);
            (&raw mut (*raw).features.context).write(pointer);
            (&raw mut (*raw).tasks.context).write(pointer);
            (&raw mut (*raw).storage.context).write(pointer);
            (&raw mut (*raw).secrets.context).write(pointer);
            (&raw mut (*raw).messaging.context).write(pointer);
            (&raw mut (*raw).translation.context).write(pointer);
            (&raw mut (*raw).quests.context).write(pointer);
            (&raw mut (*raw).spotify.context).write(pointer);
            (&raw mut (*raw).blocked_messages.context).write(pointer);
            (&raw mut (*raw).net.context).write(pointer);
            (&raw mut (*raw).desktop.context).write(pointer);
            (&raw mut (*raw).devices.context).write(pointer);
            (&raw mut (*raw).requests.context).write(pointer);
            (&raw mut (*raw).send.context).write(pointer);
            (&raw mut (*raw).client.context).write(pointer);
            (&raw mut (*raw).expressions.context).write(pointer);
            (&raw mut (*raw).render.context).write(pointer);
            (&raw mut (*raw).theme.context).write(pointer);
            (&raw mut (*raw).menus.context).write(pointer);
            (&raw mut (*raw).events.context).write(pointer);
            (&raw mut (*raw).commands.context).write(pointer);
            (&raw mut (*raw).header.context).write(pointer);
            (&raw mut (*raw).profiles.context).write(pointer);
            (&raw mut (*raw).navigation.context).write(pointer);
            (&raw mut (*raw).presence.context).write(pointer);
            (&raw mut (*raw).sound.context).write(pointer);
            (&raw mut (*raw).channels.context).write(pointer);
            (&raw mut (*raw).uploads.context).write(pointer);
            (&raw mut (*raw).chat.context).write(pointer);
            (&raw mut (*raw).actions.context).write(pointer);
            (&raw mut (*raw).audio.context).write(pointer);
            (&raw mut (*raw).account.context).write(pointer);
            (&raw mut (*raw).member_list.context).write(pointer);
            (&raw mut (*raw).lists.context).write(pointer);
            (&raw mut (*raw).overlay.context).write(pointer);
            (&raw mut (*raw).shortcuts.context).write(pointer);
            (&raw mut (*raw).composer.context).write(pointer);
        }

        let api = RawBox::new(HostApiV1 {
            struct_size: size_of::<HostApiV1>() as u32,
            abi_version: ABI_VERSION,
            context: pointer,
            log: host_log,
            data_dir: host_data_dir,
            get_interface: host_get_interface,
        });
        (context, api)
    }
}

/// Runs serialized plugin lifecycle calls (`query`, `init`, `start`, `stop`,
/// `destroy`) for a single plugin generation on its own dedicated thread with
/// a bounded wait. Giving each generation its own thread preserves thread
/// affinity for `!Send` or Win32 thread-affine plugin state even if another
/// plugin hangs and times out.
struct LifecycleRunner {
    name: String,
    sender: Option<mpsc::Sender<Box<dyn FnOnce() + Send>>>,
    handle: Option<thread::JoinHandle<()>>,
    detached: bool,
}

impl LifecycleRunner {
    fn new(plugin_id: &str) -> Self {
        Self {
            name: format!("protoncord-plugin-{plugin_id}"),
            sender: None,
            handle: None,
            detached: false,
        }
    }

    fn ensure_worker(&mut self) -> Result<&mpsc::Sender<Box<dyn FnOnce() + Send>>, ()> {
        if self.detached {
            return Err(());
        }
        if self.sender.is_none() {
            let (tx, rx) = mpsc::channel::<Box<dyn FnOnce() + Send>>();
            let handle = thread::Builder::new()
                .name(self.name.clone())
                .stack_size(256 * 1024)
                .spawn(move || {
                    while let Ok(job) = rx.recv() {
                        job();
                    }
                })
                .map_err(|_| ())?;
            self.sender = Some(tx);
            self.handle = Some(handle);
        }
        Ok(self.sender.as_ref().expect("worker initialized above"))
    }

    fn run<T: Send + 'static>(
        &mut self,
        timeout: Duration,
        work: impl FnOnce() -> T + Send + 'static,
    ) -> Result<T, ()> {
        let (done_tx, done_rx) = mpsc::sync_channel(1);
        let job: Box<dyn FnOnce() + Send> = Box::new(move || {
            let result = work();
            let _ = done_tx.send(result);
        });
        let sent = self
            .ensure_worker()
            .and_then(|sender| sender.send(job).map_err(|_| ()));
        if sent.is_err() {
            self.sender = None;
            self.handle = None;
            self.detached = true;
            return Err(());
        }
        match done_rx.recv_timeout(timeout) {
            Ok(result) => Ok(result),
            Err(_) => {
                // Detach this hung generation's lifecycle thread so dropping
                // the runner never blocks.
                self.sender = None;
                self.handle = None;
                self.detached = true;
                Err(())
            }
        }
    }

    /// Closes the worker channel and waits up to `timeout` for actual OS
    /// thread termination (including TLS destructors and `DLL_THREAD_DETACH`).
    /// If the thread does not exit within `timeout`, detaches it and returns
    /// `Err(())` so the caller pins the DLL and host allocations.
    fn shutdown_and_join(&mut self, timeout: Duration) -> Result<(), ()> {
        if self.detached {
            return Err(());
        }
        drop(self.sender.take());
        let Some(handle) = self.handle.take() else {
            return Ok(());
        };
        let wait_ms = timeout.as_millis().min(u32::MAX as u128) as u32;
        // SAFETY: `handle.as_raw_handle()` is a live Win32 thread handle owned
        // by `handle` for the duration of `WaitForSingleObject`.
        let wait = unsafe { WaitForSingleObject(handle.as_raw_handle() as HANDLE, wait_ms) };
        if wait == WAIT_OBJECT_0 {
            let _ = handle.join();
            Ok(())
        } else {
            // Thread stalled in TLS/thread detach; detach without joining.
            self.detached = true;
            drop(handle);
            Err(())
        }
    }
}

impl Drop for LifecycleRunner {
    fn drop(&mut self) {
        // Implicit drop NEVER blocks on `join`: fault paths and unwinds simply
        // close the channel and detach the thread. Clean teardown calls
        // `shutdown_and_join` with a bounded timeout beforehand.
        drop(self.sender.take());
        drop(self.handle.take());
    }
}

struct Loaded {
    id: String,
    directory: PathBuf,
    /// The manifest and DLL fingerprint it was loaded from.
    stamp: u64,
    /// Its private copy of the plugin's DLLs.
    copy: PathBuf,
    /// Whether `copy` is a shared content-addressed cache folder that stays on
    /// disk across reloads/restarts so Windows Defender and NTFS ACLs stay warm.
    cached_copy: bool,
    /// Full path of the shadow DLL loaded for this generation.
    library_path: PathBuf,
    module: HMODULE,
    context: RawBox<PluginContext>,
    api: RawBox<HostApiV1>,
    lifecycle: LifecycleRunner,
    instance: *mut c_void,
    descriptor: *const PluginDescriptorV1,
}

// SAFETY: a loaded plugin is owned exclusively by the manager owner thread.
unsafe impl Send for Loaded {}

/// A plugin that failed to drain, failed `stop`, or hung a lifecycle call.
/// Keeping the module, instance, context, and API table alive prevents any
/// stuck thread from jumping into unmapped code or freed host state. Even if
/// the manager drops unexpectedly, `RawBox` does not free on `Drop`.
struct Pinned {
    reason: String,
    _module: HMODULE,
    _copy: PathBuf,
    _context: Option<RawBox<PluginContext>>,
    _api: Option<RawBox<HostApiV1>>,
    _instance: *mut c_void,
}

// SAFETY: pinned resources are retained for the process lifetime by the
// manager owner thread and never dereferenced again by the manager.
unsafe impl Send for Pinned {}

enum LoadError {
    Failed(String),
    Faulted(Pinned),
}

enum UnloadOutcome {
    /// The plugin's process has ended and the host is done with everything
    /// it asked for.
    Unmapped,
    /// The process has ended, but the host is still in the middle of a call
    /// it made, so what was lent to the plugin must be kept.
    StillMapped(HMODULE),
    /// The off-manager unload thread did not finish within the timeout.
    TimedOut,
}

// SAFETY: `HMODULE` is an opaque Win32 module handle safe to move across threads.
unsafe impl Send for UnloadOutcome {}

type LoadLibraryFn = fn(&Code) -> io::Result<HMODULE>;
type ResolveQueryFn = fn(HMODULE) -> Option<usize>;
type UnloadModuleFn = fn(HMODULE, &Path) -> UnloadOutcome;

struct Manager {
    paths: Paths,
    window: HWND,
    logger: Arc<Logger>,
    loaded: Vec<Loaded>,
    pinned: BTreeMap<String, Pinned>,
    /// Plugins whose process ended on its own, with what they were loaded
    /// from and why: each stays off until it changes or is turned off and on.
    ended: BTreeMap<String, (u64, String)>,
    /// Plugins that did not start, with what they were loaded from: each is
    /// tried a few more times, further and further apart, and then stays
    /// off until it changes or is turned off and on.
    failed_starts: BTreeMap<String, FailedStart>,
    last_reports: Vec<PluginReport>,
    drain_timeout: Duration,
    lifecycle_timeout: Duration,
    /// Set once a loader call (`LoadLibraryExW` / `GetProcAddress` /
    /// `FreeLibrary`) or a real module's lifecycle/unload thread exit times out
    /// (which may indicate a stalled `DllMain` holding the process-wide Windows
    /// loader lock). While set, further `LoadLibraryExW` and `FreeLibrary`
    /// calls are suspended until restart so the manager owner thread never
    /// blocks indefinitely.
    loader_degraded: Option<String>,
    /// Whether the most recent `reconcile` failed to scan the plugins folder,
    /// signaling the owner loop to schedule a backoff retry.
    last_scan_failed: bool,
    /// The renamed plugins whose old data could not be moved: tried again at
    /// the next start, not at every scan, which would stop the plugin each time.
    takeover_failed: BTreeSet<String>,
    load_library_fn: LoadLibraryFn,
    resolve_query_fn: ResolveQueryFn,
    unload_module_fn: UnloadModuleFn,
    #[cfg(test)]
    approve_fixtures: bool,
}

// SAFETY: the HWND is an opaque handle; everything else is Send.
unsafe impl Send for Manager {}

/// Coalesced wakeup signal for the dedicated manager owner thread.
struct ReconcileSignal {
    state: Mutex<SignalState>,
    ready: Condvar,
}

struct SignalState {
    pending: bool,
    shutdown: bool,
}

impl ReconcileSignal {
    fn new(initial_pending: bool) -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(SignalState {
                pending: initial_pending,
                shutdown: false,
            }),
            ready: Condvar::new(),
        })
    }

    fn trigger(&self) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.pending = true;
        self.ready.notify_one();
    }

    /// Waits until reconciliation is requested. Returns `false` if shut down.
    #[cfg_attr(not(test), allow(dead_code))]
    fn wait_next(&self) -> bool {
        self.wait_next_or_timeout(None)
    }

    /// Waits until reconciliation is requested or `timeout` elapses (used for
    /// scan-error backoff retries). Returns `false` if shut down.
    fn wait_next_or_timeout(&self, timeout: Option<Duration>) -> bool {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let deadline = timeout.map(|duration| std::time::Instant::now() + duration);
        while !state.pending && !state.shutdown {
            match deadline {
                None => {
                    state = self
                        .ready
                        .wait(state)
                        .unwrap_or_else(PoisonError::into_inner);
                }
                Some(deadline) => {
                    let Some(remaining) =
                        deadline.checked_duration_since(std::time::Instant::now())
                    else {
                        return !state.shutdown;
                    };
                    let (guard, result) = self
                        .ready
                        .wait_timeout(state, remaining)
                        .unwrap_or_else(PoisonError::into_inner);
                    state = guard;
                    if state.shutdown {
                        return false;
                    }
                    if result.timed_out() && !state.pending {
                        return true;
                    }
                }
            }
        }
        if state.shutdown {
            return false;
        }
        state.pending = false;
        true
    }

    fn is_shutdown(&self) -> bool {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .shutdown
    }

    /// Waits up to `duration` for shutdown. Returns `true` if shut down.
    fn wait_shutdown(&self, duration: Duration) -> bool {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let deadline = std::time::Instant::now() + duration;
        while !state.shutdown {
            let Some(remaining) = deadline.checked_duration_since(std::time::Instant::now()) else {
                return false;
            };
            let (guard, result) = self
                .ready
                .wait_timeout(state, remaining)
                .unwrap_or_else(PoisonError::into_inner);
            state = guard;
            if state.shutdown {
                return true;
            }
            if result.timed_out() {
                return false;
            }
        }
        true
    }

    #[cfg(test)]
    fn shutdown(&self) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.shutdown = true;
        self.ready.notify_all();
    }
}

/// Reads the Win32 volume + file-index identity from an already-open directory
/// handle.
fn handle_identity(handle: HANDLE) -> io::Result<(u32, u32, u32)> {
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: `handle` is a live directory handle and `info` is writable.
    let ok = unsafe { GetFileInformationByHandle(handle, &mut info) };
    if ok == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok((
            info.dwVolumeSerialNumber,
            info.nFileIndexHigh,
            info.nFileIndexLow,
        ))
    }
}

/// Returns the stable Win32 volume + file-index identity of `path` so the
/// watcher can detect when the plugins directory is renamed and recreated.
fn dir_identity(path: &Path) -> io::Result<(u32, u32, u32)> {
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    // SAFETY: metadata-only open on a NUL-terminated path; handle closed below.
    let handle = unsafe {
        CreateFileW(
            wide.as_ptr(),
            0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            null(),
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS,
            null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE || handle.is_null() {
        return Err(io::Error::last_os_error());
    }
    let result = handle_identity(handle);
    // SAFETY: closes the handle just opened.
    unsafe { CloseHandle(handle) };
    result
}

/// What starting a plugin's code takes.
struct Code {
    id: String,
    /// The private copy of the plugin's DLL.
    library: PathBuf,
    /// The plugin's own folder: the one place on the PC it may write.
    data: PathBuf,
    runner: PathBuf,
    /// Phoenix's UI thread, which a plugin is never allowed to hold up.
    ui_thread: u32,
    /// The environment variables the user approved it to be started with.
    environment: Vec<(String, std::ffi::OsString)>,
}

/// The plugin processes that are running, by the pointer the manager holds
/// each one as. Its "module" is that process: no plugin's code is ever
/// loaded into the host.
static SANDBOXES: Mutex<BTreeSet<usize>> = Mutex::new(BTreeSet::new());
/// A plugin that did not start.
struct FailedStart {
    /// What it was loaded from: a change to it is a new plugin to try.
    stamp: u64,
    /// What its card says.
    error: String,
    tries: u32,
    /// When it may be tried again, while tries are left.
    again: Instant,
}

impl FailedStart {
    /// Whether it is to be started again now.
    fn due(&self, now: Instant) -> bool {
        self.tries < START_TRIES && now >= self.again
    }
}

/// How often a plugin that does not start is started, in all.
const START_TRIES: u32 = 3;
/// How long after the first failure the second try waits; each later one
/// waits twice as long as the one before.
const START_RETRY: Duration = Duration::from_secs(1);

/// Wakes the manager when a plugin's process has ended.
static RECONCILE: Mutex<Option<Arc<ReconcileSignal>>> = Mutex::new(None);
/// The folder that holds every plugin's data folder, and the host's own.
static DATA: Mutex<Option<PathBuf>> = Mutex::new(None);

thread_local! {
    /// The plugin process this lifecycle thread is about to ask what it is.
    static QUERIED: Cell<HMODULE> = const { Cell::new(null_mut()) };
    /// Why the last plugin asked on this lifecycle thread did not describe itself.
    static QUERY_FAILED: RefCell<Option<String>> = const { RefCell::new(None) };
}

/// The plugin process behind `module`, if it is one.
fn sandbox(module: HMODULE) -> Option<Sandbox> {
    let known = SANDBOXES
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .contains(&(module as usize));
    // SAFETY: the pointer came from `Sandbox::into_raw` and is released
    // only by `unload_module_sync`, which forgets it first.
    known.then(|| unsafe { Sandbox::borrow_raw(module) }).flatten()
}

/// Starts the plugin's process and loads its DLL there. The process can
/// read the DLL's copy, change the plugin's own data folder, and reach
/// nothing else but the host, through the plugin API.
fn load_library_sync(code: &Code) -> io::Result<HMODULE> {
    let storage = code.data.join("storage");
    fs::create_dir_all(&storage)?;
    let copy = code.library.parent().unwrap_or(&code.library);
    let started = Sandbox::start(Options {
        runner: &code.runner,
        library: &code.library,
        container: &grants::container_name(&code.id),
        readable: &[copy],
        writable: &[&code.data],
        // What the host stores for the plugin is the host's to write.
        private: &[&storage],
        environment: &code.environment,
        ui_thread: code.ui_thread,
        memory: PLUGIN_MEMORY,
        patience: LIFECYCLE_LIMIT,
        on_exit: Box::new(|| {
            if let Some(signal) = RECONCILE.lock().unwrap_or_else(PoisonError::into_inner).as_ref() {
                signal.trigger();
            }
        }),
    })
    .map_err(io::Error::other)?;
    let module: HMODULE = started.into_raw();
    SANDBOXES
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .insert(module as usize);
    Ok(module)
}

/// Ends the plugin's process. Unlike a DLL in the host, it can always be
/// ended, whatever it is doing.
fn unload_module_sync(module: HMODULE, _: &Path) -> UnloadOutcome {
    let known = SANDBOXES
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .remove(&(module as usize));
    // SAFETY: the pointer came from `Sandbox::into_raw` and, now forgotten,
    // is not used again.
    if known && !unsafe { Sandbox::release_raw(module) } {
        return UnloadOutcome::StillMapped(module);
    }
    UnloadOutcome::Unmapped
}

/// Which host call a failed `init` or `start` passed on the answer of, as
/// the end of its error: the last call on the lifecycle thread that did not
/// answer `PC_OK`, when the plugin failed with what it answered.
fn refused_by(status: Status, refusal: Option<generation::Refusal>) -> String {
    match refusal {
        Some(refusal) if refusal.status == status => format!(" (refused by {refusal})"),
        _ => String::new(),
    }
}

/// What went wrong when the plugin `id` answered `step` with `status`: in
/// words where it will not run without what this Discord build lacks.
fn failed(id: &str, step: &str, status: Status, refusal: Option<generation::Refusal>) -> String {
    let missing = features::missing(id);
    if status == UNSUPPORTED && !missing.is_empty() {
        return format!("{NOT_HERE}{}", missing.join(", "));
    }
    format!("{step} failed with status {status}{}", refused_by(status, refusal))
}

/// How the error of a plugin starts that cannot run on this Discord build:
/// what it needs follows. It is not the plugin's fault, nor the user's.
const NOT_HERE: &str = "Not available on this Discord build: ";

/// What the error of a plugin says it needs and this Discord build lacks.
pub(crate) fn not_here(error: &str) -> Option<&str> {
    error.strip_prefix(NOT_HERE)
}

/// `error`, with why the plugin's process ended if that is what happened.
fn why(module: HMODULE, error: String) -> String {
    match sandbox(module).and_then(|sandbox| sandbox.exit_reason()) {
        Some(reason) => format!("{error}: {reason}"),
        None => error,
    }
}

/// Ends the plugin's process while the manager still holds it, so that
/// every call waiting on it returns.
fn end_module(module: HMODULE, reason: &str) -> bool {
    sandbox(module).map(|sandbox| sandbox.kill(reason)).is_some()
}

fn resolve_query_sync(module: HMODULE) -> Option<usize> {
    QUERIED.set(module);
    Some(sandbox_query as QueryV1 as usize)
}

/// Asks the plugin process this thread just resolved what it is.
unsafe extern "C" fn sandbox_query(host_abi: u32) -> *const PluginDescriptorV1 {
    let Some(sandbox) = sandbox(QUERIED.replace(null_mut())) else {
        return null();
    };
    match sandbox.describe(host_abi) {
        Ok(descriptor) => descriptor,
        Err(error) => {
            QUERY_FAILED.with(|slot| *slot.borrow_mut() = Some(error));
            null()
        }
    }
}

/// Runs `unload_fn` on a dedicated short-lived thread with a bounded timeout
/// covering both the call and actual OS thread exit (TLS destructors /
/// `DLL_THREAD_DETACH`) so a stalled `DllMain` or process-wide Windows loader
/// lock cannot block the manager owner thread indefinitely.
fn unload_module_bounded(
    unload_fn: UnloadModuleFn,
    module: HMODULE,
    library_path: &Path,
    timeout: Duration,
) -> UnloadOutcome {
    if module.is_null() {
        return UnloadOutcome::Unmapped;
    }
    let deadline = std::time::Instant::now() + timeout;
    let module_addr = module as usize;
    let owned_path = library_path.to_owned();
    let (tx, rx) = mpsc::sync_channel::<UnloadOutcome>(1);
    let Ok(handle) = thread::Builder::new()
        .name("protoncord-plugin-unload".into())
        .stack_size(256 * 1024)
        .spawn(move || {
            let outcome = unload_fn(module_addr as HMODULE, &owned_path);
            let _ = tx.send(outcome);
        })
    else {
        return UnloadOutcome::StillMapped(module);
    };
    let outcome = match rx.recv_timeout(timeout) {
        Ok(outcome) => outcome,
        Err(_) => {
            // Detach stalled unload thread without joining.
            drop(handle);
            return UnloadOutcome::TimedOut;
        }
    };
    // Also bound actual OS thread exit (TLS destructors / `DLL_THREAD_DETACH`)
    // against the same deadline before calling `join()`.
    let remaining_ms = deadline
        .checked_duration_since(std::time::Instant::now())
        .map_or(0, |d| d.as_millis().min(u32::MAX as u128) as u32);
    // SAFETY: `handle.as_raw_handle()` is a live Win32 thread handle owned by
    // `handle` for the duration of `WaitForSingleObject`.
    let wait = unsafe { WaitForSingleObject(handle.as_raw_handle() as HANDLE, remaining_ms) };
    if wait == WAIT_OBJECT_0 {
        let _ = handle.join();
        outcome
    } else {
        // Thread stalled on exit after publishing its outcome; detach without
        // joining and report timeout so the caller pins and enters degraded mode.
        drop(handle);
        UnloadOutcome::TimedOut
    }
}

enum WatchWait {
    Changed,
    ChangedThenError(io::Error),
    Timeout,
    Error(io::Error),
}

/// Overlapped `ReadDirectoryChangesW` watcher that reads directory identity
/// and subscribes to changes through the **same** directory handle, eliminating
/// any TOCTOU window between identity probing and change registration.
///
/// Must be armed and awaited on the same thread (Windows cancels pending
/// overlapped I/O if its issuing thread exits).
struct ChangeNotification {
    dir_handle: HANDLE,
    event: HANDLE,
    identity: (u32, u32, u32),
    overlapped: Box<OVERLAPPED>,
    buffer: Box<[u8; 4096]>,
    pending: bool,
}

impl ChangeNotification {
    fn arm(root: &Path) -> io::Result<Self> {
        let wide: Vec<u16> = root.as_os_str().encode_wide().chain([0]).collect();
        // SAFETY: NUL-terminated path; opened with `FILE_LIST_DIRECTORY` and
        // `FILE_FLAG_OVERLAPPED` so identity and change notifications share
        // this exact handle.
        let dir_handle = unsafe {
            CreateFileW(
                wide.as_ptr(),
                FILE_LIST_DIRECTORY,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                null(),
                OPEN_EXISTING,
                FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OVERLAPPED,
                null_mut(),
            )
        };
        if dir_handle == INVALID_HANDLE_VALUE || dir_handle.is_null() {
            return Err(io::Error::last_os_error());
        }
        let identity = match handle_identity(dir_handle) {
            Ok(identity) => identity,
            Err(error) => {
                // SAFETY: closes handle opened above on error path.
                unsafe { CloseHandle(dir_handle) };
                return Err(error);
            }
        };
        // SAFETY: manual-reset, initially non-signaled event for overlapped I/O.
        let event = unsafe { CreateEventW(null(), 1, 0, null()) };
        if event.is_null() {
            let error = io::Error::last_os_error();
            // SAFETY: closes handle opened above on error path.
            unsafe { CloseHandle(dir_handle) };
            return Err(error);
        }
        let mut this = Self {
            dir_handle,
            event,
            identity,
            overlapped: Box::new(OVERLAPPED::default()),
            buffer: Box::new([0u8; 4096]),
            pending: false,
        };
        this.start_read()?;
        Ok(this)
    }

    fn start_read(&mut self) -> io::Result<()> {
        // SAFETY: `self.event` is a live manual-reset event handle.
        if unsafe { ResetEvent(self.event) } == 0 {
            return Err(io::Error::last_os_error());
        }
        *self.overlapped = OVERLAPPED::default();
        self.overlapped.hEvent = self.event;
        // SAFETY: `self.overlapped` and `self.buffer` are heap-pinned inside
        // `Box` and `Drop` cancels + waits for completion before freeing them.
        let ok = unsafe {
            ReadDirectoryChangesW(
                self.dir_handle,
                self.buffer.as_mut_ptr().cast(),
                self.buffer.len() as u32,
                1,
                FILE_NOTIFY_CHANGE_FILE_NAME
                    | FILE_NOTIFY_CHANGE_DIR_NAME
                    | FILE_NOTIFY_CHANGE_SIZE
                    | FILE_NOTIFY_CHANGE_LAST_WRITE,
                null_mut(),
                &mut *self.overlapped,
                None,
            )
        };
        if ok == 0 {
            Err(io::Error::last_os_error())
        } else {
            self.pending = true;
            Ok(())
        }
    }

    fn wait_event(&mut self, timeout_ms: u32) -> WatchWait {
        if !self.pending
            && let Err(error) = self.start_read()
        {
            return WatchWait::Error(error);
        }
        // SAFETY: `self.event` is a live event handle associated with the
        // pending `ReadDirectoryChangesW` operation.
        let wait = unsafe { WaitForSingleObject(self.event, timeout_ms) };
        if wait == WAIT_TIMEOUT {
            return WatchWait::Timeout;
        }
        if wait != WAIT_OBJECT_0 {
            return WatchWait::Error(io::Error::last_os_error());
        }
        let mut bytes_transferred = 0u32;
        // SAFETY: event signaled completion of `self.overlapped`.
        let ok = unsafe {
            GetOverlappedResult(
                self.dir_handle,
                &*self.overlapped,
                &mut bytes_transferred,
                0,
            )
        };
        self.pending = false;
        if ok == 0 {
            return WatchWait::Error(io::Error::last_os_error());
        }
        match self.start_read() {
            Ok(()) => WatchWait::Changed,
            Err(error) => WatchWait::ChangedThenError(error),
        }
    }
}

impl Drop for ChangeNotification {
    fn drop(&mut self) {
        if self.pending {
            // SAFETY: cancel any in-flight `ReadDirectoryChangesW` and wait
            // until the kernel releases `self.overlapped` and `self.buffer`
            // before dropping them.
            unsafe {
                CancelIoEx(self.dir_handle, &*self.overlapped);
                let mut bytes_transferred = 0u32;
                GetOverlappedResult(
                    self.dir_handle,
                    &*self.overlapped,
                    &mut bytes_transferred,
                    1,
                );
            }
            self.pending = false;
        }
        // SAFETY: handles opened in `arm` and no overlapped I/O remains.
        unsafe {
            CloseHandle(self.event);
            CloseHandle(self.dir_handle);
        }
    }
}

fn run_owner_loop(
    manager: &mut Manager,
    signal: &ReconcileSignal,
    base_retry: Duration,
    max_retry: Duration,
    mut on_reports: impl FnMut(Vec<PluginReport>),
) {
    let mut retry_delay: Option<Duration> = None;
    while signal.wait_next_or_timeout(retry_delay) {
        let reports = manager.reconcile();
        if manager.last_scan_failed {
            retry_delay = Some(match retry_delay {
                None => base_retry,
                Some(prev) => prev.saturating_mul(2).min(max_retry),
            });
        } else {
            retry_delay = None;
        }
        on_reports(reports);
    }
}

/// Arms directory notifications on the watcher thread before initial loading,
/// starts the dedicated manager owner thread for initial and ongoing
/// reconciliation, and leaves the folder watcher running.
pub(crate) fn start(paths: Paths, window: HWND, logger: Arc<Logger>) -> io::Result<()> {
    fs::create_dir_all(&paths.plugins)?;
    fs::create_dir_all(&paths.data)?;
    let cleanup_shadow = paths.shadow.clone();
    let _ = thread::Builder::new()
        .name("protoncord-shadow-cleanup".into())
        .stack_size(128 * 1024)
        .spawn(move || remove_stale_copies(&cleanup_shadow));

    let signal = ReconcileSignal::new(true);
    *RECONCILE.lock().unwrap_or_else(PoisonError::into_inner) = Some(Arc::clone(&signal));
    *DATA.lock().unwrap_or_else(PoisonError::into_inner) = Some(paths.data.clone());
    let watch_root = paths.plugins.clone();
    let watch_signal = Arc::clone(&signal);
    let watch_logger = Arc::clone(&logger);
    let (armed_tx, armed_rx) = mpsc::sync_channel::<()>(1);
    thread::Builder::new()
        .name("protoncord-plugins".into())
        .stack_size(128 * 1024)
        .spawn(move || {
            watch(watch_root, watch_signal, watch_logger, Some(armed_tx));
        })?;
    // Wait until the watcher thread has armed its overlapped
    // `ReadDirectoryChangesW` on itself BEFORE initial reconciliation runs so
    // files dropped during initial loading are never missed and the overlapped
    // I/O belongs to the long-lived watcher thread.
    let _ = armed_rx.recv();

    let mut manager = Manager::new(paths, window, logger);
    thread::Builder::new()
        .name("protoncord-plugin-manager".into())
        .stack_size(256 * 1024)
        .spawn(move || {
            run_owner_loop(
                &mut manager,
                &signal,
                SCAN_RETRY_BASE_DELAY,
                SCAN_RETRY_MAX_DELAY,
                |reports| {
                    settings::set_plugins(reports);
                    window::refresh();
                },
            );
        })?;
    Ok(())
}

/// Waits for changes in the plugins folder, then triggers reconciliation once
/// the folder settles. If directory notifications cannot be armed or fail,
/// falls back to bounded-backoff periodic polling and keeps retrying until
/// notifications recover so reconciliation never permanently stops.
fn watch(
    root: PathBuf,
    signal: Arc<ReconcileSignal>,
    logger: Arc<Logger>,
    armed_tx: Option<mpsc::SyncSender<()>>,
) {
    watch_with_config(
        root,
        signal,
        logger,
        WATCHER_HEALTH_CHECK_MS,
        WATCHER_REARM_BASE_DELAY,
        WATCHER_REARM_MAX_DELAY,
        armed_tx,
    );
}

fn watch_with_config(
    root: PathBuf,
    signal: Arc<ReconcileSignal>,
    logger: Arc<Logger>,
    wait_ms: u32,
    base_delay: Duration,
    max_delay: Duration,
    armed_tx: Option<mpsc::SyncSender<()>>,
) {
    let mut notification = match ChangeNotification::arm(&root) {
        Ok(handle) => Some(handle),
        Err(error) => {
            logger.line(
                "plugins",
                "ERROR",
                &format!("cannot watch {}: {error}", root.display()),
            );
            None
        }
    };
    if let Some(tx) = armed_tx {
        let _ = tx.send(());
    }

    let mut backoff = base_delay;
    while !signal.is_shutdown() {
        let Some(active) = notification.as_mut() else {
            if signal.wait_shutdown(backoff) {
                return;
            }
            match ChangeNotification::arm(&root) {
                Ok(handle) => {
                    logger.line(
                        "plugins",
                        "INFO",
                        &format!("re-armed plugins watcher for {}", root.display()),
                    );
                    backoff = base_delay;
                    notification = Some(handle);
                    signal.trigger();
                }
                Err(error) => {
                    logger.line(
                        "plugins",
                        "ERROR",
                        &format!(
                            "cannot re-arm watcher for {} (retrying in {} ms): {error}",
                            root.display(),
                            backoff.as_millis()
                        ),
                    );
                    backoff = backoff.saturating_mul(2).min(max_delay);
                    // Keep reconciling via degraded polling while notifications
                    // are unavailable.
                    signal.trigger();
                }
            }
            continue;
        };

        match active.wait_event(wait_ms) {
            WatchWait::Timeout => {
                // Periodically verify the watched directory was not renamed or
                // replaced (on Windows the open directory handle stays attached
                // to the renamed directory and never signals for the
                // replacement).
                if dir_identity(&root).ok() != Some(active.identity) {
                    logger.line(
                        "plugins",
                        "WARN",
                        &format!(
                            "watched directory {} changed identity or disappeared; re-arming",
                            root.display()
                        ),
                    );
                    notification = None;
                    signal.trigger();
                }
                continue;
            }
            WatchWait::Error(error) => {
                logger.line(
                    "plugins",
                    "ERROR",
                    &format!("plugins watcher read failed: {error}"),
                );
                notification = None;
                signal.trigger();
                continue;
            }
            WatchWait::ChangedThenError(error) => {
                logger.line(
                    "plugins",
                    "ERROR",
                    &format!("plugins watcher re-arm failed after event: {error}"),
                );
                notification = None;
                // Trigger reconciliation for the change that already arrived so
                // it is never dropped while the watcher recovers.
                signal.trigger();
                continue;
            }
            WatchWait::Changed => {}
        }

        // Wait for rapid writes (e.g. copying a DLL + manifest) to settle,
        // capped at `MAX_SETTLE` so continuous writes cannot starve reload.
        let settle_deadline = std::time::Instant::now() + MAX_SETTLE;
        loop {
            let Some(remaining) = settle_deadline.checked_duration_since(std::time::Instant::now())
            else {
                break;
            };
            let slice = SETTLE.min(remaining);
            if slice.is_zero() {
                break;
            }
            let Some(active) = notification.as_mut() else {
                break;
            };
            match active.wait_event(slice.as_millis().max(1) as u32) {
                WatchWait::Timeout => break,
                WatchWait::Changed => {}
                WatchWait::ChangedThenError(error) | WatchWait::Error(error) => {
                    logger.line(
                        "plugins",
                        "ERROR",
                        &format!("plugins watcher failed during settle: {error}"),
                    );
                    notification = None;
                    break;
                }
            }
        }
        // Also check identity right after a burst in case the directory was
        // replaced during the signaled event.
        if notification
            .as_ref()
            .is_some_and(|active| dir_identity(&root).ok() != Some(active.identity))
        {
            notification = None;
        }
        signal.trigger();
    }
}

impl Manager {
    fn new(paths: Paths, window: HWND, logger: Arc<Logger>) -> Self {
        Self {
            paths,
            window,
            logger,
            loaded: Vec::new(),
            pinned: BTreeMap::new(),
            ended: BTreeMap::new(),
            failed_starts: BTreeMap::new(),
            last_reports: Vec::new(),
            drain_timeout: DRAIN_TIMEOUT,
            lifecycle_timeout: LIFECYCLE_TIMEOUT,
            loader_degraded: None,
            last_scan_failed: false,
            takeover_failed: BTreeSet::new(),
            load_library_fn: load_library_sync,
            resolve_query_fn: resolve_query_sync,
            unload_module_fn: unload_module_sync,
            // Tests of loading and unloading are not about approval; the
            // ones that are put the real check back.
            #[cfg(test)]
            approve_fixtures: true,
        }
    }

    fn enter_loader_degraded(&mut self, reason: String) {
        if self.loader_degraded.is_none() {
            self.logger.line(
                "plugins",
                "ERROR",
                &format!(
                    "entering loader-degraded mode ({reason}); suspending further DLL loads/unloads until Phoenix restarts"
                ),
            );
            self.loader_degraded = Some(reason);
        }
    }

    /// Waits for what the host is doing for a plugin to finish. A plugin
    /// that keeps the host at it past the limit has its process ended, which
    /// ends whatever was waiting on it.
    fn drained(&self, context: &PluginContext, module: HMODULE) -> Result<(), generation::DrainTimeout> {
        let waited = context.generation.wait_drained(self.drain_timeout);
        if waited.is_err() && end_module(module, "it kept the host waiting and was stopped") {
            self.logger.line(&context.id, "WARN", "kept the host waiting; its process was ended");
            return context.generation.wait_drained(self.drain_timeout);
        }
        waited
    }

    /// Notes that the plugin `id`, loaded from `stamp`, did not start, and
    /// gives what its card says: the error, and after the last try how to
    /// have it tried again.
    fn failed_start(&mut self, id: &str, stamp: u64, error: String) -> String {
        let tries = self.failed_starts.get(id).filter(|failed| failed.stamp == stamp).map_or(0, |failed| failed.tries) + 1;
        let error = if tries >= START_TRIES {
            format!("{}. Turn it off and on to try again.", error.trim_end_matches('.'))
        } else {
            error
        };
        let again = Instant::now() + START_RETRY * 2u32.pow(tries.min(8));
        self.failed_starts.insert(id.to_owned(), FailedStart { stamp, error: error.clone(), tries, again });
        error
    }

    fn reconcile(&mut self) -> Vec<PluginReport> {
        let folders = match plugin_folders(&self.paths.plugins) {
            Ok(folders) => {
                self.last_scan_failed = false;
                folders
            }
            Err(error) => {
                // Preserve currently loaded plugins on a transient scan error
                // rather than treating unreadable directories as empty, and
                // signal the owner loop to schedule a backoff retry.
                self.last_scan_failed = true;
                self.logger.line(
                    "plugins",
                    "ERROR",
                    &format!(
                        "cannot scan {}: {error}; preserving loaded plugins and retrying",
                        self.paths.plugins.display()
                    ),
                );
                return self.last_reports.clone();
            }
        };
        struct PendingLoad {
            report_index: usize,
            directory: PathBuf,
            manifest: Manifest,
            allowed: Scopes,
            asked: Vec<grants::Permission>,
            decided: grants::Decided,
            stamp: u64,
        }
        // One parse per scan, including after a permission change. Keep
        // the sorted directory order even when reading manifests in parallel.
        let decisions = match grants::snapshot(&self.paths.data) {
            Ok(decisions) => decisions,
            // What was decided is lost, and trying again would not find it:
            // plugins ask again.
            Err(error) if error.kind() == io::ErrorKind::InvalidData => {
                self.logger.line("plugins", "ERROR", &format!("plugins ask for their permissions again: {error}"));
                grants::Snapshot::default()
            }
            // As when the folder cannot be read: nothing running is stopped
            // for want of an approval the user already gave.
            Err(error) => {
                self.last_scan_failed = true;
                self.logger.line("plugins", "ERROR", &format!("cannot read plugin permissions: {error}; preserving loaded plugins and retrying"));
                return self.last_reports.clone();
            }
        };
        #[cfg(test)]
        let approve_fixtures = self.approve_fixtures;
        let read_entry = |directory: &PathBuf| {
            read_manifest(directory).map(|manifest| {
                #[cfg(test)]
                if approve_fixtures {
                    return (manifest, grants::Decided::everything());
                }
                let decided = decisions.decided(&manifest.id);
                (manifest, decided)
            })
        };
        let workers = thread::available_parallelism().map_or(1, |n| n.get().min(8));
        let scanned = if folders.len() >= 8 && workers > 1 {
            thread::scope(|scope| {
                let tasks: Vec<_> = folders.chunks(folders.len().div_ceil(workers))
                    .map(|chunk| scope.spawn(|| chunk.iter().map(read_entry).collect::<Vec<_>>()))
                    .collect();
                tasks.into_iter().flat_map(|task| task.join().expect("manifest reader")).collect::<Vec<_>>()
            })
        } else {
            folders.iter().map(read_entry).collect()
        };
        let scanned: Vec<_> = folders.into_iter().zip(scanned).collect();
        let present: BTreeSet<String> =
            scanned.iter().filter_map(|(_, entry)| Some(entry.as_ref().ok()?.0.id.clone())).collect();
        let mut reports: Vec<PluginReport> = Vec::new();
        let mut decided_by_report: Vec<Option<grants::Decided>> = Vec::new();
        let mut pending: Vec<PendingLoad> = Vec::new();
        for (directory, entry) in scanned {
            let (manifest, decided) = match entry {
                Ok(parsed) => parsed,
                Err(error) => {
                    let folder = folder_name(&directory);
                    self.logger.line(&folder, "ERROR", &error);
                    reports.push(PluginReport::failed(&directory, folder, error));
                    decided_by_report.push(None);
                    continue;
                }
            };
            // Folders can have any name, so two can hold the same plugin.
            if reports.iter().any(|report| report.id == manifest.id) {
                let error = format!("another plugin folder already provides {}", manifest.id);
                self.logger.line(&folder_name(&directory), "ERROR", &error);
                reports.push(PluginReport::failed(&directory, manifest.id, error));
                decided_by_report.push(None);
                continue;
            }
            // A plugin renamed since: the folder of its old version is not
            // loaded beside the new one, which takes over what it had.
            if grants::renamed(&manifest.id).is_some_and(|now| present.contains(now)) {
                if let Some(index) = self.loaded.iter().position(|plugin| plugin.id == manifest.id) {
                    self.unload(index);
                }
                continue;
            }
            let decided = if self.take_over_former(&manifest.id) { grants::decided(&self.paths.data, &manifest.id) } else { decided };
            if let Some(pinned) = self.pinned.get(&manifest.id) {
                let mut report = PluginReport::from_manifest(&directory, &manifest, "faulted");
                report.error = Some(pinned.reason.clone());
                reports.push(report);
                decided_by_report.push(Some(decided));
                continue;
            }
            // A plugin whose process crashed or was ended for misbehaving.
            if let Some(index) = self.loaded.iter().position(|plugin| plugin.id == manifest.id)
                && let Some(reason) =
                    sandbox(self.loaded[index].module).and_then(|sandbox| sandbox.exit_reason())
            {
                let stamp = self.loaded[index].stamp;
                self.logger.line(&manifest.id, "ERROR", &format!("stopped: {reason}"));
                self.unload(index);
                if let Some(pinned) = self.pinned.get(&manifest.id) {
                    let mut report = PluginReport::from_manifest(&directory, &manifest, "faulted");
                    report.error = Some(pinned.reason.clone());
                    reports.push(report);
                    decided_by_report.push(Some(decided));
                    continue;
                }
                self.ended.insert(manifest.id.clone(), (stamp, reason));
            }
            // A plugin runs only once the user has switched it on with what
            // it asks for in front of them, and again when it asks for more.
            let asked = grants::describe(&manifest.permissions);
            if manifest.enabled && !decided.reviewed(&asked) {
                if let Some(index) = self.loaded.iter().position(|plugin| plugin.id == manifest.id) {
                    self.unload(index);
                }
                let mut report = match self.pinned.get(&manifest.id) {
                    Some(pinned) => {
                        let mut report = PluginReport::from_manifest(&directory, &manifest, "faulted");
                        report.error = Some(pinned.reason.clone());
                        report
                    }
                    None => PluginReport::from_manifest(&directory, &manifest, "needs approval"),
                };
                // Its switch shows off: switching it on is the approval.
                report.enabled = false;
                reports.push(report);
                decided_by_report.push(Some(decided));
                continue;
            }
            if manifest.enabled && crate::startup::selected().needs_restart(&manifest.capabilities)
            {
                let mut report =
                    PluginReport::from_manifest(&directory, &manifest, "restart required");
                report.error = Some("Restart Phoenix to finish enabling this plugin.".into());
                self.logger
                    .line(&manifest.id, "INFO", "restart required for native UI hooks");
                reports.push(report);
                decided_by_report.push(Some(decided));
                continue;
            }
            // It runs with the permissions the user left on, and what it
            // asked for while it ran that they left on: checked at each
            // use, so that changes without the plugin starting again.
            system::set_asked(&manifest.id, decided.extra());
            let allowed = decided.limit(&manifest.permissions);
            let stamp = manifest.enabled.then(|| fingerprint(&directory, &manifest, &allowed));
            if let Some(index) = self
                .loaded
                .iter()
                .position(|plugin| plugin.id == manifest.id)
                && (Some(self.loaded[index].stamp) != stamp
                    || self.loaded[index].directory != directory)
            {
                self.unload(index);
                if let Some(pinned) = self.pinned.get(&manifest.id) {
                    let mut report = PluginReport::from_manifest(&directory, &manifest, "faulted");
                    report.error = Some(pinned.reason.clone());
                    reports.push(report);
                    decided_by_report.push(Some(decided));
                    continue;
                }
            }
            let Some(stamp) = stamp else {
                self.ended.remove(&manifest.id);
                self.failed_starts.remove(&manifest.id);
                reports.push(PluginReport::from_manifest(
                    &directory, &manifest, "disabled",
                ));
                decided_by_report.push(Some(decided));
                continue;
            };
            match self.ended.get(&manifest.id) {
                Some((ended, reason)) if *ended == stamp => {
                    let mut report = PluginReport::from_manifest(&directory, &manifest, "failed");
                    report.error = Some(format!("This plugin stopped: {reason}. Turn it off and on to try again."));
                    reports.push(report);
                    decided_by_report.push(Some(decided));
                    continue;
                }
                Some(_) => {
                    self.ended.remove(&manifest.id);
                }
                None => {}
            }
            // One that did not start is not started again at once, nor for
            // ever: every try is a process of its own.
            match self.failed_starts.get(&manifest.id) {
                Some(failed) if failed.stamp == stamp && !failed.due(Instant::now()) => {
                    let mut report = PluginReport::from_manifest(&directory, &manifest, "failed");
                    report.error = Some(failed.error.clone());
                    reports.push(report);
                    decided_by_report.push(Some(decided));
                    continue;
                }
                Some(failed) if failed.stamp != stamp => {
                    self.failed_starts.remove(&manifest.id);
                }
                _ => {}
            }
            if self.loaded.iter().any(|plugin| plugin.id == manifest.id) {
                reports.push(PluginReport::from_manifest(&directory, &manifest, "active"));
                decided_by_report.push(Some(decided));
            } else if let Some(degraded) = self.loader_degraded.as_ref() {
                let error =
                    format!("plugin loading suspended ({degraded}); restart Phoenix to recover");
                self.logger.line(&manifest.id, "ERROR", &error);
                let mut report = PluginReport::from_manifest(&directory, &manifest, "failed");
                report.error = Some(error);
                reports.push(report);
                decided_by_report.push(Some(decided));
            } else {
                let report_index = reports.len();
                reports.push(PluginReport::from_manifest(&directory, &manifest, "failed"));
                decided_by_report.push(None);
                pending.push(PendingLoad {
                    report_index,
                    directory,
                    manifest,
                    allowed,
                    asked,
                    decided,
                    stamp,
                });
            }
        }
        // Load all ready plugins concurrently when using the real sandbox
        // loader (multiple isolated processes start in parallel); fall back to
        // sequential loading for a single plugin or test fault-injection mocks.
        let parallel_ok = pending.len() > 1
            && self.loader_degraded.is_none()
            && std::ptr::fn_addr_eq(self.load_library_fn, load_library_sync as LoadLibraryFn);
        if parallel_ok {
            let env = &LoadEnv {
                paths: &self.paths,
                window: self.window,
                logger: &self.logger,
                drain_timeout: self.drain_timeout,
                lifecycle_timeout: self.lifecycle_timeout,
                load_library_fn: self.load_library_fn,
                resolve_query_fn: self.resolve_query_fn,
                unload_module_fn: self.unload_module_fn,
            };
            let outcomes: Vec<(Result<Loaded, LoadError>, Option<String>)> =
                thread::scope(|scope| {
                    let handles: Vec<_> = pending
                        .iter()
                        .map(|item| {
                            scope.spawn(move || {
                                load_plugin_parallel(
                                    env,
                                    &item.directory,
                                    &item.manifest,
                                    &item.allowed,
                                    item.stamp,
                                )
                            })
                        })
                        .collect();
                    handles
                        .into_iter()
                        .map(|handle| handle.join().unwrap())
                        .collect()
                });
            for (item, (outcome, degraded)) in pending.into_iter().zip(outcomes) {
                let report_index = item.report_index;
                if let Some(reason) = degraded {
                    self.enter_loader_degraded(reason);
                }
                match outcome {
                    Ok(plugin) => {
                        self.logger.line(
                            &plugin.id,
                            "INFO",
                            &format!("active v{}", item.manifest.version),
                        );
                        self.failed_starts.remove(&plugin.id);
                        self.loaded.push(plugin);
                        reports[report_index].state = "active";
                    }
                    Err(LoadError::Failed(error)) => {
                        self.logger.line(&item.manifest.id, "ERROR", &error);
                        let off: Vec<&str> = item
                            .asked
                            .iter()
                            .filter(|permission| !item.decided.allows(permission))
                            .map(|permission| permission.title)
                            .collect();
                        let error = match off.as_slice() {
                            [] => error,
                            off => format!("It did not start. Switched off: {}.", off.join(", ")),
                        };
                        reports[report_index].state = "failed";
                        reports[report_index].error = Some(self.failed_start(&item.manifest.id, item.stamp, error));
                    }
                    Err(LoadError::Faulted(pinned)) => {
                        let reason = pinned.reason.clone();
                        self.logger.line(&item.manifest.id, "ERROR", &reason);
                        self.pinned.insert(item.manifest.id.clone(), pinned);
                        reports[report_index].state = "faulted";
                        reports[report_index].error = Some(reason);
                    }
                }
                decided_by_report[report_index] = Some(item.decided);
            }
        } else {
            for item in pending {
                let report_index = item.report_index;
                if let Some(degraded) = self.loader_degraded.as_ref() {
                    let error = format!(
                        "plugin loading suspended ({degraded}); restart Phoenix to recover"
                    );
                    self.logger.line(&item.manifest.id, "ERROR", &error);
                    reports[report_index].state = "failed";
                    reports[report_index].error = Some(error);
                    decided_by_report[report_index] = Some(item.decided);
                    continue;
                }
                match self.load(&item.directory, &item.manifest, &item.allowed, item.stamp) {
                    Ok(plugin) => {
                        self.logger.line(
                            &plugin.id,
                            "INFO",
                            &format!("active v{}", item.manifest.version),
                        );
                        self.failed_starts.remove(&plugin.id);
                        self.loaded.push(plugin);
                        reports[report_index].state = "active";
                    }
                    Err(LoadError::Failed(error)) => {
                        self.logger.line(&item.manifest.id, "ERROR", &error);
                        let off: Vec<&str> = item
                            .asked
                            .iter()
                            .filter(|permission| !item.decided.allows(permission))
                            .map(|permission| permission.title)
                            .collect();
                        let error = match off.as_slice() {
                            [] => error,
                            off => format!("It did not start. Switched off: {}.", off.join(", ")),
                        };
                        reports[report_index].state = "failed";
                        reports[report_index].error = Some(self.failed_start(&item.manifest.id, item.stamp, error));
                    }
                    Err(LoadError::Faulted(pinned)) => {
                        let reason = pinned.reason.clone();
                        self.logger.line(&item.manifest.id, "ERROR", &reason);
                        self.pinned.insert(item.manifest.id.clone(), pinned);
                        reports[report_index].state = "faulted";
                        reports[report_index].error = Some(reason);
                    }
                }
                decided_by_report[report_index] = Some(item.decided);
            }
        }
        // Plugins whose folder is gone.
        while let Some(index) = self.loaded.iter().position(|plugin| {
            !reports
                .iter()
                .any(|report| report.id == plugin.id && report.state == "active")
        }) {
            self.unload(index);
        }
        for (report, decided) in reports.iter_mut().zip(decided_by_report) {
            if report.name.is_some()
                && let Some(decided) = decided
            {
                report.approved = decided.reviewed(&report.permissions);
                report.permissions = decided.mark(grants::listed_with(std::mem::take(&mut report.permissions), &decided.added));
            }
        }
        self.last_reports = reports.clone();
        reports
    }

    fn load(
        &mut self,
        directory: &Path,
        manifest: &Manifest,
        allowed: &Scopes,
        stamp: u64,
    ) -> Result<Loaded, LoadError> {
        let (copy, cached_copy) = prepare_shadow_copy(&self.paths.shadow, &manifest.id, directory, stamp)
            .map_err(|error| {
                LoadError::Failed(format!("cannot copy the plugin's DLLs: {error}"))
            })?;
        let result = self.load_copy(&copy, cached_copy, manifest, allowed, stamp, directory);
        if !cached_copy && matches!(result, Err(LoadError::Failed(_))) {
            let _ = fs::remove_dir_all(&copy);
        }
        result
    }

    fn load_copy(
        &mut self,
        copy: &Path,
        cached_copy: bool,
        manifest: &Manifest,
        allowed: &Scopes,
        stamp: u64,
        directory: &Path,
    ) -> Result<Loaded, LoadError> {
        let library = copy.join(&manifest.library);
        let mut lifecycle = LifecycleRunner::new(&manifest.id);
        let load_fn = self.load_library_fn;
        let code = Code {
            id: manifest.id.clone(),
            library: library.clone(),
            data: self.paths.data.join(&manifest.id),
            runner: self.paths.runner.clone(),
            // SAFETY: a null window has no thread; no process ID is asked for.
            ui_thread: unsafe { GetWindowThreadProcessId(self.window, null_mut()) },
            environment: allowed.environment(),
        };
        let module = match lifecycle.run(self.lifecycle_timeout, move || {
            load_fn(&code).map(|handle| handle as usize)
        }) {
            Ok(Ok(addr)) => addr as HMODULE,
            Ok(Err(error)) => {
                let _ = lifecycle.shutdown_and_join(self.lifecycle_timeout);
                return Err(LoadError::Failed(format!(
                    "could not load {}: {error}",
                    manifest.library
                )));
            }
            Err(()) => {
                let reason = format!(
                    "LoadLibraryExW for {} timed out after {} ms; DLL stays pinned until exit",
                    manifest.library,
                    self.lifecycle_timeout.as_millis()
                );
                self.enter_loader_degraded(format!("LoadLibraryExW for {} timed out", manifest.id));
                return Err(LoadError::Faulted(Pinned {
                    reason,
                    _module: null_mut(),
                    _copy: copy.to_owned(),
                    _context: None,
                    _api: None,
                    _instance: null_mut(),
                }));
            }
        };
        let free = |manager: &mut Self, lifecycle: &mut LifecycleRunner, error: String| {
            if lifecycle
                .shutdown_and_join(manager.lifecycle_timeout)
                .is_err()
            {
                if !module.is_null() {
                    manager.enter_loader_degraded(format!(
                        "lifecycle thread for {} did not exit within {} ms",
                        manifest.id,
                        manager.lifecycle_timeout.as_millis()
                    ));
                }
                return Err(LoadError::Faulted(Pinned {
                    reason: format!(
                        "{error}; lifecycle thread did not exit within {} ms; DLL stays pinned until exit",
                        manager.lifecycle_timeout.as_millis()
                    ),
                    _module: module,
                    _copy: copy.to_owned(),
                    _context: None,
                    _api: None,
                    _instance: null_mut(),
                }));
            }
            if !module.is_null() && manager.loader_degraded.is_some() {
                return Err(LoadError::Faulted(Pinned {
                    reason: format!(
                        "{error}; Windows loader is degraded; DLL stays pinned until exit"
                    ),
                    _module: module,
                    _copy: copy.to_owned(),
                    _context: None,
                    _api: None,
                    _instance: null_mut(),
                }));
            }
            match unload_module_bounded(
                manager.unload_module_fn,
                module,
                &library,
                manager.lifecycle_timeout,
            ) {
                UnloadOutcome::Unmapped => Err(LoadError::Failed(error)),
                UnloadOutcome::StillMapped(pinned_module) => Err(LoadError::Faulted(Pinned {
                    reason: format!(
                        "{error}; module remained mapped after FreeLibrary; DLL stays pinned until exit"
                    ),
                    _module: pinned_module,
                    _copy: copy.to_owned(),
                    _context: None,
                    _api: None,
                    _instance: null_mut(),
                })),
                UnloadOutcome::TimedOut => {
                    manager.enter_loader_degraded(format!(
                        "FreeLibrary for {} timed out",
                        manifest.id
                    ));
                    Err(LoadError::Faulted(Pinned {
                        reason: format!(
                            "{error}; FreeLibrary timed out after {} ms; DLL stays pinned until exit",
                            manager.lifecycle_timeout.as_millis()
                        ),
                        _module: module,
                        _copy: copy.to_owned(),
                        _context: None,
                        _api: None,
                        _instance: null_mut(),
                    }))
                }
            }
        };
        let resolve_fn = self.resolve_query_fn;
        let module_addr = module as usize;
        let query_addr = match lifecycle.run(self.lifecycle_timeout, move || {
            resolve_fn(module_addr as HMODULE)
        }) {
            Ok(Some(addr)) => addr,
            Ok(None) => {
                return free(
                    self,
                    &mut lifecycle,
                    format!(
                        "{} does not export protoncord_plugin_query_v1",
                        manifest.library
                    ),
                );
            }
            Err(()) => {
                let reason = format!(
                    "GetProcAddress for {} timed out after {} ms; DLL stays pinned until exit",
                    manifest.library,
                    self.lifecycle_timeout.as_millis()
                );
                self.enter_loader_degraded(format!("GetProcAddress for {} timed out", manifest.id));
                return Err(LoadError::Faulted(Pinned {
                    reason,
                    _module: module,
                    _copy: copy.to_owned(),
                    _context: None,
                    _api: None,
                    _instance: null_mut(),
                }));
            }
        };
        // SAFETY: the named export is required to have QueryV1's signature.
        let query: QueryV1 = unsafe { transmute(query_addr) };
        let (descriptor, query_error) = match lifecycle.run(self.lifecycle_timeout, move || {
            QUERY_FAILED.with(|slot| slot.borrow_mut().take());
            let addr = catch_boundary(|| {
                // SAFETY: the query is the first ABI call and receives the host version.
                unsafe { query(ABI_VERSION) as usize }
            });
            let error = QUERY_FAILED.with(|slot| slot.borrow_mut().take());
            (addr, error)
        }) {
            Ok((Some(address), error)) => (address as *const PluginDescriptorV1, error),
            Ok((None, _)) => return free(self, &mut lifecycle, "plugin query panicked".into()),
            Err(()) => {
                return Err(LoadError::Faulted(Pinned {
                    reason: format!(
                        "query timed out after {} ms; DLL stays pinned until exit",
                        self.lifecycle_timeout.as_millis()
                    ),
                    _module: module,
                    _copy: copy.to_owned(),
                    _context: None,
                    _api: None,
                    _instance: null_mut(),
                }));
            }
        };
        if descriptor.is_null() {
            let error = query_error
                .unwrap_or_else(|| format!("plugin rejected host ABI {ABI_MAJOR}.{ABI_MINOR}"));
            return free(self, &mut lifecycle, error);
        }
        // SAFETY: `validate_descriptor` reads the size prefix and nullable
        // function pointers via raw pointers before forming a reference.
        let descriptor_ref = match unsafe { validate_descriptor(descriptor, manifest) } {
            Ok(validated) => validated,
            Err(error) => return free(self, &mut lifecycle, error),
        };
        let init_fn = descriptor_ref.init;
        let start_fn = descriptor_ref.start;

        let data_dir = self.paths.data.join(&manifest.id);
        if let Err(error) = fs::create_dir_all(&data_dir) {
            return free(
                self,
                &mut lifecycle,
                format!("cannot create plugin data directory: {error}"),
            );
        }
        let (context, api) = PluginContext::new(
            manifest.id.clone(),
            data_dir,
            manifest.capabilities.iter().cloned().collect(),
            self.logger.clone(),
            self.window,
            TaskScheduler::global(),
        );
        let _ = context.as_ref().granted.set(Granted {
            name: manifest.name.clone(),
            scopes: allowed.clone(),
        });
        let api_addr = api.as_ptr() as usize;
        // It starts with nothing missing, whatever it ran without before.
        features::forget_missing(&manifest.id);
        let (status, instance, refusal) = match lifecycle.run(self.lifecycle_timeout, move || {
            let _ = generation::take_refusal();
            let mut instance = null_mut();
            let status = catch_plugin_status(|| {
                // SAFETY: `api_addr` points to `api` (stable `RawBox`) and stays
                // valid even on timeout because `api` is pinned.
                unsafe { init_fn(api_addr as *const HostApiV1, &mut instance) }
            });
            (status, instance as usize, generation::take_refusal())
        }) {
            Ok((status, addr, refusal)) => (status, addr as *mut c_void, refusal),
            Err(()) => {
                let ctx = context.as_ref();
                ctx.begin_drain();
                window::revoke_generation_border_color(self.window, ctx.generation.id());
                ctx.scheduler.revoke_generation(ctx.generation.id());
                ctx.generation.mark_faulted();
                ctx.store.revoke();
                return Err(LoadError::Faulted(Pinned {
                    reason: format!(
                        "init timed out after {} ms; DLL stays pinned until exit",
                        self.lifecycle_timeout.as_millis()
                    ),
                    _module: module,
                    _copy: copy.to_owned(),
                    _context: Some(context),
                    _api: Some(api),
                    _instance: null_mut(),
                }));
            }
        };
        if status != OK || instance.is_null() {
            return self.abort_failed_load(
                module,
                copy,
                &library,
                context,
                api,
                lifecycle,
                None,
                why(module, failed(&manifest.id, "init", status, refusal)),
            );
        }

        let instance_addr = instance as usize;
        let (status, refusal) = match lifecycle.run(self.lifecycle_timeout, move || {
            let _ = generation::take_refusal();
            let status = catch_plugin_status(|| {
                // SAFETY: `instance` was returned by this descriptor's `init`.
                unsafe { start_fn(instance_addr as *mut c_void) }
            });
            (status, generation::take_refusal())
        }) {
            Ok(answer) => answer,
            Err(()) => {
                let ctx = context.as_ref();
                ctx.begin_drain();
                window::revoke_generation_border_color(self.window, ctx.generation.id());
                ctx.scheduler.revoke_generation(ctx.generation.id());
                ctx.generation.mark_faulted();
                ctx.store.revoke();
                return Err(LoadError::Faulted(Pinned {
                    reason: format!(
                        "start timed out after {} ms; DLL stays pinned until exit",
                        self.lifecycle_timeout.as_millis()
                    ),
                    _module: module,
                    _copy: copy.to_owned(),
                    _context: Some(context),
                    _api: Some(api),
                    _instance: instance,
                }));
            }
        };
        if status != OK {
            return self.abort_failed_load(
                module,
                copy,
                &library,
                context,
                api,
                lifecycle,
                Some((descriptor, instance)),
                why(module, failed(&manifest.id, "start", status, refusal)),
            );
        }
        let ctx = context.as_ref();
        if ctx.capabilities.contains("settings") {
            settings::register_provider(&ctx.id, Arc::clone(&ctx.settings_page));
        }
        Ok(Loaded {
            id: manifest.id.clone(),
            directory: directory.to_owned(),
            stamp,
            copy: copy.to_owned(),
            cached_copy,
            library_path: library,
            module,
            context,
            api,
            lifecycle,
            instance,
            descriptor,
        })
    }

    fn run_stop_and_destroy(
        &self,
        lifecycle: &mut LifecycleRunner,
        descriptor: *const PluginDescriptorV1,
        instance: *mut c_void,
    ) -> Result<(), String> {
        // SAFETY: `descriptor` was validated at load time and its module is live.
        let (stop_fn, destroy_fn) = unsafe { ((*descriptor).stop, (*descriptor).destroy) };
        let instance_addr = instance as usize;
        match lifecycle.run(self.lifecycle_timeout, move || {
            catch_plugin_status(|| {
                // SAFETY: `instance` belongs to `descriptor` and host-dispatched
                // work for this generation has drained.
                unsafe { stop_fn(instance_addr as *mut c_void) }
            })
        }) {
            Ok(OK) => {}
            Ok(PLUGIN_PANICKED) => {
                return Err("stop panicked; DLL stays pinned until exit".into());
            }
            Ok(status) => {
                return Err(format!(
                    "stop failed with status {status}; DLL stays pinned until exit"
                ));
            }
            Err(()) => {
                return Err(format!(
                    "stop timed out after {} ms; DLL stays pinned until exit",
                    self.lifecycle_timeout.as_millis()
                ));
            }
        }

        match lifecycle.run(self.lifecycle_timeout, move || {
            catch_plugin_void(|| {
                // SAFETY: `stop` returned `PC_OK`, confirming plugin activity ended.
                unsafe { destroy_fn(instance_addr as *mut c_void) }
            })
        }) {
            Ok(true) => Ok(()),
            Ok(false) => Err("destroy panicked; DLL stays pinned until exit".into()),
            Err(()) => Err(format!(
                "destroy timed out after {} ms; DLL stays pinned until exit",
                self.lifecycle_timeout.as_millis()
            )),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn abort_failed_load(
        &mut self,
        module: HMODULE,
        copy: &Path,
        library_path: &Path,
        context: RawBox<PluginContext>,
        api: RawBox<HostApiV1>,
        mut lifecycle: LifecycleRunner,
        started: Option<(*const PluginDescriptorV1, *mut c_void)>,
        error: String,
    ) -> Result<Loaded, LoadError> {
        let gen_id = context.as_ref().generation.id();
        let plugin_id = context.as_ref().id.clone();
        context.as_ref().begin_drain();
        features::forget_missing(&plugin_id);
        window::revoke_generation_border_color(self.window, gen_id);
        send::revoke_generation(gen_id);
        context.as_ref().scheduler.revoke_generation(gen_id);
        if let Err(remaining) = self.drained(context.as_ref(), module) {
            // Release any idle writer locks and border state even when pinning.
            context.as_ref().store.revoke();
            window::revoke_generation_border_color(self.window, gen_id);
            send::revoke_generation(gen_id);
            let reason =
                format!("{error}; {remaining} did not drain and the DLL stays pinned until exit");
            return Err(LoadError::Faulted(Pinned {
                reason,
                _module: module,
                _copy: copy.to_owned(),
                _context: Some(context),
                _api: Some(api),
                _instance: started.map_or(null_mut(), |(_, instance)| instance),
            }));
        }
        context.as_ref().store.revoke();
        if let Some((descriptor, instance)) = started {
            if let Err(teardown_error) =
                self.run_stop_and_destroy(&mut lifecycle, descriptor, instance)
            {
                context.as_ref().generation.mark_faulted();
                context.as_ref().store.revoke();
                window::revoke_generation_border_color(self.window, gen_id);
                send::revoke_generation(gen_id);
                return Err(LoadError::Faulted(Pinned {
                    reason: format!("{error}; {teardown_error}"),
                    _module: module,
                    _copy: copy.to_owned(),
                    _context: Some(context),
                    _api: Some(api),
                    _instance: instance,
                }));
            }
            window::revoke_generation_border_color(self.window, gen_id);
            send::revoke_generation(gen_id);
        }
        if lifecycle.shutdown_and_join(self.lifecycle_timeout).is_err() {
            context.as_ref().generation.mark_faulted();
            if !module.is_null() {
                self.enter_loader_degraded(format!(
                    "lifecycle thread for {plugin_id} did not exit within {} ms",
                    self.lifecycle_timeout.as_millis()
                ));
            }
            return Err(LoadError::Faulted(Pinned {
                reason: format!(
                    "{error}; lifecycle thread did not exit within {} ms; DLL stays pinned until exit",
                    self.lifecycle_timeout.as_millis()
                ),
                _module: module,
                _copy: copy.to_owned(),
                _context: Some(context),
                _api: Some(api),
                _instance: started.map_or(null_mut(), |(_, instance)| instance),
            }));
        }
        if !module.is_null() && self.loader_degraded.is_some() {
            context.as_ref().generation.mark_faulted();
            return Err(LoadError::Faulted(Pinned {
                reason: format!("{error}; Windows loader is degraded; DLL stays pinned until exit"),
                _module: module,
                _copy: copy.to_owned(),
                _context: Some(context),
                _api: Some(api),
                _instance: started.map_or(null_mut(), |(_, instance)| instance),
            }));
        }
        match unload_module_bounded(
            self.unload_module_fn,
            module,
            library_path,
            self.lifecycle_timeout,
        ) {
            UnloadOutcome::Unmapped => {}
            UnloadOutcome::StillMapped(pinned_module) => {
                context.as_ref().generation.mark_faulted();
                return Err(LoadError::Faulted(Pinned {
                    reason: format!(
                        "{error}; module remained mapped after FreeLibrary; DLL stays pinned until exit"
                    ),
                    _module: pinned_module,
                    _copy: copy.to_owned(),
                    _context: Some(context),
                    _api: Some(api),
                    _instance: started.map_or(null_mut(), |(_, instance)| instance),
                }));
            }
            UnloadOutcome::TimedOut => {
                context.as_ref().generation.mark_faulted();
                self.enter_loader_degraded(format!("FreeLibrary for {plugin_id} timed out"));
                return Err(LoadError::Faulted(Pinned {
                    reason: format!(
                        "{error}; FreeLibrary timed out after {} ms; DLL stays pinned until exit",
                        self.lifecycle_timeout.as_millis()
                    ),
                    _module: module,
                    _copy: copy.to_owned(),
                    _context: Some(context),
                    _api: Some(api),
                    _instance: started.map_or(null_mut(), |(_, instance)| instance),
                }));
            }
        }
        // SAFETY: lifecycle thread exited, module is confirmed unmapped, and
        // no callbacks remain.
        unsafe {
            api.release();
            context.release();
        }
        Err(LoadError::Failed(error))
    }

    /// Takes over, for a plugin that was renamed, what it had under its old
    /// ID: its data folder and what the user allowed it. The old one is
    /// stopped first if it still runs. Whether anything was taken over.
    ///
    /// The data is taken over once, which a file in the new folder records.
    /// A host that did not know of the rename may have run the new plugin
    /// already, with a folder of its own: that one is set aside, beside the
    /// others, and the old data takes its place.
    fn take_over_former(&mut self, id: &str) -> bool {
        let mut took = false;
        for old in grants::former_ids(id) {
            if let Some(index) = self.loaded.iter().position(|plugin| plugin.id == old) {
                self.unload(index);
            }
            let (from, to) = (self.paths.data.join(old), self.paths.data.join(id));
            let taken = to.join(format!("{TAKEN_OVER}{old}"));
            if from.is_dir() && !taken.exists() && !self.takeover_failed.contains(id) {
                if let Some(index) = self.loaded.iter().position(|plugin| plugin.id == id) {
                    self.unload(index);
                }
                let aside = self.paths.data.join(format!("{id}.before-{old}-{}", stamp_now()));
                let set_aside = to.exists();
                let moved = (if set_aside { renamed_soon(&to, &aside) } else { Ok(()) }).and_then(|()| {
                    renamed_soon(&from, &to).inspect_err(|_| {
                        // What it had goes back, as it was.
                        if set_aside {
                            let _ = fs::rename(&aside, &to);
                        }
                    })
                });
                match moved.and_then(|()| fs::write(&taken, b"")) {
                    Ok(()) => {
                        let put = if set_aside { format!("; what it had is in {}", aside.display()) } else { String::new() };
                        self.logger.line(id, "INFO", &format!("took over the data of {old}{put}"));
                        took = true;
                    }
                    Err(error) => {
                        self.takeover_failed.insert(id.to_owned());
                        self.logger.line(id, "WARN", &format!("cannot take over the data of {old}: {error}"));
                    }
                }
            }
            match grants::adopt(&self.paths.data, old, id) {
                Ok(adopted) => took |= adopted,
                Err(error) => self.logger.line(id, "WARN", &format!("cannot take over what {old} was allowed: {error}")),
            }
        }
        took
    }

    fn unload(&mut self, index: usize) {
        let mut plugin = self.loaded.remove(index);
        let gen_id = plugin.context.as_ref().generation.id();
        // 1. Tombstone the generation so no new calls or callbacks are admitted.
        plugin.context.as_ref().begin_drain();
        // 2. Revoke host registrations and cancel pending tasks/timers.
        settings::unregister_provider(&plugin.id);
        features::forget_missing(&plugin.id);
        window::revoke_generation_border_color(self.window, gen_id);
        send::revoke_generation(gen_id);
        plugin.context.as_ref().scheduler.revoke_generation(gen_id);
        // 3. Wait for all in-flight callbacks and destructors to drain.
        if let Err(remaining) = self.drained(plugin.context.as_ref(), plugin.module) {
            // Release any idle writer locks and border state even when pinning.
            plugin.context.as_ref().store.revoke();
            window::revoke_generation_border_color(self.window, gen_id);
            send::revoke_generation(gen_id);
            let reason = format!(
                "did not drain {remaining} within {} ms; DLL stays pinned until exit",
                self.drain_timeout.as_millis()
            );
            self.logger.line(&plugin.id, "ERROR", &reason);
            let id = plugin.id.clone();
            self.pinned.insert(
                id,
                Pinned {
                    reason,
                    _module: plugin.module,
                    _copy: plugin.copy,
                    _context: Some(plugin.context),
                    _api: Some(plugin.api),
                    _instance: plugin.instance,
                },
            );
            return;
        }
        // 4. Revoke storage (rolling back any leaked transactions), then run
        // stop and destroy on this generation's own lifecycle thread. Only
        // `PC_OK` from `stop` confirms plugin-owned activity ended.
        plugin.context.as_ref().store.revoke();
        if let Err(reason) =
            self.run_stop_and_destroy(&mut plugin.lifecycle, plugin.descriptor, plugin.instance)
        {
            plugin.context.as_ref().generation.mark_faulted();
            plugin.context.as_ref().store.revoke();
            window::revoke_generation_border_color(self.window, gen_id);
            send::revoke_generation(gen_id);
            self.logger.line(&plugin.id, "ERROR", &reason);
            let id = plugin.id.clone();
            self.pinned.insert(
                id,
                Pinned {
                    reason,
                    _module: plugin.module,
                    _copy: plugin.copy,
                    _context: Some(plugin.context),
                    _api: Some(plugin.api),
                    _instance: plugin.instance,
                },
            );
            return;
        }
        window::revoke_generation_border_color(self.window, gen_id);
        send::revoke_generation(gen_id);
        if plugin
            .lifecycle
            .shutdown_and_join(self.lifecycle_timeout)
            .is_err()
        {
            plugin.context.as_ref().generation.mark_faulted();
            if !plugin.module.is_null() {
                self.enter_loader_degraded(format!(
                    "lifecycle thread for {} did not exit within {} ms",
                    plugin.id,
                    self.lifecycle_timeout.as_millis()
                ));
            }
            let reason = format!(
                "lifecycle thread did not exit within {} ms; DLL stays pinned until exit",
                self.lifecycle_timeout.as_millis()
            );
            self.logger.line(&plugin.id, "ERROR", &reason);
            let id = plugin.id.clone();
            self.pinned.insert(
                id,
                Pinned {
                    reason,
                    _module: plugin.module,
                    _copy: plugin.copy,
                    _context: Some(plugin.context),
                    _api: Some(plugin.api),
                    _instance: plugin.instance,
                },
            );
            return;
        }
        if !plugin.module.is_null()
            && let Some(degraded) = self.loader_degraded.as_ref()
        {
            plugin.context.as_ref().generation.mark_faulted();
            let reason = format!(
                "stopped logically, but FreeLibrary skipped because Windows loader is degraded ({degraded}); DLL stays pinned until exit"
            );
            self.logger.line(&plugin.id, "WARN", &reason);
            let id = plugin.id.clone();
            self.pinned.insert(
                id,
                Pinned {
                    reason,
                    _module: plugin.module,
                    _copy: plugin.copy,
                    _context: Some(plugin.context),
                    _api: Some(plugin.api),
                    _instance: plugin.instance,
                },
            );
            return;
        }
        match unload_module_bounded(
            self.unload_module_fn,
            plugin.module,
            &plugin.library_path,
            self.lifecycle_timeout,
        ) {
            UnloadOutcome::Unmapped => {}
            UnloadOutcome::StillMapped(pinned_module) => {
                plugin.context.as_ref().generation.mark_faulted();
                let reason =
                    "module remained mapped after FreeLibrary; DLL stays pinned until exit"
                        .to_owned();
                self.logger.line(&plugin.id, "ERROR", &reason);
                let id = plugin.id.clone();
                self.pinned.insert(
                    id,
                    Pinned {
                        reason,
                        _module: pinned_module,
                        _copy: plugin.copy,
                        _context: Some(plugin.context),
                        _api: Some(plugin.api),
                        _instance: plugin.instance,
                    },
                );
                return;
            }
            UnloadOutcome::TimedOut => {
                plugin.context.as_ref().generation.mark_faulted();
                self.enter_loader_degraded(format!("FreeLibrary for {} timed out", plugin.id));
                let reason = format!(
                    "FreeLibrary timed out after {} ms; DLL stays pinned until exit",
                    self.lifecycle_timeout.as_millis()
                );
                self.logger.line(&plugin.id, "ERROR", &reason);
                let id = plugin.id.clone();
                self.pinned.insert(
                    id,
                    Pinned {
                        reason,
                        _module: plugin.module,
                        _copy: plugin.copy,
                        _context: Some(plugin.context),
                        _api: Some(plugin.api),
                        _instance: plugin.instance,
                    },
                );
                return;
            }
        }
        let id = plugin.id;
        let copy = plugin.copy;
        let cached_copy = plugin.cached_copy;
        // SAFETY: lifecycle thread exited, module is confirmed unmapped, and
        // no callbacks remain.
        unsafe {
            plugin.api.release();
            plugin.context.release();
        }
        if !cached_copy {
            let _ = fs::remove_dir_all(&copy);
        }
        self.logger.line(&id, "INFO", "unloaded");
    }
}

/// Shared read-only configuration passed to parallel plugin load workers.
struct LoadEnv<'a> {
    paths: &'a Paths,
    window: HWND,
    logger: &'a Arc<Logger>,
    drain_timeout: Duration,
    lifecycle_timeout: Duration,
    load_library_fn: LoadLibraryFn,
    resolve_query_fn: ResolveQueryFn,
    unload_module_fn: UnloadModuleFn,
}

// SAFETY: `HWND` is an opaque Win32 handle; every other field is Sync.
unsafe impl Sync for LoadEnv<'_> {}

/// Loads one plugin end-to-end on a worker thread without touching `Manager`'s
/// mutable state; any loader-degraded reason is returned to the manager thread.
fn load_plugin_parallel(
    env: &LoadEnv<'_>,
    directory: &Path,
    manifest: &Manifest,
    allowed: &Scopes,
    stamp: u64,
) -> (Result<Loaded, LoadError>, Option<String>) {
    let mut scratch = Manager {
        paths: env.paths.clone(),
        window: env.window,
        logger: Arc::clone(env.logger),
        loaded: Vec::new(),
        pinned: BTreeMap::new(),
        ended: BTreeMap::new(),
        failed_starts: BTreeMap::new(),
        last_reports: Vec::new(),
        drain_timeout: env.drain_timeout,
        lifecycle_timeout: env.lifecycle_timeout,
        loader_degraded: None,
        last_scan_failed: false,
        takeover_failed: BTreeSet::new(),
        load_library_fn: env.load_library_fn,
        resolve_query_fn: env.resolve_query_fn,
        unload_module_fn: env.unload_module_fn,
        #[cfg(test)]
        approve_fixtures: false,
    };
    let outcome = scratch.load(directory, manifest, allowed, stamp);
    (outcome, scratch.loader_degraded)
}

fn folder_name(directory: &Path) -> String {
    directory
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default()
}

fn plugin_folders(root: &Path) -> io::Result<Vec<PathBuf>> {
    let entries = fs::read_dir(root)?;
    let mut folders: Vec<PathBuf> = Vec::new();
    for entry in entries {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            folders.push(entry.path());
        }
    }
    folders.sort();
    Ok(folders)
}

/// The plugin's DLLs: the files it can load.
fn libraries(directory: &Path) -> Vec<PathBuf> {
    let mut found: Vec<PathBuf> = fs::read_dir(directory)
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        // A link is not a library: copying through one would put a file
        // from anywhere on the PC where the plugin can read it.
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_file()))
        .map(|entry| entry.path())
        .filter(|path| {
            path.extension()
                .is_some_and(|extension| extension.eq_ignore_ascii_case("dll"))
        })
        .collect();
    found.sort();
    found
}

/// Changes whenever the manifest, any of the plugin's DLLs, or what the
/// user allows it changes.
/// `allowed` is what the plugin asks for less the permissions the user
/// switched off.
fn fingerprint(directory: &Path, manifest: &Manifest, allowed: &Scopes) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    serde_json::to_string(manifest)
        .unwrap_or_default()
        .hash(&mut hasher);
    serde_json::to_string(allowed).unwrap_or_default().hash(&mut hasher);
    for library in libraries(directory) {
        library.file_name().hash(&mut hasher);
        if let Ok(metadata) = fs::metadata(&library) {
            metadata.len().hash(&mut hasher);
            metadata.modified().ok().hash(&mut hasher);
        }
    }
    hasher.finish()
}

/// Fingerprint of just the plugin's DLL files (names, lengths, mtimes).
fn dll_fingerprint(dlls: &[PathBuf]) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    for library in dlls {
        library.file_name().hash(&mut hasher);
        if let Ok(metadata) = fs::metadata(library) {
            metadata.len().hash(&mut hasher);
            metadata.modified().ok().hash(&mut hasher);
        }
    }
    hasher.finish()
}

/// Returns a shadow directory holding a private copy of `directory`'s DLLs and
/// whether it is a content-addressed cache folder (`true`) or a single-load
/// fallback (`false`).
///
/// Reusing a content-addressed read-only folder when a plugin's DLLs have not
/// changed avoids copying megabytes of DLLs, rewriting NTFS ACLs, and
/// triggering cold Windows Defender scans on every startup and restart.
fn prepare_shadow_copy(
    shadow_root: &Path,
    id: &str,
    directory: &Path,
    stamp: u64,
) -> io::Result<(PathBuf, bool)> {
    let dlls = libraries(directory);
    let dll_hash = dll_fingerprint(&dlls);
    let cache_root = shadow_root.join("cache");
    let target = cache_root.join(format!("{id}-{dll_hash:016x}"));
    let ready = target.join(".ready");

    let is_ready = || {
        ready.is_file()
            && dlls.iter().all(|src| {
                src.file_name().is_some_and(|name| {
                    let dst = target.join(name);
                    match (fs::metadata(src), fs::metadata(dst)) {
                        (Ok(a), Ok(b)) => b.is_file() && a.len() == b.len(),
                        _ => false,
                    }
                })
            })
    };
    if is_ready() {
        return Ok((target, true));
    }

    static SEQS: AtomicU64 = AtomicU64::new(0);
    let seq = SEQS.fetch_add(1, Ordering::Relaxed);
    fs::create_dir_all(&cache_root)?;
    let staging = cache_root.join(format!(".tmp-{id}-{}-{seq}", std::process::id()));
    let _ = fs::remove_dir_all(&staging);
    copy_library_list(&dlls, &staging)?;
    fs::write(staging.join(".ready"), b"1")?;
    if fs::rename(&staging, &target).is_ok() {
        return Ok((target, true));
    }
    let _ = fs::remove_dir_all(&staging);
    if is_ready() {
        return Ok((target, true));
    }

    // Fallback: unique per-load folder if atomic publish lost an unusual race.
    let copy = shadow_root
        .join(std::process::id().to_string())
        .join(format!("{id}-{stamp:016x}-{seq}"));
    copy_library_list(&dlls, &copy)?;
    Ok((copy, false))
}

fn copy_library_list(dlls: &[PathBuf], copy: &Path) -> io::Result<()> {
    fs::create_dir_all(copy)?;
    for library in dlls {
        if let Some(name) = library.file_name() {
            fs::copy(library, copy.join(name))?;
        }
    }
    Ok(())
}

/// Removes DLL copies left by Phoenix processes that have exited, plus
/// abandoned temporary staging folders in `cache`.
fn remove_stale_copies(shadow: &Path) {
    for entry in fs::read_dir(shadow)
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
    {
        if entry.file_name() == "cache" {
            let current_pid = std::process::id();
            for temp in fs::read_dir(entry.path())
                .into_iter()
                .flatten()
                .filter_map(Result::ok)
            {
                let stale_temp = temp.file_name().to_str().is_some_and(|name| {
                    let Some(rest) = name.strip_prefix(".tmp-") else {
                        return false;
                    };
                    // Format: `.tmp-<id>-<pid>-<seq>`: never delete a staging
                    // folder owned by this process or another live Phoenix.
                    let owner_pid = rest
                        .rsplit('-')
                        .nth(1)
                        .and_then(|segment| segment.parse::<u32>().ok());
                    match owner_pid {
                        Some(pid) if pid == current_pid => false,
                        Some(pid) => !process_alive(pid),
                        None => true,
                    }
                });
                if stale_temp {
                    let _ = fs::remove_dir_all(temp.path());
                }
            }
            continue;
        }
        let alive = entry
            .file_name()
            .to_str()
            .and_then(|name| name.parse::<u32>().ok())
            .is_some_and(process_alive);
        if !alive {
            let _ = fs::remove_dir_all(entry.path());
        }
    }
}

fn process_alive(pid: u32) -> bool {
    // SAFETY: a query-only handle, closed at once.
    let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    let open = !process.is_null();
    if open {
        // SAFETY: closes the handle just opened.
        unsafe { CloseHandle(process) };
    }
    open
}

/// Text without a leading UTF-8 byte-order mark, which Windows editors often
/// write and JSON parsers reject.
pub(crate) fn without_bom(text: &str) -> &str {
    text.strip_prefix('\u{feff}').unwrap_or(text)
}

fn read_manifest(directory: &Path) -> Result<Manifest, String> {
    let path = directory.join("plugin.json");
    let source = fs::read_to_string(&path)
        .map_err(|error| format!("cannot read {}: {error}", path.display()))?;
    let manifest = serde_json::from_str(without_bom(&source))
        .map_err(|error| format!("invalid manifest: {error}"))?;
    validate_manifest(&manifest)?;
    Ok(manifest)
}

/// Reads the same manifests, in the same duplicate-ID order, as reconciliation.
#[cfg(test)]
pub(crate) fn startup_ui(root: &Path) -> crate::startup::UiFeatures {
    let mut features = crate::startup::UiFeatures::default();
    let mut ids = BTreeSet::new();
    for directory in plugin_folders(root).unwrap_or_default() {
        if let Ok(manifest) = read_manifest(&directory)
            && ids.insert(manifest.id)
            && manifest.enabled
        {
            features.include(&manifest.capabilities);
        }
    }
    features
}

/// Sets whether the plugin in `directory` is enabled. The watcher sees the
/// manifest change and loads or unloads it.
pub(crate) fn set_enabled(directory: &Path, enabled: bool) -> Result<(), String> {
    let mut manifest = read_manifest(directory)?;
    if manifest.enabled == enabled {
        return Ok(());
    }
    manifest.enabled = enabled;
    let mut bytes = serde_json::to_vec_pretty(&manifest).map_err(|error| error.to_string())?;
    bytes.push(b'\n');
    let path = directory.join("plugin.json");
    let temporary = path.with_extension(format!("{}.tmp", std::process::id()));
    fs::write(&temporary, bytes).map_err(|error| error.to_string())?;
    // Windows rename replaces the destination as a single filesystem
    // operation. If it fails, the current manifest is still present.
    if let Err(error) = fs::rename(&temporary, &path) {
        let _ = fs::remove_file(temporary);
        return Err(format!("cannot save {}: {error}", path.display()));
    }
    Ok(())
}

/// Switches the plugin in `directory` on or off, as the user just did in
/// settings. Switching it on allows what it asks for but what they switched
/// off; `shown` is what they had in front of them.
pub(crate) fn switch(directory: &Path, enabled: bool, shown: &BTreeSet<String>) -> Result<(), String> {
    if enabled {
        let manifest = read_manifest(directory)?;
        if !manifest.requested().is_subset(shown) {
            return Err("This plugin changed what it asks for. Look at it again before turning it on.".into());
        }
        let data = DATA
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
            .ok_or("plugins are not running")?;
        grants::settle(&data, &manifest.id, &grants::describe(&manifest.permissions))
            .map_err(|error| format!("cannot save what was allowed: {error}"))?;
    }
    set_enabled(directory, enabled)?;
    // A plugin that only needed approving has a manifest that did not change.
    if let Some(signal) = RECONCILE.lock().unwrap_or_else(PoisonError::into_inner).as_ref() {
        signal.trigger();
    }
    Ok(())
}

/// Switches one permission of the plugin in `directory` on or off, as the
/// user just did in settings. A running plugin starts again with it.
pub(crate) fn permit(directory: &Path, key: &str, allow: bool) -> Result<(), String> {
    let manifest = read_manifest(directory)?;
    let data = DATA
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone()
        .ok_or("plugins are not running")?;
    // What it asked for while it ran is switched with the manifest's.
    let asked = grants::listed_with(grants::describe(&manifest.permissions), &grants::decided(&data, &manifest.id).added);
    let permission =
        asked.iter().find(|permission| permission.key == key).ok_or("This plugin no longer asks for that.")?;
    grants::decide(&data, &manifest.id, permission, allow)
        .map_err(|error| format!("cannot save what was allowed: {error}"))?;
    if let Some(signal) = RECONCILE.lock().unwrap_or_else(PoisonError::into_inner).as_ref() {
        signal.trigger();
    }
    Ok(())
}

fn validate_manifest(manifest: &Manifest) -> Result<(), String> {
    if !valid_id(&manifest.id) {
        return Err("id must use lowercase ASCII letters, digits, dots, or hyphens".into());
    }
    if manifest.id == HOST_DATA {
        return Err(format!("{HOST_DATA} is the host's own name"));
    }
    if manifest.name.trim().is_empty() || manifest.version.trim().is_empty() {
        return Err("name and version must not be empty".into());
    }
    if manifest.abi_major != ABI_MAJOR || manifest.min_abi_minor > ABI_MINOR {
        return Err(format!(
            "requires ABI {}.{}, host provides {}.{}",
            manifest.abi_major, manifest.min_abi_minor, ABI_MAJOR, ABI_MINOR
        ));
    }
    let library = Path::new(&manifest.library);
    if library.components().count() != 1
        || !matches!(library.components().next(), Some(Component::Normal(_)))
        || library.extension().and_then(|value| value.to_str()) != Some("dll")
    {
        return Err("library must be a .dll filename without a path".into());
    }
    if manifest
        .capabilities
        .iter()
        .any(|capability| !features::is_supported_capability(capability))
    {
        return Err("manifest requests an unknown capability".into());
    }
    if manifest.capabilities.iter().collect::<BTreeSet<_>>().len() != manifest.capabilities.len() {
        return Err("manifest capabilities must be unique".into());
    }
    if let Some(page) = &manifest.settings {
        declared_page(page).map_err(|error| format!("settings: {error}"))?;
    }
    if manifest.tags.len() > MAX_TAGS {
        return Err(format!("at most {MAX_TAGS} tags"));
    }
    if let Some(tag) = manifest.tags.iter().find(|tag| !PLUGIN_TAGS.contains(&tag.as_str())) {
        return Err(format!("{tag:?} is not a plugin tag"));
    }
    if manifest.tags.iter().collect::<BTreeSet<_>>().len() != manifest.tags.len() {
        return Err("tags must be unique".into());
    }
    manifest.permissions.validate(&manifest.capabilities)
}

/// Whether the settings page a manifest declares is one the plugin could
/// publish: the same limits as `publish_page` and `set_items`.
fn declared_page(page: &settings::ExtensionPage) -> Result<(), String> {
    let text = |value: &str, what: &str, limit: usize| {
        let plain = value.len() <= limit && !value.chars().any(|character| character.is_control() && character != '\n');
        plain.then_some(()).ok_or_else(|| format!("{what} is too long or has control characters"))
    };
    text(&page.title, "the title", 200)?;
    text(&page.description, "the description", 4096)?;
    if page.title.trim().is_empty() {
        return Err("the title must not be empty".into());
    }
    if page.items.len() > MAX_SETTINGS_ITEMS {
        return Err(format!("at most {MAX_SETTINGS_ITEMS} rows"));
    }
    let mut ids = BTreeSet::new();
    for item in &page.items {
        let (id, title, subtitle, label) = match item {
            settings::PageItem::Text { title, subtitle, .. } => (None, title, subtitle, None),
            settings::PageItem::Section { title, subtitle } => (None, title, subtitle, None),
            settings::PageItem::Button { id, title, subtitle, label, .. } => (Some(id), title, subtitle, Some(label)),
            settings::PageItem::Switch { id, title, subtitle, .. } => (Some(id), title, subtitle, None),
            settings::PageItem::Input { id, title, subtitle, value, secret, look } => {
                let table = matches!(look.shape, settings::shaped::Shape::Table(_));
                let value = if table { &value.replace([ROW_END, CELL_END], " ") } else { value };
                text(value, "an input's text", longest(&look.shape))?;
                if *secret && !value.is_empty() {
                    return Err(format!("secret input {id:?} cannot declare its text"));
                }
                (Some(id), title, subtitle, None)
            }
            settings::PageItem::Choice { id, title, subtitle, options, chosen, .. } => {
                if !choices_fit(options) || *chosen >= options.len() {
                    return Err(format!("choice {id:?} needs 2 to {MAX_CHOICES} options of up to 60 characters, one chosen"));
                }
                (Some(id), title, subtitle, None)
            }
        };
        text(title, "a row's title", 200)?;
        text(subtitle, "a row's subtitle", 4096)?;
        if let Some(look) = item.look() {
            text(&look.tag, "a row's tag", MAX_TAG)?;
            text(&look.hint, "an input's hint", MAX_HINT)?;
            text(&look.menu, "a list's menu item", crate::menus::MAX_LABEL)?;
            if !shape_fits(look, matches!(item, settings::PageItem::Input { secret: false, .. })) {
                return Err(format!("{title:?} cannot be the shape it declares"));
            }
        }
        if matches!(item, settings::PageItem::Section { .. }) && title.trim().is_empty() {
            return Err("a section needs a title".into());
        }
        if let Some(label) = label {
            text(label, "a button's label", 80)?;
        }
        if let Some(id) = id {
            let plain = !id.is_empty() && id.len() <= 64 && id.bytes().all(|byte| byte.is_ascii_graphic());
            if !plain || !ids.insert(id.as_str()) {
                return Err(format!("row id {id:?} is not 1 to 64 printable ASCII characters, or is used twice"));
            }
        }
    }
    Ok(())
}

/// Validates a plugin-supplied descriptor by reading its size prefix, ABI
/// version, and nullable lifecycle function pointers through raw pointers
/// before ever forming `&PluginDescriptorV1`.
///
/// # Safety
/// If non-null, `descriptor` must be readable for at least its 4-byte
/// `struct_size` prefix (and for `struct_size` bytes when valid) and remain
/// live for `'a`.
unsafe fn validate_descriptor<'a>(
    descriptor: *const PluginDescriptorV1,
    manifest: &Manifest,
) -> Result<&'a PluginDescriptorV1, String> {
    if descriptor.is_null() || !descriptor.is_aligned() {
        return Err("descriptor pointer is null or misaligned".into());
    }
    // SAFETY: ABI contract guarantees at least the 4-byte `struct_size` prefix.
    let struct_size = unsafe { (&raw const (*descriptor).struct_size).read() };
    if struct_size < size_of::<PluginDescriptorV1>() as u32 {
        return Err("descriptor is smaller than ABI v1".into());
    }
    // SAFETY: `struct_size` covers the full `PluginDescriptorV1` layout; read
    // lifecycle function pointers as nullable `Option<fn>` before forming a
    // Rust reference.
    let (abi_version, has_lifecycle) = unsafe {
        let abi_version = (&raw const (*descriptor).abi_version).read();
        let has_lifecycle = (&raw const (*descriptor).init)
            .cast::<Option<InitFn>>()
            .read()
            .is_some()
            && (&raw const (*descriptor).start)
                .cast::<Option<StartFn>>()
                .read()
                .is_some()
            && (&raw const (*descriptor).stop)
                .cast::<Option<StopFn>>()
                .read()
                .is_some()
            && (&raw const (*descriptor).destroy)
                .cast::<Option<DestroyFn>>()
                .read()
                .is_some();
        (abi_version, has_lifecycle)
    };
    if abi_version >> 16 != ABI_MAJOR as u32 || abi_version as u16 > ABI_MINOR {
        return Err(format!(
            "descriptor ABI is incompatible with host ABI {ABI_MAJOR}.{ABI_MINOR}"
        ));
    }
    if !has_lifecycle {
        return Err("descriptor is missing a required lifecycle function".into());
    }
    // SAFETY: alignment, size, ABI version, and non-null fn pointers are valid.
    let descriptor = unsafe { &*descriptor };

    let id = pc_str(descriptor.id, "descriptor id")?;
    let name = pc_str(descriptor.name, "descriptor name")?;
    let version = pc_str(descriptor.version, "descriptor version")?;
    if id != manifest.id || name != manifest.name || version != manifest.version {
        return Err("manifest identity does not match compiled descriptor".into());
    }
    if descriptor.capability_count > 64
        || (descriptor.capability_count != 0 && descriptor.capabilities.is_null())
    {
        return Err("descriptor capability table is invalid".into());
    }
    let capabilities = if descriptor.capability_count == 0 {
        &[][..]
    } else {
        // SAFETY: pointer and count are validated above and owned by the
        // descriptor.
        unsafe {
            slice::from_raw_parts(
                descriptor.capabilities,
                descriptor.capability_count as usize,
            )
        }
    };
    let compiled = capabilities
        .iter()
        .map(|value| pc_str(*value, "descriptor capability"))
        .collect::<Result<BTreeSet<_>, _>>()?;
    let declared = manifest
        .capabilities
        .iter()
        .map(String::as_str)
        .collect::<BTreeSet<_>>();
    if compiled != declared {
        return Err("manifest capabilities do not match compiled descriptor".into());
    }
    Ok(descriptor)
}

fn pc_str<'a>(value: PcStr, field: &str) -> Result<&'a str, String> {
    if value.length > MAX_TEXT {
        return Err(format!("{field} exceeds {MAX_TEXT} bytes"));
    }
    // SAFETY: called only for plugin-owned descriptor data or during an ABI
    // call.
    unsafe { value.as_str() }.map_err(|_| format!("{field} is not UTF-8"))
}

fn pc_bytes<'a>(value: PcBytes) -> Result<&'a [u8], Status> {
    if value.length > MAX_BYTES {
        return Err(INVALID_ARGUMENT);
    }
    // SAFETY: called only for borrowed plugin buffers during an ABI call.
    unsafe { value.as_slice() }.map_err(|_| INVALID_ARGUMENT)
}

fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && !id.starts_with(['.', '-'])
        && !id.ends_with(['.', '-'])
        && id.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'.' || byte == b'-'
        })
}

unsafe fn plugin_context<'a>(pointer: *mut c_void) -> Result<&'a PluginContext, Status> {
    if pointer.is_null() {
        Err(INVALID_ARGUMENT)
    } else {
        // SAFETY: the host created this context behind a stable `RawBox`,
        // which outlives the plugin.
        Ok(unsafe { &*pointer.cast::<PluginContext>() })
    }
}

unsafe extern "C" fn host_log(context: *mut c_void, level: LogLevel, message: PcStr) {
    let _ = catch_boundary(|| {
        // SAFETY: the pointer is supplied by this host API table.
        let Ok(context) = (unsafe { plugin_context(context) }) else {
            return;
        };
        let level = match level.0 {
            0 => "TRACE",
            1 => "DEBUG",
            2 => "INFO",
            3 => "WARN",
            4 => "ERROR",
            _ => "UNKNOWN",
        };
        let message = pc_str(message, "log message").unwrap_or("<invalid UTF-8 log message>");
        context.logger.line(&context.id, level, message);
    });
}

unsafe extern "C" fn host_data_dir(
    context: *mut c_void,
    output: *mut u8,
    capacity: usize,
    required: *mut usize,
) -> Status {
    catch_host_status(|| {
        if required.is_null() {
            return INVALID_ARGUMENT;
        }
        // SAFETY: the pointer is supplied by this host API table.
        let Ok(context) = (unsafe { plugin_context(context) }) else {
            return INVALID_ARGUMENT;
        };
        let Some(_guard) = context.generation.try_enter() else {
            return INVALID_STATE;
        };
        let text = context.data_dir.to_string_lossy();
        let bytes = text.as_bytes();
        // SAFETY: required was validated above.
        unsafe { *required = bytes.len() };
        if capacity < bytes.len() || (output.is_null() && !bytes.is_empty()) {
            return BUFFER_TOO_SMALL;
        }
        if !bytes.is_empty() {
            // SAFETY: the caller advertised sufficient writable capacity.
            unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), output, bytes.len()) };
        }
        OK
    })
}

unsafe extern "C" fn host_get_interface(
    context: *mut c_void,
    name: PcStr,
    minimum_version: u32,
    output: *mut *const c_void,
) -> Status {
    // The interface a refusal is about, for the log of a plugin that cannot
    // start without it.
    let mut asked = None;
    let status = catch_host_status(|| {
        if output.is_null() {
            return INVALID_ARGUMENT;
        }
        // SAFETY: output was validated and is writable by ABI contract.
        unsafe { *output = null() };
        // SAFETY: the pointer is supplied by this host API table.
        let Ok(context) = (unsafe { plugin_context(context) }) else {
            return INVALID_ARGUMENT;
        };
        let Some(_guard) = context.generation.try_enter() else {
            return INVALID_STATE;
        };
        let Ok(name) = pc_str(name, "interface name") else {
            return INVALID_ARGUMENT;
        };
        match features::lookup_interface(name, !context.window_handle.is_null()) {
            InterfaceLookup::NotFound => NOT_FOUND,
            InterfaceLookup::Unsupported => UNSUPPORTED,
            InterfaceLookup::Live {
                kind,
                name,
                capability,
                version,
                missing,
            } => {
                asked = Some(name);
                if !context.capabilities.contains(capability) {
                    return DENIED;
                }
                if minimum_version > version {
                    return UNSUPPORTED;
                }
                if let Some(reason) = missing {
                    // Without Phoenix's window there is no border to set.
                    if kind == LiveInterface::Window {
                        return UNSUPPORTED;
                    }
                    // Everything else is handed out all the same. What the
                    // plugin registers waits for a build that has the place
                    // for it, and what it asks of a missing place answers
                    // `PC_UNSUPPORTED`, so the plugin runs with whatever
                    // this build still has.
                    context.runs_without(kind.feature(), &reason);
                }
                let table: *const c_void = match kind {
                    LiveInterface::Window => (&raw const context.window).cast(),
                    LiveInterface::Settings => (&raw const context.settings).cast(),
                    LiveInterface::Features => (&raw const context.features).cast(),
                    LiveInterface::Tasks => (&raw const context.tasks).cast(),
                    LiveInterface::Storage => (&raw const context.storage).cast(),
                    LiveInterface::Secrets => (&raw const context.secrets).cast(),
                    LiveInterface::Messaging => (&raw const context.messaging).cast(),
                    LiveInterface::Translation => (&raw const context.translation).cast(),
                    LiveInterface::Quests => (&raw const context.quests).cast(),
                    LiveInterface::Spotify => (&raw const context.spotify).cast(),
                    LiveInterface::BlockedMessages => (&raw const context.blocked_messages).cast(),
                    LiveInterface::Net => (&raw const context.net).cast(),
                    LiveInterface::Desktop => (&raw const context.desktop).cast(),
                    LiveInterface::Devices => (&raw const context.devices).cast(),
                    LiveInterface::Requests => (&raw const context.requests).cast(),
                    LiveInterface::Send => (&raw const context.send).cast(),
                    LiveInterface::Client => (&raw const context.client).cast(),
                    LiveInterface::Expressions => (&raw const context.expressions).cast(),
                    LiveInterface::Chat => (&raw const context.chat).cast(),
                    LiveInterface::Render => (&raw const context.render).cast(),
                    LiveInterface::Theme => (&raw const context.theme).cast(),
                    LiveInterface::Menus => (&raw const context.menus).cast(),
                    LiveInterface::Events => {
                        // From now on the host learns names for plugins.
                        crate::events::learn_names();
                        (&raw const context.events).cast()
                    }
                    LiveInterface::Commands => (&raw const context.commands).cast(),
                    LiveInterface::Header => (&raw const context.header).cast(),
                    LiveInterface::Profiles => (&raw const context.profiles).cast(),
                    LiveInterface::Navigation => (&raw const context.navigation).cast(),
                    LiveInterface::Presence => (&raw const context.presence).cast(),
                    LiveInterface::Sound => (&raw const context.sound).cast(),
                    LiveInterface::Channels => {
                        // Names and member lists are learned from the first
                        // plugin that may ask.
                        crate::channels::learn();
                        (&raw const context.channels).cast()
                    }
                    LiveInterface::Account => (&raw const context.account).cast(),
                    LiveInterface::Lists => (&raw const context.lists).cast(),
                    LiveInterface::Overlay => (&raw const context.overlay).cast(),
                    LiveInterface::Shortcuts => (&raw const context.shortcuts).cast(),
                    LiveInterface::Composer => (&raw const context.composer).cast(),
                    LiveInterface::Uploads => (&raw const context.uploads).cast(),
                    LiveInterface::Actions => {
                        // Members are kept from the first plugin that may ask.
                        crate::member_lists::watch();
                        (&raw const context.actions).cast()
                    }
                    LiveInterface::Audio => (&raw const context.audio).cast(),
                    LiveInterface::MemberList => (&raw const context.member_list).cast(),
                };
                // SAFETY: the table is embedded in the context, which outlives the plugin.
                unsafe { *output = table };
                OK
            }
        }
    });
    if status != OK
        && let Some(name) = asked
    {
        generation::refused_interface(name, status);
    }
    status
}

unsafe extern "C" fn host_window_set_border_color(context: *mut c_void, color: u32) -> Status {
    catch_host_status(|| {
        // SAFETY: the interface table supplies its own context.
        let Ok(context) = (unsafe { plugin_context(context) }) else {
            return INVALID_ARGUMENT;
        };
        if !context.capabilities.contains("window") {
            return DENIED;
        }
        let Some(_guard) = context.generation.try_enter() else {
            return INVALID_STATE;
        };
        window::set_generation_border_color(
            context.window_handle,
            context.generation.id(),
            color,
            || context.generation.is_active(),
        )
    })
}

unsafe extern "C" fn host_window_reset_border_color(context: *mut c_void) -> Status {
    catch_host_status(|| {
        // SAFETY: the interface table supplies its own context.
        let Ok(context) = (unsafe { plugin_context(context) }) else {
            return INVALID_ARGUMENT;
        };
        if !context.capabilities.contains("window") {
            return DENIED;
        }
        // Permitted during draining so `stop()` can undo border changes.
        window::reset_generation_border_color(context.window_handle, context.generation.id())
    })
}

unsafe extern "C" fn host_publish_settings(
    context: *mut c_void,
    title: PcStr,
    description: PcStr,
) -> Status {
    catch_host_status(|| {
        // SAFETY: the interface table supplies its own context.
        let Ok(context) = (unsafe { plugin_context(context) }) else {
            return INVALID_ARGUMENT;
        };
        if !context.capabilities.contains("settings") {
            return DENIED;
        }
        let Some(_guard) = context.generation.try_enter() else {
            return INVALID_STATE;
        };
        let (Ok(title), Ok(description)) = (
            pc_str(title, "settings title"),
            pc_str(description, "settings description"),
        ) else {
            return INVALID_ARGUMENT;
        };
        let title = title.trim();
        if title.is_empty()
            || title.len() > 120
            || title.chars().any(char::is_control)
            || description.len() > 4096
        {
            return INVALID_ARGUMENT;
        }
        let Ok(mut page) = context.settings_page.write() else {
            return ERROR;
        };
        // Republishing keeps the rows the plugin set.
        let items = page.take().map(|page| page.items).unwrap_or_default();
        *page = Some(settings::ExtensionPage {
            title: title.to_owned(),
            description: description.to_owned(),
            items,
        });
        drop(page);
        context
            .logger
            .line(&context.id, "INFO", "published settings page");
        settings::page_changed(&context.id);
        window::refresh();
        OK
    })
}

/// Most rows a plugin's settings page may have.
const MAX_SETTINGS_ITEMS: usize = 256;

/// The longest tag at a row's end, and hint in an empty input, in bytes.
const MAX_TAG: usize = 60;
const MAX_HINT: usize = 200;

/// A settings or composer string: at most `limit` bytes, no control
/// characters except line breaks.
fn ui_text(value: PcStr, what: &str, limit: usize) -> Result<String, Status> {
    let text = pc_str(value, what).map_err(|_| INVALID_ARGUMENT)?;
    if text.len() > limit
        || text
            .chars()
            .any(|character| character.is_control() && character != '\n')
    {
        return Err(INVALID_ARGUMENT);
    }
    Ok(text.to_owned())
}

/// What a row says, as the page can show it: a control character is a space
/// and what is longer than `limit` bytes is cut. It is often somebody else's
/// words, such as a game's name, and one row must not cost the page.
fn ui_words(value: PcStr, what: &str, limit: usize) -> Result<String, Status> {
    let mut text = pc_str(value, what).map_err(|_| INVALID_ARGUMENT)?.replace(|letter: char| letter.is_control() && letter != '\n', " ");
    if text.len() > limit {
        const MORE: char = '\u{2026}';
        let mut end = limit - MORE.len_utf8();
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        text.truncate(end);
        text.push(MORE);
    }
    Ok(text)
}

/// An item ID: 1 to 64 printable ASCII bytes.
fn ui_id(value: PcStr) -> Result<String, Status> {
    let id = ui_text(value, "settings item id", 64)?;
    if id.is_empty() || !id.bytes().all(|byte| byte.is_ascii_graphic()) {
        return Err(INVALID_ARGUMENT);
    }
    Ok(id)
}

/// The longest text an input row holds.
const MAX_INPUT: usize = 4000;

/// The same for one of this shape.
fn longest(shape: &settings::shaped::Shape) -> usize {
    use settings::shaped::{MAX_TABLE, Shape};
    if matches!(shape, Shape::Table(_)) { MAX_TABLE } else { MAX_INPUT }
}

/// Whether a choice row's options can be shown: two to [`MAX_CHOICES`],
/// each 1 to 60 characters.
fn choices_fit(options: &[String]) -> bool {
    (2..=MAX_CHOICES).contains(&options.len())
        && options.iter().all(|option| !option.trim().is_empty() && option.chars().count() <= 60)
}

/// Whether a row can have the shape and the menu item `look` gives it:
/// `typed` is an input that is not a secret.
fn shape_fits(look: &settings::Look, typed: bool) -> bool {
    use settings::shaped::Shape;
    let shaped = !look.shape.is_line();
    let menu = !look.menu.is_empty();
    (!shaped || typed && !look.search)
        && (!menu || matches!(look.shape, Shape::Who(_)) && !look.menu.trim().is_empty() && look.menu.chars().count() <= crate::menus::MAX_LABEL)
}

fn settings_item(item: &SettingsItemV1) -> Result<settings::PageItem, Status> {
    if (item.struct_size as usize) < size_of::<SettingsItemV1>() {
        return Err(INVALID_ARGUMENT);
    }
    let title = ui_words(item.title, "settings item title", 200)?;
    let subtitle = ui_words(item.subtitle, "settings item subtitle", 4096)?;
    let kind = item.kind & !(SETTINGS_ITEM_UNDER | SETTINGS_ITEM_SEARCH);
    let mut look = settings::Look {
        under: item.kind & SETTINGS_ITEM_UNDER != 0,
        search: item.kind & SETTINGS_ITEM_SEARCH != 0,
        ..settings::Look::default()
    };
    // A heading is always shown, and only an input is searched with.
    if (look.under && kind == SETTINGS_ITEM_SECTION) || (look.search && (kind != SETTINGS_ITEM_INPUT || item.checked != 0)) {
        return Err(INVALID_ARGUMENT);
    }
    Ok(match kind {
        SETTINGS_ITEM_TEXT => {
            look.tag = ui_text(item.label, "settings item tag", MAX_TAG)?;
            settings::PageItem::Text { title, subtitle, look }
        }
        SETTINGS_ITEM_SECTION if !title.trim().is_empty() => settings::PageItem::Section { title, subtitle },
        SETTINGS_ITEM_SECTION => return Err(INVALID_ARGUMENT),
        SETTINGS_ITEM_BUTTON => {
            let label = ui_text(item.label, "settings item label", 60)?;
            if label.trim().is_empty() {
                return Err(INVALID_ARGUMENT);
            }
            settings::PageItem::Button {
                id: ui_id(item.id)?,
                title,
                subtitle,
                label,
                look,
            }
        }
        SETTINGS_ITEM_SWITCH => {
            look.tag = ui_text(item.label, "settings item tag", MAX_TAG)?;
            settings::PageItem::Switch { id: ui_id(item.id)?, title, subtitle, checked: item.checked != 0, look }
        }
        SETTINGS_ITEM_INPUT => {
            let secret = item.checked != 0;
            // Its text, and on lines after it what it says while it has
            // none, how it is set and the menu item it has.
            // A table's rows and cells are parted by controls of their own.
            let text = pc_str(item.label, "settings input text").map_err(|_| INVALID_ARGUMENT)?;
            let mut lines = text.split('\n');
            let mut line = || lines.next().unwrap_or_default();
            let (value, hint, shape, menu) = (line(), line(), line(), line());
            if lines.next().is_some() || [shape, menu].concat().contains(char::is_control) {
                return Err(INVALID_ARGUMENT);
            }
            look.hint = ui_words(PcStr::from_borrowed(hint), "settings input hint", MAX_HINT)?;
            // A shape this host does not know is refused, not typed in.
            look.shape = settings::shaped::Shape::parse(shape).ok_or(UNSUPPORTED)?;
            let table = matches!(look.shape, settings::shaped::Shape::Table(_));
            let stray = |letter: char| letter.is_control() && !(table && matches!(letter, ROW_END | CELL_END));
            if value.len() > longest(&look.shape) || value.contains(stray) {
                return Err(INVALID_ARGUMENT);
            }
            look.menu = menu.to_owned();
            if !shape_fits(&look, !secret) {
                return Err(INVALID_ARGUMENT);
            }
            let value = value.to_owned();
            settings::PageItem::Input {
                id: ui_id(item.id)?,
                title,
                subtitle,
                // A secret is never shown back, whatever the plugin sends.
                value: if secret { String::new() } else { value },
                secret,
                look,
            }
        }
        SETTINGS_ITEM_CHOICE => {
            let names = ui_text(item.label, "settings choice options", MAX_CHOICES * 61)?;
            let options: Vec<String> = names.split('\n').map(str::to_owned).collect();
            let chosen = usize::from(item.checked);
            if !choices_fit(&options) || chosen >= options.len() {
                return Err(INVALID_ARGUMENT);
            }
            settings::PageItem::Choice { id: ui_id(item.id)?, title, subtitle, options, chosen, look }
        }
        _ => return Err(UNSUPPORTED),
    })
}

unsafe extern "C" fn host_settings_set_items(
    context: *mut c_void,
    items: *const SettingsItemV1,
    count: usize,
) -> Status {
    catch_host_status(|| {
        // SAFETY: the interface table supplies its own context.
        let Ok(context) = (unsafe { plugin_context(context) }) else {
            return INVALID_ARGUMENT;
        };
        if !context.capabilities.contains("settings") {
            return DENIED;
        }
        let Some(_guard) = context.generation.try_enter() else {
            return INVALID_STATE;
        };
        if count > MAX_SETTINGS_ITEMS || (count > 0 && items.is_null()) {
            return INVALID_ARGUMENT;
        }
        let raw = if count == 0 {
            &[][..]
        } else {
            // SAFETY: the plugin passes `count` readable rows for this call.
            unsafe { std::slice::from_raw_parts(items, count) }
        };
        let parsed: Result<Vec<_>, Status> = raw.iter().map(settings_item).collect();
        let Ok(parsed) = parsed else {
            return INVALID_ARGUMENT;
        };
        let Ok(mut guard) = context.settings_page.write() else {
            return ERROR;
        };
        let Some(page) = guard.as_mut() else {
            return INVALID_STATE;
        };
        settings::show_inputs(&context.id, 0, &parsed);
        if page.items != parsed {
            page.items = parsed;
            drop(guard);
            settings::page_changed(&context.id);
            window::refresh();
        }
        OK
    })
}

unsafe extern "C" fn host_settings_set_handler(
    context: *mut c_void,
    handler: Option<UiEventFn>,
    user: *mut c_void,
) -> Status {
    catch_host_status(|| {
        // SAFETY: the interface table supplies its own context.
        let Ok(context) = (unsafe { plugin_context(context) }) else {
            return INVALID_ARGUMENT;
        };
        if !context.capabilities.contains("settings") {
            return DENIED;
        }
        let Some(_guard) = context.generation.try_enter() else {
            return INVALID_STATE;
        };
        let Some(handler) = handler else {
            settings::set_handler(&context.id, None);
            return OK;
        };
        let generation = context.generation.clone();
        let clicked = Arc::clone(&context.clicked);
        let user = user as usize;
        let deliver: settings::UiHandler = Arc::new(move |id: &str, channel: u64, value: u8| {
            let (generation, id) = (generation.clone(), id.to_owned());
            // What the user just did is what lets the plugin read the
            // clipboard or open Notepad for the next few seconds.
            // A menu can close automatically on navigation. That must
            // never extend the grant for a user-initiated action.
            if id != protoncord_phoenix_api::COMPOSER_CLOSED_EVENT_ID {
                clicked.store(now_ms(), Ordering::Relaxed);
            }
            // Off Phoenix's UI thread, so the plugin may block. A draining or
            // faulted plugin receives nothing.
            let _ = std::thread::Builder::new()
                .name("protoncord-ui-event".into())
                .spawn(move || {
                    let Some(_guard) = generation.try_enter() else {
                        return;
                    };
                    // SAFETY: the plugin registered `handler` with `user`
                    // and keeps both valid while its generation is active;
                    // the ID outlives the call.
                    unsafe {
                        handler(
                            user as *mut c_void,
                            PcStr::from_borrowed(&id),
                            channel,
                            value,
                        )
                    };
                });
        });
        settings::set_handler(&context.id, Some(deliver));
        OK
    })
}

unsafe extern "C" fn host_settings_set_composer(
    context: *mut c_void,
    channel: u64,
    state: u32,
    tooltip: PcStr,
) -> Status {
    catch_host_status(|| {
        // SAFETY: the interface table supplies its own context.
        let Ok(context) = (unsafe { plugin_context(context) }) else {
            return INVALID_ARGUMENT;
        };
        if !context.capabilities.contains("settings") {
            return DENIED;
        }
        let Some(_guard) = context.generation.try_enter() else {
            return INVALID_STATE;
        };
        let dms_only = state & COMPOSER_DMS_ONLY != 0;
        let notify_close = state & protoncord_phoenix_api::COMPOSER_NOTIFY_CLOSE != 0;
        let state = state & !(COMPOSER_DMS_ONLY | protoncord_phoenix_api::COMPOSER_NOTIFY_CLOSE);
        if state > COMPOSER_DANGER {
            return UNSUPPORTED;
        }
        let Ok(tooltip) = ui_text(tooltip, "composer tooltip", 200) else {
            return INVALID_ARGUMENT;
        };
        let state = (state != COMPOSER_HIDDEN).then_some(settings::ComposerState {
            state,
            tooltip,
            dms_only,
            notify_close,
        });
        settings::set_composer(&context.id, channel, state);
        OK
    })
}

unsafe extern "C" fn host_settings_set_composer_icon(context: *mut c_void, icon: PcStr) -> Status {
    catch_host_status(|| {
        // SAFETY: the interface table supplies its own context.
        let Ok(context) = (unsafe { plugin_context(context) }) else {
            return INVALID_ARGUMENT;
        };
        if !context.capabilities.contains("settings") {
            return DENIED;
        }
        let Some(_guard) = context.generation.try_enter() else {
            return INVALID_STATE;
        };
        let Ok(name) = ui_text(icon, "composer icon", 64) else {
            return INVALID_ARGUMENT;
        };
        if name.is_empty() {
            settings::set_composer_icon(&context.id, None);
            return OK;
        }
        let Some(path) = crate::composer::icon_path(&name) else {
            return NOT_FOUND;
        };
        settings::set_composer_icon(&context.id, Some(path));
        OK
    })
}

unsafe extern "C" fn host_settings_input_text(
    context: *mut c_void,
    id: PcStr,
    channel: u64,
    sink: *const TextSinkV1,
) -> Status {
    catch_host_status(|| {
        // SAFETY: the interface table supplies its own context.
        let Ok(context) = (unsafe { plugin_context(context) }) else {
            return INVALID_ARGUMENT;
        };
        if !context.capabilities.contains("settings") {
            return DENIED;
        }
        let Some(_guard) = context.generation.try_enter() else {
            return INVALID_STATE;
        };
        let (Ok(id), false) = (ui_id(id), sink.is_null()) else {
            return INVALID_ARGUMENT;
        };
        let Some(text) = settings::input_text(&context.id, channel, &id) else {
            return NOT_FOUND;
        };
        // SAFETY: the plugin lends a live sink for this call.
        unsafe { ((*sink).write)((*sink).context, PcStr::from_borrowed(&text)) };
        OK
    })
}

unsafe extern "C" fn host_settings_set_composer_menu(
    context: *mut c_void,
    channel: u64,
    title: PcStr,
    subtitle: PcStr,
    items: *const SettingsItemV1,
    count: usize,
) -> Status {
    catch_host_status(|| {
        // SAFETY: the interface table supplies its own context.
        let Ok(context) = (unsafe { plugin_context(context) }) else {
            return INVALID_ARGUMENT;
        };
        if !context.capabilities.contains("settings") {
            return DENIED;
        }
        let Some(_guard) = context.generation.try_enter() else {
            return INVALID_STATE;
        };
        if count > MAX_SETTINGS_ITEMS || (count > 0 && items.is_null()) {
            return INVALID_ARGUMENT;
        }
        let Ok(title) = ui_text(title, "composer menu title", 200) else {
            return INVALID_ARGUMENT;
        };
        let Ok(description) = ui_text(subtitle, "composer menu subtitle", 512) else {
            return INVALID_ARGUMENT;
        };
        if title.is_empty() && count == 0 {
            settings::set_composer_menu(&context.id, channel, None);
            return OK;
        }
        let raw = if count == 0 {
            &[][..]
        } else {
            // SAFETY: the plugin passes `count` readable rows for this call.
            unsafe { std::slice::from_raw_parts(items, count) }
        };
        let parsed: Result<Vec<_>, Status> = raw.iter().map(settings_item).collect();
        let Ok(parsed) = parsed else {
            return INVALID_ARGUMENT;
        };
        settings::show_inputs(&context.id, channel, &parsed);
        settings::set_composer_menu(
            &context.id,
            channel,
            Some(settings::ExtensionPage {
                title,
                description,
                items: parsed,
            }),
        );
        OK
    })
}

unsafe extern "C" fn host_features_list(
    context: *mut c_void,
    visitor: Option<FeatureVisitorFn>,
    user: *mut c_void,
) -> Status {
    catch_host_status(|| {
        let Some(visitor) = visitor else {
            return INVALID_ARGUMENT;
        };
        // SAFETY: the interface table supplies its own context.
        let Ok(context) = (unsafe { plugin_context(context) }) else {
            return INVALID_ARGUMENT;
        };
        if !context.capabilities.contains("features") {
            return DENIED;
        }
        let Some(_guard) = context.generation.try_enter() else {
            return INVALID_STATE;
        };
        features::visit_all(!context.window_handle.is_null(), visitor, user)
    })
}

unsafe extern "C" fn host_features_get(
    context: *mut c_void,
    name: PcStr,
    visitor: Option<FeatureVisitorFn>,
    user: *mut c_void,
) -> Status {
    catch_host_status(|| {
        let Some(visitor) = visitor else {
            return INVALID_ARGUMENT;
        };
        // SAFETY: the interface table supplies its own context.
        let Ok(context) = (unsafe { plugin_context(context) }) else {
            return INVALID_ARGUMENT;
        };
        if !context.capabilities.contains("features") {
            return DENIED;
        }
        let Some(_guard) = context.generation.try_enter() else {
            return INVALID_STATE;
        };
        let Ok(name) = pc_str(name, "feature name") else {
            return INVALID_ARGUMENT;
        };
        features::visit_one(!context.window_handle.is_null(), name, visitor, user)
    })
}

unsafe extern "C" fn host_tasks_spawn(
    context: *mut c_void,
    lane: u32,
    callback: Option<TaskFn>,
    drop_user: Option<DropFn>,
    user: *mut c_void,
    output: *mut PcOp,
) -> Status {
    catch_host_status(|| {
        if output.is_null() {
            return INVALID_ARGUMENT;
        }
        // SAFETY: output was validated non-null.
        unsafe { *output = 0 };
        let Some(callback) = callback else {
            return INVALID_ARGUMENT;
        };
        // SAFETY: the interface table supplies its own context.
        let Ok(context) = (unsafe { plugin_context(context) }) else {
            return INVALID_ARGUMENT;
        };
        if !context.capabilities.contains("tasks") {
            return DENIED;
        }
        let Some(_guard) = context.generation.try_enter() else {
            return INVALID_STATE;
        };
        match context.scheduler.spawn(
            &context.generation,
            &context.id,
            Some(&context.logger),
            lane,
            callback,
            drop_user,
            user,
        ) {
            Ok(op) => {
                // SAFETY: output was validated non-null.
                unsafe { *output = op };
                OK
            }
            Err(status) => status,
        }
    })
}

unsafe extern "C" fn host_tasks_timer(
    context: *mut c_void,
    spec: *const TimerSpecV1,
    callback: Option<TaskFn>,
    drop_user: Option<DropFn>,
    user: *mut c_void,
    output: *mut PcOp,
) -> Status {
    catch_host_status(|| {
        if spec.is_null() || output.is_null() {
            return INVALID_ARGUMENT;
        }
        // SAFETY: output was validated non-null.
        unsafe { *output = 0 };
        let Some(callback) = callback else {
            return INVALID_ARGUMENT;
        };
        // SAFETY: the interface table supplies its own context.
        let Ok(context) = (unsafe { plugin_context(context) }) else {
            return INVALID_ARGUMENT;
        };
        if !context.capabilities.contains("tasks") {
            return DENIED;
        }
        let Some(_guard) = context.generation.try_enter() else {
            return INVALID_STATE;
        };
        // SAFETY: `timer_raw` reads the `struct_size` prefix through a raw
        // pointer before reading the remaining `TimerSpecV1` fields.
        match unsafe {
            context.scheduler.timer_raw(
                &context.generation,
                &context.id,
                Some(&context.logger),
                spec,
                callback,
                drop_user,
                user,
            )
        } {
            Ok(op) => {
                // SAFETY: output was validated non-null.
                unsafe { *output = op };
                OK
            }
            Err(status) => status,
        }
    })
}

unsafe extern "C" fn host_tasks_cancel(context: *mut c_void, op: PcOp) -> Status {
    catch_host_status(|| {
        // SAFETY: the interface table supplies its own context.
        let Ok(context) = (unsafe { plugin_context(context) }) else {
            return INVALID_ARGUMENT;
        };
        if !context.capabilities.contains("tasks") {
            return DENIED;
        }
        // Permitted during draining so `stop()`/`Drop` can cancel handles cleanly.
        context.scheduler.cancel(context.generation.id(), op)
    })
}

unsafe extern "C" fn host_storage_begin(
    context: *mut c_void,
    namespace_name: PcStr,
    mode: u32,
    output: *mut PcHandle,
) -> Status {
    catch_host_status(|| {
        if output.is_null() {
            return INVALID_ARGUMENT;
        }
        // SAFETY: output was validated non-null.
        unsafe { *output = 0 };
        // SAFETY: the interface table supplies its own context.
        let Ok(context) = (unsafe { plugin_context(context) }) else {
            return INVALID_ARGUMENT;
        };
        if !context.capabilities.contains("storage") {
            return DENIED;
        }
        let Some(_guard) = context.generation.try_enter() else {
            return INVALID_STATE;
        };
        let Ok(namespace) = pc_str(namespace_name, "storage namespace") else {
            return INVALID_ARGUMENT;
        };
        match context.store.begin(namespace, mode) {
            Ok(handle) => {
                // SAFETY: output was validated non-null.
                unsafe { *output = handle };
                OK
            }
            Err(status) => status,
        }
    })
}

unsafe extern "C" fn host_storage_get(
    context: *mut c_void,
    tx: PcHandle,
    key: PcBytes,
    output: *mut u8,
    capacity: usize,
    required: *mut usize,
) -> Status {
    catch_host_status(|| {
        // SAFETY: the interface table supplies its own context.
        let Ok(context) = (unsafe { plugin_context(context) }) else {
            return INVALID_ARGUMENT;
        };
        if !context.capabilities.contains("storage") {
            return DENIED;
        }
        let Some(_guard) = context.generation.try_enter() else {
            return INVALID_STATE;
        };
        let Ok(key) = pc_bytes(key) else {
            return INVALID_ARGUMENT;
        };
        context.store.get(tx, key, output, capacity, required)
    })
}

unsafe extern "C" fn host_storage_put(
    context: *mut c_void,
    tx: PcHandle,
    key: PcBytes,
    value: PcBytes,
) -> Status {
    catch_host_status(|| {
        // SAFETY: the interface table supplies its own context.
        let Ok(context) = (unsafe { plugin_context(context) }) else {
            return INVALID_ARGUMENT;
        };
        if !context.capabilities.contains("storage") {
            return DENIED;
        }
        let Some(_guard) = context.generation.try_enter() else {
            return INVALID_STATE;
        };
        let (Ok(key), Ok(value)) = (pc_bytes(key), pc_bytes(value)) else {
            return INVALID_ARGUMENT;
        };
        context.store.put(tx, key, value)
    })
}

unsafe extern "C" fn host_storage_delete_key(
    context: *mut c_void,
    tx: PcHandle,
    key: PcBytes,
) -> Status {
    catch_host_status(|| {
        // SAFETY: the interface table supplies its own context.
        let Ok(context) = (unsafe { plugin_context(context) }) else {
            return INVALID_ARGUMENT;
        };
        if !context.capabilities.contains("storage") {
            return DENIED;
        }
        let Some(_guard) = context.generation.try_enter() else {
            return INVALID_STATE;
        };
        let Ok(key) = pc_bytes(key) else {
            return INVALID_ARGUMENT;
        };
        context.store.delete_key(tx, key)
    })
}

unsafe extern "C" fn host_storage_list_prefix(
    context: *mut c_void,
    tx: PcHandle,
    prefix: PcBytes,
    visitor: Option<KeyVisitorFn>,
    user: *mut c_void,
) -> Status {
    catch_host_status(|| {
        let Some(visitor) = visitor else {
            return INVALID_ARGUMENT;
        };
        // SAFETY: the interface table supplies its own context.
        let Ok(context) = (unsafe { plugin_context(context) }) else {
            return INVALID_ARGUMENT;
        };
        if !context.capabilities.contains("storage") {
            return DENIED;
        }
        let Some(_guard) = context.generation.try_enter() else {
            return INVALID_STATE;
        };
        let Ok(prefix) = pc_bytes(prefix) else {
            return INVALID_ARGUMENT;
        };
        context.store.list_prefix(tx, prefix, visitor, user)
    })
}

unsafe extern "C" fn host_storage_commit(context: *mut c_void, tx: PcHandle) -> Status {
    catch_host_status(|| {
        // SAFETY: the interface table supplies its own context.
        let Ok(context) = (unsafe { plugin_context(context) }) else {
            return INVALID_ARGUMENT;
        };
        if !context.capabilities.contains("storage") {
            return DENIED;
        }
        let Some(_guard) = context.generation.try_enter() else {
            return INVALID_STATE;
        };
        context.store.commit(tx)
    })
}

unsafe extern "C" fn host_storage_abort(context: *mut c_void, tx: PcHandle) -> Status {
    catch_host_status(|| {
        // SAFETY: the interface table supplies its own context.
        let Ok(context) = (unsafe { plugin_context(context) }) else {
            return INVALID_ARGUMENT;
        };
        if !context.capabilities.contains("storage") {
            return DENIED;
        }
        // Permitted during draining so `Drop` on open Transaction handles succeeds cleanly.
        context.store.abort(tx)
    })
}

unsafe extern "C" fn host_secrets_protect(
    context: *mut c_void,
    purpose: PcStr,
    plaintext: PcBytes,
    output: *mut u8,
    capacity: usize,
    required: *mut usize,
) -> Status {
    catch_host_status(|| {
        // SAFETY: the interface table supplies its own context.
        let Ok(context) = (unsafe { plugin_context(context) }) else {
            return INVALID_ARGUMENT;
        };
        if !context.capabilities.contains("secrets") {
            return DENIED;
        }
        let Some(_guard) = context.generation.try_enter() else {
            return INVALID_STATE;
        };
        let Ok(purpose) = pc_str(purpose, "secret purpose") else {
            return INVALID_ARGUMENT;
        };
        if !secrets::valid_purpose(purpose) {
            return INVALID_ARGUMENT;
        }
        let Ok(plaintext) = pc_bytes(plaintext) else {
            return INVALID_ARGUMENT;
        };
        secrets::protect(&context.id, purpose, plaintext, output, capacity, required)
    })
}

unsafe extern "C" fn host_secrets_unprotect(
    context: *mut c_void,
    purpose: PcStr,
    ciphertext: PcBytes,
    output: *mut u8,
    capacity: usize,
    required: *mut usize,
) -> Status {
    catch_host_status(|| {
        if required.is_null() {
            return INVALID_ARGUMENT;
        }
        // SAFETY: the interface table supplies its own context.
        let Ok(context) = (unsafe { plugin_context(context) }) else {
            return INVALID_ARGUMENT;
        };
        if !context.capabilities.contains("secrets") {
            return DENIED;
        }
        let Some(_guard) = context.generation.try_enter() else {
            return INVALID_STATE;
        };
        let Ok(purpose) = pc_str(purpose, "secret purpose") else {
            return INVALID_ARGUMENT;
        };
        if !secrets::valid_purpose(purpose) {
            return INVALID_ARGUMENT;
        }
        // Reject malformed spans (null pointer with non-zero length) as
        // INVALID_ARGUMENT, but apply the secrets length policy before
        // forming a slice so every oversized/extended ciphertext (even > 16 MiB)
        // consistently clears `required` and returns `PC_DENIED`.
        if ciphertext.length > 0 && ciphertext.pointer.is_null() {
            return INVALID_ARGUMENT;
        }
        if ciphertext.length > secrets::MAX_CIPHERTEXT_BYTES {
            // SAFETY: `required` was validated non-null above.
            unsafe { *required = 0 };
            return DENIED;
        }
        let Ok(ciphertext) = (unsafe { ciphertext.as_slice() }) else {
            return INVALID_ARGUMENT;
        };
        let opened = secrets::unprotect(&context.id, purpose, ciphertext, output, capacity, required);
        if opened != DENIED {
            return opened;
        }
        // A renamed plugin opens what it sealed under the ID it had.
        grants::former_ids(&context.id)
            .map(|old| secrets::unprotect(old, purpose, ciphertext, output, capacity, required))
            .find(|opened| *opened != DENIED)
            .unwrap_or(opened)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugins::generation::Phase;
    use protoncord_phoenix_api::{
        CONFLICT, FeatureState, Host, LANE_WORKER, STORAGE_INTERFACE_NAME, TASKS_INTERFACE_NAME,
        TIMER_SPEC_VERSION, TX_READ, TimerAction,
    };
    use std::{
        process::Command,
        sync::{
            LazyLock,
            atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
        },
        time::Instant,
    };

    static HARNESS_SEQ: AtomicU64 = AtomicU64::new(1);

    /// How long a manager waits for a plugin that hangs in these tests: long
    /// enough that the one beside it, which does not, is done in time on a
    /// busy machine.
    const STALL: Duration = Duration::from_secs(2);

    struct TestHarness {
        root: PathBuf,
        context: Option<RawBox<PluginContext>>,
        api: Option<RawBox<HostApiV1>>,
    }

    impl TestHarness {
        fn new(id: &str, capabilities: &[&str]) -> Self {
            let seq = HARNESS_SEQ.fetch_add(1, Ordering::Relaxed);
            let root = std::env::temp_dir().join(format!(
                "protoncord-host-abi-{id}-{}-{seq}",
                std::process::id()
            ));
            let _ = fs::remove_dir_all(&root);
            let data_dir = root.join("data");
            fs::create_dir_all(&data_dir).unwrap();
            let logger = Arc::new(Logger::create(&root).unwrap());
            let caps = capabilities.iter().map(|&c| c.to_owned()).collect();
            let (context, api) = PluginContext::new(
                id.to_owned(),
                data_dir,
                caps,
                logger,
                null_mut(),
                TaskScheduler::global(),
            );
            Self {
                root,
                context: Some(context),
                api: Some(api),
            }
        }

        fn ctx(&self) -> &RawBox<PluginContext> {
            self.context.as_ref().expect("harness live")
        }

        fn host(&self) -> Host {
            // SAFETY: self.api stays behind a stable RawBox for the harness lifetime.
            unsafe { Host::from_raw(self.api.as_ref().expect("harness live").as_ptr()) }.unwrap()
        }
    }

    impl Drop for TestHarness {
        fn drop(&mut self) {
            if let Some(context) = self.context.take() {
                let drained = {
                    let ctx = context.as_ref();
                    ctx.begin_drain();
                    ctx.scheduler.revoke_generation(ctx.generation.id());
                    let drained = ctx.generation.wait_drained(Duration::from_secs(2)).is_ok();
                    ctx.store.revoke();
                    drained
                };
                if drained {
                    if let Some(api) = self.api.take() {
                        // SAFETY: harness drained cleanly.
                        unsafe { api.release() };
                    }
                    // SAFETY: harness drained cleanly.
                    unsafe { context.release() };
                }
            }
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    /// The plugin process's program, built beside the tests.
    fn runner() -> PathBuf {
        static RUNNER: LazyLock<PathBuf> = LazyLock::new(|| {
            let exe = std::env::current_exe().unwrap();
            let output = exe
                .ancestors()
                .find(|folder| folder.file_name().is_some_and(|name| name == "debug" || name == "release"))
                .expect("a profile folder")
                .to_owned();
            let mut build = Command::new(env!("CARGO"));
            build.args(["build", "--quiet", "-p", "protoncord-sandbox", "--bin", "protoncord-plugin"]);
            if output.file_name().is_some_and(|name| name == "release") {
                build.arg("--release");
            }
            assert!(build.status().unwrap().success(), "the plugin process did not build");
            output.join("protoncord-plugin.exe")
        });
        RUNNER.clone()
    }

    /// A real plugin DLL: the one the sandbox's own tests try to escape
    /// with.
    fn fixture_plugin(paths: &Paths, targets: &str) -> (PathBuf, std::sync::MutexGuard<'static, ()>) {
        // One container, so one test with it at a time.
        static ONE: Mutex<()> = Mutex::new(());
        let one = ONE.lock().unwrap_or_else(PoisonError::into_inner);
        let mut build = Command::new(env!("CARGO"));
        build.args(["build", "--quiet", "-p", "protoncord-sandbox-escape"]);
        let output = paths.runner.parent().unwrap();
        if output.file_name().is_some_and(|name| name == "release") {
            build.arg("--release");
        }
        assert!(build.status().unwrap().success(), "the fixture plugin did not build");
        let folder = paths.plugins.join("escape");
        fs::create_dir_all(&folder).unwrap();
        fs::copy(output.join("protoncord_sandbox_escape.dll"), folder.join("escape.dll")).unwrap();
        fs::write(
            folder.join("plugin.json"),
            r#"{"id":"protoncord.test.escape","name":"Escape","version":"0.0.0","library":"escape.dll","abi_major":1,"min_abi_minor":2,"enabled":true}"#,
        )
        .unwrap();
        let data = paths.data.join("protoncord.test.escape");
        fs::create_dir_all(&data).unwrap();
        fs::write(data.join("targets.txt"), targets).unwrap();
        (folder, one)
    }

    #[test]
    fn a_plugin_that_does_not_start_is_tried_a_few_times_and_no_more() {
        let (root, paths, logger) = temp_workspace("start-fails");
        let (folder, _one) = fixture_plugin(&paths, "");
        // Not a library: every start of it fails.
        fs::write(folder.join("escape.dll"), b"not a library").unwrap();
        let mut manager = Manager::new(paths, null_mut(), logger);
        let tries = |manager: &Manager| manager.failed_starts.get("protoncord.test.escape").map(|failed| failed.tries);
        let wait_over = |manager: &mut Manager| manager.failed_starts.values_mut().for_each(|failed| failed.again = Instant::now());

        let first = manager.reconcile().remove(0);
        assert_eq!(first.state, "failed");
        assert_eq!(tries(&manager), Some(1));
        // Looked at again at once, it is not started again: each start is
        // a process of its own.
        let again = manager.reconcile().remove(0);
        assert_eq!((again.state, again.error.as_deref()), ("failed", first.error.as_deref()));
        assert_eq!(tries(&manager), Some(1), "it was started again at once");
        // Once it has waited it is, a few times in all.
        for tried in 2..=START_TRIES {
            wait_over(&mut manager);
            assert_eq!(manager.reconcile()[0].state, "failed");
            assert_eq!(tries(&manager), Some(tried));
        }
        wait_over(&mut manager);
        let last = manager.reconcile().remove(0);
        assert_eq!(tries(&manager), Some(START_TRIES), "it is still being started");
        assert!(last.error.as_deref().unwrap().ends_with("Turn it off and on to try again."), "{:?}", last.error);
        assert!(manager.loaded.is_empty() && manager.pinned.is_empty());

        // Off and on, it is tried anew.
        set_enabled(&folder, false).unwrap();
        assert_eq!(manager.reconcile()[0].state, "disabled");
        assert!(manager.failed_starts.is_empty());
        set_enabled(&folder, true).unwrap();
        assert_eq!(manager.reconcile()[0].state, "failed");
        assert_eq!(tries(&manager), Some(1));

        drop(manager);
        protoncord_sandbox::launch::Container::forget(&grants::container_name("protoncord.test.escape"));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn a_plugin_whose_process_ends_is_reported_and_stays_off_until_turned_off_and_on() {
        let (root, paths, logger) = temp_workspace("process-ends");
        let (folder, _one) = fixture_plugin(&paths, "");
        let mut manager = Manager::new(paths, null_mut(), logger);
        let reports = manager.reconcile();
        assert_eq!(reports[0].state, "active", "{:?}", reports[0].error);

        // Its process dies under it, as in a crash.
        let running = sandbox(manager.loaded[0].module).expect("a plugin process");
        assert_ne!(running.process_id(), std::process::id());
        running.kill("it crashed");
        let reports = manager.reconcile();
        assert_eq!(reports[0].state, "failed");
        assert!(reports[0].error.as_deref().unwrap().contains("it crashed"), "{:?}", reports[0].error);
        assert!(manager.loaded.is_empty());
        assert!(manager.pinned.is_empty());
        // It is not started again behind the user's back.
        assert_eq!(manager.reconcile()[0].state, "failed");

        set_enabled(&folder, false).unwrap();
        assert_eq!(manager.reconcile()[0].state, "disabled");
        set_enabled(&folder, true).unwrap();
        assert_eq!(manager.reconcile()[0].state, "active");
        set_enabled(&folder, false).unwrap();
        assert_eq!(manager.reconcile()[0].state, "disabled");
        assert!(manager.pinned.is_empty());

        drop(manager);
        protoncord_sandbox::launch::Container::forget(&grants::container_name("protoncord.test.escape"));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn a_plugin_runs_only_once_the_user_has_switched_it_on_with_what_it_asks_for() {
        let (root, paths, logger) = temp_workspace("approval");
        let (folder, _one) = fixture_plugin(&paths, "");
        let mut manager = Manager::new(paths.clone(), null_mut(), logger);
        manager.approve_fixtures = false;
        *DATA.lock().unwrap_or_else(PoisonError::into_inner) = Some(paths.data.clone());

        // Dropped into the folder, enabled: nothing of it runs.
        let report = manager.reconcile().remove(0);
        assert_eq!((report.state, report.enabled), ("needs approval", false));
        assert!(manager.loaded.is_empty());
        assert!(!paths.shadow.exists(), "its DLL was not even copied");

        // The user switches it on, having been shown what it asks for.
        switch(&folder, true, &report.requested).unwrap();
        let report = manager.reconcile().remove(0);
        assert_eq!((report.state, report.enabled), ("active", true), "{:?}", report.error);

        // An update that asks for more is stopped until they do so again.
        let manifest = fs::read_to_string(folder.join("plugin.json")).unwrap();
        let asking = manifest.replacen('{', r#"{"permissions":{"environment":["PROTONCORD_TEST_APPROVAL"]},"#, 1);
        fs::write(folder.join("plugin.json"), asking).unwrap();
        let asked = manager.reconcile().remove(0);
        assert_eq!((asked.state, asked.enabled), ("needs approval", false));
        assert!(manager.loaded.is_empty());
        assert!(report.approved && !asked.approved);
        let [environment] = asked.permissions.as_slice() else { panic!("{:?}", asked.permissions) };
        assert_eq!((environment.title, environment.items.as_slice()), ("Environment", ["PROTONCORD_TEST_APPROVAL".to_owned()].as_slice()));
        // What the user was shown before is not what it asks for now.
        assert!(switch(&folder, true, &report.requested).is_err());
        assert_eq!(manager.reconcile()[0].state, "needs approval");
        switch(&folder, true, &asked.requested).unwrap();
        let on = manager.reconcile().remove(0);
        assert_eq!(on.state, "active");
        assert!(on.permissions[0].allowed);

        // Each permission has a switch of its own: off, the plugin starts
        // again without it, and stays on.
        let running = manager.loaded[0].stamp;
        permit(&folder, "environment", false).unwrap();
        let off = manager.reconcile().remove(0);
        assert_eq!((off.state, off.enabled, off.approved), ("active", true, true));
        assert!(!off.permissions[0].allowed);
        assert_ne!(manager.loaded[0].stamp, running, "it was not started again");
        assert!(permit(&folder, "net", true).is_err(), "it asks for no such thing");
        permit(&folder, "environment", true).unwrap();
        let back = manager.reconcile().remove(0);
        assert!(back.permissions[0].allowed);
        assert_eq!(manager.loaded[0].stamp, running);

        // Asking for less again needs no one's say-so; switching off and on
        // does not either.
        fs::write(folder.join("plugin.json"), manifest).unwrap();
        assert_eq!(manager.reconcile()[0].state, "active");
        set_enabled(&folder, false).unwrap();
        assert_eq!(manager.reconcile()[0].state, "disabled");
        set_enabled(&folder, true).unwrap();
        let again = manager.reconcile().remove(0);
        assert_eq!(again.state, "active", "{:?}", again.error);

        // What was approved is the host's to keep: forgotten, it is gone.
        grants::forget(&paths.data, "protoncord.test.escape").unwrap();
        assert_eq!(manager.reconcile()[0].state, "needs approval");
        assert!(manager.loaded.is_empty());

        drop(manager);
        protoncord_sandbox::launch::Container::forget(&grants::container_name("protoncord.test.escape"));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn what_reaches_past_discord_is_only_what_was_approved() {
        // Nothing here is meant to open a window; if something did, it
        // would be where nobody sees it.
        crate::desktop::on_a_hidden_desktop(what_reaches_past_discord);
    }

    fn what_reaches_past_discord() {
        use protoncord_phoenix_api::{Dialog, DialogOutcome, Request, SecurityKeyRequest, UsbDevice};

        let harness = TestHarness::new("system.scoped", &["net", "desktop", "devices"]);
        let context = harness.ctx().as_ref();
        let readable = harness.root.join("readable");
        fs::create_dir_all(&readable).unwrap();
        fs::write(readable.join("a.bin"), b"twelve bytes").unwrap();
        fs::write(harness.root.join("other.bin"), b"not yours").unwrap();
        let scopes: Scopes = serde_json::from_value(serde_json::json!({
            "net": ["example.invalid"],
            "desktop": ["clipboard", "edit", "dialogs", "save", "protected"],
            "read": [readable.to_str().unwrap()],
            "security_key": ["localhost"],
            "usb": ["1209:53c1"],
        }))
        .unwrap();
        scopes.validate(&["net".into(), "desktop".into(), "devices".into()]).unwrap();
        assert!(context.granted.set(Granted { name: "Scoped".into(), scopes }).is_ok());
        let host = harness.host();

        let net = host.net().unwrap();
        assert_eq!(net.request(&Request::get("https://other.invalid/")).err(), Some(DENIED));
        for url in [
            "http://example.invalid/",
            "https://example.invalid:8443/",
            "https://user@example.invalid/",
            "https://EXAMPLE.invalid/",
            "https://example.invalid/a b",
            "https://example.invalid/#x",
            "example.invalid",
        ] {
            assert_eq!(net.request(&Request::get(url)).err(), Some(INVALID_ARGUMENT), "{url}");
        }
        let smuggled = Request { headers: &[("Host", "other.invalid")], ..Request::get("https://example.invalid/") };
        assert_eq!(net.request(&smuggled).err(), Some(INVALID_ARGUMENT));
        let split = Request { headers: &[("X-A", "b\r\nHost: other.invalid")], ..Request::get("https://example.invalid/") };
        assert_eq!(net.request(&split).err(), Some(INVALID_ARGUMENT));
        let verb = Request { method: "CONNECT", ..Request::get("https://example.invalid/") };
        assert_eq!(net.request(&verb).err(), Some(INVALID_ARGUMENT));

        let desktop = host.desktop().unwrap();
        // Nothing of the plugin's has been clicked.
        assert_eq!(desktop.clipboard_text().err(), Some(DENIED));
        assert_eq!(desktop.edit_file("config.json").err(), Some(DENIED));
        context.clicked.store(now_ms(), Ordering::Relaxed);
        for name in ["..\\config.json", "sub\\config.json", "C:\\Windows\\win.ini", "config.json:stream", ""] {
            assert_eq!(desktop.edit_file(name).err(), Some(INVALID_ARGUMENT), "{name}");
        }
        assert_eq!(desktop.edit_file("missing.json").err(), Some(NOT_FOUND));
        // A click long ago is no click.
        context.clicked.store(1, Ordering::Relaxed);
        std::thread::sleep(Duration::from_millis(5));
        if now_ms() > 5_001 {
            assert_eq!(desktop.edit_file("missing.json").err(), Some(DENIED));
        }

        assert_eq!(desktop.read_file(&readable.join("a.bin"), 64), Ok(Some(b"twelve bytes".to_vec())));
        assert_eq!(desktop.read_file(&readable.join("a.bin"), 4).err(), Some(BUFFER_TOO_SMALL));
        assert_eq!(desktop.read_file(&readable.join("missing.bin"), 64), Ok(None));
        assert_eq!(desktop.read_file(&harness.root.join("other.bin"), 64).err(), Some(DENIED));
        assert_eq!(desktop.read_file(&readable.join("..").join("other.bin"), 64).err(), Some(DENIED));
        assert_eq!(desktop.read_file(Path::new("readable\\a.bin"), 64).err(), Some(DENIED));

        for name in ["setup.exe", "..\\a.bin", "noextension", "a.bin:stream"] {
            assert_eq!(desktop.save_file(name, b"x").err(), Some(INVALID_ARGUMENT), "{name}");
        }

        // Windows seals for the user and opens what it sealed, with the
        // same entropy and with none; anything else it will not open.
        for entropy in [b"salt".as_slice(), b""] {
            let sealed = desktop.protect(b"kept", entropy).unwrap();
            assert!(!sealed.windows(4).any(|part| part == b"kept"));
            assert_eq!(desktop.unprotect(&sealed, entropy), Ok(b"kept".to_vec()));
            assert_eq!(desktop.unprotect(&sealed, b"other").err(), Some(ERROR));
        }
        assert_eq!(desktop.unprotect(b"never sealed", b"").err(), Some(ERROR));
        let dialog = Dialog { title: "T", body: "B", markdown: false, buttons: &[], image: None, active: None };
        let crowded = Dialog { buttons: &["1", "2", "3", "4", "5", "6"], ..dialog };
        assert_eq!(desktop.show(&crowded).err(), Some(INVALID_ARGUMENT));
        let unlabelled = Dialog { buttons: &["Older", ""], ..dialog };
        assert_eq!(desktop.show(&unlabelled).err(), Some(INVALID_ARGUMENT));
        let picture = Dialog { image: Some(b"<svg/>"), ..dialog };
        assert_eq!(desktop.show(&picture).err(), Some(UNSUPPORTED));
        // A dialog its plugin no longer wants closes before it is ever seen.
        let unwanted = Dialog { active: Some(&|| false), ..dialog };
        assert_eq!(desktop.show(&unwanted), Ok(DialogOutcome::Invalidated));
        assert_eq!(desktop.ask("T", "OK", Some(&|| false)), Ok(None));
        assert_eq!(context.dialogs.load(Ordering::Relaxed), 0);

        let devices = host.devices().unwrap();
        let key = SecurityKeyRequest {
            relying_party: "example.com",
            client_data: "{}",
            credential: &[1; 16],
            hmac_salt: None,
            attachment: 2,
            user_verification: 1,
            timeout: Duration::ZERO,
        };
        assert_eq!(devices.security_key(&key).err(), Some(DENIED));
        let guid = 0x5a5a5a5a_5a5a_5a5a_5a5a_5a5a5a5a5a5a;
        let other = UsbDevice { vendor: 0x1209, product: 0x4f4b, interface_guid: guid, interface: 0 };
        assert_eq!(devices.usb(&other).err().map(|error| error.status), Some(DENIED));
        // Approved, and not plugged in: no interface has this made-up GUID.
        let approved = UsbDevice { product: 0x53c1, ..other };
        assert_eq!(devices.usb(&approved).err().map(|error| error.status), Some(NOT_FOUND));

        // A plugin with the capabilities and nothing approved under them.
        let bare = TestHarness::new("system.bare", &["net", "desktop", "devices"]);
        let host = bare.host();
        bare.ctx().as_ref().clicked.store(now_ms(), Ordering::Relaxed);
        assert_eq!(host.net().unwrap().request(&Request::get("https://example.invalid/")).err(), Some(DENIED));
        let desktop = host.desktop().unwrap();
        assert_eq!(desktop.clipboard_text().err(), Some(DENIED));
        assert_eq!(desktop.edit_file("config.json").err(), Some(DENIED));
        assert_eq!(desktop.show(&dialog).err(), Some(DENIED));
        assert_eq!(desktop.ask("T", "OK", None).err(), Some(DENIED));
        assert_eq!(desktop.save_file("a.bin", b"x").err(), Some(DENIED));
        assert_eq!(desktop.read_file(&readable.join("a.bin"), 64).err(), Some(DENIED));
        assert_eq!(desktop.protect(b"kept", b"").err(), Some(DENIED));
        assert_eq!(desktop.unprotect(b"sealed", b"").err(), Some(DENIED));
        let local = SecurityKeyRequest { relying_party: "localhost", ..key };
        assert_eq!(host.devices().unwrap().security_key(&local).err(), Some(DENIED));
        assert_eq!(host.devices().unwrap().usb(&approved).err().map(|error| error.status), Some(DENIED));

        // And one without the capabilities gets no table at all.
        let none = TestHarness::new("system.none", &[]);
        assert_eq!(none.host().net().err(), Some(DENIED));
        assert_eq!(none.host().desktop().err(), Some(DENIED));
        assert_eq!(none.host().devices().err(), Some(DENIED));
    }

    #[test]
    fn manifests_say_how_far_each_capability_reaches() {
        let manifest = |extra: &str| {
            let text = format!(
                r#"{{"id":"scoped.test","name":"Scoped","version":"1.0.0","library":"scoped.dll","abi_major":1,"min_abi_minor":6{extra}}}"#
            );
            serde_json::from_str::<Manifest>(&text).map_err(|error| error.to_string()).and_then(|manifest| {
                validate_manifest(&manifest)?;
                Ok(manifest)
            })
        };
        let scoped = manifest(
            r#","capabilities":["net","desktop","devices"],"permissions":{"net":["api.example.com"],"desktop":["dialogs"],"read":["%APPDATA%\\discord"],"environment":["APPDATA"],"security_key":["localhost"],"usb":["1209:53c1"]}"#,
        )
        .unwrap();
        assert!(scoped.requested().contains("net:api.example.com") && !scoped.requested().contains("devices"));
        // The manifest that is written back keeps them.
        let kept: Manifest = serde_json::from_str(&serde_json::to_string(&scoped).unwrap()).unwrap();
        assert_eq!(kept.permissions, scoped.permissions);
        assert!(!serde_json::to_string(&manifest("").unwrap()).unwrap().contains("permissions"));
        for refused in [
            // A scope without the capability it narrows.
            r#","permissions":{"net":["api.example.com"]}"#,
            r#","capabilities":["net"],"permissions":{"usb":["1209:53c1"]}"#,
            // Not a public host's whole name.
            r#","capabilities":["net"],"permissions":{"net":["localhost"]}"#,
            r#","capabilities":["net"],"permissions":{"net":["127.0.0.1"]}"#,
            r#","capabilities":["net"],"permissions":{"net":["*.example.com"]}"#,
            r#","capabilities":["net"],"permissions":{"net":["example.com/path"]}"#,
            r#","capabilities":["desktop"],"permissions":{"desktop":["everything"]}"#,
            r#","capabilities":["desktop"],"permissions":{"read":["relative\\path"]}"#,
            r#","capabilities":["desktop"],"permissions":{"read":["C:\\Users\\..\\Windows"]}"#,
            r#","permissions":{"environment":["PATH"]}"#,
            r#","permissions":{"environment":["lower"]}"#,
            r#","capabilities":["devices"],"permissions":{"usb":["1209"]}"#,
            r#","permissions":{"sudo":["yes"]}"#,
        ] {
            assert!(manifest(refused).is_err(), "{refused}");
        }
    }

    #[test]
    fn a_plugin_that_never_starts_is_ended_and_nothing_of_it_is_kept() {
        let (root, paths, logger) = temp_workspace("never-starts");
        let _one = fixture_plugin(&paths, "hang=start
");
        let mut manager = Manager::new(paths, null_mut(), logger);
        let reports = manager.reconcile();
        assert_eq!(reports[0].state, "failed");
        assert!(reports[0].error.as_deref().unwrap().contains("did not answer"), "{:?}", reports[0].error);
        assert!(manager.loaded.is_empty());
        assert!(manager.pinned.is_empty());
        assert!(manager.loader_degraded.is_none());

        drop(manager);
        protoncord_sandbox::launch::Container::forget(&grants::container_name("protoncord.test.escape"));
        let _ = fs::remove_dir_all(&root);
    }

    fn temp_workspace(label: &str) -> (PathBuf, Paths, Arc<Logger>) {
        let seq = HARNESS_SEQ.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "protoncord-manager-{label}-{}-{seq}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        let paths = Paths {
            plugins: root.join("plugins"),
            data: root.join("data"),
            shadow: root.join("shadow"),
            runner: runner(),
        };
        fs::create_dir_all(&paths.plugins).unwrap();
        fs::create_dir_all(&paths.data).unwrap();
        let logger = Arc::new(Logger::create(&root).unwrap());
        (root, paths, logger)
    }

    #[test]
    fn startup_ui_reads_enabled_manifests_and_defers_new_hooks() {
        let (root, paths, logger) = temp_workspace("startup-ui");
        let dir = paths.plugins.join("arbitrary folder");
        fs::create_dir(&dir).unwrap();
        fs::write(
            dir.join("plugin.json"),
            include_str!("../../plugins/translate/plugin.json"),
        )
        .unwrap();
        assert_eq!(
            startup_ui(&paths.plugins),
            crate::startup::UiFeatures::default()
        );
        set_enabled(&dir, true).unwrap();
        let mut manager = Manager::new(paths.clone(), null_mut(), logger);
        let reports = manager.reconcile();
        assert_eq!(reports[0].state, "restart required");
        assert!(reports[0].enabled);
        assert!(manager.loaded.is_empty());
        let next = startup_ui(&paths.plugins);
        assert!(next.translation);
        assert!(!next.messaging && !next.theme);
        assert!(!next.needs_restart(&["translation".into()]));
        assert!(next.needs_restart(&["messaging".into()]));
        fs::write(
            dir.join("plugin.json"),
            include_str!("../../plugins/secure-messaging/plugin.json"),
        )
        .unwrap();
        set_enabled(&dir, true).unwrap();
        let next = startup_ui(&paths.plugins);
        assert!(next.messaging && !next.translation);
        set_enabled(&dir, false).unwrap();
        assert_eq!(manager.reconcile()[0].state, "disabled");
        let themes = root.join("themes");
        fs::create_dir_all(themes.join("example")).unwrap();
        fs::write(themes.join("example/theme.json"), r#"{"name":"Example"}"#).unwrap();
        assert!(!crate::theme::has_saved_theme(&themes));
        crate::theme::save_active(&themes, Some("missing")).unwrap();
        assert!(!crate::theme::has_saved_theme(&themes));
        crate::theme::save_active(&themes, Some("example")).unwrap();
        assert!(crate::theme::has_saved_theme(&themes));
        crate::theme::save_active(&themes, None).unwrap();
        assert!(!crate::theme::has_saved_theme(&themes));
        drop(manager);
        fs::remove_dir_all(root).unwrap();
    }

    fn make_fake_loaded(
        id: &str,
        plugin_dir: &Path,
        root: &Path,
        paths: &Paths,
        logger: &Arc<Logger>,
        descriptor: &'static PluginDescriptorV1,
    ) -> Loaded {
        let (context, api) = PluginContext::new(
            id.into(),
            paths.data.join(id),
            BTreeSet::new(),
            Arc::clone(logger),
            null_mut(),
            TaskScheduler::global(),
        );
        let copy = root.join(format!("shadow-{id}"));
        Loaded {
            id: id.into(),
            directory: plugin_dir.to_owned(),
            stamp: 0,
            library_path: copy.join(format!("{id}.dll")),
            copy,
            cached_copy: false,
            module: null_mut(),
            context,
            api,
            lifecycle: LifecycleRunner::new(id),
            instance: null_mut(),
            descriptor,
        }
    }

    #[test]
    fn a_manifest_may_declare_the_settings_page_shown_before_the_plugin_has_run() {
        let with = |settings: &str| {
            let text = format!(
                r#"{{"id":"example.plugin","name":"Example","version":"1.0.0","library":"example.dll","abi_major":{ABI_MAJOR},"min_abi_minor":0,"settings":{settings}}}"#
            );
            serde_json::from_str::<Manifest>(&text)
                .map_err(|error| error.to_string())
                .and_then(|manifest| validate_manifest(&manifest).map(|()| manifest))
        };
        let manifest = with(
            r#"{"title":"Example","items":[{"kind":"section","title":"Options"},{"kind":"switch","id":"a","title":"A","checked":true},{"kind":"button","id":"go","title":"Go","label":"Go"}]}"#,
        )
        .unwrap();
        let report = PluginReport::from_manifest(Path::new("example"), &manifest, "disabled");
        let page = report.settings.expect("the declared page is reported");
        assert_eq!(page.title, "Example");
        assert_eq!(
            page.items[1],
            settings::PageItem::Switch { id: "a".into(), title: "A".into(), subtitle: String::new(), checked: true, look: settings::Look::default() }
        );
        // Rows may fold away, be searched with, and say what is typed in them.
        let manifest = with(
            r#"{"title":"Example","items":[{"kind":"text","title":"More","tag":"New"},{"kind":"input","id":"find","title":"","search":true,"hint":"Find one","under":true}]}"#,
        )
        .unwrap();
        let items = manifest.settings.clone().unwrap().items;
        assert!(!items[0].is_under() && items[1].is_under());
        assert_eq!(items[0].look().unwrap().tag, "New");
        assert!(items[1].look().is_some_and(|look| look.search && look.hint == "Find one"));
        // It survives the manifest being written back, as a switch does it.
        assert!(serde_json::to_string(&manifest).unwrap().contains(r#""settings""#));
        for refused in [
            r#"{"title":" "}"#,
            r#"{"title":"Example","items":[{"kind":"switch","id":"","title":"A"}]}"#,
            r#"{"title":"Example","items":[{"kind":"switch","id":"a b","title":"A"}]}"#,
            r#"{"title":"Example","items":[{"kind":"switch","id":"a","title":"A"},{"kind":"button","id":"a","title":"B","label":"B"}]}"#,
            r#"{"title":"Example","items":[{"kind":"section","title":""}]}"#,
            r#"{"title":"Example","items":[{"kind":"slider","id":"a","title":"A"}]}"#,
        ] {
            assert!(with(refused).is_err(), "{refused}");
        }
    }

    #[test]
    fn tags_come_from_the_one_list() {
        let with = |tags: &str| {
            let text = format!(
                r#"{{"id":"example.tags","name":"Example","version":"1","library":"example.dll","abi_major":{ABI_MAJOR},"min_abi_minor":0,"tags":{tags}}}"#
            );
            validate_manifest(&serde_json::from_str::<Manifest>(&text).unwrap())
        };
        assert!(with("[]").is_ok());
        assert!(with(r#"["Chat","Utility"]"#).is_ok());
        assert!(with(r#"["Chat","Utility","Fun"]"#).is_ok());
        assert!(with(r#"["Chat","Utility","Fun","Media"]"#).is_err());
        assert!(with(r#"["chat"]"#).is_err());
        assert!(with(r#"["Chat","Chat"]"#).is_err());
    }

    /// Every bundled plugin's manifest is one this host loads, with the
    /// settings page it declares.
    #[test]
    fn bundled_manifests_are_valid_and_declare_their_settings() {
        let plugins = Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("plugins");
        let mut seen = 0;
        for entry in fs::read_dir(&plugins).unwrap().flatten() {
            let path = entry.path().join("plugin.json");
            let Ok(text) = fs::read_to_string(&path) else { continue };
            let manifest: Manifest = serde_json::from_str(text.strip_prefix('\u{feff}').unwrap_or(&text))
                .unwrap_or_else(|error| panic!("{}: {error}", path.display()));
            validate_manifest(&manifest).unwrap_or_else(|error| panic!("{}: {error}", path.display()));
            assert!(!manifest.tags.is_empty(), "{} has no tags", path.display());
            // A tile on the Plugins page draws two lines of it.
            let length = manifest.description.chars().count();
            assert!((1..=80).contains(&length), "{}: {length} characters", path.display());
            let page = manifest.settings.unwrap_or_else(|| panic!("{} declares no settings", path.display()));
            // One with nothing to set lists no rows, and its page opens on
            // its permissions.
            assert!(!page.title.is_empty() && !page.description.is_empty(), "{}", path.display());
            seen += 1;
        }
        assert!(seen >= 5, "found {seen} bundled plugins");
    }

    #[test]
    fn ids_are_conservative_and_path_safe() {
        assert!(valid_id("protoncord.diagnostics"));
        for invalid in [
            "",
            "UPPER",
            ".hidden",
            "trailing-",
            "two/slashes",
            "under_score",
        ] {
            assert!(!valid_id(invalid), "{invalid}");
        }
    }

    #[test]
    fn ignores_a_byte_order_mark() {
        assert_eq!(without_bom("\u{feff}{}"), "{}");
        assert_eq!(without_bom("{}"), "{}");
    }

    #[test]
    fn manifests_reject_library_paths_and_accept_v1_2_capabilities() {
        let mut manifest = Manifest {
            id: "test.plugin".into(),
            name: "Test".into(),
            version: "1.0.0".into(),
            library: "..\\evil.dll".into(),
            abi_major: ABI_MAJOR,
            min_abi_minor: ABI_MINOR,
            enabled: true,
            capabilities: vec![
                "window".into(),
                "settings".into(),
                "features".into(),
                "tasks".into(),
                "storage".into(),
                "secrets".into(),
            ],
            description: String::new(),
            authors: vec![],
            permissions: Scopes::default(),
            settings: None,
            tags: vec![],
            programs: vec![],
        };
        assert!(validate_manifest(&manifest).is_err());
        manifest.library = "test.dll".into();
        assert!(validate_manifest(&manifest).is_ok());
        manifest.tags = vec!["Reactions".into(), "Fun".into()];
        assert!(validate_manifest(&manifest).is_ok());
        manifest.tags.push("Fun".into());
        assert!(validate_manifest(&manifest).is_err(), "a tag twice");
        manifest.tags = vec!["Reactions".into(), "Games".into()];
        assert!(validate_manifest(&manifest).is_err(), "not a plugin tag");
        manifest.tags = vec!["Chat".into(), "Fun".into(), "Media".into(), "Utility".into()];
        assert!(validate_manifest(&manifest).is_err(), "four tags");
        manifest.tags.clear();
        manifest.capabilities.push("unknown".into());
        assert!(validate_manifest(&manifest).is_err());
        manifest.capabilities.pop();
        manifest.tags = vec!["Notifications".into(), "Voice".into()];
        assert!(validate_manifest(&manifest).is_ok());
        for tags in [vec!["Notes"], vec!["Chat", "Chat"], vec!["Chat", "Fun", "Media", "Voice"]] {
            manifest.tags = tags.into_iter().map(String::from).collect();
            assert!(validate_manifest(&manifest).is_err(), "{:?}", manifest.tags);
        }
    }

    #[test]
    fn fingerprints_follow_the_dlls() {
        let directory =
            std::env::temp_dir().join(format!("protoncord-fingerprint-{}", std::process::id()));
        fs::create_dir_all(&directory).unwrap();
        let manifest: Manifest = serde_json::from_str(
            r#"{"id":"a.b","name":"A","version":"1","library":"a.dll","abi_major":1,"min_abi_minor":0}"#,
        )
        .unwrap();
        fs::write(directory.join("a.dll"), b"one").unwrap();
        let allowed = manifest.permissions.clone();
        let first = fingerprint(&directory, &manifest, &allowed);
        fs::write(directory.join("a.dll"), b"three").unwrap();
        assert_ne!(first, fingerprint(&directory, &manifest, &allowed));
        // What the user allows it is part of what it runs as.
        let more = Scopes { messages: vec!["read".to_owned()], ..Scopes::default() };
        assert_ne!(fingerprint(&directory, &manifest, &allowed), fingerprint(&directory, &manifest, &more));
        let _ = fs::remove_dir_all(&directory);
    }

    #[test]
    fn messaging_waits_for_a_session_and_refuses_plaintext() {
        let harness = TestHarness::new("test.messaging", &["messaging"]);
        // Standalone harnesses have no Phoenix send guard. Supply only the
        // harness's messaging table to exercise the SDK/host ABI directly.
        unsafe extern "C" fn fixture_lookup(
            context: *mut c_void,
            _: PcStr,
            minimum: u32,
            output: *mut *const c_void,
        ) -> Status {
            if minimum != 2 { return UNSUPPORTED; }
            unsafe { output.write((&raw const (*context.cast::<PluginContext>()).messaging).cast()) };
            OK
        }
        unsafe { (*harness.api.as_ref().unwrap().as_mut_ptr()).get_interface = fixture_lookup };
        {
            // The interface by itself allows nothing: each call needs the
            // permission for what it does.
            let api = harness.host().messaging().unwrap();
            assert_eq!(api.account(), Err(DENIED));
            assert_eq!(api.recipients(12), Err(DENIED));
            assert_eq!(api.channel_info(12), Err(DENIED));
            assert_eq!(api.fetch(12, 0), Err(DENIED));
            assert_eq!(api.set_projector(|_, _, _, _| None), Err(DENIED));
            assert_eq!(api.post_file(12, "", "pc-x-0.pcaf", &[1]), Err(DENIED));
        }
        let scopes: Scopes =
            serde_json::from_str(r#"{"messages":["read","display","send","files"],"account":["identity","conversations"]}"#).unwrap();
        assert!(harness.ctx().as_ref().granted.set(Granted { name: "Messaging".into(), scopes }).is_ok());
        {
            let api = harness.host().messaging().unwrap();
            // No Phoenix request has been seen, so there is no session and
            // nothing is sent anywhere. Without the send guard, where the
            // session is recognised, none ever comes: that is unsupported,
            // not something to wait for.
            assert!(crate::startup::site_status(crate::startup::SiteKind::SendGuard).is_err());
            assert_eq!(api.account(), Err(UNSUPPORTED));
            assert_eq!(api.recipients(12), Err(UNSUPPORTED));
            assert_eq!(api.channel_info(12), Err(UNSUPPORTED));
            assert_eq!(api.fetch(12, 0), Err(UNSUPPORTED));
            assert_eq!(api.post(12, "plaintext"), Err(DENIED));
            assert_eq!(api.post_file(12, "", "x", &[1]), Err(INVALID_ARGUMENT));
            assert_eq!(api.post_file(12, "", "pc-x-0.pcaf", &[]), Err(INVALID_ARGUMENT));
            // The offline Phoenix test can install rows in this same process.
            // Without them a plugin must never see a successful registration.
            match api.set_projector(|_, _, _, _| None) {
                Ok(()) => assert!(crate::projection::available()),
                Err(status) => assert_eq!(status, UNSUPPORTED),
            }
            let table = &harness.ctx().as_ref().messaging;
            // SAFETY: the harness owns this table. Clearing takes no user data.
            assert_eq!(unsafe { (table.set_projector)(table.context, None, null_mut()) }, OK);
        }
        // Simulate a legacy host that returns its table despite a newer request.
        // SAFETY: the harness owns this table and has no running plugin.
        unsafe { (*harness.ctx().as_mut_ptr()).messaging.version = 1 };
        assert_eq!(
            harness.host().messaging().err(),
            Some(protoncord_phoenix_api::INCOMPATIBLE_ABI)
        );
    }

    #[test]
    fn an_interface_allows_nothing_without_the_permissions_its_functions_need() {
        let harness =
            TestHarness::new("test.permissions", &["translation", "quests", "spotify", "blocked_messages"]);
        let context: *mut c_void = harness.ctx().as_mut_ptr().cast();
        let calls = |context: *mut c_void| {
            let mut account = 0u64;
            // SAFETY: the harness's own context, and arguments that are
            // each either nothing or the test's own.
            unsafe {
                [
                    extensions::configure_spotify(context, 0),
                    extensions::configure_blocked_messages(context, 0, null(), 0),
                    extensions::hide_quest_bar(context, 0),
                    extensions::configure_quests(context, PcStr::from_static("not json")),
                    extensions::set_translator(context, None, null_mut()),
                    extensions::finish_translation(context, 0, PcStr::from_static("text")),
                    extensions::quest_account(context, &mut account),
                    extensions::quest_request(
                        context,
                        1,
                        PcStr::from_static("GET"),
                        PcStr::from_static("/quests/@me"),
                        PcStr::from_static(""),
                        null_mut(),
                        null(),
                    ),
                ]
            }
        };
        assert_eq!(calls(context), [DENIED; 8]);
        // One permission opens only the functions that need it.
        let scopes: Scopes = serde_json::from_str(r#"{"messages":["hide","read_selected"],"discord":["connections"]}"#).unwrap();
        assert!(harness.ctx().as_ref().granted.set(Granted { name: "Some".into(), scopes }).is_ok());
        assert_eq!(calls(context), [OK, OK, DENIED, DENIED, OK, DENIED, DENIED, DENIED]);

        let every = TestHarness::new("test.permissions.every", &["translation", "quests", "spotify", "blocked_messages"]);
        let context: *mut c_void = every.ctx().as_mut_ptr().cast();
        let scopes: Scopes = serde_json::from_str(
            r#"{"messages":["hide","read","display"],"account":["identity"],"api":["quests"],"discord":["connections","interface"]}"#,
        )
        .unwrap();
        assert!(every.ctx().as_ref().granted.set(Granted { name: "Every".into(), scopes }).is_ok());
        let calls = calls(context);
        assert!(!calls.contains(&DENIED), "{calls:?}");
        // Reading every message covers the ones the user picks.
        assert_eq!(calls[4], OK);
    }

    #[test]
    fn a_build_without_a_features_place_still_hands_out_its_interface() {
        use protoncord_phoenix_api::{
            Command, CommandReply, EVENT_TYPING_START, MENU_EMOJI, MenuItem, SettingsItem, event_bit,
        };
        // No Phoenix is patched in a unit test, so none of its places were
        // found: the settings page and send guard among them.
        assert!(crate::startup::site_status(crate::startup::SiteKind::SettingsUi).is_err());
        let id = "test.runs.without";
        let harness = TestHarness::new(
            id,
            &[
                "settings", "menus", "events", "commands", "navigation", "presence", "profiles", "audio",
                "expressions", "messaging", "window",
            ],
        );
        let scopes: Scopes = serde_json::from_str(
            r#"{"discord":["interface","requests","notifications"],"account":["conversations","profiles","identity"],"messages":["rewrite"]}"#,
        )
        .unwrap();
        assert!(harness.ctx().as_ref().granted.set(Granted { name: "Runs Without".into(), scopes }).is_ok());
        let host = harness.host();

        // Every registration is checked as before, kept and answered OK,
        // and waits for a build that has its place.
        let settings = host.settings().expect("handed out without its page");
        assert_eq!(settings.publish_page("Runs without", "Kept for a build that has the page."), Ok(()));
        assert_eq!(settings.set_items(&[SettingsItem::Text { title: "Row", subtitle: "" }]), Ok(()));
        let menus = host.menus().unwrap();
        let item = |menu| MenuItem { menu, id: "copy", label: "Copy", flags: 0, icon: 0 };
        assert_eq!(menus.set_items(&[item(MENU_EMOJI)]), Ok(()));
        assert_eq!(menus.set_items(&[item(99)]), Err(INVALID_ARGUMENT));
        assert_eq!(host.events().unwrap().subscribe(event_bit(EVENT_TYPING_START), |_| {}), Ok(()));
        let command = Command { name: "runs-without", description: "Kept for a build that has commands", options: &[] };
        assert_eq!(host.commands().unwrap().set(&[command], |_| CommandReply::Nothing), Ok(()));
        assert_eq!(host.navigation().unwrap().watch(|_| {}), Ok(()));
        assert_eq!(host.presence().unwrap().set(|_| None), Ok(()));
        assert_eq!(host.profiles().unwrap().set(|_| None), Ok(()));
        assert_eq!(host.audio().unwrap().use_sound("message1", "mute"), Ok(()));
        // A GIF rule: the emoji rules' flag is another test's to check.
        assert_eq!(host.expressions().unwrap().set_rules(r#"{"gif_picker": {"pick": "insert"}}"#), Ok(()));
        assert_eq!(host.expressions().unwrap().set_rules("{bad"), Err(INVALID_ARGUMENT));

        // What asks for something only the missing place has says so.
        assert_eq!(host.presence().unwrap().get().err(), Some(UNSUPPORTED));
        assert_eq!(host.profiles().unwrap().get(1).err(), Some(UNSUPPORTED));
        let messaging = host.messaging().unwrap();
        assert_eq!(messaging.account().err(), Some(UNSUPPORTED));
        // Only the send guard asks an encryptor: without it the plugin is
        // refused rather than left believing its messages are encrypted.
        assert_eq!(messaging.set_encryptor(|_, _, _| None).err(), Some(UNSUPPORTED));
        // Without Phoenix's window there is no border to set.
        assert_eq!(host.window().err(), Some(UNSUPPORTED));

        // Its page lists what it runs without, and the log says each once.
        let missing = features::missing(id);
        for feature in [
            "settings page", "menus", "emoji menu", "events", "slash commands", "navigation", "presence", "profiles",
            "notification sounds", "GIF picks", "messaging",
        ] {
            assert!(missing.contains(&feature), "{feature}: {missing:?}");
        }
        host.settings().unwrap();
        let log = fs::read_to_string(harness.root.join("logs").join("latest.log")).unwrap();
        let said = "Runs Without: settings page is not available on this Discord build (";
        assert_eq!(log.matches(said).count(), 1, "{log}");
        assert!(log.contains("); the plugin runs without it"), "{log}");
        features::forget_missing(id);
    }

    #[test]
    fn a_failed_start_names_the_call_that_refused_it() {
        let harness = TestHarness::new("test.refused", &[]);
        let _ = generation::take_refusal();
        assert_eq!(harness.host().settings().err(), Some(DENIED));
        let refusal = generation::take_refusal();
        assert_eq!(refused_by(DENIED, refusal), " (refused by get_interface(\"protoncord.settings\"))");
        // A plugin that failed with something else is not said to have been
        // refused by it.
        assert_eq!(refused_by(ERROR, refusal), "");
        assert_eq!(refused_by(DENIED, None), "");
    }

    #[test]
    fn sdk_wrappers_enforce_capabilities_and_round_trip_all_v1_2_interfaces() {
        let denied = TestHarness::new("no.caps", &[]);
        assert_eq!(denied.host().features().err(), Some(DENIED));
        assert_eq!(denied.host().tasks().err(), Some(DENIED));
        assert_eq!(denied.host().storage().err(), Some(DENIED));
        assert_eq!(denied.host().secrets().err(), Some(DENIED));

        // Roadmap interface lookup returns PC_UNSUPPORTED consistently with
        // `protoncord.features`, while unknown names return PC_NOT_FOUND.
        let mut table: *const c_void = null();
        assert_eq!(
            unsafe {
                host_get_interface(
                    denied.ctx().as_mut_ptr().cast(),
                    PcStr::from_static("protoncord.session"),
                    1,
                    &mut table,
                )
            },
            UNSUPPORTED
        );
        assert!(table.is_null());
        assert_eq!(
            unsafe {
                host_get_interface(
                    denied.ctx().as_mut_ptr().cast(),
                    PcStr::from_static("protoncord.does-not-exist"),
                    1,
                    &mut table,
                )
            },
            NOT_FOUND
        );

        let harness = TestHarness::new("full.sdk", &["features", "tasks", "storage", "secrets"]);
        let host = harness.host();

        // Features
        let features = host.features().unwrap();
        let all = features.list().unwrap();
        assert!(
            all.iter()
                .any(|f| { f.name == TASKS_INTERFACE_NAME && f.state == FeatureState::Available })
        );
        assert!(
            all.iter()
                .any(|f| { f.name == "protoncord.policy" && f.state == FeatureState::Unsupported })
        );
        let storage_info = features.get(STORAGE_INTERFACE_NAME).unwrap().unwrap();
        assert_eq!(storage_info.state, FeatureState::Available);
        assert_eq!(features.get("protoncord.nope").unwrap(), None);

        // Storage (commit, abort on drop, single writer, prefix list)
        let storage = host.storage().unwrap();
        let mut tx = storage.begin_write("state").unwrap();
        tx.put(b"a:1", b"one").unwrap();
        tx.put(b"a:2", b"two").unwrap();
        assert_eq!(storage.begin_write("state").err(), Some(CONFLICT));
        tx.commit().unwrap();

        {
            let mut aborted = storage.begin_write("state").unwrap();
            aborted.put(b"a:1", b"rolled-back").unwrap();
            // Dropping without commit aborts automatically.
        }
        let read = storage.begin_read("state").unwrap();
        assert_eq!(read.get(b"a:1").unwrap(), Some(b"one".to_vec()));
        assert_eq!(
            read.list_prefix(b"a:").unwrap(),
            vec![b"a:1".to_vec(), b"a:2".to_vec()]
        );
        drop(read);

        // Secrets (round-trip and wrong-purpose failure)
        let secrets = host.secrets().unwrap();
        let sealed = secrets.protect("sdk.test", b"secret-bytes").unwrap();
        let opened = secrets.unprotect("sdk.test", &sealed).unwrap();
        assert_eq!(opened.as_slice(), b"secret-bytes");
        assert_eq!(
            secrets.unprotect("wrong.purpose", &sealed).err(),
            Some(DENIED)
        );

        // Tasks (spawn + repeating timer + drain stops all further callbacks)
        let tasks = host.tasks().unwrap();
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_task = Arc::clone(&hits);
        let spawned = tasks
            .spawn(move || {
                hits_task.fetch_add(1, Ordering::SeqCst);
            })
            .unwrap();
        let hits_timer = Arc::clone(&hits);
        let repeating = tasks
            .every(
                Duration::from_millis(5),
                Duration::from_millis(5),
                move || {
                    hits_timer.fetch_add(1, Ordering::SeqCst);
                    TimerAction::Continue
                },
            )
            .unwrap();

        let deadline = Instant::now() + Duration::from_secs(30);
        while hits.load(Ordering::SeqCst) < 3 && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(5));
        }
        assert!(hits.load(Ordering::SeqCst) >= 3);

        // Begin unload drain while handles are still held (simulating hot-unload).
        let ctx = harness.ctx().as_ref();
        ctx.begin_drain();
        ctx.scheduler.revoke_generation(ctx.generation.id());
        assert_eq!(ctx.generation.wait_drained(Duration::from_secs(2)), Ok(()));
        let after_drain = hits.load(Ordering::SeqCst);

        // New host calls from the drained generation are rejected.
        assert_eq!(host.storage().err(), Some(INVALID_STATE));
        assert_eq!(storage.begin_read("state").err(), Some(INVALID_STATE));
        assert_eq!(secrets.protect("sdk.test", b"x").err(), Some(INVALID_STATE));
        assert_eq!(tasks.spawn(|| {}).err(), Some(INVALID_STATE));

        // Dropping handles during destroy is idempotent and never crashes.
        drop(repeating);
        drop(spawned);
        thread::sleep(Duration::from_millis(60));
        assert_eq!(hits.load(Ordering::SeqCst), after_drain);
    }

    #[test]
    fn host_validates_descriptor_and_timer_prefixes_and_nullable_callbacks() {
        #[repr(C, align(8))]
        struct PrefixOnly {
            struct_size: u32,
            version: u32,
        }

        let manifest = Manifest {
            id: "prefix.test".into(),
            name: "Prefix".into(),
            version: "1.0.0".into(),
            library: "prefix.dll".into(),
            abi_major: ABI_MAJOR,
            min_abi_minor: ABI_MINOR,
            enabled: true,
            capabilities: vec![],
            description: String::new(),
            authors: vec![],
            permissions: Scopes::default(),
            settings: None,
            tags: vec![],
            programs: vec![],
        };

        // 8-byte prefix-only descriptor must be rejected without reading past 8 bytes.
        let short_descriptor = PrefixOnly {
            struct_size: size_of::<PrefixOnly>() as u32,
            version: ABI_VERSION,
        };
        assert!(
            unsafe {
                validate_descriptor(
                    (&raw const short_descriptor).cast::<PluginDescriptorV1>(),
                    &manifest,
                )
            }
            .is_err()
        );

        // Full-size descriptor with NULL lifecycle fn pointers must be rejected without UB.
        #[repr(C, align(8))]
        struct RawNullDescriptor {
            struct_size: u32,
            abi_version: u32,
            rest: [u8; size_of::<PluginDescriptorV1>() - 8],
        }
        let null_fn_descriptor = RawNullDescriptor {
            struct_size: size_of::<PluginDescriptorV1>() as u32,
            abi_version: ABI_VERSION,
            rest: [0u8; size_of::<PluginDescriptorV1>() - 8],
        };
        let err = unsafe {
            validate_descriptor(
                (&raw const null_fn_descriptor).cast::<PluginDescriptorV1>(),
                &manifest,
            )
        }
        .err()
        .unwrap();
        assert!(err.contains("lifecycle"));

        // Truncated TimerSpecV1 and NULL callbacks through host ABI entry points.
        let harness = TestHarness::new("prefix.abi", &["features", "tasks", "storage"]);
        let ctx = harness.ctx().as_mut_ptr().cast::<c_void>();
        let short_spec = PrefixOnly {
            struct_size: size_of::<PrefixOnly>() as u32,
            version: TIMER_SPEC_VERSION,
        };
        unsafe extern "C" fn noop_task(_: *mut c_void, _: PcOp) -> Status {
            OK
        }
        let mut op: PcOp = 0;
        assert_eq!(
            unsafe {
                host_tasks_timer(
                    ctx,
                    (&raw const short_spec).cast::<TimerSpecV1>(),
                    Some(noop_task),
                    None,
                    null_mut(),
                    &mut op,
                )
            },
            INVALID_ARGUMENT
        );
        assert_eq!(
            unsafe { host_tasks_spawn(ctx, LANE_WORKER, None, None, null_mut(), &mut op) },
            INVALID_ARGUMENT
        );
        assert_eq!(
            unsafe { host_features_list(ctx, None, null_mut()) },
            INVALID_ARGUMENT
        );
        assert_eq!(
            unsafe {
                host_features_get(
                    ctx,
                    PcStr::from_static("protoncord.tasks"),
                    None,
                    null_mut(),
                )
            },
            INVALID_ARGUMENT
        );
        let mut tx = 0;
        assert_eq!(
            unsafe { host_storage_begin(ctx, PcStr::from_static("ns"), TX_READ, &mut tx) },
            OK
        );
        assert_eq!(
            unsafe {
                host_storage_list_prefix(ctx, tx, PcBytes::from_borrowed(b""), None, null_mut())
            },
            INVALID_ARGUMENT
        );
        assert_eq!(unsafe { host_storage_abort(ctx, tx) }, OK);
    }

    #[test]
    fn manager_pins_unresponsive_plugin_as_faulted_without_calling_stop_or_destroy() {
        static STOP_OR_DESTROY_CALLED: AtomicBool = AtomicBool::new(false);
        unsafe extern "C" fn noop_init(_: *const HostApiV1, _: *mut *mut c_void) -> Status {
            OK
        }
        unsafe extern "C" fn noop_start(_: *mut c_void) -> Status {
            OK
        }
        unsafe extern "C" fn record_stop(_: *mut c_void) -> Status {
            STOP_OR_DESTROY_CALLED.store(true, Ordering::SeqCst);
            OK
        }
        unsafe extern "C" fn record_destroy(_: *mut c_void) {
            STOP_OR_DESTROY_CALLED.store(true, Ordering::SeqCst);
        }

        static DESCRIPTOR: PluginDescriptorV1 = PluginDescriptorV1 {
            struct_size: size_of::<PluginDescriptorV1>() as u32,
            abi_version: ABI_VERSION,
            id: PcStr::from_static("faulty.plugin"),
            name: PcStr::from_static("Faulty"),
            version: PcStr::from_static("1.0.0"),
            capabilities: null(),
            capability_count: 0,
            flags: 0,
            init: noop_init,
            start: noop_start,
            stop: record_stop,
            destroy: record_destroy,
        };

        let (root, paths, logger) = temp_workspace("drain-fault");
        let plugin_dir = paths.plugins.join("faulty");
        fs::create_dir_all(&plugin_dir).unwrap();
        fs::write(
            plugin_dir.join("plugin.json"),
            r#"{"id":"faulty.plugin","name":"Faulty","version":"1.0.0","library":"faulty.dll","abi_major":1,"min_abi_minor":2,"enabled":false}"#,
        )
        .unwrap();

        let loaded = make_fake_loaded(
            "faulty.plugin",
            &plugin_dir,
            &root,
            &paths,
            &logger,
            &DESCRIPTOR,
        );
        let stuck_guard = loaded.context.as_ref().generation.try_enter().unwrap();

        let mut manager = Manager::new(paths, null_mut(), logger);
        manager.drain_timeout = Duration::from_millis(50);
        manager.loaded.push(loaded);

        STOP_OR_DESTROY_CALLED.store(false, Ordering::SeqCst);
        let reports = manager.reconcile();
        assert!(manager.loaded.is_empty());
        assert!(manager.pinned.contains_key("faulty.plugin"));
        assert!(!STOP_OR_DESTROY_CALLED.load(Ordering::SeqCst));
        assert_eq!(reports.len(), 1);
        assert_eq!(reports[0].state, "faulted");
        assert!(
            reports[0]
                .error
                .as_deref()
                .is_some_and(|text| text.contains("did not drain"))
        );

        // Re-enabling the manifest keeps reporting `faulted` rather than loading a second copy.
        set_enabled(&plugin_dir, true).unwrap();
        let reports_again = manager.reconcile();
        assert_eq!(reports_again[0].state, "faulted");
        assert!(manager.loaded.is_empty());

        drop(stuck_guard);
        drop(manager);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn stop_error_or_panic_pins_module_and_skips_destroy_on_unload_and_failed_start() {
        static DESTROY_CALLED: AtomicUsize = AtomicUsize::new(0);
        unsafe extern "C" fn noop_init(_: *const HostApiV1, _: *mut *mut c_void) -> Status {
            OK
        }
        unsafe extern "C" fn noop_start(_: *mut c_void) -> Status {
            OK
        }
        unsafe extern "C" fn error_stop(_: *mut c_void) -> Status {
            ERROR
        }
        unsafe extern "C" fn panic_stop(_: *mut c_void) -> Status {
            PLUGIN_PANICKED
        }
        unsafe extern "C" fn ok_stop(_: *mut c_void) -> Status {
            OK
        }
        unsafe extern "C" fn record_destroy(_: *mut c_void) {
            DESTROY_CALLED.fetch_add(1, Ordering::SeqCst);
        }

        static ERR_DESC: PluginDescriptorV1 = PluginDescriptorV1 {
            struct_size: size_of::<PluginDescriptorV1>() as u32,
            abi_version: ABI_VERSION,
            id: PcStr::from_static("err.stop"),
            name: PcStr::from_static("ErrStop"),
            version: PcStr::from_static("1.0.0"),
            capabilities: null(),
            capability_count: 0,
            flags: 0,
            init: noop_init,
            start: noop_start,
            stop: error_stop,
            destroy: record_destroy,
        };
        static PANIC_DESC: PluginDescriptorV1 = PluginDescriptorV1 {
            struct_size: size_of::<PluginDescriptorV1>() as u32,
            abi_version: ABI_VERSION,
            id: PcStr::from_static("panic.stop"),
            name: PcStr::from_static("PanicStop"),
            version: PcStr::from_static("1.0.0"),
            capabilities: null(),
            capability_count: 0,
            flags: 0,
            init: noop_init,
            start: noop_start,
            stop: panic_stop,
            destroy: record_destroy,
        };
        static OK_DESC: PluginDescriptorV1 = PluginDescriptorV1 {
            struct_size: size_of::<PluginDescriptorV1>() as u32,
            abi_version: ABI_VERSION,
            id: PcStr::from_static("ok.stop"),
            name: PcStr::from_static("OkStop"),
            version: PcStr::from_static("1.0.0"),
            capabilities: null(),
            capability_count: 0,
            flags: 0,
            init: noop_init,
            start: noop_start,
            stop: ok_stop,
            destroy: record_destroy,
        };

        DESTROY_CALLED.store(0, Ordering::SeqCst);
        let (root, paths, logger) = temp_workspace("stop-pin");
        let dir_err = paths.plugins.join("01-err");
        let dir_panic = paths.plugins.join("02-panic");
        fs::create_dir_all(&dir_err).unwrap();
        fs::create_dir_all(&dir_panic).unwrap();
        fs::write(
            dir_err.join("plugin.json"),
            r#"{"id":"err.stop","name":"ErrStop","version":"1.0.0","library":"err.dll","abi_major":1,"min_abi_minor":2,"enabled":false}"#,
        )
        .unwrap();
        fs::write(
            dir_panic.join("plugin.json"),
            r#"{"id":"panic.stop","name":"PanicStop","version":"1.0.0","library":"panic.dll","abi_major":1,"min_abi_minor":2,"enabled":false}"#,
        )
        .unwrap();

        let loaded_err = make_fake_loaded("err.stop", &dir_err, &root, &paths, &logger, &ERR_DESC);
        let gen_err = Arc::clone(&loaded_err.context.as_ref().generation);
        let loaded_panic = make_fake_loaded(
            "panic.stop",
            &dir_panic,
            &root,
            &paths,
            &logger,
            &PANIC_DESC,
        );
        let gen_panic = Arc::clone(&loaded_panic.context.as_ref().generation);

        let mut manager = Manager::new(paths.clone(), null_mut(), Arc::clone(&logger));
        manager.loaded.push(loaded_err);
        manager.loaded.push(loaded_panic);

        // 1. Unload path: both error-stop and panic-stop must pin and skip destroy.
        let reports = manager.reconcile();
        assert_eq!(DESTROY_CALLED.load(Ordering::SeqCst), 0);
        assert_eq!(gen_err.phase(), Phase::Faulted);
        assert_eq!(gen_panic.phase(), Phase::Faulted);
        assert!(manager.pinned.contains_key("err.stop"));
        assert!(manager.pinned.contains_key("panic.stop"));
        assert!(reports.iter().all(|r| r.state == "faulted"));

        // 2. Failed-start cleanup path: failing `stop` must also fault/pin and skip destroy.
        let (ctx_fail, api_fail) = PluginContext::new(
            "failed.start".into(),
            paths.data.join("failed.start"),
            BTreeSet::new(),
            Arc::clone(&logger),
            null_mut(),
            TaskScheduler::global(),
        );
        let gen_fail = Arc::clone(&ctx_fail.as_ref().generation);
        let res = manager.abort_failed_load(
            null_mut(),
            &root.join("copy-fail"),
            &root.join("copy-fail").join("failed.dll"),
            ctx_fail,
            api_fail,
            LifecycleRunner::new("failed.start"),
            Some((&ERR_DESC, null_mut())),
            "start failed with status -1".into(),
        );
        assert!(matches!(res, Err(LoadError::Faulted(_))));
        assert_eq!(gen_fail.phase(), Phase::Faulted);
        assert_eq!(DESTROY_CALLED.load(Ordering::SeqCst), 0);

        // 3. Failed-start cleanup where `stop` returns OK calls `destroy` and returns Failed (not Faulted).
        let (ctx_ok, api_ok) = PluginContext::new(
            "clean.start.fail".into(),
            paths.data.join("clean.start.fail"),
            BTreeSet::new(),
            Arc::clone(&logger),
            null_mut(),
            TaskScheduler::global(),
        );
        let res_ok = manager.abort_failed_load(
            null_mut(),
            &root.join("copy-ok"),
            &root.join("copy-ok").join("clean.dll"),
            ctx_ok,
            api_ok,
            LifecycleRunner::new("clean.start.fail"),
            Some((&OK_DESC, null_mut())),
            "start failed with status -1".into(),
        );
        assert!(matches!(res_ok, Err(LoadError::Failed(_))));
        assert_eq!(DESTROY_CALLED.load(Ordering::SeqCst), 1);

        drop(manager);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn manager_continues_reconciling_other_plugins_after_hung_lifecycle_call() {
        static RELEASE_HUNG: LazyLock<(Mutex<bool>, Condvar)> =
            LazyLock::new(|| (Mutex::new(false), Condvar::new()));
        static HUNG_DESTROY_CALLED: AtomicBool = AtomicBool::new(false);
        static GOOD_STOP_CALLED: AtomicBool = AtomicBool::new(false);
        static GOOD_DESTROY_CALLED: AtomicBool = AtomicBool::new(false);

        unsafe extern "C" fn noop_init(_: *const HostApiV1, _: *mut *mut c_void) -> Status {
            OK
        }
        unsafe extern "C" fn noop_start(_: *mut c_void) -> Status {
            OK
        }
        unsafe extern "C" fn hung_stop(_: *mut c_void) -> Status {
            let (lock, cv) = &*RELEASE_HUNG;
            let mut released = lock.lock().unwrap();
            while !*released {
                released = cv.wait(released).unwrap();
            }
            OK
        }
        unsafe extern "C" fn hung_destroy(_: *mut c_void) {
            HUNG_DESTROY_CALLED.store(true, Ordering::SeqCst);
        }
        unsafe extern "C" fn good_stop(_: *mut c_void) -> Status {
            GOOD_STOP_CALLED.store(true, Ordering::SeqCst);
            OK
        }
        unsafe extern "C" fn good_destroy(_: *mut c_void) {
            GOOD_DESTROY_CALLED.store(true, Ordering::SeqCst);
        }

        static HUNG_DESC: PluginDescriptorV1 = PluginDescriptorV1 {
            struct_size: size_of::<PluginDescriptorV1>() as u32,
            abi_version: ABI_VERSION,
            id: PcStr::from_static("hung.plugin"),
            name: PcStr::from_static("Hung"),
            version: PcStr::from_static("1.0.0"),
            capabilities: null(),
            capability_count: 0,
            flags: 0,
            init: noop_init,
            start: noop_start,
            stop: hung_stop,
            destroy: hung_destroy,
        };
        static GOOD_DESC: PluginDescriptorV1 = PluginDescriptorV1 {
            struct_size: size_of::<PluginDescriptorV1>() as u32,
            abi_version: ABI_VERSION,
            id: PcStr::from_static("good.plugin"),
            name: PcStr::from_static("Good"),
            version: PcStr::from_static("1.0.0"),
            capabilities: null(),
            capability_count: 0,
            flags: 0,
            init: noop_init,
            start: noop_start,
            stop: good_stop,
            destroy: good_destroy,
        };

        *RELEASE_HUNG.0.lock().unwrap() = false;
        HUNG_DESTROY_CALLED.store(false, Ordering::SeqCst);
        GOOD_STOP_CALLED.store(false, Ordering::SeqCst);
        GOOD_DESTROY_CALLED.store(false, Ordering::SeqCst);

        let (root, paths, logger) = temp_workspace("hung-lifecycle");
        let dir_hung = paths.plugins.join("01-hung");
        let dir_good = paths.plugins.join("02-good");
        fs::create_dir_all(&dir_hung).unwrap();
        fs::create_dir_all(&dir_good).unwrap();
        fs::write(
            dir_hung.join("plugin.json"),
            r#"{"id":"hung.plugin","name":"Hung","version":"1.0.0","library":"hung.dll","abi_major":1,"min_abi_minor":2,"enabled":false}"#,
        )
        .unwrap();
        fs::write(
            dir_good.join("plugin.json"),
            r#"{"id":"good.plugin","name":"Good","version":"1.0.0","library":"good.dll","abi_major":1,"min_abi_minor":2,"enabled":false}"#,
        )
        .unwrap();

        let loaded_hung =
            make_fake_loaded("hung.plugin", &dir_hung, &root, &paths, &logger, &HUNG_DESC);
        let gen_hung = Arc::clone(&loaded_hung.context.as_ref().generation);
        let loaded_good =
            make_fake_loaded("good.plugin", &dir_good, &root, &paths, &logger, &GOOD_DESC);

        // Run Manager on a dedicated owner thread, verifying trigger() never
        // blocks and the owner thread times out `01-hung` and finishes `02-good`.
        let signal = ReconcileSignal::new(true);
        let owner_signal = Arc::clone(&signal);
        let (done_tx, done_rx) = mpsc::channel();
        let owner = thread::spawn(move || {
            let mut manager = Manager::new(paths, null_mut(), logger);
            manager.lifecycle_timeout = STALL;
            manager.loaded.push(loaded_hung);
            manager.loaded.push(loaded_good);
            if owner_signal.wait_next() {
                let reports = manager.reconcile();
                let pinned_hung = manager.pinned.contains_key("hung.plugin");
                let loaded_empty = manager.loaded.is_empty();
                let _ = done_tx.send((reports, pinned_hung, loaded_empty));
            }
            // Wait until the test releases the hung stop thread before dropping pinned state.
            let _ = owner_signal.wait_next();
            drop(manager);
        });

        // Additional triggers while hung must return immediately without blocking.
        let trigger_start = Instant::now();
        signal.trigger();
        assert!(trigger_start.elapsed() < STALL / 2);

        let (reports, pinned_hung, loaded_empty) =
            done_rx.recv_timeout(Duration::from_secs(30)).unwrap();
        assert!(pinned_hung);
        assert!(loaded_empty);
        assert_eq!(gen_hung.phase(), Phase::Faulted);
        assert!(!HUNG_DESTROY_CALLED.load(Ordering::SeqCst));
        assert!(GOOD_STOP_CALLED.load(Ordering::SeqCst));
        assert!(GOOD_DESTROY_CALLED.load(Ordering::SeqCst));

        let hung_report = reports.iter().find(|r| r.id == "hung.plugin").unwrap();
        assert_eq!(hung_report.state, "faulted");
        assert!(
            hung_report
                .error
                .as_deref()
                .is_some_and(|msg| msg.contains("timed out"))
        );
        let good_report = reports.iter().find(|r| r.id == "good.plugin").unwrap();
        assert_eq!(good_report.state, "disabled");

        // Release the hung stop thread before cleaning up the owner thread.
        *RELEASE_HUNG.0.lock().unwrap() = true;
        RELEASE_HUNG.1.notify_all();
        thread::sleep(Duration::from_millis(30));
        signal.shutdown();
        owner.join().unwrap();
        let _ = fs::remove_dir_all(&root);
    }

    fn find_msvc_vcvars64() -> Option<PathBuf> {
        let vswhere =
            PathBuf::from(r"C:\Program Files (x86)\Microsoft Visual Studio\Installer\vswhere.exe");
        if !vswhere.exists() {
            return None;
        }
        let output = Command::new(vswhere)
            .args([
                "-latest",
                "-products",
                "*",
                "-requires",
                "Microsoft.VisualStudio.Component.VC.Tools.x86.x64",
                "-property",
                "installationPath",
            ])
            .output()
            .ok()?;
        if !output.status.success() {
            return None;
        }
        let install = String::from_utf8_lossy(&output.stdout).trim().to_owned();
        if install.is_empty() {
            return None;
        }
        let vcvars = PathBuf::from(install)
            .join("VC")
            .join("Auxiliary")
            .join("Build")
            .join("vcvars64.bat");
        vcvars.exists().then_some(vcvars)
    }

    #[test]
    fn cpp_plugin_built_against_public_header_exports_unmangled_query_and_runs() {
        let Some(vcvars) = find_msvc_vcvars64() else {
            return;
        };
        let (root, paths, logger) = temp_workspace("cpp-abi");
        let build_dir = root.join("build");
        fs::create_dir_all(&build_dir).unwrap();
        let plugin_dir = paths.plugins.join("cpp-smoke");
        fs::create_dir_all(&plugin_dir).unwrap();

        // Notice: NO `extern "C"` in this .cpp file â€” it relies strictly on
        // the `extern "C"` guards in include/protoncord_plugin.h.
        let cpp_source = r#"
#include "protoncord_plugin.h"
#include <stdint.h>

static uint32_t g_instance_token = 1;

static pc_status PC_CALL cpp_init(const pc_host_api_v1 *api, void **instance) {
    if (!api || !instance) return PC_INVALID_ARGUMENT;
    *instance = &g_instance_token;
    return PC_OK;
}

static pc_status PC_CALL cpp_start(void *instance) {
    return instance == &g_instance_token ? PC_OK : PC_INVALID_ARGUMENT;
}

static pc_status PC_CALL cpp_stop(void *instance) {
    return instance == &g_instance_token ? PC_OK : PC_INVALID_ARGUMENT;
}

static void PC_CALL cpp_destroy(void *instance) {
    (void)instance;
}

static const uint8_t ID[] = "cpp.smoke";
static const uint8_t NAME[] = "CppSmoke";
static const uint8_t VER[] = "1.0.0";

static const pc_plugin_descriptor_v1 DESCRIPTOR = {
    sizeof(pc_plugin_descriptor_v1),
    PC_ABI_VERSION,
    { ID, sizeof(ID) - 1 },
    { NAME, sizeof(NAME) - 1 },
    { VER, sizeof(VER) - 1 },
    nullptr,
    0,
    0,
    cpp_init,
    cpp_start,
    cpp_stop,
    cpp_destroy
};

PC_EXPORT const pc_plugin_descriptor_v1 *PC_CALL protoncord_plugin_query_v1(uint32_t host_abi_version) {
    if ((host_abi_version >> 16) != PC_ABI_MAJOR) {
        return nullptr;
    }
    return &DESCRIPTOR;
}
"#;
        let cpp_path = build_dir.join("cpp_smoke.cpp");
        let obj_path = build_dir.join("cpp_smoke.obj");
        let dll_path = plugin_dir.join("cpp_smoke.dll");
        fs::write(&cpp_path, cpp_source).unwrap();

        let include_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .join("include");
        assert!(include_dir.join("protoncord_plugin.h").exists());

        let build_cmd = build_dir.join("build.cmd");
        let script = format!(
            "@echo off\r\ncall \"{}\" >NUL || exit /b 1\r\ncl /nologo /LD /W4 /WX /I\"{}\" \"{}\" /Fo\"{}\" /Fe\"{}\"\r\n",
            vcvars.display(),
            include_dir.display(),
            cpp_path.display(),
            obj_path.display(),
            dll_path.display(),
        );
        fs::write(&build_cmd, script).unwrap();
        let output = Command::new("cmd")
            .arg("/C")
            .arg(&build_cmd)
            .current_dir(&build_dir)
            .output()
            .expect("failed to invoke MSVC cl.exe");
        assert!(
            output.status.success(),
            "C++ plugin compile failed:\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(dll_path.exists());

        // Load and unload it through the manager, in a sandbox: that it is
        // found there shows the export is the unmangled
        // `protoncord_plugin_query_v1`.
        fs::write(
            plugin_dir.join("plugin.json"),
            r#"{"id":"cpp.smoke","name":"CppSmoke","version":"1.0.0","library":"cpp_smoke.dll","abi_major":1,"min_abi_minor":2,"enabled":true}"#,
        )
        .unwrap();
        let mut manager = Manager::new(paths, null_mut(), logger);
        let loaded_reports = manager.reconcile();
        assert_eq!(loaded_reports.len(), 1);
        assert_eq!(
            loaded_reports[0].state, "active",
            "{:?}",
            loaded_reports[0].error
        );
        assert_eq!(manager.loaded.len(), 1);

        set_enabled(&plugin_dir, false).unwrap();
        let unloaded_reports = manager.reconcile();
        assert_eq!(unloaded_reports[0].state, "disabled");
        assert!(manager.loaded.is_empty());
        assert!(manager.pinned.is_empty());

        drop(manager);
        protoncord_sandbox::launch::Container::forget(&grants::container_name("cpp.smoke"));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn change_notification_captures_writes_made_after_arm_and_rearms_cleanly() {
        let (root, paths, _) = temp_workspace("watcher");
        let mut notification = ChangeNotification::arm(&paths.plugins).unwrap();

        // Simulate a plugin folder appearing during initial reconciliation
        // (after arming, before the watcher enters WaitForSingleObject).
        let dropped = paths.plugins.join("dropped");
        fs::create_dir_all(&dropped).unwrap();
        fs::write(dropped.join("plugin.json"), b"{}").unwrap();

        assert!(matches!(notification.wait_event(2_000), WatchWait::Changed));

        // Dropping cancels the pending overlapped read and closes handles cleanly.
        drop(notification);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn plugin_keeps_its_lifecycle_thread_when_another_plugin_times_out() {
        static A_THREADS: LazyLock<Mutex<Vec<thread::ThreadId>>> =
            LazyLock::new(|| Mutex::new(Vec::new()));
        static B_RELEASE: LazyLock<(Mutex<bool>, Condvar)> =
            LazyLock::new(|| (Mutex::new(false), Condvar::new()));

        unsafe extern "C" fn a_init(_: *const HostApiV1, out: *mut *mut c_void) -> Status {
            A_THREADS.lock().unwrap().push(thread::current().id());
            unsafe { *out = 1usize as *mut c_void };
            OK
        }
        unsafe extern "C" fn a_start(_: *mut c_void) -> Status {
            A_THREADS.lock().unwrap().push(thread::current().id());
            OK
        }
        unsafe extern "C" fn a_stop(_: *mut c_void) -> Status {
            A_THREADS.lock().unwrap().push(thread::current().id());
            OK
        }
        unsafe extern "C" fn a_destroy(_: *mut c_void) {
            A_THREADS.lock().unwrap().push(thread::current().id());
        }
        unsafe extern "C" fn b_noop_init(_: *const HostApiV1, _: *mut *mut c_void) -> Status {
            OK
        }
        unsafe extern "C" fn b_noop_start(_: *mut c_void) -> Status {
            OK
        }
        unsafe extern "C" fn b_hung_stop(_: *mut c_void) -> Status {
            let (lock, cv) = &*B_RELEASE;
            let mut released = lock.lock().unwrap();
            while !*released {
                released = cv.wait(released).unwrap();
            }
            OK
        }
        unsafe extern "C" fn b_destroy(_: *mut c_void) {}

        static DESC_A: PluginDescriptorV1 = PluginDescriptorV1 {
            struct_size: size_of::<PluginDescriptorV1>() as u32,
            abi_version: ABI_VERSION,
            id: PcStr::from_static("affine.a"),
            name: PcStr::from_static("AffineA"),
            version: PcStr::from_static("1.0.0"),
            capabilities: null(),
            capability_count: 0,
            flags: 0,
            init: a_init,
            start: a_start,
            stop: a_stop,
            destroy: a_destroy,
        };
        static DESC_B: PluginDescriptorV1 = PluginDescriptorV1 {
            struct_size: size_of::<PluginDescriptorV1>() as u32,
            abi_version: ABI_VERSION,
            id: PcStr::from_static("hung.b"),
            name: PcStr::from_static("HungB"),
            version: PcStr::from_static("1.0.0"),
            capabilities: null(),
            capability_count: 0,
            flags: 0,
            init: b_noop_init,
            start: b_noop_start,
            stop: b_hung_stop,
            destroy: b_destroy,
        };

        A_THREADS.lock().unwrap().clear();
        *B_RELEASE.0.lock().unwrap() = false;

        let (root, paths, logger) = temp_workspace("thread-affinity");
        let dir_a = paths.plugins.join("02-a");
        let dir_b = paths.plugins.join("01-b");
        fs::create_dir_all(&dir_a).unwrap();
        fs::create_dir_all(&dir_b).unwrap();
        fs::write(
            dir_a.join("plugin.json"),
            r#"{"id":"affine.a","name":"AffineA","version":"1.0.0","library":"a.dll","abi_major":1,"min_abi_minor":2,"enabled":false}"#,
        )
        .unwrap();
        fs::write(
            dir_b.join("plugin.json"),
            r#"{"id":"hung.b","name":"HungB","version":"1.0.0","library":"b.dll","abi_major":1,"min_abi_minor":2,"enabled":false}"#,
        )
        .unwrap();

        let mut loaded_a = make_fake_loaded("affine.a", &dir_a, &root, &paths, &logger, &DESC_A);
        let api_addr = loaded_a.api.as_ptr() as usize;
        let inst_addr = loaded_a
            .lifecycle
            .run(Duration::from_secs(2), move || {
                let mut instance = null_mut();
                assert_eq!(
                    unsafe { a_init(api_addr as *const HostApiV1, &mut instance) },
                    OK
                );
                assert_eq!(unsafe { a_start(instance) }, OK);
                instance as usize
            })
            .unwrap();
        loaded_a.instance = inst_addr as *mut c_void;

        let loaded_b = make_fake_loaded("hung.b", &dir_b, &root, &paths, &logger, &DESC_B);

        let mut manager = Manager::new(paths, null_mut(), logger);
        manager.lifecycle_timeout = STALL;
        // Unload B first (which hangs and times out), then unload A.
        manager.loaded.push(loaded_b);
        manager.loaded.push(loaded_a);

        let reports = manager.reconcile();
        assert_eq!(
            reports.iter().find(|r| r.id == "hung.b").unwrap().state,
            "faulted"
        );
        assert_eq!(
            reports.iter().find(|r| r.id == "affine.a").unwrap().state,
            "disabled"
        );

        let recorded = A_THREADS.lock().unwrap().clone();
        assert_eq!(
            recorded.len(),
            4,
            "expected init, start, stop, destroy for A"
        );
        assert!(
            recorded.iter().all(|&tid| tid == recorded[0]),
            "plugin A moved across threads after plugin B timed out: {recorded:?}"
        );

        *B_RELEASE.0.lock().unwrap() = true;
        B_RELEASE.1.notify_all();
        thread::sleep(Duration::from_millis(30));
        drop(manager);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn faulted_drain_releases_storage_writer_lock_and_manager_drop_retains_contexts() {
        unsafe extern "C" fn noop_init(_: *const HostApiV1, _: *mut *mut c_void) -> Status {
            OK
        }
        unsafe extern "C" fn noop_start(_: *mut c_void) -> Status {
            OK
        }
        unsafe extern "C" fn noop_stop(_: *mut c_void) -> Status {
            OK
        }
        unsafe extern "C" fn noop_destroy(_: *mut c_void) {}

        static DESC: PluginDescriptorV1 = PluginDescriptorV1 {
            struct_size: size_of::<PluginDescriptorV1>() as u32,
            abi_version: ABI_VERSION,
            id: PcStr::from_static("locked.fault"),
            name: PcStr::from_static("LockedFault"),
            version: PcStr::from_static("1.0.0"),
            capabilities: null(),
            capability_count: 0,
            flags: 0,
            init: noop_init,
            start: noop_start,
            stop: noop_stop,
            destroy: noop_destroy,
        };

        let (root, paths, logger) = temp_workspace("fault-lock-release");
        let plugin_dir = paths.plugins.join("locked");
        fs::create_dir_all(&plugin_dir).unwrap();
        fs::write(
            plugin_dir.join("plugin.json"),
            r#"{"id":"locked.fault","name":"LockedFault","version":"1.0.0","library":"locked.dll","abi_major":1,"min_abi_minor":2,"enabled":false}"#,
        )
        .unwrap();

        let loaded = make_fake_loaded("locked.fault", &plugin_dir, &root, &paths, &logger, &DESC);
        let pinned_gen = Arc::clone(&loaded.context.as_ref().generation);
        let storage_root = paths.data.join("locked.fault").join("storage");

        // Open an uncommitted write transaction holding the OS writer lock.
        let _leaked_tx = loaded
            .context
            .as_ref()
            .store
            .begin("state", protoncord_phoenix_api::TX_WRITE)
            .unwrap();
        let peer_store = PluginStorage::new(storage_root.clone());
        assert_eq!(
            peer_store.begin("state", protoncord_phoenix_api::TX_WRITE),
            Err(CONFLICT)
        );

        // Hold an in-flight guard so unload drain times out and pins the plugin.
        let stuck_guard = pinned_gen.try_enter().unwrap();
        let mut manager = Manager::new(paths.clone(), null_mut(), Arc::clone(&logger));
        manager.drain_timeout = Duration::from_millis(50);
        manager.loaded.push(loaded);

        let reports = manager.reconcile();
        assert_eq!(reports[0].state, "faulted");
        assert!(manager.pinned.contains_key("locked.fault"));

        // Even though the plugin is pinned, its idle writer lock was released
        // so another Phoenix instance can acquire TX_WRITE immediately.
        let peer_tx = peer_store
            .begin("state", protoncord_phoenix_api::TX_WRITE)
            .expect("faulted generation must release idle writer lock");
        assert_eq!(peer_store.abort(peer_tx), OK);

        // Also keep a live Loaded plugin in manager and drop Manager to
        // simulate an unexpected owner-thread unwind: RawBox allocations for
        // both Pinned and Loaded entries must be retained (never freed).
        let live_loaded = make_fake_loaded("live.keep", &plugin_dir, &root, &paths, &logger, &DESC);
        let live_gen = Arc::clone(&live_loaded.context.as_ref().generation);
        manager.loaded.push(live_loaded);

        drop(stuck_guard);
        drop(manager);
        assert!(
            Arc::strong_count(&pinned_gen) >= 2,
            "dropping Manager must retain pinned PluginContext for process lifetime"
        );
        assert!(
            Arc::strong_count(&live_gen) >= 2,
            "dropping Manager must retain live PluginContext on unexpected unwind"
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn watcher_recovers_after_initial_arm_failure_and_keeps_reconciling() {
        let (root, paths, logger) = temp_workspace("watcher-recover");
        // Remove the plugins folder so initial arming fails (`notification = None`).
        fs::remove_dir_all(&paths.plugins).unwrap();

        let signal = ReconcileSignal::new(false);
        let watcher_signal = Arc::clone(&signal);
        let watch_root = paths.plugins.clone();
        let watch_logger = Arc::clone(&logger);
        let (armed_tx, armed_rx) = mpsc::sync_channel(1);
        let handle = thread::spawn(move || {
            watch_with_config(
                watch_root,
                watcher_signal,
                watch_logger,
                50,
                Duration::from_millis(25),
                Duration::from_millis(50),
                Some(armed_tx),
            );
        });
        armed_rx.recv().unwrap();

        // While the directory is still missing, degraded polling must still trigger reconciliation.
        assert!(signal.wait_next());

        // Now recreate the folder; the watcher should re-arm and trigger on new files.
        fs::create_dir_all(&paths.plugins).unwrap();
        let deadline = Instant::now() + Duration::from_secs(30);
        let mut saw_event = false;
        while Instant::now() < deadline {
            fs::write(paths.plugins.join("probe.txt"), b"changed").unwrap();
            if signal.wait_next() {
                saw_event = true;
                break;
            }
        }
        assert!(
            saw_event,
            "watcher did not recover and signal after folder creation"
        );

        signal.shutdown();
        handle.join().unwrap();
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn stalled_lifecycle_thread_exit_times_out_and_pins_without_blocking_other_plugins() {
        static TLS_RELEASE: LazyLock<(Mutex<bool>, Condvar)> =
            LazyLock::new(|| (Mutex::new(false), Condvar::new()));
        static GOOD_DESTROYED: AtomicBool = AtomicBool::new(false);

        struct BlockingTls;
        impl Drop for BlockingTls {
            fn drop(&mut self) {
                let (lock, cv) = &*TLS_RELEASE;
                let mut released = lock.lock().unwrap();
                while !*released {
                    released = cv.wait(released).unwrap();
                }
            }
        }
        thread_local! {
            static STALL_ON_EXIT: std::cell::RefCell<Option<BlockingTls>> =
                const { std::cell::RefCell::new(None) };
        }

        unsafe extern "C" fn arm_tls_init(_: *const HostApiV1, out: *mut *mut c_void) -> Status {
            STALL_ON_EXIT.with(|slot| *slot.borrow_mut() = Some(BlockingTls));
            unsafe { *out = 1usize as *mut c_void };
            OK
        }
        unsafe extern "C" fn ok_start(_: *mut c_void) -> Status {
            OK
        }
        unsafe extern "C" fn ok_stop(_: *mut c_void) -> Status {
            OK
        }
        unsafe extern "C" fn ok_destroy(_: *mut c_void) {}
        unsafe extern "C" fn good_destroy(_: *mut c_void) {
            GOOD_DESTROYED.store(true, Ordering::SeqCst);
        }

        static STALL_DESC: PluginDescriptorV1 = PluginDescriptorV1 {
            struct_size: size_of::<PluginDescriptorV1>() as u32,
            abi_version: ABI_VERSION,
            id: PcStr::from_static("tls.stall"),
            name: PcStr::from_static("TlsStall"),
            version: PcStr::from_static("1.0.0"),
            capabilities: null(),
            capability_count: 0,
            flags: 0,
            init: arm_tls_init,
            start: ok_start,
            stop: ok_stop,
            destroy: ok_destroy,
        };
        static GOOD_DESC: PluginDescriptorV1 = PluginDescriptorV1 {
            struct_size: size_of::<PluginDescriptorV1>() as u32,
            abi_version: ABI_VERSION,
            id: PcStr::from_static("tls.good"),
            name: PcStr::from_static("TlsGood"),
            version: PcStr::from_static("1.0.0"),
            capabilities: null(),
            capability_count: 0,
            flags: 0,
            init: arm_tls_init,
            start: ok_start,
            stop: ok_stop,
            destroy: good_destroy,
        };

        *TLS_RELEASE.0.lock().unwrap() = false;
        GOOD_DESTROYED.store(false, Ordering::SeqCst);

        let (root, paths, logger) = temp_workspace("tls-exit-stall");
        let dir_stall = paths.plugins.join("01-stall");
        let dir_good = paths.plugins.join("02-good");
        fs::create_dir_all(&dir_stall).unwrap();
        fs::create_dir_all(&dir_good).unwrap();
        fs::write(
            dir_stall.join("plugin.json"),
            r#"{"id":"tls.stall","name":"TlsStall","version":"1.0.0","library":"s.dll","abi_major":1,"min_abi_minor":2,"enabled":false}"#,
        )
        .unwrap();
        fs::write(
            dir_good.join("plugin.json"),
            r#"{"id":"tls.good","name":"TlsGood","version":"1.0.0","library":"g.dll","abi_major":1,"min_abi_minor":2,"enabled":false}"#,
        )
        .unwrap();

        let mut loaded_stall =
            make_fake_loaded("tls.stall", &dir_stall, &root, &paths, &logger, &STALL_DESC);
        let gen_stall = Arc::clone(&loaded_stall.context.as_ref().generation);
        let api_addr = loaded_stall.api.as_ptr() as usize;
        let inst = loaded_stall
            .lifecycle
            .run(Duration::from_secs(2), move || {
                let mut instance = null_mut();
                assert_eq!(
                    unsafe { arm_tls_init(api_addr as *const HostApiV1, &mut instance) },
                    OK
                );
                instance as usize
            })
            .unwrap();
        loaded_stall.instance = inst as *mut c_void;

        let loaded_good =
            make_fake_loaded("tls.good", &dir_good, &root, &paths, &logger, &GOOD_DESC);

        let mut manager = Manager::new(paths, null_mut(), logger);
        manager.lifecycle_timeout = STALL;
        manager.loaded.push(loaded_stall);
        manager.loaded.push(loaded_good);

        let started = Instant::now();
        let reports = manager.reconcile();
        assert!(
            started.elapsed() < Duration::from_secs(15),
            "reconcile blocked indefinitely on stalled TLS destructor"
        );
        assert_eq!(
            reports.iter().find(|r| r.id == "tls.stall").unwrap().state,
            "faulted"
        );
        assert_eq!(
            reports.iter().find(|r| r.id == "tls.good").unwrap().state,
            "disabled"
        );
        assert_eq!(gen_stall.phase(), Phase::Faulted);
        assert!(manager.pinned.contains_key("tls.stall"));
        assert!(GOOD_DESTROYED.load(Ordering::SeqCst));

        *TLS_RELEASE.0.lock().unwrap() = true;
        TLS_RELEASE.1.notify_all();
        thread::sleep(Duration::from_millis(30));
        drop(manager);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn watcher_detects_replaced_plugins_directory_and_rearms() {
        let (root, paths, logger) = temp_workspace("watcher-replace");

        let signal = ReconcileSignal::new(false);
        let watcher_signal = Arc::clone(&signal);
        let watch_root = paths.plugins.clone();
        let watch_logger = Arc::clone(&logger);
        let (armed_tx, armed_rx) = mpsc::sync_channel(1);
        let handle = thread::spawn(move || {
            watch_with_config(
                watch_root,
                watcher_signal,
                watch_logger,
                50,
                Duration::from_millis(25),
                Duration::from_millis(50),
                Some(armed_tx),
            );
        });
        armed_rx.recv().unwrap();

        // Rename the watched directory and recreate a brand-new directory at the
        // exact same path (on Windows the open directory handle stays attached
        // to the renamed directory).
        let renamed = root.join("plugins-renamed");
        fs::rename(&paths.plugins, &renamed).unwrap();
        fs::create_dir_all(&paths.plugins).unwrap();

        // Wait for the watcher's identity check to trigger and re-arm on the new directory.
        assert!(signal.wait_next());
        thread::sleep(Duration::from_millis(120));
        // Clear any pending trigger from re-arming, then verify writes in the
        // REPLACEMENT directory now wake the re-armed watcher.
        let _ = {
            let mut st = signal.state.lock().unwrap();
            st.pending = false;
        };
        fs::write(paths.plugins.join("after-replace.txt"), b"hello").unwrap();
        let deadline = Instant::now() + Duration::from_secs(30);
        let mut saw_change = false;
        while Instant::now() < deadline {
            if signal.state.lock().unwrap().pending {
                saw_change = true;
                break;
            }
            thread::sleep(Duration::from_millis(20));
        }
        assert!(
            saw_change,
            "watcher did not detect writes in replacement plugins directory"
        );

        signal.shutdown();
        handle.join().unwrap();
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn a_renamed_plugin_takes_over_its_old_data_and_its_old_folder_is_not_loaded() {
        let (root, paths, logger) = temp_workspace("renamed");
        let (old, now) = grants::RENAMED[0];
        for (folder, id) in [("old", old), ("new", now)] {
            let directory = paths.plugins.join(folder);
            fs::create_dir_all(&directory).unwrap();
            let manifest = format!(
                r#"{{"id":"{id}","name":"N","version":"1","library":"n.dll","abi_major":{ABI_MAJOR},"min_abi_minor":0,"enabled":false}}"#
            );
            fs::write(directory.join("plugin.json"), manifest).unwrap();
        }
        fs::create_dir_all(paths.data.join(old).join("storage")).unwrap();
        fs::write(paths.data.join(old).join("storage").join("kept"), b"key").unwrap();
        // A host that did not know of the rename ran the new one already.
        fs::create_dir_all(paths.data.join(now).join("storage")).unwrap();
        fs::write(paths.data.join(now).join("storage").join("kept"), b"empty").unwrap();
        let mut manager = Manager::new(paths.clone(), null_mut(), logger);
        let reports = manager.reconcile();
        assert_eq!(reports.iter().map(|report| report.id.as_str()).collect::<Vec<_>>(), [now]);
        assert_eq!(fs::read(paths.data.join(now).join("storage").join("kept")).unwrap(), b"key");
        assert!(!paths.data.join(old).exists());
        let aside: Vec<String> = fs::read_dir(&paths.data)
            .unwrap()
            .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
            .filter(|name| name.starts_with(&format!("{now}.before-")))
            .collect();
        assert_eq!(aside.len(), 1, "what it had made is set aside, not lost");
        // Taken over once: an old folder made again later stays as it is.
        fs::create_dir_all(paths.data.join(old)).unwrap();
        manager.reconcile();
        assert!(paths.data.join(old).exists());
        assert_eq!(fs::read(paths.data.join(now).join("storage").join("kept")).unwrap(), b"key");
        fs::remove_dir_all(paths.data.join(old)).unwrap();
        // With the new one gone, the old one is a plugin like any other.
        fs::remove_dir_all(paths.plugins.join("new")).unwrap();
        assert_eq!(manager.reconcile().iter().map(|report| report.id.as_str()).collect::<Vec<_>>(), [old]);
        drop(manager);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn transient_scan_error_preserves_loaded_plugins() {
        static UNLOADED: AtomicBool = AtomicBool::new(false);
        unsafe extern "C" fn noop_init(_: *const HostApiV1, _: *mut *mut c_void) -> Status {
            OK
        }
        unsafe extern "C" fn noop_start(_: *mut c_void) -> Status {
            OK
        }
        unsafe extern "C" fn mark_stop(_: *mut c_void) -> Status {
            UNLOADED.store(true, Ordering::SeqCst);
            OK
        }
        unsafe extern "C" fn mark_destroy(_: *mut c_void) {
            UNLOADED.store(true, Ordering::SeqCst);
        }

        static DESC: PluginDescriptorV1 = PluginDescriptorV1 {
            struct_size: size_of::<PluginDescriptorV1>() as u32,
            abi_version: ABI_VERSION,
            id: PcStr::from_static("stay.alive"),
            name: PcStr::from_static("StayAlive"),
            version: PcStr::from_static("1.0.0"),
            capabilities: null(),
            capability_count: 0,
            flags: 0,
            init: noop_init,
            start: noop_start,
            stop: mark_stop,
            destroy: mark_destroy,
        };

        UNLOADED.store(false, Ordering::SeqCst);
        let (root, paths, logger) = temp_workspace("scan-error");
        let plugin_dir = paths.plugins.join("stay");
        fs::create_dir_all(&plugin_dir).unwrap();
        let loaded = make_fake_loaded("stay.alive", &plugin_dir, &root, &paths, &logger, &DESC);

        let mut manager = Manager::new(paths.clone(), null_mut(), logger);
        manager.loaded.push(loaded);

        // Remove the plugins root so `fs::read_dir` returns an error.
        fs::remove_dir_all(&paths.plugins).unwrap();
        let _ = manager.reconcile();

        assert!(manager.last_scan_failed);
        assert_eq!(
            manager.loaded.len(),
            1,
            "transient scan error must not unload healthy plugins"
        );
        assert!(!UNLOADED.load(Ordering::SeqCst));

        drop(manager);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn failed_scan_schedules_backoff_retry_and_clears_on_recovery() {
        static STOPPED: AtomicBool = AtomicBool::new(false);
        unsafe extern "C" fn noop_init(_: *const HostApiV1, _: *mut *mut c_void) -> Status {
            OK
        }
        unsafe extern "C" fn noop_start(_: *mut c_void) -> Status {
            OK
        }
        unsafe extern "C" fn mark_stop(_: *mut c_void) -> Status {
            STOPPED.store(true, Ordering::SeqCst);
            OK
        }
        unsafe extern "C" fn noop_destroy(_: *mut c_void) {}

        static DESC: PluginDescriptorV1 = PluginDescriptorV1 {
            struct_size: size_of::<PluginDescriptorV1>() as u32,
            abi_version: ABI_VERSION,
            id: PcStr::from_static("retry.scan"),
            name: PcStr::from_static("RetryScan"),
            version: PcStr::from_static("1.0.0"),
            capabilities: null(),
            capability_count: 0,
            flags: 0,
            init: noop_init,
            start: noop_start,
            stop: mark_stop,
            destroy: noop_destroy,
        };

        STOPPED.store(false, Ordering::SeqCst);
        let (root, paths, logger) = temp_workspace("scan-retry");
        let plugin_dir = paths.plugins.join("retry");
        fs::create_dir_all(&plugin_dir).unwrap();
        let loaded = make_fake_loaded("retry.scan", &plugin_dir, &root, &paths, &logger, &DESC);
        // Remove the plugins root so the initial triggered reconcile fails to scan.
        fs::remove_dir_all(&paths.plugins).unwrap();

        let signal = ReconcileSignal::new(true);
        let owner_signal = Arc::clone(&signal);
        let mut manager = Manager::new(paths.clone(), null_mut(), logger);
        manager.loaded.push(loaded);

        let attempts = Arc::new(AtomicUsize::new(0));
        let owner_attempts = Arc::clone(&attempts);
        let recovered = Arc::new(AtomicBool::new(false));
        let owner_recovered = Arc::clone(&recovered);
        let handle = thread::spawn(move || {
            run_owner_loop(
                &mut manager,
                &owner_signal,
                Duration::from_millis(25),
                Duration::from_millis(50),
                |reports| {
                    owner_attempts.fetch_add(1, Ordering::SeqCst);
                    if reports
                        .iter()
                        .any(|r| r.id == "retry.scan" && r.state == "disabled")
                    {
                        owner_recovered.store(true, Ordering::SeqCst);
                    }
                },
            );
            manager
        });

        // Wait for at least one failed scan attempt; plugin must remain loaded.
        let deadline = Instant::now() + Duration::from_secs(30);
        while attempts.load(Ordering::SeqCst) == 0 && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(10));
        }
        assert!(attempts.load(Ordering::SeqCst) >= 1);
        assert!(!STOPPED.load(Ordering::SeqCst));

        // Stage the replacement plugins directory with the disabled manifest
        // complete before renaming it into place atomically, avoiding any
        // partial-fixture window during backoff retries, WITHOUT calling
        // `signal.trigger()`.
        let staged_root = root.join("plugins-staged");
        let staged_plugin_dir = staged_root.join("retry");
        fs::create_dir_all(&staged_plugin_dir).unwrap();
        fs::write(
            staged_plugin_dir.join("plugin.json"),
            r#"{"id":"retry.scan","name":"RetryScan","version":"1.0.0","library":"r.dll","abi_major":1,"min_abi_minor":2,"enabled":false}"#,
        )
        .unwrap();
        fs::rename(&staged_root, &paths.plugins).unwrap();

        // Wait for the recovered report to be published (after `attempts` has
        // been incremented) before capturing the post-recovery baseline.
        let deadline = Instant::now() + Duration::from_secs(30);
        while !recovered.load(Ordering::SeqCst) && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(10));
        }
        assert!(
            recovered.load(Ordering::SeqCst) && STOPPED.load(Ordering::SeqCst),
            "scheduled scan-error backoff retry did not reconcile pending disable"
        );

        // Once recovered, backoff clears and the loop stops polling on its own.
        let after_recovery = attempts.load(Ordering::SeqCst);
        thread::sleep(Duration::from_millis(120));
        assert_eq!(
            attempts.load(Ordering::SeqCst),
            after_recovery,
            "owner loop kept polling after scan recovered"
        );

        signal.shutdown();
        let manager = handle.join().unwrap();
        assert!(!manager.last_scan_failed);
        assert!(manager.loaded.is_empty());
        drop(manager);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn extra_module_reference_pins_host_allocations_instead_of_freeing() {
        unsafe extern "C" fn noop_init(_: *const HostApiV1, _: *mut *mut c_void) -> Status {
            OK
        }
        unsafe extern "C" fn noop_start(_: *mut c_void) -> Status {
            OK
        }
        unsafe extern "C" fn noop_stop(_: *mut c_void) -> Status {
            OK
        }
        unsafe extern "C" fn noop_destroy(_: *mut c_void) {}

        static DESC: PluginDescriptorV1 = PluginDescriptorV1 {
            struct_size: size_of::<PluginDescriptorV1>() as u32,
            abi_version: ABI_VERSION,
            id: PcStr::from_static("still.mapped"),
            name: PcStr::from_static("StillMapped"),
            version: PcStr::from_static("1.0.0"),
            capabilities: null(),
            capability_count: 0,
            flags: 0,
            init: noop_init,
            start: noop_start,
            stop: noop_stop,
            destroy: noop_destroy,
        };

        let (root, paths, logger) = temp_workspace("still-mapped");
        let plugin_dir = paths.plugins.join("mapped");
        fs::create_dir_all(&plugin_dir).unwrap();
        fs::write(
            plugin_dir.join("plugin.json"),
            r#"{"id":"still.mapped","name":"StillMapped","version":"1.0.0","library":"m.dll","abi_major":1,"min_abi_minor":2,"enabled":false}"#,
        )
        .unwrap();

        // The host is still in the middle of something the plugin asked for.
        fn still_answering(module: HMODULE, _: &Path) -> UnloadOutcome {
            UnloadOutcome::StillMapped(module)
        }
        let extra_ref = 0x1234usize as HMODULE;

        let mut loaded =
            make_fake_loaded("still.mapped", &plugin_dir, &root, &paths, &logger, &DESC);
        loaded.module = extra_ref;
        loaded.library_path = PathBuf::from("kernel32.dll");
        let generation = Arc::clone(&loaded.context.as_ref().generation);

        let mut manager = Manager::new(paths, null_mut(), logger);
        manager.unload_module_fn = still_answering;
        manager.loaded.push(loaded);

        let reports = manager.reconcile();
        assert_eq!(reports[0].state, "faulted");
        let pinned = manager.pinned.get("still.mapped").expect("plugin pinned");
        assert_eq!(pinned._module, extra_ref);
        assert_eq!(generation.phase(), Phase::Faulted);
        assert!(
            Arc::strong_count(&generation) >= 2,
            "context and API table must stay pinned when module remains mapped after FreeLibrary"
        );
        drop(manager);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn loader_timeout_enters_degraded_mode_and_suspends_loader_calls_without_blocking() {
        static LOADER_RELEASE: LazyLock<(Mutex<bool>, Condvar)> =
            LazyLock::new(|| (Mutex::new(false), Condvar::new()));
        static UNLOAD_CALLS: AtomicUsize = AtomicUsize::new(0);
        static LOAD_CALLS: AtomicUsize = AtomicUsize::new(0);
        static SECOND_STOPPED: AtomicBool = AtomicBool::new(false);

        fn blocking_unload(_: HMODULE, _: &Path) -> UnloadOutcome {
            UNLOAD_CALLS.fetch_add(1, Ordering::SeqCst);
            let (lock, cv) = &*LOADER_RELEASE;
            let mut released = lock.lock().unwrap();
            while !*released {
                released = cv.wait(released).unwrap();
            }
            UnloadOutcome::Unmapped
        }
        fn counting_load(_: &Code) -> io::Result<HMODULE> {
            LOAD_CALLS.fetch_add(1, Ordering::SeqCst);
            Err(io::Error::new(
                io::ErrorKind::NotFound,
                "should not be called",
            ))
        }

        unsafe extern "C" fn noop_init(_: *const HostApiV1, _: *mut *mut c_void) -> Status {
            OK
        }
        unsafe extern "C" fn noop_start(_: *mut c_void) -> Status {
            OK
        }
        unsafe extern "C" fn ok_stop(_: *mut c_void) -> Status {
            OK
        }
        unsafe extern "C" fn second_stop(_: *mut c_void) -> Status {
            SECOND_STOPPED.store(true, Ordering::SeqCst);
            OK
        }
        unsafe extern "C" fn noop_destroy(_: *mut c_void) {}

        static STALL_DESC: PluginDescriptorV1 = PluginDescriptorV1 {
            struct_size: size_of::<PluginDescriptorV1>() as u32,
            abi_version: ABI_VERSION,
            id: PcStr::from_static("loader.stall"),
            name: PcStr::from_static("LoaderStall"),
            version: PcStr::from_static("1.0.0"),
            capabilities: null(),
            capability_count: 0,
            flags: 0,
            init: noop_init,
            start: noop_start,
            stop: ok_stop,
            destroy: noop_destroy,
        };
        static SECOND_DESC: PluginDescriptorV1 = PluginDescriptorV1 {
            struct_size: size_of::<PluginDescriptorV1>() as u32,
            abi_version: ABI_VERSION,
            id: PcStr::from_static("loader.second"),
            name: PcStr::from_static("LoaderSecond"),
            version: PcStr::from_static("1.0.0"),
            capabilities: null(),
            capability_count: 0,
            flags: 0,
            init: noop_init,
            start: noop_start,
            stop: second_stop,
            destroy: noop_destroy,
        };

        *LOADER_RELEASE.0.lock().unwrap() = false;
        UNLOAD_CALLS.store(0, Ordering::SeqCst);
        LOAD_CALLS.store(0, Ordering::SeqCst);
        SECOND_STOPPED.store(false, Ordering::SeqCst);

        let (root, paths, logger) = temp_workspace("loader-degraded");
        let dir_stall = paths.plugins.join("01-stall");
        let dir_second = paths.plugins.join("02-second");
        let dir_new = paths.plugins.join("03-new");
        fs::create_dir_all(&dir_stall).unwrap();
        fs::create_dir_all(&dir_second).unwrap();
        fs::create_dir_all(&dir_new).unwrap();
        fs::write(
            dir_stall.join("plugin.json"),
            r#"{"id":"loader.stall","name":"LoaderStall","version":"1.0.0","library":"s.dll","abi_major":1,"min_abi_minor":2,"enabled":false}"#,
        )
        .unwrap();
        fs::write(
            dir_second.join("plugin.json"),
            r#"{"id":"loader.second","name":"LoaderSecond","version":"1.0.0","library":"g.dll","abi_major":1,"min_abi_minor":2,"enabled":false}"#,
        )
        .unwrap();
        fs::write(
            dir_new.join("plugin.json"),
            r#"{"id":"loader.new","name":"LoaderNew","version":"1.0.0","library":"n.dll","abi_major":1,"min_abi_minor":2,"enabled":true}"#,
        )
        .unwrap();
        fs::write(dir_new.join("n.dll"), b"fake").unwrap();

        let mut loaded_stall = make_fake_loaded(
            "loader.stall",
            &dir_stall,
            &root,
            &paths,
            &logger,
            &STALL_DESC,
        );
        loaded_stall.module = 0x1234usize as HMODULE;
        let mut loaded_second = make_fake_loaded(
            "loader.second",
            &dir_second,
            &root,
            &paths,
            &logger,
            &SECOND_DESC,
        );
        loaded_second.module = 0x5678usize as HMODULE;

        let mut manager = Manager::new(paths, null_mut(), logger);
        manager.lifecycle_timeout = STALL;
        manager.load_library_fn = counting_load;
        manager.unload_module_fn = blocking_unload;
        manager.loaded.push(loaded_stall);
        manager.loaded.push(loaded_second);

        let started = Instant::now();
        let reports = manager.reconcile();
        assert!(
            started.elapsed() < Duration::from_secs(15),
            "reconcile must bound stalled FreeLibrary and enter degraded mode"
        );
        assert!(manager.loader_degraded.is_some());
        // Only the first plugin invoked FreeLibrary; once degraded, the second
        // plugin stopped logically without calling FreeLibrary, and the third
        // plugin suspended LoadLibraryExW.
        assert_eq!(UNLOAD_CALLS.load(Ordering::SeqCst), 1);
        assert_eq!(LOAD_CALLS.load(Ordering::SeqCst), 0);
        assert!(SECOND_STOPPED.load(Ordering::SeqCst));
        assert_eq!(
            reports
                .iter()
                .find(|r| r.id == "loader.stall")
                .unwrap()
                .state,
            "faulted"
        );
        assert_eq!(
            reports
                .iter()
                .find(|r| r.id == "loader.second")
                .unwrap()
                .state,
            "faulted"
        );
        let new_report = reports.iter().find(|r| r.id == "loader.new").unwrap();
        assert_eq!(new_report.state, "failed");
        assert!(
            new_report
                .error
                .as_deref()
                .unwrap_or("")
                .contains("plugin loading suspended")
        );

        *LOADER_RELEASE.0.lock().unwrap() = true;
        LOADER_RELEASE.1.notify_all();
        thread::sleep(Duration::from_millis(30));
        drop(manager);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn unload_helper_exit_stall_and_getprocaddress_stall_bound_and_degrade() {
        static EXIT_RELEASE: LazyLock<(Mutex<bool>, Condvar)> =
            LazyLock::new(|| (Mutex::new(false), Condvar::new()));
        static RESOLVE_RELEASE: LazyLock<(Mutex<bool>, Condvar)> =
            LazyLock::new(|| (Mutex::new(false), Condvar::new()));

        struct BlockingExitTls;
        impl Drop for BlockingExitTls {
            fn drop(&mut self) {
                let (lock, cv) = &*EXIT_RELEASE;
                let mut released = lock.lock().unwrap();
                while !*released {
                    released = cv.wait(released).unwrap();
                }
            }
        }
        thread_local! {
            static UNLOAD_EXIT_STALL: std::cell::RefCell<Option<BlockingExitTls>> =
                const { std::cell::RefCell::new(None) };
        }

        // Publishes `Unmapped` immediately, then stalls during thread exit
        // (TLS destructor / `DLL_THREAD_DETACH` path).
        fn unload_stalls_on_thread_exit(_: HMODULE, _: &Path) -> UnloadOutcome {
            UNLOAD_EXIT_STALL.with(|slot| *slot.borrow_mut() = Some(BlockingExitTls));
            UnloadOutcome::Unmapped
        }
        fn fake_load_ok(_: &Code) -> io::Result<HMODULE> {
            Ok(0x9999usize as HMODULE)
        }
        fn blocking_resolve_query(_: HMODULE) -> Option<usize> {
            let (lock, cv) = &*RESOLVE_RELEASE;
            let mut released = lock.lock().unwrap();
            while !*released {
                released = cv.wait(released).unwrap();
            }
            None
        }

        *EXIT_RELEASE.0.lock().unwrap() = false;
        *RESOLVE_RELEASE.0.lock().unwrap() = false;

        // Safety watchdog: if a regression reintroduces an unbounded wait,
        // release both blockers after 20 seconds so the elapsed-time assertions
        // fail cleanly instead of hanging the test runner.
        let watchdog_done = Arc::new(AtomicBool::new(false));
        let watchdog_flag = Arc::clone(&watchdog_done);
        let watchdog = thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(20);
            while !watchdog_flag.load(Ordering::SeqCst) && Instant::now() < deadline {
                thread::sleep(Duration::from_millis(25));
            }
            if !watchdog_flag.load(Ordering::SeqCst) {
                *EXIT_RELEASE.0.lock().unwrap() = true;
                EXIT_RELEASE.1.notify_all();
                *RESOLVE_RELEASE.0.lock().unwrap() = true;
                RESOLVE_RELEASE.1.notify_all();
            }
        });

        // 1. Unload helper thread exit stall after sending `Unmapped` must still
        //    time out under the same deadline (never blocking indefinitely in `join`).
        let started = Instant::now();
        let outcome = unload_module_bounded(
            unload_stalls_on_thread_exit,
            0x4321usize as HMODULE,
            Path::new("fake.dll"),
            Duration::from_millis(80),
        );
        assert!(
            started.elapsed() < Duration::from_secs(15),
            "unload_module_bounded blocked indefinitely on stalled thread exit"
        );
        assert!(matches!(outcome, UnloadOutcome::TimedOut));

        // 2. Stalled `GetProcAddress` runs on the lifecycle thread, times out,
        //    pins the module as faulted, and enters loader-degraded mode.
        let (root, paths, logger) = temp_workspace("resolve-stall");
        let dir = paths.plugins.join("01-resolve");
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("plugin.json"),
            r#"{"id":"resolve.stall","name":"ResolveStall","version":"1.0.0","library":"r.dll","abi_major":1,"min_abi_minor":2,"enabled":true}"#,
        )
        .unwrap();
        fs::write(dir.join("r.dll"), b"fake").unwrap();

        let mut manager = Manager::new(paths, null_mut(), logger);
        manager.lifecycle_timeout = STALL;
        manager.load_library_fn = fake_load_ok;
        manager.resolve_query_fn = blocking_resolve_query;

        let started = Instant::now();
        let reports = manager.reconcile();
        assert!(
            started.elapsed() < Duration::from_secs(15),
            "reconcile blocked indefinitely on stalled GetProcAddress"
        );
        assert_eq!(reports[0].state, "faulted");
        assert!(manager.pinned.contains_key("resolve.stall"));
        assert!(manager.loader_degraded.is_some());

        watchdog_done.store(true, Ordering::SeqCst);
        *EXIT_RELEASE.0.lock().unwrap() = true;
        EXIT_RELEASE.1.notify_all();
        *RESOLVE_RELEASE.0.lock().unwrap() = true;
        RESOLVE_RELEASE.1.notify_all();
        let _ = watchdog.join();
        thread::sleep(Duration::from_millis(30));
        drop(manager);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn host_secrets_unprotect_returns_denied_for_all_oversized_ciphertexts_above_16mib() {
        let harness = TestHarness::new("oversized.secrets", &["secrets"]);
        let ctx = harness.ctx().as_mut_ptr().cast::<c_void>();
        let dummy: u8 = 0;

        // Valid non-null pointer with length > 16 MiB (beyond generic MAX_BYTES)
        // must still return PC_DENIED and zero `required`, not PC_INVALID_ARGUMENT.
        let mut required = 1234usize;
        let status = unsafe {
            host_secrets_unprotect(
                ctx,
                PcStr::from_static("vault"),
                PcBytes {
                    pointer: &raw const dummy,
                    length: MAX_BYTES + 1,
                },
                null_mut(),
                0,
                &mut required,
            )
        };
        assert_eq!(status, DENIED);
        assert_eq!(required, 0);

        // Invalid purposes (empty, > 256 bytes, or NUL-containing) must ALWAYS
        // return PC_INVALID_ARGUMENT for BOTH small and oversized ciphertexts.
        let too_long = "a".repeat(257);
        let with_nul = "bad\0purpose";
        for bad_purpose in [
            PcStr::from_static(""),
            PcStr {
                pointer: too_long.as_ptr(),
                length: too_long.len(),
            },
            PcStr {
                pointer: with_nul.as_ptr(),
                length: with_nul.len(),
            },
        ] {
            for len in [16usize, MAX_BYTES + 1] {
                let mut required = 1234usize;
                let status = unsafe {
                    host_secrets_unprotect(
                        ctx,
                        bad_purpose,
                        PcBytes {
                            pointer: &raw const dummy,
                            length: len,
                        },
                        null_mut(),
                        0,
                        &mut required,
                    )
                };
                assert_eq!(status, INVALID_ARGUMENT);
            }
        }

        // Malformed span (null pointer with non-zero length) still returns PC_INVALID_ARGUMENT.
        let mut required = 1234usize;
        let status = unsafe {
            host_secrets_unprotect(
                ctx,
                PcStr::from_static("vault"),
                PcBytes {
                    pointer: null(),
                    length: 16,
                },
                null_mut(),
                0,
                &mut required,
            )
        };
        assert_eq!(status, INVALID_ARGUMENT);
    }
}
