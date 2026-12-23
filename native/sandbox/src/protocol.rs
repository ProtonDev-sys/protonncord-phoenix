//! The calls that cross a link, by number. Both programs are built from
//! this one list, and a host only ever starts the plugin process that was
//! installed with it, so the numbers are free to change between versions.

/// What the host asks of the plugin's process.
pub mod plugin {
    /// Answer calls on a new link, on a thread of its own.
    pub const SERVE: u16 = 1;
    pub const LOAD: u16 = 2;
    pub const QUERY: u16 = 3;
    pub const INIT: u16 = 4;
    pub const START: u16 = 5;
    pub const STOP: u16 = 6;
    pub const DESTROY: u16 = 7;
    pub const TASK: u16 = 10;
    pub const DROP: u16 = 11;
    pub const UI_EVENT: u16 = 12;
    pub const ENCRYPT: u16 = 13;
    pub const DECRYPT: u16 = 14;
    /// Opening or sealing an edit, or projecting a message: all take the
    /// same three numbers and a text, and write a text.
    pub const REWRITE: u16 = 15;
    pub const SEAL_FILES: u16 = 16;
    /// Making the sealed copy of a forwarded message.
    pub const FORWARD: u16 = 19;
    /// A notification's account, channel, message, author and envelope.
    pub const NOTIFICATION_PREVIEW: u16 = 20;
    /// Sealing an edit that changes its message's files.
    pub const SEAL_EDIT: u16 = 21;
    pub const TRANSLATE: u16 = 17;
    /// Whether the thread that is waiting on a dialog still wants it.
    pub const ACTIVE: u16 = 18;
    /// A gateway event for the plugin's subscription.
    pub const EVENT: u16 = 230;
    /// A click on one of the plugin's menu items.
    pub const MENU_CLICK: u16 = 260;
    /// Running one of the plugin's slash commands.
    pub const COMMAND: u16 = 351;
    /// A channel the user opened, for the plugin's navigation watcher.
    pub const NAVIGATION_OPENED: u16 = 565;
    /// A presence about to be sent, for the plugin's hook.
    pub const PRESENCE: u16 = 620;
    /// A file of a message being sent, for the plugin's upload hook.
    pub const UPLOAD: u16 = 920;
}

/// What the plugin's process asks of the host.
pub mod host {
    /// A new link for another of the plugin's threads.
    pub const CONNECT: u16 = 1;
    pub const LOG: u16 = 2;
    pub const DATA_DIR: u16 = 3;
    pub const INTERFACE: u16 = 4;

    pub const WINDOW_SET_BORDER: u16 = 10;
    pub const WINDOW_RESET_BORDER: u16 = 11;

    pub const SETTINGS_PUBLISH_PAGE: u16 = 20;
    pub const SETTINGS_SET_ITEMS: u16 = 21;
    pub const SETTINGS_SET_HANDLER: u16 = 22;
    pub const SETTINGS_SET_COMPOSER: u16 = 23;
    pub const SETTINGS_SET_COMPOSER_MENU: u16 = 24;

    pub const FEATURES_LIST: u16 = 30;
    pub const FEATURES_GET: u16 = 31;

    pub const TASKS_SPAWN: u16 = 40;
    pub const TASKS_TIMER: u16 = 41;
    pub const TASKS_CANCEL: u16 = 42;

    pub const STORAGE_BEGIN: u16 = 50;
    pub const STORAGE_GET: u16 = 51;
    pub const STORAGE_PUT: u16 = 52;
    pub const STORAGE_DELETE: u16 = 53;
    pub const STORAGE_LIST_PREFIX: u16 = 54;
    pub const STORAGE_COMMIT: u16 = 55;
    pub const STORAGE_ABORT: u16 = 56;

    pub const SECRETS_PROTECT: u16 = 60;
    pub const SECRETS_UNPROTECT: u16 = 61;

    pub const MESSAGING_ACCOUNT: u16 = 70;
    pub const MESSAGING_RECIPIENTS: u16 = 71;
    pub const MESSAGING_SET_PROTECTED: u16 = 72;
    pub const MESSAGING_IS_PROTECTED: u16 = 73;
    pub const MESSAGING_SET_ENCRYPTOR: u16 = 74;
    pub const MESSAGING_POST: u16 = 75;
    pub const MESSAGING_FETCH: u16 = 76;
    pub const MESSAGING_REVEAL: u16 = 77;
    pub const MESSAGING_POST_FILE: u16 = 78;
    pub const MESSAGING_DOWNLOAD_ATTACHMENT: u16 = 79;
    pub const MESSAGING_CHANNEL_INFO: u16 = 80;
    pub const MESSAGING_SET_DECRYPTOR: u16 = 81;
    pub const MESSAGING_SET_PROJECTOR: u16 = 82;
    pub const MESSAGING_SERVE_MEDIA: u16 = 83;
    pub const MESSAGING_SET_FILE_SEALER: u16 = 84;
    pub const MESSAGING_INVALIDATE_PROJECTIONS: u16 = 85;
    pub const MESSAGING_SET_EDITOR: u16 = 86;
    pub const MESSAGING_SET_FORWARDER: u16 = 87;
    pub const MESSAGING_OPEN_SEALED: u16 = 88;
    pub const MESSAGING_SERVE_OPENED: u16 = 89;

    pub const TRANSLATION_SET_HANDLER: u16 = 90;
    pub const TRANSLATION_ACTIVE: u16 = 91;
    pub const TRANSLATION_FINISH: u16 = 92;
    // Messaging again: its own run of numbers is full.
    pub const MESSAGING_DISCARD_OPENED: u16 = 93;
    pub const MESSAGING_REPROJECT: u16 = 94;
    pub const MESSAGING_SET_NOTIFICATION_PREVIEW: u16 = 95;
    pub const MESSAGING_RECIPIENTS_AS: u16 = 96;
    pub const MESSAGING_CHANNEL_INFO_AS: u16 = 97;
    pub const MESSAGING_POST_AS: u16 = 98;
    pub const MESSAGING_ATTACHMENTS: u16 = 99;
    pub const MESSAGING_SET_FILE_PREPARER: u16 = 106;
    pub const MESSAGING_SET_EDIT_SEALER: u16 = 107;

    pub const QUESTS_HIDE_BAR: u16 = 100;
    pub const QUESTS_ACCOUNT: u16 = 101;
    pub const QUESTS_REQUEST: u16 = 102;
    pub const QUESTS_CONFIGURE: u16 = 103;
    pub const QUESTS_PUBLISH: u16 = 104;
    pub const QUESTS_NOTIFY: u16 = 105;

    pub const SPOTIFY_CONFIGURE: u16 = 110;
    pub const BLOCKED_MESSAGES_CONFIGURE: u16 = 111;

    pub const NET_REQUEST: u16 = 120;

    pub const DESKTOP_CLIPBOARD_TEXT: u16 = 130;
    pub const DESKTOP_EDIT_FILE: u16 = 131;
    pub const DESKTOP_SHOW: u16 = 132;
    pub const DESKTOP_ASK: u16 = 133;
    pub const DESKTOP_SAVE_FILE: u16 = 134;
    pub const DESKTOP_READ_FILE: u16 = 135;
    pub const DESKTOP_PROTECT: u16 = 136;
    pub const DESKTOP_UNPROTECT: u16 = 137;

    pub const DEVICES_SECURITY_KEY: u16 = 140;
    pub const DEVICES_USB_OPEN: u16 = 141;
    pub const DEVICES_USB_DESCRIBE: u16 = 142;
    pub const DEVICES_USB_WRITE: u16 = 143;
    pub const DEVICES_USB_READ: u16 = 144;
    pub const DEVICES_USB_RESET: u16 = 145;
    pub const DEVICES_USB_CLOSE: u16 = 146;

    pub const REQUESTS_SET_RULES: u16 = 150;
    pub const REQUESTS_SET_FLAGS: u16 = 151;
    pub const SETTINGS_SET_COMPOSER_ICON: u16 = 152;
    /// The settings interface's further calls.
    pub const SETTINGS_INPUT_TEXT: u16 = 500;
    pub const SEND_SET_HOOK: u16 = 153;

    pub const RENDER_SET_RENDERER: u16 = 200;
    pub const RENDER_REFRESH: u16 = 201;

    pub const EVENTS_SUBSCRIBE: u16 = 231;
    pub const EVENTS_NOTIFY: u16 = 232;
    pub const EVENTS_LOOKUP: u16 = 233;
    pub const EVENTS_LIST: u16 = 234;
    pub const EVENTS_SET_NOTIFICATION_RULES: u16 = 235;

    pub const THEME_READ: u16 = 290;
    pub const THEME_SELECT: u16 = 291;
    pub const THEME_COLOR: u16 = 292;
    pub const THEME_SET_LAYER: u16 = 293;

    pub const CLIENT_SET: u16 = 320;
    pub const CLIENT_CLEAR: u16 = 321;

    pub const MENUS_SET_ITEMS: u16 = 261;
    pub const MENUS_SET_HANDLER: u16 = 262;
    pub const DESKTOP_SET_CLIPBOARD_TEXT: u16 = 263;
    pub const DESKTOP_OPEN_LINK: u16 = 264;
    pub const DESKTOP_RUN: u16 = 265;
    pub const DESKTOP_START: u16 = 266;
    pub const DESKTOP_WRITE: u16 = 267;
    pub const DESKTOP_READ: u16 = 268;
    pub const DESKTOP_END: u16 = 269;
    pub const DESKTOP_ASK_PERMISSION: u16 = 270;
    pub const DESKTOP_GIVE_BACK: u16 = 271;
    pub const COMMANDS_SET: u16 = 350;
    pub const SEND_INSERT_TEXT: u16 = 352;
    pub const SEND_SET_AHEAD: u16 = 353;

    pub const EXPRESSIONS_SET_RULES: u16 = 410;
    pub const HEADER_SET_DECORATOR: u16 = 380;
    pub const HEADER_REFRESH: u16 = 381;
    pub const EXPRESSIONS_REACT: u16 = 411;
    pub const EXPRESSIONS_FAVORITES: u16 = 412;
    pub const EXPRESSIONS_SERVER: u16 = 413;
    pub const CHAT_EDIT_MESSAGE: u16 = 440;
    pub const CHAT_JUMP: u16 = 441;
    pub const CHAT_HISTORY: u16 = 442;
    pub const CHAT_SEARCH: u16 = 443;
    pub const CHAT_SHOW_LOCAL: u16 = 444;
    pub const CHAT_UPDATE_LOCAL: u16 = 445;
    pub const CHAT_HIDE_LOCAL: u16 = 446;
    pub const ACTIONS_POST: u16 = 470;
    pub const ACTIONS_PIN: u16 = 471;
    pub const ACTIONS_MEMBERS: u16 = 472;
    pub const ACTIONS_FRIEND_INVITES: u16 = 473;
    pub const ACTIONS_NOW_PLAYING: u16 = 474;
    pub const ACTIONS_REQUEST: u16 = 475;

    pub const PROFILES_SET_HOOK: u16 = 530;
    pub const PROFILES_GET: u16 = 531;
    pub const NAVIGATION_CURRENT: u16 = 560;
    pub const NAVIGATION_WATCH: u16 = 561;
    pub const NAVIGATION_SET_START_CHANNEL: u16 = 562;

    pub const PRESENCE_SET_HOOK: u16 = 620;
    pub const PRESENCE_REFRESH: u16 = 621;
    pub const PRESENCE_GET: u16 = 622;

    pub const CHANNELS_GUILD: u16 = 650;
    pub const CHANNELS_MEMBER: u16 = 651;
    pub const CHANNELS_GUILDS: u16 = 652;
    pub const CHANNELS_CHANNEL: u16 = 653;

    pub const AUDIO_SET_SOUND: u16 = 710;
    pub const AUDIO_CHOOSE_FILE: u16 = 711;

    pub const ACCOUNT_SESSIONS: u16 = 770;

    pub const SOUND_PLAY: u16 = 830;
    pub const SOUND_STOP: u16 = 831;
    pub const SOUND_ADD_KEY_SOUND: u16 = 832;
    pub const SOUND_CLEAR_KEY_SOUNDS: u16 = 833;

    pub const MEMBER_LIST_SET_DECORATOR: u16 = 860;
    pub const MEMBER_LIST_REFRESH: u16 = 861;

    pub const UPLOADS_SET_HOOK: u16 = 920;
    /// `protoncord.audio`'s `use_sound`, appended in ABI 1.9.
    pub const AUDIO_USE_SOUND: u16 = 921;

    pub const LISTS_SET_CHANNEL_NAMER: u16 = 950;
    pub const LISTS_REFRESH: u16 = 951;

    pub const OVERLAY_SHOW: u16 = 890;
    pub const OVERLAY_DRAW: u16 = 891;
    pub const OVERLAY_HIDE: u16 = 892;
    pub const OVERLAY_ADD_IMAGE: u16 = 893;
    pub const OVERLAY_REMOVE_IMAGE: u16 = 894;
    pub const OVERLAY_SET_HANDLER: u16 = 895;
    pub const OVERLAY_WINDOW: u16 = 896;

    pub const SHORTCUTS_SET: u16 = 980;
    pub const SHORTCUTS_SET_HANDLER: u16 = 981;

    pub const COMPOSER_SET_HANDLER: u16 = 990;
    pub const COMPOSER_SET_KEYS: u16 = 991;
    pub const COMPOSER_EDIT: u16 = 992;
    pub const COMPOSER_READ: u16 = 993;
}

/// The host's interfaces, in the order both sides keep their tables.
pub const INTERFACES: [&str; 44] = [
    protoncord_phoenix_api::WINDOW_INTERFACE_NAME,
    protoncord_phoenix_api::SETTINGS_INTERFACE_NAME,
    protoncord_phoenix_api::FEATURES_INTERFACE_NAME,
    protoncord_phoenix_api::TASKS_INTERFACE_NAME,
    protoncord_phoenix_api::STORAGE_INTERFACE_NAME,
    protoncord_phoenix_api::SECRETS_INTERFACE_NAME,
    protoncord_phoenix_api::MESSAGING_INTERFACE_NAME,
    protoncord_phoenix_api::TRANSLATION_INTERFACE_NAME,
    protoncord_phoenix_api::QUESTS_INTERFACE_NAME,
    protoncord_phoenix_api::SPOTIFY_INTERFACE_NAME,
    protoncord_phoenix_api::BLOCKED_MESSAGES_INTERFACE_NAME,
    protoncord_phoenix_api::NET_INTERFACE_NAME,
    protoncord_phoenix_api::DESKTOP_INTERFACE_NAME,
    protoncord_phoenix_api::DEVICES_INTERFACE_NAME,
    protoncord_phoenix_api::REQUESTS_INTERFACE_NAME,
    protoncord_phoenix_api::SEND_INTERFACE_NAME,
    protoncord_phoenix_api::RENDER_INTERFACE_NAME,
    protoncord_phoenix_api::EVENTS_INTERFACE_NAME,
    protoncord_phoenix_api::MENUS_INTERFACE_NAME,
    protoncord_phoenix_api::THEME_INTERFACE_NAME,
    protoncord_phoenix_api::CLIENT_INTERFACE_NAME,
    protoncord_phoenix_api::COMMANDS_INTERFACE_NAME,
    protoncord_phoenix_api::HEADER_INTERFACE_NAME,
    protoncord_phoenix_api::EXPRESSIONS_INTERFACE_NAME,
    protoncord_phoenix_api::CHAT_INTERFACE_NAME,
    protoncord_phoenix_api::ACTIONS_INTERFACE_NAME,
    // 26 is another interface's place in ABI 1.9.
    "protoncord.reserved-26",
    protoncord_phoenix_api::PROFILES_INTERFACE_NAME,
    protoncord_phoenix_api::NAVIGATION_INTERFACE_NAME,
    // 29 is another interface's place in ABI 1.9.
    "protoncord.reserved-29",
    protoncord_phoenix_api::PRESENCE_INTERFACE_NAME,
    protoncord_phoenix_api::CHANNELS_INTERFACE_NAME,
    // 32 is another interface's place in ABI 1.9.
    "protoncord.reserved-32",
    protoncord_phoenix_api::AUDIO_INTERFACE_NAME,
    // 34 is another interface's place in ABI 1.9.
    "protoncord.reserved-34",
    protoncord_phoenix_api::ACCOUNT_INTERFACE_NAME,
    // 36 is another interface's place in ABI 1.9.
    "protoncord.reserved-36",
    protoncord_phoenix_api::SOUND_INTERFACE_NAME,
    protoncord_phoenix_api::MEMBER_LIST_INTERFACE_NAME,
    protoncord_phoenix_api::OVERLAY_INTERFACE_NAME,
    protoncord_phoenix_api::UPLOADS_INTERFACE_NAME,
    protoncord_phoenix_api::LISTS_INTERFACE_NAME,
    protoncord_phoenix_api::SHORTCUTS_INTERFACE_NAME,
    protoncord_phoenix_api::COMPOSER_INTERFACE_NAME,
];

pub const WINDOW: usize = 0;
pub const SETTINGS: usize = 1;
pub const FEATURES: usize = 2;
pub const TASKS: usize = 3;
pub const STORAGE: usize = 4;
pub const SECRETS: usize = 5;
pub const MESSAGING: usize = 6;
pub const TRANSLATION: usize = 7;
pub const QUESTS: usize = 8;
pub const SPOTIFY: usize = 9;
pub const BLOCKED_MESSAGES: usize = 10;
pub const NET: usize = 11;
pub const DESKTOP: usize = 12;
pub const DEVICES: usize = 13;
pub const REQUESTS: usize = 14;
pub const SEND: usize = 15;
pub const RENDER: usize = 16;
pub const EVENTS: usize = 17;
pub const MENUS: usize = 18;
pub const THEME: usize = 19;
pub const CLIENT: usize = 20;
pub const COMMANDS: usize = 21;
pub const HEADER: usize = 22;
pub const EXPRESSIONS: usize = 23;
pub const CHAT: usize = 24;
pub const ACTIONS: usize = 25;
pub const PROFILES: usize = 27;
pub const NAVIGATION: usize = 28;
pub const PRESENCE: usize = 30;
pub const CHANNELS: usize = 31;
pub const AUDIO: usize = 33;
pub const ACCOUNT: usize = 35;
pub const SOUND: usize = 37;
pub const MEMBER_LIST: usize = 38;
pub const UPLOADS: usize = 40;
pub const OVERLAY: usize = 39;
pub const LISTS: usize = 41;
pub const SHORTCUTS: usize = 42;
pub const COMPOSER: usize = 43;
