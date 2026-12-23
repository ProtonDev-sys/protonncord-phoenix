#ifndef PROTONCORD_PLUGIN_H
#define PROTONCORD_PLUGIN_H

#include <stddef.h>
#include <stdint.h>

#if defined(_WIN32) && !defined(_WIN64)
#error ProtonCord Phoenix plugins require a 64-bit Windows target
#endif

#ifdef _MSC_VER
#define PC_CALL __cdecl
#define PC_EXPORT __declspec(dllexport)
#else
#define PC_CALL
#define PC_EXPORT
#endif

#ifdef __cplusplus
extern "C" {
#endif

#define PC_ABI_MAJOR 1u
#define PC_ABI_MINOR 9u
#define PC_ABI_VERSION ((PC_ABI_MAJOR << 16) | PC_ABI_MINOR)

typedef int32_t pc_status;
enum {
    PC_OK = 0,
    PC_ERROR = -1,
    PC_INVALID_ARGUMENT = -2,
    PC_UNSUPPORTED = -3,
    PC_DENIED = -4,
    PC_BUFFER_TOO_SMALL = -5,
    PC_NOT_FOUND = -6,
    PC_INCOMPATIBLE_ABI = -7,
    PC_INVALID_STATE = -8,
    PC_PLUGIN_PANICKED = -9,
    PC_CANCELLED = -10,
    PC_CONFLICT = -11,
    PC_TIMEOUT = -12
};

typedef uint64_t pc_id;
typedef uint64_t pc_handle;
typedef uint64_t pc_op;

#define PC_INVALID_HANDLE ((pc_handle)0)
#define PC_INVALID_OP ((pc_op)0)

typedef struct pc_str {
    const uint8_t *pointer;
    size_t length;
} pc_str;

typedef struct pc_bytes {
    const uint8_t *pointer;
    size_t length;
} pc_bytes;

/* Optional destructor called once by the host after a registered callback will
 * never run again, always before plugin unload drain completes. */
typedef void (PC_CALL *pc_drop_fn)(void *user);

typedef int32_t pc_log_level;
enum {
    PC_LOG_TRACE = 0,
    PC_LOG_DEBUG = 1,
    PC_LOG_INFO = 2,
    PC_LOG_WARN = 3,
    PC_LOG_ERROR = 4
};

typedef struct pc_host_api_v1 {
    uint32_t struct_size;
    uint32_t abi_version;
    void *context;
    void (PC_CALL *log)(void *context, pc_log_level level, pc_str message);
    pc_status (PC_CALL *data_dir)(void *context, uint8_t *output, size_t capacity, size_t *required);
    pc_status (PC_CALL *get_interface)(void *context, pc_str name, uint32_t minimum_version, const void **output);
} pc_host_api_v1;

/* Lookup "protoncord.window", version 1, with the "window" capability. */
typedef struct pc_window_api_v1 {
    uint32_t struct_size;
    uint32_t version;
    void *context;
    pc_status (PC_CALL *set_border_color)(void *context, uint32_t colorref);
    pc_status (PC_CALL *reset_border_color)(void *context);
} pc_window_api_v1;

/* Lookup "protoncord.settings", version 1, with the "settings" capability. */
typedef uint32_t pc_settings_item_kind;
enum {
    PC_SETTINGS_ITEM_TEXT = 0,   /* a line of text */
    PC_SETTINGS_ITEM_BUTTON = 1, /* clicking sends the item's id with value 0 */
    PC_SETTINGS_ITEM_SWITCH = 2, /* flipping sends the item's id with the new state */
    PC_SETTINGS_ITEM_SECTION = 3, /* a heading that starts a group of rows; since 1.6 */
    /* A line of text the user types, label holding it; checked marks a
       secret, whose text is never shown. A second line of label is what
       an empty one says is typed in it; one without a title and subtitle is
       as wide as the page. A third line is how it is set by hand, not
       typed: "slider <low> <high> <step> [unit]", "colour",
       "colour optional", "font", "table <column>|<column>" for rows
       parted by U+001E with cells parted by U+001F, or any of "people
       blocked chats channels servers" for IDs picked by name, with a
       fourth line for the item their menus have. Leaving it changed sends its id with value 0; input_text
       reads the text. Since 1.9. */
    PC_SETTINGS_ITEM_INPUT = 4,
    /* 2 to 16 options, the lines of label, with the one numbered checked
       chosen. Choosing one sends its id with the option's number. Since 1.9. */
    PC_SETTINGS_ITEM_CHOICE = 5,
    /* OR'd into a kind but SECTION: the row folds away under the row above
       it, whose title opens and closes it. An earlier 1.9 host refuses the
       page. */
    PC_SETTINGS_ITEM_UNDER = 0x100,
    /* OR'd into INPUT: Discord's search bar, whose text is sent as it is
       typed. An earlier 1.9 host refuses the page. */
    PC_SETTINGS_ITEM_SEARCH = 0x200
};

/* One row of a plugin's settings page, below its description. */
typedef struct pc_settings_item_v1 {
    uint32_t struct_size;
    pc_settings_item_kind kind;
    pc_str id;       /* ASCII, at most 64 bytes; unused for text */
    pc_str title;
    pc_str subtitle;
    pc_str label;    /* a button's label, an input's text, a choice's options,
                        a tag at the end of a text or a switch */
    uint8_t checked; /* a switch's state, a secret input, a choice's option */
    uint8_t reserved[7];
} pc_settings_item_v1;

typedef uint32_t pc_composer_state;
enum {
    PC_COMPOSER_HIDDEN = 0,
    PC_COMPOSER_NEUTRAL = 1,
    PC_COMPOSER_ACTIVE = 2,
    PC_COMPOSER_WARNING = 3,
    PC_COMPOSER_DANGER = 4,
    /* OR'd into a state: shown in DMs and group DMs only, never in a
       server's channels. An earlier 1.9 host returns PC_UNSUPPORTED. */
    PC_COMPOSER_DMS_ONLY = 0x100,
    /* Request a "composer:closed" event when the menu is dismissed. */
    PC_COMPOSER_NOTIFY_CLOSE = 0x200
};

/* Called on a host worker thread, never Phoenix's UI thread, so it may
   block. Composer clicks use the id "composer" and their channel; settings
   items use channel 0. value is a switch's new state, 0 otherwise. */
typedef void (PC_CALL *pc_ui_event_fn)(void *user, pc_str id, uint64_t channel, uint8_t value);

struct pc_text_sink_v1; /* below, with protoncord.messaging */

typedef struct pc_settings_api_v1 {
    uint32_t struct_size;
    uint32_t version;
    void *context;
    pc_status (PC_CALL *publish_page)(void *context, pc_str title, pc_str description);
    /* Replaces the page's rows; publish_page must have been called. */
    pc_status (PC_CALL *set_items)(void *context, const pc_settings_item_v1 *items, size_t count);
    /* Sets, or with NULL clears, the plugin's UI event handler. */
    pc_status (PC_CALL *set_handler)(void *context, pc_ui_event_fn handler, void *user);
    /* Shows the plugin's composer button in channel (0: every DM and group
       DM without a state of its own). */
    pc_status (PC_CALL *set_composer)(void *context, uint64_t channel, pc_composer_state state, pc_str tooltip);
    /* Sets the menu the plugin's composer button opens in channel: a dialog
       over the conversation with the title and subtitle, then the rows.
       Pass count == 0 and empty title to clear. */
    pc_status (PC_CALL *set_composer_menu)(
        void *context,
        uint64_t channel,
        pc_str title,
        pc_str subtitle,
        const pc_settings_item_v1 *items,
        size_t count
    );
    /* Since ABI 1.8, so check struct_size: gives the plugin's composer
       buttons one of Phoenix's icons by name, such as "Keyboard"; an empty
       name restores the lock. PC_NOT_FOUND when Phoenix has no such icon. */
    pc_status (PC_CALL *set_composer_icon)(void *context, pc_str icon);
    /* Since ABI 1.9, so check struct_size: what was typed into the text
       field id on the page (channel 0) or in channel's composer menu.
       PC_NOT_FOUND when there is no such field. */
    pc_status (PC_CALL *input_text)(void *context, pc_str id, uint64_t channel, const struct pc_text_sink_v1 *sink);
} pc_settings_api_v1;

/* Lookup "protoncord.features", version 1, with the "features" capability. */
typedef uint32_t pc_feature_kind;
enum {
    PC_FEATURE_INTERFACE = 1,
    PC_FEATURE_SITE = 2
};

typedef uint32_t pc_feature_state;
enum {
    PC_FEATURE_AVAILABLE = 1,
    PC_FEATURE_UNAVAILABLE = 2,
    PC_FEATURE_UNSUPPORTED = 3
};

typedef struct pc_feature_info_v1 {
    uint32_t struct_size;
    uint32_t version;
    pc_feature_kind kind;
    pc_feature_state state;
    uint32_t interface_version;
    uint32_t reserved;
    pc_str name;
    pc_str reason;
} pc_feature_info_v1;

/* Return PC_OK to continue, PC_CANCELLED to stop early, or an error status. */
typedef pc_status (PC_CALL *pc_feature_visitor_fn)(
    void *user,
    const pc_feature_info_v1 *feature
);

typedef struct pc_features_api_v1 {
    uint32_t struct_size;
    uint32_t version;
    void *context;
    pc_status (PC_CALL *list)(
        void *context,
        pc_feature_visitor_fn visitor,
        void *user
    );
    pc_status (PC_CALL *get)(
        void *context,
        pc_str name,
        pc_feature_visitor_fn visitor,
        void *user
    );
} pc_features_api_v1;

/* Lookup "protoncord.tasks", version 1, with the "tasks" capability. */
typedef uint32_t pc_lane;
enum {
    PC_LANE_WORKER = 1,
    PC_LANE_UI = 2,
    PC_LANE_EVENTS = 3
};

/* Runs on the requested lane. For repeating timers, returning any status
 * other than PC_OK (such as PC_CANCELLED) stops further ticks. */
typedef pc_status (PC_CALL *pc_task_fn)(void *user, pc_op op);

typedef struct pc_timer_spec_v1 {
    uint32_t struct_size;
    uint32_t version;
    pc_lane lane;
    uint32_t flags;
    uint64_t delay_ms;
    uint64_t interval_ms;
} pc_timer_spec_v1;

typedef struct pc_tasks_api_v1 {
    uint32_t struct_size;
    uint32_t version;
    void *context;
    pc_status (PC_CALL *spawn)(
        void *context,
        pc_lane lane,
        pc_task_fn callback,
        pc_drop_fn drop_user,
        void *user,
        pc_op *output
    );
    pc_status (PC_CALL *timer)(
        void *context,
        const pc_timer_spec_v1 *spec,
        pc_task_fn callback,
        pc_drop_fn drop_user,
        void *user,
        pc_op *output
    );
    pc_status (PC_CALL *cancel)(void *context, pc_op op);
} pc_tasks_api_v1;

/* Lookup "protoncord.storage", version 1, with the "storage" capability. */
typedef uint32_t pc_tx_mode;
enum {
    PC_TX_READ = 1,
    PC_TX_WRITE = 2
};

/* Visits keys matching a prefix in lexicographical byte order. Return PC_OK to
 * continue, PC_CANCELLED to stop early, or an error status. */
typedef pc_status (PC_CALL *pc_key_visitor_fn)(void *user, pc_bytes key);

typedef struct pc_storage_api_v1 {
    uint32_t struct_size;
    uint32_t version;
    void *context;
    pc_status (PC_CALL *begin)(
        void *context,
        pc_str namespace_name,
        pc_tx_mode mode,
        pc_handle *output
    );
    pc_status (PC_CALL *get)(
        void *context,
        pc_handle tx,
        pc_bytes key,
        uint8_t *output,
        size_t capacity,
        size_t *required
    );
    pc_status (PC_CALL *put)(
        void *context,
        pc_handle tx,
        pc_bytes key,
        pc_bytes value
    );
    pc_status (PC_CALL *delete_key)(
        void *context,
        pc_handle tx,
        pc_bytes key
    );
    pc_status (PC_CALL *list_prefix)(
        void *context,
        pc_handle tx,
        pc_bytes prefix,
        pc_key_visitor_fn visitor,
        void *user
    );
    pc_status (PC_CALL *commit)(void *context, pc_handle tx);
    pc_status (PC_CALL *abort)(void *context, pc_handle tx);
} pc_storage_api_v1;

/* Lookup "protoncord.secrets", version 1, with the "secrets" capability. */
typedef struct pc_secrets_api_v1 {
    uint32_t struct_size;
    uint32_t version;
    void *context;
    pc_status (PC_CALL *protect)(
        void *context,
        pc_str purpose,
        pc_bytes plaintext,
        uint8_t *output,
        size_t capacity,
        size_t *required
    );
    pc_status (PC_CALL *unprotect)(
        void *context,
        pc_str purpose,
        pc_bytes ciphertext,
        uint8_t *output,
        size_t capacity,
        size_t *required
    );
} pc_secrets_api_v1;

/* Receives text from a callback, possibly in several parts. */
typedef struct pc_text_sink_v1 {
    void *context;
    void (PC_CALL *write)(void *context, pc_str text);
} pc_text_sink_v1;

/* Receives raw bytes from a callback, possibly in several parts. */
typedef struct pc_bytes_sink_v1 {
    void *context;
    void (PC_CALL *write)(void *context, pc_bytes data);
} pc_bytes_sink_v1;

/* Encrypts a message the user is sending to a protected conversation: write
 * the ciphertext to the sink and return 1, or return 0 to refuse the message.
 * Runs on the thread sending the message; keep it quick. */
typedef uint8_t (PC_CALL *pc_encrypt_fn)(
    void *user, uint64_t account, uint64_t channel, pc_str text, const pc_text_sink_v1 *sink);

/* Decrypts a canonical PCEM envelope for display on Phoenix's render path:
 * write the display text to the sink and return 1, or return 0 to leave it
 * unchanged. Must be fast (<1ms) and never perform network or disk I/O. */
typedef uint8_t (PC_CALL *pc_decrypt_fn)(
    void *user, uint64_t channel_hint, pc_str envelope, const pc_text_sink_v1 *sink);

/* Writes plain text for this notification and returns 1, or returns 0 for
 * no preview. Runs synchronously, using only in-memory state. */
typedef uint8_t (PC_CALL *pc_notification_preview_fn)(
    void *user, uint64_t account, uint64_t channel, uint64_t message,
    uint64_t author, pc_str envelope, const pc_text_sink_v1 *sink);

/* Lookup "protoncord.messaging", minimum version 2, with the "messaging" capability.
 * The v1 layout is preserved. In v2, account, recipients, channel_info,
 * fetch and post return PC_UNSUPPORTED when no authorized provider exists.
 * In a protected conversation nothing but ciphertext can be sent, enforced by
 * the host whether or not any plugin is loaded. */
typedef struct pc_messaging_api_v1 {
    uint32_t struct_size;
    uint32_t version;
    void *context;
    pc_status (PC_CALL *account)(void *context, uint64_t *account);
    pc_status (PC_CALL *recipients)(
        void *context, uint64_t channel, uint8_t *group, uint64_t *ids, size_t capacity, size_t *required);
    pc_status (PC_CALL *set_protected)(void *context, uint64_t account, uint64_t channel, uint8_t protected_);
    pc_status (PC_CALL *is_protected)(void *context, uint64_t account, uint64_t channel, uint8_t *protected_);
    pc_status (PC_CALL *set_encryptor)(void *context, pc_encrypt_fn encrypt, void *user);
    /* Posts ciphertext as the signed-in account; readable text is refused. */
    pc_status (PC_CALL *post)(void *context, uint64_t channel, pc_str text);
    /* Writes up to 50 of the conversation's newest messages after `after`
     * (0 for the newest) to the sink, as Discord's JSON message array. */
    pc_status (PC_CALL *fetch)(void *context, uint64_t channel, uint64_t after, const pc_text_sink_v1 *sink);
    /* Shows `plaintext` in Phoenix wherever the envelope text appears. */
    pc_status (PC_CALL *reveal)(void *context, pc_str envelope, pc_str plaintext);
    /* Reserved attachment-posting slot. Currently returns PC_UNSUPPORTED. */
    pc_status (PC_CALL *post_file)(
        void *context, uint64_t channel, pc_str text, pc_str filename, pc_bytes data);
    /* Downloads an attachment from Discord's CDN for (channel, attachment_id)
     * without sending account credentials, capped at `max_bytes`. */
    pc_status (PC_CALL *download_attachment)(
        void *context,
        uint64_t channel,
        uint64_t attachment_id,
        pc_str url,
        size_t max_bytes,
        const pc_bytes_sink_v1 *sink);
    /* Writes the channel's JSON object from Discord's API (type, name,
     * recipients with usernames) to the sink. */
    pc_status (PC_CALL *channel_info)(
        void *context,
        uint64_t channel,
        const pc_text_sink_v1 *sink);
    /* Registers a fast synchronous display decryptor invoked on Phoenix's
     * markdown parse path (pass NULL to clear). */
    pc_status (PC_CALL *set_decryptor)(void *context, pc_decrypt_fn decrypt, void *user);
    /* Registers the background projector for encrypted message rows (see
     * ProjectFn in the Rust SDK). It answers JSON { text, attachments,
     * replace_attachments, flags, row_only, link_previews }. Text may be at
     * most 256 KiB. Use row_only for private text and captions. With
     * link_previews true the host sends the links in text to Discord's link
     * preview service and shows the embeds it makes. Legacy embed_urls are
     * ignored. A row another account signed in here would see otherwise names
     * the account it is for in account (its ID, a string): it is projected
     * again when Phoenix shows another. */
    pc_status (PC_CALL *set_projector)(void *context, void *project, void *user);
    pc_status (PC_CALL *serve_media)(void *context, uint64_t channel, uint64_t message, size_t index, pc_str name, pc_str mime, pc_bytes data, const pc_text_sink_v1 *sink);
    /* Registers the sealer for messages sent with attachments in a
     * protected conversation (see SealFilesFn in the Rust SDK). Passing
     * NULL clears only this sealer; messages with files are then refused. */
    pc_status (PC_CALL *set_file_sealer)(void *context, void *seal, void *user);
    pc_status (PC_CALL *invalidate_projections)(void *context);
    /* Registers the functions for edits of the account's own encrypted
     * messages (see EditFn in the Rust SDK): `open` turns the envelope a
     * message holds into the text its editor starts with and may be NULL;
     * `seal` turns the new text into the message's new ciphertext. Only the
     * plugin that holds the encryptor may. Pass a NULL `seal` to clear. */
    pc_status (PC_CALL *set_editor)(void *context, void *open, void *seal, void *user);
    /* Appended to the 1.9 table: check struct_size first. Registers what
     * makes the sealed copy sent in place of a message the user forwards
     * into a protected conversation (see ForwardFn in the Rust SDK): it is
     * given the account, that conversation and the forwarded message as
     * Discord's JSON object. Only the plugin that holds the encryptor may.
     * Pass NULL to clear; such forwards are then refused. */
    pc_status (PC_CALL *set_forwarder)(void *context, void *forward, void *user);
    /* Appended after set_forwarder: check struct_size first. Fetches an
     * attachment from Discord's CDN and opens it in the host: an
     * AES-256-GCM ciphertext of exactly `size` bytes, its 16-byte tag at
     * the end, opened with `key` (32 bytes), `nonce` (12) and `aad`. The
     * plaintext stays in the host. The sink is given the handle naming it
     * (uint64_t, little-endian), the SHA-256 of the ciphertext (32 bytes),
     * the plaintext's length (uint64_t, little-endian) and its first
     * `prefix` bytes, at most PC_MAX_OPENED_PREFIX. */
    pc_status (PC_CALL *open_sealed)(void *context, uint64_t channel, uint64_t attachment, pc_str url, size_t size, pc_bytes key, pc_bytes nonce, pc_bytes aad, size_t prefix, const pc_bytes_sink_v1 *sink);
    /* Serves what `handle` holds, from `offset` on, on the loopback media
     * server as file `index` of `message`, and writes
     * {"url", "width", "height"}. The handle is used up either way. */
    pc_status (PC_CALL *serve_opened)(void *context, uint64_t handle, uint64_t message, size_t index, size_t offset, pc_str name, pc_str mime, const pc_text_sink_v1 *sink);
    /* Drops what `handle` holds, unserved. */
    pc_status (PC_CALL *discard_opened)(void *context, uint64_t handle);
    /* Projects one message's row again; the row keeps what it shows until
     * the new projection is ready. */
    pc_status (PC_CALL *reproject)(void *context, uint64_t channel, uint64_t message);
    /* Appended after reproject. Check struct_size first. Pass NULL to clear. */
    pc_status (PC_CALL *set_notification_preview)(
        void *context, pc_notification_preview_fn preview, void *user);
    /* recipients, channel_info and post as `account`, which must be signed
     * in. Several accounts signed in to one Discord may be in the same
     * conversation: the calls above ask as the one its window shows. Appended
     * after set_notification_preview. Check struct_size first. */
    pc_status (PC_CALL *recipients_as)(
        void *context, uint64_t account, uint64_t channel, uint8_t *group, uint64_t *ids, size_t capacity, size_t *required);
    pc_status (PC_CALL *channel_info_as)(
        void *context, uint64_t account, uint64_t channel, const pc_text_sink_v1 *sink);
    pc_status (PC_CALL *post_as)(void *context, uint64_t account, uint64_t channel, pc_str text);
    /* Appended after post_as: check struct_size first. The attachments of a
     * message whose row the projector was asked for, as Phoenix holds them:
     * a JSON array of {"id", "filename", "size", "url"}. Nothing is asked of
     * Discord. PC_NOT_FOUND for a message whose row was not drawn, or long
     * ago. */
    pc_status (PC_CALL *attachments)(void *context, uint64_t channel, uint64_t message, const pc_text_sink_v1 *sink);
    /* Registers what seals a message's files as soon as the user has added
     * them (see MessagingSetFilePreparerFn in the Rust SDK), so that they
     * are uploaded by the time it is sent. `prepare` is a SealFilesFn given
     * an empty text, and writes a number of its own for the sealed files, in
     * decimal and not 0, where a file sealer writes the envelope. `finish`
     * is an EditFn given that number in the message's place and the text of
     * the message, and writes its envelope. A message whose files are not
     * the ones prepared, or that `finish` returns 0 for, goes to the file
     * sealer whole. Only the plugin that holds the file sealer may. Pass
     * NULL for both to clear. */
    pc_status (PC_CALL *set_file_preparer)(void *context, void *prepare, void *finish, void *user);
    /* Registers what seals an edit that changes the files of its message
     * (SealEditFn in the Rust SDK): asked for an edit that the editor's
     * sealing hook returned 0 for. It is given the account, channel, message
     * and new text and answers as a file sealer does, and the message then
     * has exactly those files, or none. A text too long for an envelope can
     * so become a file, and one that fits again none. Only the plugin that
     * holds the editor may. Pass NULL to clear. */
    pc_status (PC_CALL *set_edit_sealer)(void *context, void *seal, void *user);
} pc_messaging_api_v1;

#define PC_MAX_OPENED_PREFIX (1u << 20)

/* Interface protoncord.translation, version 1. The UI callback copies its
 * borrowed input and queues work. Finish with an empty span on failure. */
typedef pc_status (PC_CALL *pc_translate_fn)(void *user, pc_op request, pc_str text);
typedef struct pc_translation_api_v1 {
    uint32_t struct_size;
    uint32_t version;
    void *context;
    pc_status (PC_CALL *set_handler)(void *context, pc_translate_fn handler, void *user);
    pc_status (PC_CALL *active)(void *context, pc_op request);
    pc_status (PC_CALL *finish)(void *context, pc_op request, pc_str text);
} pc_translation_api_v1;

/* Lookup "protoncord.quests" with the "quests" capability. Version 1 ends
 * after hide_bar. Request minimum version 2 and check struct_size before
 * accessing account or any later member. */
typedef struct pc_quests_api_v1 {
    uint32_t struct_size;
    uint32_t version;
    void *context;
    pc_status (PC_CALL *hide_bar)(void *context, uint8_t hidden);
    pc_status (PC_CALL *account)(void *context, pc_id *account);
    pc_status (PC_CALL *request)(
        void *context, pc_id account, pc_str method, pc_str path, pc_str body,
        uint32_t *http_status, const pc_text_sink_v1 *sink);
    pc_status (PC_CALL *configure)(void *context, pc_str json);
    pc_status (PC_CALL *publish)(void *context, pc_str json);
    pc_status (PC_CALL *notify)(void *context, pc_str title, pc_str body, pc_str sound, uint32_t volume);
} pc_quests_api_v1;

/* Lookup "protoncord.spotify" with the "spotify" capability. configure
 * replaces this plugin's flags; the host clears them when it unloads. */
#define PC_SPOTIFY_PREMIUM 1u       /* Treat the linked account as Premium. */
#define PC_SPOTIFY_NO_AUTO_PAUSE 2u /* Never pause Spotify while talking. */
typedef struct pc_spotify_api_v1 {
    uint32_t struct_size;
    uint32_t version;
    void *context;
    pc_status (PC_CALL *configure)(void *context, uint32_t flags);
} pc_spotify_api_v1;

/* Lookup "protoncord.requests" (since 1.8) with the "requests" capability:
 * rules for the requests Discord itself makes to its API. A route such as
 * "/science" must match the whole path, the query aside; a segment that is
 * a lone asterisk matches any one segment. set_rules replaces this plugin's
 * rules (at most PC_MAX_REQUEST_RULES); none, or unloading, removes them.
 * Needs the discord:requests permission. */
#define PC_REQUEST_EMPTY 1u /* Keep it, with the lists in its JSON body emptied. */
#define PC_REQUEST_STOP 2u  /* Send it nowhere, its body blanked. */
#define PC_MAX_REQUEST_RULES 64u
/* set_flags: replaces this plugin's flags; PC_UNSUPPORTED when this Phoenix
 * build cannot do what one asks. */
#define PC_REQUESTS_NO_METRICS 1u /* Discord records no performance metrics. */
typedef struct pc_request_rule_v1 {
    uint32_t struct_size;
    uint32_t action;
    pc_str route;
} pc_request_rule_v1;
typedef struct pc_requests_api_v1 {
    uint32_t struct_size;
    uint32_t version;
    void *context;
    pc_status (PC_CALL *set_rules)(void *context, const pc_request_rule_v1 *rules, size_t count);
    pc_status (PC_CALL *set_flags)(void *context, uint32_t flags);
} pc_requests_api_v1;

/* Lookup "protoncord.menus" (since 1.9) with the "menus" capability: items
 * a plugin adds to Phoenix's menus, and a handler told which was clicked on
 * what. set_items replaces this plugin's items (at most PC_MAX_MENU_ITEMS)
 * and needs the discord:interface permission; PC_UNSUPPORTED when this
 * Phoenix build has no place for a kind of menu asked for. The handler runs
 * on a host worker thread with the item's ID and target, a JSON object
 * describing what the menu was opened on: for a message
 * {"message":{"id","channel_id","author":{"id","username","global_name"},
 * "content","timestamp","type","flags","stickers":[{"id","name"}],
 * "attachments":[{"id","filename","url","content_type","size"}]}}, IDs as
 * strings; attachments are never given in a conversation Secure Messaging
 * protects. Without the messages:read_selected permission a message is
 * only its id and channel_id. The NEEDS_ flags are for message items only;
 * a host older than a flag refuses it with PC_INVALID_ARGUMENT. For a user, channel or server it is {"user":{"id"}},
 * {"channel":{"id"}} or {"guild":{"id"}}. PC_MENU_MEDIA, PC_MENU_LINK and
 * PC_MENU_EMOJI items go in a message's menu when it was opened on an
 * image or attachment, a link, or a server emoji; the message's target
 * then also has "media":{"url","content_type","attachment_id"},
 * "link":{"url"} or "emoji":{"id","name","animated"} (the name from the
 * message's text, or null), given only with messages:read_selected and
 * never in a conversation Secure Messaging protects. PC_MENU_ROLE gives
 * {"role":{"id","guild_id"}} (guild_id null when Phoenix has not loaded
 * the role), with "name" and "color" ("#rrggbb" or null) given only with
 * messages:read_selected. A click lets the plugin use the clipboard for a
 * few seconds. */
#define PC_MENU_MESSAGE 1u
#define PC_MENU_USER 2u
#define PC_MENU_CHANNEL 3u
#define PC_MENU_GUILD 4u
#define PC_MENU_MEDIA 5u
#define PC_MENU_EMOJI 6u
#define PC_MENU_LINK 7u
#define PC_MENU_ROLE 8u
#define PC_MAX_MENU_ITEMS 32u
#define PC_MENU_ITEM_NEEDS_TEXT 1u /* Only on messages that have text. */
#define PC_MENU_ITEM_NEEDS_STICKER 2u /* Only on messages that have a sticker. */
#define PC_MENU_ITEM_NEEDS_ATTACHMENT 4u /* Only on messages with an attachment. */
#define PC_MENU_ITEM_NEEDS_MANAGE 8u /* Only on messages the user may manage. */
#define PC_MENU_ITEM_NEEDS_EMBEDS 16u /* Only on messages that show embeds. */
#define PC_MENU_ITEM_NEEDS_SUPPRESSED_EMBEDS 32u /* Only with SUPPRESS_EMBEDS set. */
#define PC_MENU_ICON_NONE 0u
#define PC_MENU_ICON_COPY 1u    /* As on Copy Text. */
#define PC_MENU_ICON_LINK 2u    /* As on Copy Message Link. */
#define PC_MENU_ICON_ID 3u      /* As on Copy Message ID. */
#define PC_MENU_ICON_SEARCH 4u  /* As on Search with Google. */
#define PC_MENU_ICON_OPEN 5u    /* An arrow out of a box: opens outside Phoenix. */
#define PC_MENU_ICON_DETAILS 6u /* An i in a circle. */
typedef struct pc_menu_item_v1 {
    uint32_t struct_size;
    uint32_t menu;     /* PC_MENU_* */
    uint32_t flags;    /* PC_MENU_ITEM_* */
    uint32_t icon;     /* PC_MENU_ICON_*; one the host does not know shows none. */
    pc_str id;         /* 1 to 64 printable ASCII characters, passed back on a click. */
    pc_str label;      /* 1 to 64 characters. */
} pc_menu_item_v1;
typedef void (PC_CALL *pc_menu_click_fn)(void *user, uint32_t menu, pc_str item, pc_str target);
typedef struct pc_menus_api_v1 {
    uint32_t struct_size;
    uint32_t version;
    void *context;
    pc_status (PC_CALL *set_items)(void *context, const pc_menu_item_v1 *items, size_t count);
    /* Sets, or with NULL removes, the click handler. */
    pc_status (PC_CALL *set_handler)(void *context, pc_menu_click_fn handler, void *user);
} pc_menus_api_v1;

/* Lookup "protoncord.send" with the "send" capability; needs the
 * messages: rewrite permission. The hook is called with each message the
 * user sends or edits, before it leaves: message is the edited message's
 * ID, 0 for a new one, and body the JSON object Phoenix is about to send.
 * It returns PC_SEND_PASS, or PC_SEND_REPLACE having written the JSON object
 * to send instead (at most PC_MAX_SEND_BODY bytes). The host keeps nonce as
 * Phoenix set it. Conversations Secure Messaging protects are not given to
 * hooks. Since ABI 1.8. */
#define PC_SEND_PASS 0u
#define PC_SEND_REPLACE 1u
#define PC_MAX_SEND_BODY (256u << 10)
/* The most text insert_text types, in bytes. Since ABI 1.9. */
#define PC_MAX_INSERT_TEXT 4000u
typedef uint8_t (PC_CALL *pc_send_hook_fn)(
    void *user,
    uint64_t account,
    uint64_t channel,
    uint64_t message,
    pc_str body,
    const pc_text_sink_v1 *sink
);
typedef struct pc_send_api_v1 {
    uint32_t struct_size;
    uint32_t version;
    void *context;
    /* Sets, or with NULL removes, this plugin's send hook. */
    pc_status (PC_CALL *set_hook)(void *context, pc_send_hook_fn hook, void *user);
    /* Types one line of text into the message box of channel, which Phoenix
     * must be showing, within five seconds of the user clicking something
     * of the plugin's. Since ABI 1.9: check struct_size. */
    pc_status (PC_CALL *insert_text)(void *context, uint64_t channel, pc_str text);
    /* With 1, the send hook is called ahead of each new message too, on a
     * thread nothing waits for, with a body holding only its content; its
     * answer then is dropped. With 0, no longer. Appended to the 1.9 table:
     * check struct_size. */
    pc_status (PC_CALL *set_ahead)(void *context, uint8_t ahead);
} pc_send_api_v1;

/* Lookup "protoncord.client" (since 1.9) with the "client" capability: small
 * changes to Discord's client, each named, that do nothing until a plugin
 * asks. set turns the named tweak on for this plugin or changes its value
 * (at most PC_MAX_TWEAK_VALUE bytes; tweaks without one take ""); clear
 * turns it off, as unloading does for all of them. PC_NOT_FOUND for a name
 * the host does not know, PC_UNSUPPORTED when this Phoenix build has no
 * place to make it, PC_DENIED without the permission it needs,
 * PC_INVALID_ARGUMENT for a value it does not take. */
#define PC_MAX_TWEAK_VALUE 256u
#define PC_TWEAK_NO_F1 "no-f1" /* F1 does not open help; discord: interface. */
#define PC_TWEAK_TITLE "title" /* The window title says the value for "Discord"; discord: interface. */
#define PC_TWEAK_ALWAYS_TRUST "always-trust" /* Links open without asking to leave Discord; discord: interface. */
#define PC_TWEAK_NO_SYSTEM_BADGE "no-system-badge" /* No unread badge on the taskbar button; discord: notifications. */
#define PC_TWEAK_CUSTOM_IDLE "custom-idle" /* Idle after the value's minutes (10 to 1440), "0" never; discord: interface. */
#define PC_TWEAK_DISABLE_CALL_IDLE "disable-call-idle" /* DM calls are not ended when idle; discord: interface. */
#define PC_TWEAK_MULTI_VOICE "multi-voice" /* Each account can be in a call at once; discord: interface. */
#define PC_TWEAK_NO_RPC "no-rpc" /* Other programs cannot reach the local RPC; discord: interface. */
#define PC_TWEAK_PLATFORM "platform" /* Shown as web, android, ios, xbox, playstation or vr; discord: requests. */
#define PC_TWEAK_NO_MIDDLE_CLICK_OPEN "no-middle-click-open" /* A middle click does not open links or images; discord: interface. */
#define PC_TWEAK_OPEN_IN_APP "open-in-app" /* Links open in the apps the value names (spotify,steam,epic,tidal,itunes,vrcx,telegram); discord: interface. */
#define PC_TWEAK_NOTIFICATION_VOLUME "notification-volume" /* Notification sounds at the value's percent (0 to 100); discord: notifications. */
#define PC_TWEAK_NO_PENDING_COUNT "no-pending-count" /* No count of "friends", "requests" or "friends,requests" in the DM list; discord: interface. */
#define PC_TWEAK_IMAGE_QUALITY "image-quality" /* Images at "full" resolution, or attachments as their "original" file; discord: interface. */
#define PC_TWEAK_YOUTUBE_ADBLOCK "youtube-adblock" /* YouTube embeds play without ads; discord: interface. */
#define PC_TWEAK_NO_MASKED_PASTE "no-masked-paste" /* A link pasted over a selection is not made a masked link; discord: interface. */
#define PC_TWEAK_LONG_MESSAGES "long-messages" /* Messages over the length limit go on to send hooks; messages: rewrite. */
#define PC_TWEAK_EXPERIMENTS "experiments" /* Settings lists Experiments, Build Overrides and Developer Options; discord: interface. */
#define PC_TWEAK_EXPAND_ROLES "expand-roles" /* Profiles list all of a member's roles; discord: interface. */
#define PC_TWEAK_SHOW_ALL_MESSAGE_BUTTONS "show-all-message-buttons" /* The hover bar shows Shift's buttons without Shift; discord: interface. */
#define PC_TWEAK_MORE_QUICK_REACTIONS "more-quick-reactions" /* The hover bar offers up to N quick reactions, 1 to 20; discord: interface. */
typedef struct pc_client_api_v1 {
    uint32_t struct_size;
    uint32_t version;
    void *context;
    pc_status (PC_CALL *set)(void *context, pc_str tweak, pc_str value);
    pc_status (PC_CALL *clear)(void *context, pc_str tweak);
} pc_client_api_v1;
/* Lookup "protoncord.events" with the "events" capability. subscribe
 * replaces this plugin's subscription: kinds is PC_EVENT_BIT(kind) ORed
 * together; 0 kinds or a NULL handler ends it, and so does unloading.
 * Message kinds and PC_EVENT_READ_STATE need messages: read; the others
 * need account: conversations. Events arrive in the order Phoenix applied
 * them, one at a time, on a host thread of the plugin's own. notify shows
 * a notification and, with volume above 0, plays one of the sounds in
 * Windows' Media folder by file name; it needs discord: notifications and
 * returns PC_CONFLICT past 5 notifications in 10 seconds. Since ABI 1.9. */
#define PC_EVENT_MESSAGE_CREATE 1u          /* text: content; user: author. */
#define PC_EVENT_MESSAGE_UPDATE 2u          /* text: new content; previous: old. */
#define PC_EVENT_MESSAGE_DELETE 3u          /* previous: content; user: author. */
#define PC_EVENT_TYPING_START 4u
#define PC_EVENT_PRESENCE_UPDATE 5u         /* text: online, idle, dnd or offline. */
#define PC_EVENT_RELATIONSHIP_ADD 6u        /* text: the user's name. */
#define PC_EVENT_RELATIONSHIP_REMOVE 7u     /* text: the name Phoenix knew. */
#define PC_EVENT_GUILD_REMOVE 8u
#define PC_EVENT_CHANNEL_RECIPIENT_ADD 9u   /* text: the user's name. */
#define PC_EVENT_CHANNEL_RECIPIENT_REMOVE 10u
#define PC_EVENT_CHANNEL_DELETE 11u         /* text: the channel's name. */
#define PC_EVENT_VOICE_STATE 12u            /* channel: 0 once they left. */
#define PC_EVENT_CALL_CREATE 13u
#define PC_EVENT_READ_STATE 14u             /* message: read up to. */
#define PC_EVENT_READY 15u                  /* list is complete; json is empty. */
#define PC_EVENT_LAST 15u
#define PC_EVENT_BIT(kind) (1ull << ((kind) - 1u))
#define PC_EVENTS_ALL ((1ull << PC_EVENT_LAST) - 1u)
#define PC_EVENT_PREVIOUS_KNOWN 1u          /* previous holds what Phoenix had. */
typedef struct pc_event_v1 {
    uint32_t struct_size;
    uint32_t kind;
    pc_id account;
    pc_id channel;
    pc_id guild;
    pc_id user;
    pc_id message;
    uint32_t flags;
    uint32_t reserved;
    pc_str text;
    pc_str previous;
    pc_str json;                            /* The event's d, as Discord sent it. */
} pc_event_v1;
typedef pc_status (PC_CALL *pc_event_fn)(void *user, const pc_event_v1 *event);
typedef struct pc_events_api_v1 {
    uint32_t struct_size;
    uint32_t version;
    void *context;
    pc_status (PC_CALL *subscribe)(void *context, uint64_t kinds, pc_event_fn handler, void *user);
    pc_status (PC_CALL *notify)(void *context, pc_str title, pc_str body, pc_str sound, uint32_t volume);
    /* Appended in 1.9: present when struct_size >= 48. Both need
     * account: conversations and write JSON. lookup describes one user,
     * conversation or server (PC_NAMED_*), PC_NOT_FOUND when the host has
     * not seen it; list writes the account's relationships, private
     * conversations or servers, complete once PC_EVENT_READY came. */
    pc_status (PC_CALL *lookup)(void *context, uint32_t kind, pc_id id, const pc_text_sink_v1 *sink);
    pc_status (PC_CALL *list)(void *context, uint32_t kind, const pc_text_sink_v1 *sink);
    /* Appended in 1.9 after list: present when struct_size >= 56. Needs
     * discord: notifications. Replaces the plugin's rules for Phoenix's own
     * notifications, sounds and unread badges, as JSON:
     * {"silence": ["user id", ...], "once": {"dms": bool, "groups": bool}}.
     * "{}" clears them. PC_UNSUPPORTED when the hooks were not found. */
    pc_status (PC_CALL *set_notification_rules)(void *context, pc_str rules);
} pc_events_api_v1;
#define PC_NAMED_USER 1u
#define PC_NAMED_CHANNEL 2u
#define PC_NAMED_GUILD 3u

/* Lookup "protoncord.commands" with the "commands" capability; needs the
 * discord: interface permission. The plugin's slash commands are listed in
 * Phoenix's slash-command autocomplete beside the built-in ones. When the
 * user sends one, run is called with the conversation's ID, the
 * command's name without its "/", and the options the user
 * gave as a JSON object by name (text as strings, whole numbers as
 * numbers). It returns PC_COMMAND_NOTHING, or PC_COMMAND_SEND or
 * PC_COMMAND_NOTICE having written the text (at most PC_MAX_COMMAND_REPLY
 * bytes): sent as the user, which needs messages: send, or shown to the
 * user alone in a window of the host's. Phoenix waits for it. Since ABI
 * 1.9. */
#define PC_COMMAND_OPTION_STRING 3u
#define PC_COMMAND_OPTION_INTEGER 4u
#define PC_COMMAND_NOTHING 0u
#define PC_COMMAND_SEND 1u
#define PC_COMMAND_NOTICE 2u
#define PC_MAX_COMMANDS 25u
#define PC_MAX_COMMAND_OPTIONS 25u
#define PC_MAX_COMMAND_REPLY 4000u
typedef struct pc_command_option_v1 {
    uint32_t struct_size;
    uint8_t type;        /* PC_COMMAND_OPTION_STRING or _INTEGER */
    uint8_t required;    /* 1 when needed; required options come first */
    uint8_t reserved[2];
    pc_str name;         /* 1 to 32 of a-z, 0-9, - and _ */
    pc_str description;  /* 1 to 100 characters */
} pc_command_option_v1;
typedef struct pc_command_v1 {
    uint32_t struct_size;
    uint32_t reserved;
    pc_str name;         /* without the "/"; 1 to 32 of a-z, 0-9, - and _ */
    pc_str description;  /* 1 to 100 characters */
    const pc_command_option_v1 *options;
    size_t option_count;
} pc_command_v1;
typedef uint8_t (PC_CALL *pc_command_fn)(
    void *user,
    uint64_t channel,
    pc_str name,
    pc_str options,
    const pc_text_sink_v1 *reply
);
typedef struct pc_commands_api_v1 {
    uint32_t struct_size;
    uint32_t version;
    void *context;
    /* Replaces this plugin's commands, all run by run; count == 0 or
     * run == NULL removes them, as does unloading. PC_CONFLICT when a
     * built-in command or another plugin's has one of the names. */
    pc_status (PC_CALL *set)(void *context, const pc_command_v1 *commands, size_t count, pc_command_fn run, void *user);
} pc_commands_api_v1;

/* Lookup "protoncord.actions" (since 1.9) with the "actions" capability:
 * what a plugin does, or looks up, as the signed-in account through
 * Discord's API. Each call waits for Discord's answer, so make it from a
 * task or a handler of the plugin's own, never from a command's run.
 * PC_INVALID_STATE before Phoenix has signed in; PC_ERROR when Discord
 * refuses, and the host logs why.
 *
 * post (messages: send) posts text (1 to PC_MAX_POST_TEXT bytes) in a
 * conversation as the user, as a reply to reply_to unless it is 0, and
 * writes the new message's ID. PC_POST_NO_PINGS pings no one. PC_DENIED in
 * a conversation Secure Messaging protects.
 * pin (messages: manage) pins, unpins or toggles a message (PC_PIN_*) and
 * writes whether it is pinned now.
 * members (account: conversations) writes the people in a conversation as
 * a JSON array of {"id", "name", "bot", "roles"}: a DM's or group DM's
 * recipients, or the members Phoenix has loaded of a channel's server
 * (a server's own ID works too), with their role IDs; "name" is "" for
 * one ProtonnCord has not seen named.
 * friend_invites (account: friends) lists, creates or revokes friend
 * invites (PC_FRIEND_INVITES_*; revoke takes a code, or "" for all) and
 * writes Discord's answer.
 * now_playing (account: activity) writes the track Spotify is playing for
 * the account as JSON (name, url, album, artists); PC_NOT_FOUND when
 * nothing is, PC_INVALID_STATE when no Spotify account is linked.
 * request (api: any; appended after now_playing, check struct_size) makes
 * a request to Discord's API as the user: method is GET, POST, PUT, PATCH
 * or DELETE; path starts after the API's version, as "/users/@me", and may
 * end in a query (at most PC_MAX_API_PATH bytes); body is JSON (at most
 * PC_MAX_API_BODY bytes) or empty. It writes Discord's HTTP status and its
 * answer, whatever the status. PC_DENIED for a request that signs in,
 * changes what keeps the account the user's or spends money, and for one
 * that would write to a conversation Secure Messaging protects. */
#define PC_POST_NO_PINGS 1u
#define PC_MAX_POST_TEXT 4000u
#define PC_PIN_REMOVE 0u
#define PC_PIN_ADD 1u
#define PC_PIN_TOGGLE 2u
#define PC_FRIEND_INVITES_LIST 0u
#define PC_FRIEND_INVITES_CREATE 1u
#define PC_FRIEND_INVITES_REVOKE 2u
#define PC_MAX_API_PATH 2048u
#define PC_MAX_API_BODY (1u << 20)
typedef struct pc_actions_api_v1 {
    uint32_t struct_size;
    uint32_t version;
    void *context;
    pc_status (PC_CALL *post)(void *context, pc_id channel, pc_str text, pc_id reply_to, uint32_t flags, pc_id *message);
    pc_status (PC_CALL *pin)(void *context, pc_id channel, pc_id message, uint32_t action, uint8_t *pinned);
    pc_status (PC_CALL *members)(void *context, pc_id channel, const pc_text_sink_v1 *sink);
    pc_status (PC_CALL *friend_invites)(void *context, uint32_t action, pc_str code, const pc_text_sink_v1 *sink);
    pc_status (PC_CALL *now_playing)(void *context, const pc_text_sink_v1 *sink);
    pc_status (PC_CALL *request)(void *context, pc_str method, pc_str path, pc_str body, uint32_t *http_status, const pc_text_sink_v1 *sink);
} pc_actions_api_v1;

/* Lookup "protoncord.audio" (since 1.9) with the "audio" capability:
 * Phoenix's own sounds.
 *
 * set_sound (discord: notifications) has Phoenix play bytes, an MP3, WAV,
 * Ogg Vorbis, FLAC or MP4 audio file of at most PC_MAX_SOUND_BYTES,
 * wherever it would play its sound name (lowercase letters, digits and
 * underscores, such as message1 or call_ringing). Empty bytes give the
 * sound back to Phoenix, and so does unloading. PC_INVALID_ARGUMENT for a
 * file of another kind. A sound already playing finishes as it was.
 * choose_file (discord: notifications, desktop: dialogs) opens Windows' Open dialog for a
 * sound file and writes the chosen file's name and contents;
 * PC_CANCELLED when the user chose none. It waits for the user: call it
 * from a task or a handler of the plugin's own.
 * use_sound (discord: notifications), appended in 1.9: check struct_size,
 * has Phoenix play its own sound other wherever it would play its sound
 * name, such as call_ringing_beat for call_ringing. An empty other gives
 * the sound back, and so does unloading. A name Phoenix has no sound for
 * plays nothing. */
#define PC_MAX_SOUND_BYTES (8u * 1024u * 1024u)
#define PC_MAX_SOUND_NAME 64u
typedef struct pc_audio_api_v1 {
    uint32_t struct_size;
    uint32_t version;
    void *context;
    pc_status (PC_CALL *set_sound)(void *context, pc_str name, pc_bytes bytes);
    pc_status (PC_CALL *choose_file)(void *context, const pc_text_sink_v1 *name, const pc_bytes_sink_v1 *bytes);
    pc_status (PC_CALL *use_sound)(void *context, pc_str name, pc_str other);
} pc_audio_api_v1;

/* Lookup "protoncord.account" (since 1.9) with the "account" capability:
 * what a plugin may read about the signed-in account itself, through the
 * session the host borrows from Phoenix. Nothing in it changes the account
 * or signs a device out. Each call waits for Discord's answer.
 * sessions (account: sessions) writes the devices signed in to the account
 * as Discord gives them: {"user_sessions": [{"id_hash",
 * "approx_last_used_time", "client_info": {"os", "platform",
 * "location"}}]}. PC_INVALID_STATE before Phoenix has signed in, PC_ERROR
 * when Discord refused. */
typedef struct pc_account_api_v1 {
    uint32_t struct_size;
    uint32_t version;
    void *context;
    pc_status (PC_CALL *sessions)(void *context, const pc_text_sink_v1 *sink);
} pc_account_api_v1;

/* Lookup "protoncord.render" (since 1.9) with the "render" capability:
 * how messages are drawn in Phoenix's chat. The renderer is called on a
 * host worker thread with each message about to be drawn: its channel, ID
 * and server (0 outside one), and a JSON object describing it (id,
 * channel_id, guild_id, author, content, type, flags, timestamp,
 * attachments, embeds). It returns PC_RENDER_PASS, or PC_RENDER_CHANGE
 * having written a JSON object (at most PC_MAX_RENDER_OUTPUT bytes):
 * "content" to draw instead, "accessories" (lines of small text under it),
 * "hide" (take it out of chat; needs messages: hide) and "hide_media"
 * (draw it without its attachments and embeds). The answer is
 * kept until the message changes or refresh is called. set_renderer needs
 * the messages: read and display permissions. */
#define PC_RENDER_PASS 0u
#define PC_RENDER_CHANGE 1u
#define PC_MAX_RENDER_OUTPUT (64u << 10)
typedef uint8_t (PC_CALL *pc_render_fn)(
    void *user,
    uint64_t channel,
    uint64_t message,
    uint64_t guild,
    pc_str json,
    const pc_text_sink_v1 *sink
);
typedef struct pc_render_api_v1 {
    uint32_t struct_size;
    uint32_t version;
    void *context;
    /* Sets, or with NULL removes, this plugin's renderer. */
    pc_status (PC_CALL *set_renderer)(void *context, pc_render_fn renderer, void *user);
    /* The renderer's answers changed: every message shown is asked again. */
    pc_status (PC_CALL *refresh)(void *context);
} pc_render_api_v1;

/* Lookup "protoncord.theme" (since 1.9) with the "theme" capability; every
 * function needs the discord:interface permission. Phoenix draws with its
 * own colours, then the active theme's, then each plugin's layer, later
 * plugins over earlier ones. A layer is JSON with theme.json's base,
 * colors, saturation, panels and fonts keys.
 * read writes {"active", "themes": [{"id", "name", "description",
 * "usable"}], "saturation", "fonts": {"text", "code", "headings"}}.
 * select switches to a theme by ID or name, or to Discord's colours for an
 * empty one, and saves the choice: PC_NOT_FOUND for no such theme,
 * PC_INVALID_STATE for one that cannot be used.
 * color gives a token's colour now, 0xRRGGBBAA: PC_NOT_FOUND for a token
 * Phoenix does not have.
 * set_layer replaces this plugin's layer; empty text, or unloading, removes
 * it. PC_INVALID_ARGUMENT for JSON that is not a layer. */
typedef struct pc_theme_api_v1 {
    uint32_t struct_size;
    uint32_t version;
    void *context;
    pc_status (PC_CALL *read)(void *context, const pc_text_sink_v1 *sink);
    pc_status (PC_CALL *select)(void *context, pc_str theme);
    pc_status (PC_CALL *color)(void *context, pc_str token, uint32_t *rgba);
    pc_status (PC_CALL *set_layer)(void *context, pc_str layer);
} pc_theme_api_v1;

/* Lookup "protoncord.expressions" (since 1.9) with the "expressions"
 * capability: how Phoenix offers emojis, stickers and GIFs. set_rules
 * replaces this plugin's rules with a JSON object, such as
 * {"emoji_autocomplete": {"servers": "none"}}, at most
 * PC_MAX_EXPRESSION_RULES bytes; empty text, or unloading, removes them.
 * PC_INVALID_ARGUMENT for rules the host cannot read, PC_UNSUPPORTED when
 * this Phoenix build has no place for one of them, PC_DENIED without
 * discord: interface.
 *
 * react (appended in 1.9: check struct_size first) reacts to a message as
 * the account, through Phoenix's own action. emoji is a standard emoji, or a
 * server's as name:id, <:name:id> or <a:name:id>; PC_REACT_REMOVE in flags
 * takes the reaction off. PC_OK once it is queued on Phoenix's UI thread,
 * PC_INVALID_ARGUMENT for an emoji or IDs it cannot use, PC_INVALID_STATE
 * while Phoenix cannot take it, PC_UNSUPPORTED when this build has no place
 * to react, PC_DENIED without messages: send.
 *
 * favorites (appended in 1.9) writes the account's favourites of one kind
 * as JSON: PC_FAVORITE_GIFS [{"url","src","format","width","height"}], the
 * latest first; PC_FAVORITE_EMOJIS a standard emoji's name or a server
 * emoji's ID each; PC_FAVORITE_STICKERS the IDs as strings. server
 * (appended in 1.9) writes a server's own emojis and stickers as JSON:
 * {"emojis":[{"id","name","animated"}],"stickers":[{"id","name",
 * "format_type"}]}, PC_NOT_FOUND for a server the account is not in. Both
 * need account: expressions; PC_INVALID_STATE before Phoenix has signed
 * in. */
#define PC_MAX_EXPRESSION_RULES 65536u
#define PC_REACT_REMOVE 1u
#define PC_FAVORITE_GIFS 1u
#define PC_FAVORITE_EMOJIS 2u
#define PC_FAVORITE_STICKERS 3u
typedef struct pc_expressions_api_v1 {
    uint32_t struct_size;
    uint32_t version;
    void *context;
    pc_status (PC_CALL *set_rules)(void *context, pc_str rules);
    pc_status (PC_CALL *react)(void *context, uint64_t channel, uint64_t message, pc_str emoji, uint32_t flags);
    pc_status (PC_CALL *favorites)(void *context, uint32_t kind, const pc_text_sink_v1 *sink);
    pc_status (PC_CALL *server)(void *context, uint64_t guild, const pc_text_sink_v1 *sink);
} pc_expressions_api_v1;
/* Lookup "protoncord.header" (since 1.9) with the "header" capability: the
 * author line above messages in Phoenix's chat. The decorator is called on
 * a host worker thread with each message whose author line is about to be
 * drawn: its channel, ID and server (0 outside one), and a JSON object
 * describing it (what the renderer is given, and name, time, pinned, nonce,
 * webhook_id, utc_offset and color). It returns PC_HEADER_PASS, or
 * PC_HEADER_CHANGE having written a JSON object (at most
 * PC_MAX_HEADER_OUTPUT bytes): "name" to show instead of the author's,
 * "color" ("#rrggbb") for the name, "tags" (short texts after the name)
 * and "time" to show instead of the time. The answer is kept until the
 * message changes or refresh is called. set_decorator needs the messages:
 * read and display permissions. */
#define PC_HEADER_PASS 0u
#define PC_HEADER_CHANGE 1u
#define PC_MAX_HEADER_OUTPUT (16u << 10)
typedef uint8_t (PC_CALL *pc_header_fn)(
    void *user,
    uint64_t channel,
    uint64_t message,
    uint64_t guild,
    pc_str json,
    const pc_text_sink_v1 *sink
);
typedef struct pc_header_api_v1 {
    uint32_t struct_size;
    uint32_t version;
    void *context;
    /* Sets, or with NULL removes, this plugin's decorator. */
    pc_status (PC_CALL *set_decorator)(void *context, pc_header_fn decorator, void *user);
    /* The decorator's answers changed: every author line shown is asked again. */
    pc_status (PC_CALL *refresh)(void *context);
} pc_header_api_v1;

/* Lookup "protoncord.member_list" (since 1.9) with the "member_list"
 * capability: the rows of Phoenix's member list. The decorator is called on
 * a host worker thread with each member whose row is about to be drawn: the
 * server, the member's user ID, the channel whose list it is, and a JSON
 * object describing the row (name, color, status, bot, owner, roles,
 * permissions, presence and communication_disabled_until). It returns
 * PC_MEMBER_LIST_PASS, or PC_MEMBER_LIST_CHANGE having written a JSON object
 * (at most PC_MAX_MEMBER_LIST_OUTPUT bytes): "name" to show instead, "color"
 * ("#rrggbb") for the name and "tags" (short texts after the name). The
 * answer is kept until what the row is told changes or refresh is called.
 * set_decorator needs the account: conversations and discord: interface
 * permissions. */
#define PC_MEMBER_LIST_PASS 0u
#define PC_MEMBER_LIST_CHANGE 1u
#define PC_MAX_MEMBER_LIST_OUTPUT (16u << 10)
typedef uint8_t (PC_CALL *pc_member_list_fn)(
    void *user,
    uint64_t guild,
    uint64_t member,
    uint64_t channel,
    pc_str json,
    const pc_text_sink_v1 *sink
);
typedef struct pc_member_list_api_v1 {
    uint32_t struct_size;
    uint32_t version;
    void *context;
    /* Sets, or with NULL removes, this plugin's decorator. */
    pc_status (PC_CALL *set_decorator)(void *context, pc_member_list_fn decorator, void *user);
    /* The decorator's answers changed: every row shown is asked again. */
    pc_status (PC_CALL *refresh)(void *context);
} pc_member_list_api_v1;
/* Lookup "protoncord.navigation" (since 1.9) with the "navigation"
 * capability: the channel open in Phoenix's main view, and the channel
 * Phoenix opens when it starts. current writes the channel open now, or
 * returns PC_NOT_FOUND before the user has opened one. watch sets, or with
 * NULL removes, a watcher told the channel open now and then each channel
 * the user opens, on a host thread of the plugin's own; its return value is
 * ignored. Both need the account:conversations permission.
 * set_start_channel names the channel Phoenix opens when it next starts, as
 * a discord:// link would, or with 0 clears it; it stays until changed and
 * is used while the plugin is switched on. It needs discord:interface. */
typedef pc_status (PC_CALL *pc_navigation_fn)(void *user, uint64_t channel);
typedef struct pc_navigation_api_v1 {
    uint32_t struct_size;
    uint32_t version;
    void *context;
    pc_status (PC_CALL *current)(void *context, uint64_t *channel);
    pc_status (PC_CALL *watch)(void *context, pc_navigation_fn handler, void *user);
    pc_status (PC_CALL *set_start_channel)(void *context, uint64_t channel);
} pc_navigation_api_v1;

/* Lookup "protoncord.channels" (since 1.9) with the "channels" capability:
 * servers, their roles and members' roles, as Phoenix's client state holds
 * them. Nothing is asked of Discord. Each call writes JSON to the sink and
 * needs the account:conversations permission. guild writes a server (id,
 * name, owner_id, owner_name, icon, description, vanity_url_code,
 * premium_tier, premium_subscription_count, verification_level, roles with
 * @everyone, highest first, members_loaded, member_count, online_count), or
 * returns PC_NOT_FOUND. member writes a member's owner flag, role IDs and
 * permissions, or PC_NOT_FOUND while Phoenix has not loaded the member.
 * guilds writes every server as [{"id", "name"}]. channel writes a
 * channel's id, guild_id, name and type, or PC_NOT_FOUND. */
typedef struct pc_channels_api_v1 {
    uint32_t struct_size;
    uint32_t version;
    void *context;
    pc_status (PC_CALL *guild)(void *context, pc_id guild, const pc_text_sink_v1 *sink);
    pc_status (PC_CALL *member)(void *context, pc_id guild, pc_id user, const pc_text_sink_v1 *sink);
    pc_status (PC_CALL *guilds)(void *context, const pc_text_sink_v1 *sink);
    pc_status (PC_CALL *channel)(void *context, pc_id channel, const pc_text_sink_v1 *sink);
} pc_channels_api_v1;

/* Lookup "protoncord.profiles" (since 1.9) with the "profiles" capability:
 * the profiles Phoenix receives, and how they are shown. The hook is called
 * with each profile Phoenix receives, before Phoenix reads it: the account,
 * whose profile it is, the server it was asked for (0 outside one) and the
 * profile as JSON, as Discord sent it with what earlier hooks changed. It
 * returns PC_PROFILE_PASS, or PC_PROFILE_CHANGE having written a JSON object
 * (at most PC_MAX_PROFILE_OUTPUT bytes): "lines" (small text under the bio)
 * and "theme" ([primary, accent] as 0xRRGGBB, or null for none). Phoenix
 * waits for it. The account's own profile is never given to hooks.
 * set_hook needs account: profiles and discord: interface; get needs
 * account: profiles. */
#define PC_PROFILE_PASS 0u
#define PC_PROFILE_CHANGE 1u
#define PC_MAX_PROFILE_OUTPUT (64u << 10)
typedef uint8_t (PC_CALL *pc_profile_hook_fn)(
    void *user,
    uint64_t account,
    uint64_t profile_user,
    uint64_t guild,
    pc_str json,
    const pc_text_sink_v1 *sink
);
typedef struct pc_profiles_api_v1 {
    uint32_t struct_size;
    uint32_t version;
    void *context;
    /* Sets, or with NULL removes, this plugin's hook. */
    pc_status (PC_CALL *set_hook)(void *context, pc_profile_hook_fn hook, void *user);
    /* Writes the last profile Phoenix received for a user, as Discord sent
     * it; PC_NOT_FOUND when it received none since it started. */
    pc_status (PC_CALL *get)(void *context, pc_id user, const pc_text_sink_v1 *sink);
} pc_profiles_api_v1;

/* Lookup "protoncord.presence" (since 1.9) with the "presence" capability:
 * the activities the account shows. The hook is called with each presence
 * Phoenix sends to Discord's gateway, before it leaves: the account and the
 * presence as JSON ("status", "since", "activities", "afk"), with what
 * earlier hooks changed. It returns PC_PRESENCE_PASS, or PC_PRESENCE_CHANGE
 * having written {"activities": [...]} (at most PC_MAX_PRESENCE_OUTPUT
 * bytes, PC_MAX_PRESENCE_ACTIVITIES activities), the activities to send
 * instead. Phoenix's gateway waits for it. Setting or removing the hook, and
 * refresh, send the presence again. Every function needs
 * discord: requests. */
#define PC_PRESENCE_PASS 0u
#define PC_PRESENCE_CHANGE 1u
#define PC_MAX_PRESENCE_OUTPUT (64u << 10)
#define PC_MAX_PRESENCE_ACTIVITIES 16u
typedef uint8_t (PC_CALL *pc_presence_hook_fn)(
    void *user,
    uint64_t account,
    pc_str json,
    const pc_text_sink_v1 *sink
);
typedef struct pc_presence_api_v1 {
    uint32_t struct_size;
    uint32_t version;
    void *context;
    /* Sets, or with NULL removes, this plugin's hook. */
    pc_status (PC_CALL *set_hook)(void *context, pc_presence_hook_fn hook, void *user);
    /* The hook's answers changed: the presence is sent again soon. */
    pc_status (PC_CALL *refresh)(void *context);
    /* Writes the presence last sent, with the hooks' changes; PC_NOT_FOUND
     * before Phoenix has sent one. */
    pc_status (PC_CALL *get)(void *context, const pc_text_sink_v1 *sink);
} pc_presence_api_v1;
/* Lookup "protoncord.chat" (since 1.9) with the "chat" capability: acting
 * on the messages in Phoenix's chat as the user. edit_message edits a
 * message as the account: edit is a JSON object with "content" (the new
 * text) and/or "flags" (the message's flags, such as with or without
 * PC_MESSAGE_FLAG_SUPPRESS_EMBEDS), at most PC_MAX_CHAT_EDIT bytes. Discord
 * decides what may change: the text only of the account's own messages. It
 * blocks until Discord answers. PC_INVALID_ARGUMENT for an edit the host
 * cannot read; PC_DENIED without messages: send, for new text in a
 * conversation Secure Messaging protects, or when Discord refuses;
 * PC_NOT_FOUND when Discord knows no such message; PC_ERROR otherwise. */
#define PC_MAX_CHAT_EDIT 16384u
#define PC_MESSAGE_FLAG_SUPPRESS_EMBEDS 4u
#define PC_MAX_CHAT_HISTORY 50u
#define PC_MAX_LOCAL_TEXT 4000u
typedef struct pc_chat_api_v1 {
    uint32_t struct_size;
    uint32_t version;
    void *context;
    pc_status (PC_CALL *edit_message)(void *context, uint64_t channel, uint64_t message, pc_str edit);
    /* Appended in 1.9: check struct_size. Moves the main view to message in
     * channel, opening it first if needed (0: its newest messages; the
     * channel's own ID: its first ones); needs discord: interface. */
    pc_status (PC_CALL *jump)(void *context, uint64_t channel, uint64_t message);
    /* Appended in 1.9. Writes up to PC_MAX_CHAT_HISTORY messages as Discord's
     * JSON array, newest first; query is a JSON object with at most one of
     * "before", "after", "around" and a "limit". Needs messages: read. */
    pc_status (PC_CALL *history)(void *context, uint64_t channel, pc_str query, const pc_text_sink_v1 *sink);
    /* Appended in 1.9. Discord's search in a channel: query has "author_id",
     * "mentions", "sort_order" and "offset"; writes {"total_results",
     * "messages"}. Needs messages: read. */
    pc_status (PC_CALL *search)(void *context, uint64_t channel, pc_str query, const pc_text_sink_v1 *sink);
    /* Appended in 1.9 after search. Shows a message in channel that only
     * this client has, as Discord shows an app's answer for the user alone
     * ("Only you can see this", with Dismiss); Discord never gets it. local
     * is a JSON object with "content" (1 to PC_MAX_LOCAL_TEXT bytes) and
     * optionally "name", who it is shown from (1 to 32 characters; the
     * plugin's name otherwise). Writes its ID. update_local gives one of
     * the plugin's local messages new "content" and/or "name"; hide_local
     * takes it away. All need messages: display; PC_NOT_FOUND for a message
     * the host does not know, PC_DENIED for another plugin's, PC_UNSUPPORTED
     * on a build whose gateway handlers were not found. */
    pc_status (PC_CALL *show_local)(void *context, uint64_t channel, pc_str local, uint64_t *message);
    pc_status (PC_CALL *update_local)(void *context, uint64_t channel, uint64_t message, pc_str local);
    pc_status (PC_CALL *hide_local)(void *context, uint64_t channel, uint64_t message);
} pc_chat_api_v1;
#define PC_MAX_LOCAL_TEXT 4000u

/* Lookup "protoncord.sound" (since 1.9) with the "sound" capability: short
 * sounds played through Phoenix. play decodes a WAV (PCM or float) or MP3
 * clip of at most PC_MAX_SOUND_BYTES bytes and PC_MAX_SOUND_SECONDS seconds
 * and plays it at volume percent (0 to 100), alongside whatever else plays;
 * it returns once the clip is decoded. With PC_SOUND_FOCUSED_ONLY in flags
 * it plays only while Phoenix's window is in front. PC_INVALID_ARGUMENT for
 * audio the host cannot read or unknown flags, PC_CONFLICT while PC_MAX_SOUNDS_PLAYING of the plugin's
 * clips play. stop stops them. add_key_sound adds a clip (at most
 * PC_MAX_KEY_SOUND_MS long, PC_MAX_KEY_SOUNDS in all) the host plays each
 * time a key of the kind is pressed in Phoenix's windows, one picked at
 * random among several; the plugin is never told of keys. Backspace and
 * Enter fall back to PC_SOUND_KEY_OTHER; Caps Lock and the arrows play only
 * their own; modifiers and media keys play none. clear_key_sounds, or
 * unloading, removes them. Every function needs discord: notifications.
 * PC_MAX_SOUND_BYTES is protoncord.audio's, the same for both. */
#define PC_MAX_SOUND_SECONDS 30u
#define PC_MAX_SOUNDS_PLAYING 16u
#define PC_MAX_KEY_SOUNDS 32u
#define PC_MAX_KEY_SOUND_MS 2000u
#define PC_SOUND_FOCUSED_ONLY 1u
#define PC_SOUND_KEY_OTHER 0u
#define PC_SOUND_KEY_BACKSPACE 1u
#define PC_SOUND_KEY_ENTER 2u
#define PC_SOUND_KEY_CAPS_LOCK 3u
#define PC_SOUND_KEY_ARROW 4u
typedef struct pc_sound_api_v1 {
    uint32_t struct_size;
    uint32_t version;
    void *context;
    pc_status (PC_CALL *play)(void *context, pc_bytes clip, uint32_t volume, uint32_t flags);
    pc_status (PC_CALL *stop)(void *context);
    pc_status (PC_CALL *add_key_sound)(void *context, uint32_t kind, pc_bytes clip, uint32_t volume);
    pc_status (PC_CALL *clear_key_sounds)(void *context);
} pc_sound_api_v1;
/* Lookup "protoncord.lists" (since 1.9) with the "lists" capability: the
 * channel list of a server. The channel namer is called on a host thread
 * with each channel the list is about to show under a name it was not
 * asked about: the channel's ID, 0, 0 and a JSON object {"id", "type",
 * "name"} (the ID as a string, Discord's channel type, the name the list
 * would show). It returns PC_LISTS_PASS, or PC_LISTS_CHANGE having written
 * the name to show instead: one line of at most PC_MAX_CHANNEL_NAME bytes.
 * The answer is kept until the name changes or refresh is called; the list
 * shows it from the next time Phoenix builds it. set_channel_namer needs
 * discord: interface and account: conversations. */
#define PC_LISTS_PASS 0u
#define PC_LISTS_CHANGE 1u
#define PC_MAX_CHANNEL_NAME 200u
typedef uint8_t (PC_CALL *pc_channel_name_fn)(
    void *user,
    uint64_t channel,
    uint64_t reserved1,
    uint64_t reserved2,
    pc_str json,
    const pc_text_sink_v1 *sink
);
typedef struct pc_lists_api_v1 {
    uint32_t struct_size;
    uint32_t version;
    void *context;
    /* Sets, or with NULL removes, this plugin's channel namer. */
    pc_status (PC_CALL *set_channel_namer)(void *context, pc_channel_name_fn namer, void *user);
    /* The namer's answers changed: every channel is asked again. */
    pc_status (PC_CALL *refresh)(void *context);
} pc_lists_api_v1;
/* Lookup "protoncord.overlay" (since 1.9) with the "overlay" capability:
 * surfaces the plugin draws on over Phoenix's window. A surface is a host
 * window owned by Phoenix's main window, named by the plugin (1 to
 * PC_MAX_OVERLAY_NAME printable ASCII characters). show takes a JSON
 * placement {"anchor": "window"|"cursor", "at": "top-left"|"top"|
 * "top-right"|"left"|"center"|"right"|"bottom-left"|"bottom"|
 * "bottom-right", "x", "y", "width", "height", "input": "none"|"clicks"|
 * "keyboard"}, in Phoenix's logical pixels; a width or height of 0 is the
 * window's. draw takes a JSON array of commands, each one of {"rect":
 * [x,y,w,h]}, {"ellipse": [cx,cy,rx,ry]}, {"line": [x1,y1,x2,y2]},
 * {"text": "...", "box": [x,y,w,h]} or {"image": id, "box": [x,y,w,h]},
 * with "fill", "stroke", "width", "radius", "color", "size", "weight",
 * "align", "valign", "wrap", "font", "source", "opacity" and "rotate" as
 * docs/plugin-api.md says. add_image takes PNG or JPEG bytes with a width
 * and height of 0, or width * height RGBA pixels, and writes the image's
 * ID. Events reach the handler on a host thread, in order, as (user,
 * PC_OVERLAY_EVENT_*, surface, json). Every function needs
 * discord: interface. */
#define PC_MAX_OVERLAY_SURFACES 8u
#define PC_MAX_OVERLAY_NAME 64u
#define PC_MAX_OVERLAY_SIDE 4096u
#define PC_MAX_OVERLAY_DRAWING (256u * 1024u)
#define PC_MAX_OVERLAY_COMMANDS 2048u
#define PC_MAX_OVERLAY_TEXT 4000u
#define PC_MAX_OVERLAY_IMAGES 64u
#define PC_MAX_OVERLAY_IMAGE_BYTES (16u << 20)
#define PC_MAX_OVERLAY_IMAGE_PIXELS (4u << 20)
#define PC_MAX_OVERLAY_IMAGE_SIDE 4096u
#define PC_MAX_OVERLAY_IMAGE_MEMORY (64u << 20)
#define PC_MAX_OVERLAY_FRAMES 60u
#define PC_OVERLAY_EVENT_CLICK 1u
#define PC_OVERLAY_EVENT_MOVE 2u
#define PC_OVERLAY_EVENT_LEAVE 3u
#define PC_OVERLAY_EVENT_WHEEL 4u
#define PC_OVERLAY_EVENT_KEY 5u
#define PC_OVERLAY_EVENT_TEXT 6u
#define PC_OVERLAY_EVENT_BLUR 7u
typedef void (PC_CALL *pc_overlay_event_fn)(void *user, uint32_t kind, pc_str surface, pc_str json);
typedef struct pc_overlay_api_v1 {
    uint32_t struct_size;
    uint32_t version;
    void *context;
    pc_status (PC_CALL *show)(void *context, pc_str surface, pc_str placement);
    pc_status (PC_CALL *draw)(void *context, pc_str surface, pc_str drawing);
    pc_status (PC_CALL *hide)(void *context, pc_str surface);
    pc_status (PC_CALL *add_image)(void *context, pc_bytes bytes, uint32_t width, uint32_t height, uint32_t *id);
    pc_status (PC_CALL *remove_image)(void *context, uint32_t id);
    pc_status (PC_CALL *set_handler)(void *context, pc_overlay_event_fn handler, void *user);
    /* {"width", "height", "scale", "front", "cursor": {"x", "y"} | null} */
    pc_status (PC_CALL *window)(void *context, const pc_text_sink_v1 *sink);
} pc_overlay_api_v1;

/* Lookup "protoncord.shortcuts" (since 1.9) with the "shortcuts"
 * capability: keyboard shortcuts pressed in Phoenix's windows. set takes a
 * JSON array of at most PC_MAX_SHORTCUTS {"id", "keys", "title"}, such as
 * {"id": "open", "keys": "Ctrl+Shift+K", "title": "Open the palette"}; []
 * removes them. The handler is told (user, PC_SHORTCUT_PRESSED, id,
 * {"keys", "channel"}) on a host thread when one is pressed, and of no
 * other key; "channel" is "0" unless the plugin has account: conversations.
 * After a press, PC_SHORTCUT_RELEASED comes with the same JSON when the
 * chord's Ctrl or Alt is let go (not Shift). Both need discord: interface. */
#define PC_MAX_SHORTCUTS 16u
#define PC_MAX_SHORTCUTS_JSON (16u * 1024u)
#define PC_SHORTCUT_RELEASED 2u
#define PC_SHORTCUT_PRESSED 1u
typedef void (PC_CALL *pc_shortcut_fn)(void *user, uint32_t kind, pc_str id, pc_str json);
typedef struct pc_shortcuts_api_v1 {
    uint32_t struct_size;
    uint32_t version;
    void *context;
    pc_status (PC_CALL *set)(void *context, pc_str json);
    pc_status (PC_CALL *set_handler)(void *context, pc_shortcut_fn handler, void *user);
} pc_shortcuts_api_v1;

/* Lookup "protoncord.composer" (since 1.9) with the "composer" capability:
 * the text field that has the keyboard in Phoenix's window, such as the
 * message box. Its state is JSON: {"version", "focused", "channel", "text",
 * "start", "end", "box": {"x", "y", "width", "height"}}, offsets in UTF-16
 * code units, start..end the selection, box in the window's logical
 * pixels; {"version", "focused": false} when no field has the keyboard.
 * The handler (messages: rewrite) is told (user, PC_COMPOSER_CHANGED, "",
 * state) when it changes, and (user, PC_COMPOSER_KEY, key, state) for one
 * of the keys set_keys (discord: interface) takes, a JSON array of at most
 * PC_MAX_COMPOSER_KEYS such as ["Tab", "Shift+Tab", "Ctrl+Space"]; Phoenix
 * is not given those while a field has the keyboard. edit (messages:
 * rewrite, within a few seconds of the plugin's key or a click on something
 * of the plugin's) takes {"version", "start", "end", "text", "caret"},
 * replacing start..end with text and putting the caret at caret, with
 * "select" code units after it selected if that is given, or
 * {"version", "press": key}, giving Phoenix a key the plugin took; it
 * types, and returns once the field shows it: PC_CONFLICT when the text
 * changed since version, PC_NOT_FOUND when no field has the keyboard,
 * PC_ERROR when the field did not end as asked. read (messages: rewrite)
 * writes the state now. Conversations Secure Messaging protects are not
 * shown: no field has the keyboard there. */
#define PC_COMPOSER_CHANGED 1u
#define PC_COMPOSER_KEY 2u
#define PC_MAX_COMPOSER_KEYS 16u
#define PC_MAX_COMPOSER_KEYS_JSON (4u * 1024u)
#define PC_MAX_COMPOSER_EDIT (16u * 1024u)
#define PC_MAX_COMPOSER_TEXT (16u * 1024u)
typedef void (PC_CALL *pc_composer_event_fn)(void *user, uint32_t kind, pc_str key, pc_str json);
typedef struct pc_composer_api_v1 {
    uint32_t struct_size;
    uint32_t version;
    void *context;
    pc_status (PC_CALL *set_handler)(void *context, pc_composer_event_fn handler, void *user);
    pc_status (PC_CALL *set_keys)(void *context, pc_str json);
    pc_status (PC_CALL *edit)(void *context, pc_str json);
    pc_status (PC_CALL *read)(void *context, const pc_text_sink_v1 *sink);
} pc_composer_api_v1;

/* Lookup "protoncord.uploads" (since 1.9) with the "uploads" capability:
 * the files the user attaches to a message. set_hook (messages: rewrite and
 * files) sets, or with NULL removes, the plugin's upload hook; unloading
 * removes it. The hook is called on the thread sending the message with
 * each of its files up to PC_MAX_UPLOAD_FILE bytes, outside conversations
 * Secure Messaging protects. It returns PC_UPLOAD_PASS, or PC_UPLOAD_REPLACE
 * having written the file's new name (at most PC_MAX_UPLOAD_NAME bytes, no
 * folders) to name, its new contents (at most PC_MAX_UPLOAD_FILE bytes) to
 * bytes, or both; what it does not write stays. Hooks of several plugins
 * run in the order they were set, each given what the one before left.
 * While any hook is set, files are uploaded when the message is sent, not
 * when they are attached. */
#define PC_MAX_UPLOAD_FILE (32u * 1024u * 1024u)
#define PC_MAX_UPLOAD_NAME 255u
#define PC_UPLOAD_PASS 0u
#define PC_UPLOAD_REPLACE 1u
typedef struct pc_file_v1 {
    pc_str name;
    pc_str mime; /* such as image/png; empty when not known */
    pc_bytes data;
    uint8_t spoiler;
} pc_file_v1;
typedef uint8_t (PC_CALL *pc_upload_hook_fn)(
    void *user,
    uint64_t account,
    uint64_t channel,
    const pc_file_v1 *file,
    const pc_text_sink_v1 *name,
    const pc_bytes_sink_v1 *bytes);
typedef struct pc_uploads_api_v1 {
    uint32_t struct_size;
    uint32_t version;
    void *context;
    pc_status (PC_CALL *set_hook)(void *context, pc_upload_hook_fn hook, void *user);
} pc_uploads_api_v1;

/* Lookup "protoncord.blocked_messages" with the "blocked_messages" capability.
 * configure replaces this plugin's blocked-message filter; flags == 0 or
 * unloading the plugin restores stock Phoenix behavior. */
#define PC_BLOCKED_ACTIVE 1u                /* Enable blocked-message filtering. */
#define PC_BLOCKED_HIDE_IGNORED 2u          /* Also hide messages from ignored users. */
#define PC_BLOCKED_DISABLE_NOTIFICATIONS 4u /* Hide notifications/unreads even when collapsed. */
#define PC_BLOCKED_ALLOW_AUTOMOD 8u         /* Allow AutoMod messages (type 24) to bypass filtering. */
#define PC_BLOCKED_HIDE_REPLIES 16u         /* Hide replies to blocked/ignored users. */
#define PC_BLOCKED_DEFAULT_HIDE 32u         /* Hide by default and collapse overrides; otherwise invert. */
typedef struct pc_blocked_messages_api_v1 {
    uint32_t struct_size;
    uint32_t version;
    void *context;
    pc_status (PC_CALL *configure)(
        void *context,
        uint32_t flags,
        const pc_id *override_users,
        size_t override_count
    );
} pc_blocked_messages_api_v1;

/* A plugin runs in a sandbox: it cannot open a socket, a window, a file
 * outside its own data folder, or a device. The three interfaces below are
 * the only way out. Each is a capability the user approves when switching
 * the plugin on, narrowed by "permissions" in the plugin's manifest. */

/* Lookup "protoncord.net" with the "net" capability. One HTTPS request; the
 * URL's host must be listed under permissions.net. Redirects are not
 * followed, and no cookies or Windows credentials are added. */
typedef struct pc_net_request_v1 {
    uint32_t struct_size;
    uint32_t timeout_ms;   /* 0 for 30 seconds; at most 120 seconds. */
    pc_str method;
    pc_str url;            /* https://host/path?query */
    pc_str headers;        /* "Name: value" lines, each ended by CR LF. */
    pc_bytes body;
    uint64_t max_response; /* 0 for 1 MiB; at most 64 MiB. */
} pc_net_request_v1;

typedef struct pc_net_api_v1 {
    uint32_t struct_size;
    uint32_t version;
    void *context;
    /* Blocks until the whole answer has arrived, then writes its body to
     * the sink. PC_DENIED for a host the plugin was not approved for,
     * PC_TIMEOUT, PC_BUFFER_TOO_SMALL for an answer over max_response. */
    pc_status (PC_CALL *request)(
        void *context, const pc_net_request_v1 *request, uint32_t *http_status,
        const pc_bytes_sink_v1 *sink);
} pc_net_api_v1;

/* Lookup "protoncord.desktop" with the "desktop" capability. Each function
 * also needs its entry under permissions.desktop ("clipboard", "edit",
 * "dialogs", "save", "protected", "links"), permissions.read or
 * permissions.run, and returns PC_DENIED without. */
#define PC_DIALOG_MARKDOWN 1u    /* Show the body's markdown as formatting. */
#define PC_DIALOG_CLOSED 0u      /* Closed with Close, its cross, Escape or a click beside it. */
#define PC_DIALOG_INVALIDATED 1u /* Closed because active returned 0. */
#define PC_DIALOG_BUTTON 2u      /* The first button; the second is one more. */
#define PC_DIALOG_MAX_BUTTONS 5u

/* Asked about twice a second while a dialog is open, on the thread that
 * opened it. Returning 0 closes the dialog. */
typedef uint8_t (PC_CALL *pc_desktop_active_fn)(void *user);

typedef struct pc_desktop_dialog_v1 {
    uint32_t struct_size;
    uint32_t flags;   /* PC_DIALOG_MARKDOWN */
    pc_str title;     /* The host adds the plugin's name. */
    pc_str body;
    pc_str buttons;   /* Up to PC_DIALOG_MAX_BUTTONS labels, one a line; Close when empty. */
    pc_bytes image;   /* A PNG or JPEG shown under the text; empty for none. */
    pc_desktop_active_fn active; /* May be NULL. */
    void *user;
} pc_desktop_dialog_v1;

/* One run of a program listed under permissions.run. It runs as the user,
 * outside the sandbox, in the plugin's data folder, with Phoenix's
 * environment, the variables of `environment` set over it, and no window. */
typedef struct pc_run_request_v1 {
    uint32_t struct_size;
    uint32_t timeout_ms; /* 0 for 60 seconds; at most PC_MAX_RUN_TIMEOUT_MS. */
    pc_str program;      /* Its name under permissions.run, as "claude". */
    pc_str arguments;    /* One a line, each ended by LF; no other control
                          * characters, at most PC_MAX_RUN_ARGUMENTS bytes. */
    pc_bytes input;      /* Written to its standard input, which then closes. */
    uint64_t max_output; /* 0 for 1 MiB; at most 64 MiB. */
    pc_str environment;  /* NAME=value, one a line, each ended by LF; no other
                          * control characters, at most
                          * PC_MAX_RUN_ENVIRONMENT bytes. Only the program's
                          * own variables: a name starts with the program's in
                          * capitals, what is not a letter or digit as _, and
                          * a _ (GROK_HOME for "grok"). Appended to the first
                          * request, of PC_RUN_REQUEST_FIRST_SIZE bytes: a
                          * host reads it when struct_size covers it. */
    pc_str output_file;  /* A file in the plugin's data folder, by its name
                          * there, that gets what the program prints as it
                          * prints it, to read while it runs; empty for none.
                          * Made empty when the run starts and left when it
                          * ends. Appended to the request of
                          * PC_RUN_REQUEST_SECOND_SIZE bytes: a host from
                          * before it writes no such file. */
} pc_run_request_v1;
#define PC_RUN_REQUEST_FIRST_SIZE 64u
#define PC_RUN_REQUEST_SECOND_SIZE 80u
#define PC_MAX_RUN_TIMEOUT_MS 1800000u
#define PC_MAX_RUN_ARGUMENTS 16384u
#define PC_MAX_RUN_ENVIRONMENT 4096u
#define PC_MAX_RUN_ERRORS 65536u /* What of its error output is kept. */

typedef struct pc_desktop_api_v1 {
    uint32_t struct_size;
    uint32_t version;
    void *context;
    /* The clipboard's text. Only within a few seconds of the user clicking
     * something of the plugin's. PC_NOT_FOUND when it holds no text. */
    pc_status (PC_CALL *clipboard_text)(void *context, const pc_text_sink_v1 *sink);
    /* Opens a file from the plugin's data folder in Notepad, by its name
     * there. Only within a few seconds of a click. */
    pc_status (PC_CALL *edit_file)(void *context, pc_str name);
    /* Shows a dialog and waits for it to close. outcome receives
     * PC_DIALOG_CLOSED, PC_DIALOG_INVALIDATED or PC_DIALOG_BUTTON + n.
     * PC_UNSUPPORTED when the image cannot be shown, PC_CONFLICT when the
     * plugin already has two dialogs open. */
    pc_status (PC_CALL *show)(void *context, const pc_desktop_dialog_v1 *dialog, uint32_t *outcome);
    /* Asks for one line of text. PC_CANCELLED when the user closed it. */
    pc_status (PC_CALL *ask)(
        void *context, pc_str title, pc_str accept, pc_desktop_active_fn active, void *user,
        const pc_text_sink_v1 *sink);
    /* Lets the user choose where to save the bytes, starting from the
     * suggested name. The file keeps that name's extension, which may not
     * be one Windows runs, and is marked as coming from the internet.
     * PC_CANCELLED when the user chose nowhere. */
    pc_status (PC_CALL *save_file)(void *context, pc_str suggested_name, pc_bytes bytes);
    /* Reads a file listed under permissions.read, or in a folder listed
     * there. The path may start with a %VARIABLE% that one of those entries
     * starts with, which the host fills in. PC_NOT_FOUND when there is no
     * such file or the variable is not set, PC_BUFFER_TOO_SMALL when it is
     * larger than max. */
    pc_status (PC_CALL *read_file)(void *context, pc_str path, uint64_t max, const pc_bytes_sink_v1 *sink);
    /* Since ABI 1.7; both need "protected" under permissions.desktop.
     * protect has Windows encrypt the bytes for the user's account on this
     * PC, mixed with entropy (which may be empty). unprotect has it decrypt
     * what it encrypted for that account with the same entropy, whichever
     * program asked; PC_ERROR when Windows will not. */
    pc_status (PC_CALL *protect)(void *context, pc_bytes data, pc_bytes entropy, const pc_bytes_sink_v1 *sink);
    pc_status (PC_CALL *unprotect)(void *context, pc_bytes data, pc_bytes entropy, const pc_bytes_sink_v1 *sink);
    /* Since ABI 1.9, so check struct_size: puts text on the clipboard, at
     * most PC_MAX_CLIPBOARD_TEXT bytes. Needs "clipboard" under
     * permissions.desktop and works only within a few seconds of the user
     * clicking something of the plugin's, such as its menu item. */
    pc_status (PC_CALL *set_clipboard_text)(void *context, pc_str text);
    /* Appended to the 1.9 table, so check struct_size: opens a web link
     * (http or https, at most PC_MAX_LINK bytes) in the user's browser.
     * Needs "links" under permissions.desktop and works only within a few
     * seconds of the user clicking something of the plugin's.
     * PC_INVALID_ARGUMENT for anything but a web link. */
    pc_status (PC_CALL *open_link)(void *context, pc_str url);
    /* Appended to the 1.9 table after open_link, so check struct_size: runs
     * a program named under permissions.run, found on Phoenix's PATH, and
     * waits for it to end. Writes its exit code, then what it printed to
     * output and the first PC_MAX_RUN_ERRORS bytes of its error output to
     * errors (which may be NULL). PC_NOT_FOUND when no such program is
     * installed, PC_TIMEOUT when it ran past its time (it is ended),
     * PC_BUFFER_TOO_SMALL when it printed more than max_output (likewise),
     * PC_INVALID_STATE when the plugin was stopped meanwhile. */
    pc_status (PC_CALL *run)(
        void *context, const pc_run_request_v1 *request, int32_t *exit_code,
        const pc_bytes_sink_v1 *output, const pc_bytes_sink_v1 *errors);
    /* Appended after run, so check struct_size: start runs a program as
     * run does but leaves it running, having written the request's input
     * to it (its timeout, max_output and output_file are not used), and
     * writes its handle; PC_CONFLICT with PC_MAX_PROCESSES running. write
     * gives it bytes on its standard input (at most PC_MAX_PROCESS_WRITE).
     * read writes what it printed since the last read, waiting up to
     * timeout_ms (at most PC_MAX_PROCESS_WAIT_MS) for something:
     * PC_TIMEOUT when nothing came, PC_NOT_FOUND once it has ended and all
     * it printed was read. end ends it and what it started; unloading ends
     * them all. Each needs the program under permissions.run. */
    pc_status (PC_CALL *start)(void *context, const pc_run_request_v1 *request, uint64_t *handle);
    pc_status (PC_CALL *write)(void *context, uint64_t handle, pc_bytes bytes);
    pc_status (PC_CALL *read)(void *context, uint64_t handle, uint32_t timeout_ms, const pc_bytes_sink_v1 *sink);
    pc_status (PC_CALL *end)(void *context, uint64_t handle);
    /* Appended after end, so check struct_size: asks the user, in a window
     * of the host's, to allow the plugin more while it runs, as when they
     * install a tool with it. entries is one or more lines (at most
     * PC_MAX_ASKED), each "run:<program>" (a program to run, as under
     * permissions.run, which needs the desktop capability) or
     * "net:<host>" (a site to reach, which needs net); reason says why, in
     * at most PC_MAX_ASK_REASON bytes. Works only within a few seconds of
     * the user clicking something of the plugin's, and waits for their
     * answer. PC_OK at once when the plugin already has them all;
     * PC_DENIED when the user said no, PC_CONFLICT while another window of
     * the plugin's is open. What they allow is kept, listed on the plugin's
     * Permissions page and switched off there like the manifest's. */
    pc_status (PC_CALL *ask_permission)(void *context, pc_str entries, pc_str reason);
    /* Appended with ask_permission: gives back entries (lines, as above)
     * the plugin asked for while it ran and needs no longer, such as a
     * program it removed. The manifest's own are kept. */
    pc_status (PC_CALL *give_back)(void *context, pc_str entries);
} pc_desktop_api_v1;
#define PC_MAX_ASKED 8u
#define PC_MAX_ASK_REASON 200u
#define PC_MAX_PROCESSES 4u
#define PC_MAX_PROCESS_WRITE (4u << 20)
#define PC_MAX_PROCESS_READ (4u << 20)
#define PC_MAX_PROCESS_WAIT_MS 60000u
#define PC_MAX_CLIPBOARD_TEXT (1u << 20)

/* Lookup "protoncord.devices" with the "devices" capability. */
#define PC_SECURITY_KEY_LARGE_BLOB 1u  /* Read the credential's large blob. */
#define PC_SECURITY_KEY_HMAC_SECRET 2u /* Evaluate hmac-secret (PRF) with hmac_salt. */

/* A WebAuthn assertion. The relying party must be listed under
 * permissions.security_key. */
typedef struct pc_security_key_request_v1 {
    uint32_t struct_size;
    uint32_t flags;             /* PC_SECURITY_KEY_* */
    uint32_t timeout_ms;        /* 0 for two minutes. */
    uint32_t attachment;        /* 0 any, 1 this PC's own, 2 one that plugs in. */
    uint32_t user_verification; /* 0 any, 1 required, 2 preferred, 3 discouraged. */
    uint32_t reserved;
    pc_str relying_party;
    pc_str client_data;         /* The client data JSON that is signed. */
    pc_bytes credential;        /* The one credential allowed to answer. */
    pc_bytes hmac_salt;         /* 32 bytes, with PC_SECURITY_KEY_HMAC_SECRET. */
} pc_security_key_request_v1;

typedef struct pc_security_key_result_v1 {
    uint32_t struct_size;
    uint32_t reserved;
    pc_bytes_sink_v1 authenticator_data;
    pc_bytes_sink_v1 signature;
    pc_bytes_sink_v1 credential; /* The ID of the credential that answered. */
    pc_bytes_sink_v1 secret;     /* The hmac-secret output or the large blob. */
} pc_security_key_result_v1;

/* A WinUSB function, found by the device interface GUID its driver
 * registers. vendor:product must be listed under permissions.usb. */
typedef struct pc_usb_device_v1 {
    uint32_t struct_size;
    uint16_t vendor;
    uint16_t product;
    uint8_t interface_guid[16]; /* Laid out as Windows' GUID. */
    uint8_t interface_number;   /* Of a composite device's function. */
    uint8_t reserved[7];
} pc_usb_device_v1;

typedef struct pc_usb_endpoint_v1 {
    uint8_t address; /* Bit 7 is set for one the device sends on. */
    uint8_t kind;    /* 0 control, 1 isochronous, 2 bulk, 3 interrupt. */
    uint16_t max_packet;
} pc_usb_endpoint_v1;

#define PC_USB_MAX_ENDPOINTS 16u

typedef struct pc_usb_interface_v1 {
    uint32_t struct_size;
    uint8_t device_class;
    uint8_t subclass;
    uint8_t protocol;
    uint8_t endpoint_count;
    pc_usb_endpoint_v1 endpoints[PC_USB_MAX_ENDPOINTS];
} pc_usb_interface_v1;

typedef struct pc_devices_api_v1 {
    uint32_t struct_size;
    uint32_t version;
    void *context;
    /* Waits for the user. PC_UNSUPPORTED when this Windows cannot do what
     * was asked, PC_CANCELLED when the user declined, PC_NOT_FOUND when the
     * key had no secret of the kind asked for. */
    pc_status (PC_CALL *security_key)(
        void *context, const pc_security_key_request_v1 *request,
        const pc_security_key_result_v1 *result);
    /* Every USB function also stores Windows' own error code, 0 for none,
     * through its last argument. PC_NOT_FOUND when no such device is
     * plugged in, PC_CONFLICT when another program has it. */
    pc_status (PC_CALL *usb_open)(
        void *context, const pc_usb_device_v1 *device, pc_handle *handle, uint32_t *os_error);
    pc_status (PC_CALL *usb_describe)(
        void *context, pc_handle handle, pc_usb_interface_v1 *interface_info, uint32_t *os_error);
    pc_status (PC_CALL *usb_write)(
        void *context, pc_handle handle, uint8_t endpoint, uint32_t timeout_ms, pc_bytes bytes,
        uint32_t *sent, uint32_t *os_error);
    pc_status (PC_CALL *usb_read)(
        void *context, pc_handle handle, uint8_t endpoint, uint32_t timeout_ms, uint8_t *buffer,
        uint32_t capacity, uint32_t *received, uint32_t *os_error);
    /* Clears a stalled endpoint and discards what it had buffered. */
    pc_status (PC_CALL *usb_reset)(void *context, pc_handle handle, uint8_t endpoint, uint32_t *os_error);
    pc_status (PC_CALL *usb_close)(void *context, pc_handle handle);
} pc_devices_api_v1;

typedef struct pc_plugin_descriptor_v1 {
    uint32_t struct_size;
    uint32_t abi_version;
    pc_str id;
    pc_str name;
    pc_str version;
    const pc_str *capabilities;
    uint32_t capability_count;
    uint32_t flags;
    pc_status (PC_CALL *init)(const pc_host_api_v1 *api, void **instance);
    pc_status (PC_CALL *start)(void *instance);
    pc_status (PC_CALL *stop)(void *instance);
    void (PC_CALL *destroy)(void *instance);
} pc_plugin_descriptor_v1;

typedef const pc_plugin_descriptor_v1 *(PC_CALL *pc_query_v1)(uint32_t host_abi_version);

/* Every plugin exports exactly this symbol. The returned descriptor is static. */
PC_EXPORT const pc_plugin_descriptor_v1 *PC_CALL protoncord_plugin_query_v1(uint32_t host_abi_version);

#ifdef __cplusplus
}
#endif

#if defined(__cplusplus)
static_assert(sizeof(pc_str) == 16, "unexpected pc_str layout");
static_assert(sizeof(pc_bytes) == 16, "unexpected pc_bytes layout");
static_assert(sizeof(pc_host_api_v1) == 40, "unexpected pc_host_api_v1 layout");
static_assert(sizeof(pc_window_api_v1) == 32, "unexpected pc_window_api_v1 layout");
static_assert(sizeof(pc_settings_api_v1) == 72, "unexpected pc_settings_api_v1 layout");
static_assert(sizeof(pc_settings_item_v1) == 80, "unexpected pc_settings_item_v1 layout");
static_assert(sizeof(pc_feature_info_v1) == 56, "unexpected pc_feature_info_v1 layout");
static_assert(sizeof(pc_features_api_v1) == 32, "unexpected pc_features_api_v1 layout");
static_assert(sizeof(pc_timer_spec_v1) == 32, "unexpected pc_timer_spec_v1 layout");
static_assert(sizeof(pc_tasks_api_v1) == 40, "unexpected pc_tasks_api_v1 layout");
static_assert(sizeof(pc_storage_api_v1) == 72, "unexpected pc_storage_api_v1 layout");
static_assert(sizeof(pc_text_sink_v1) == 16, "unexpected pc_text_sink_v1 layout");
static_assert(sizeof(pc_bytes_sink_v1) == 16, "unexpected pc_bytes_sink_v1 layout");
static_assert(offsetof(pc_messaging_api_v1, set_editor) == 144, "unexpected messaging v1 prefix size");
static_assert(offsetof(pc_messaging_api_v1, set_forwarder) == 152, "unexpected messaging v1 prefix size");
static_assert(offsetof(pc_messaging_api_v1, open_sealed) == 160, "unexpected messaging v1 prefix size");
static_assert(offsetof(pc_messaging_api_v1, set_notification_preview) == 192, "unexpected messaging v1 prefix size");
static_assert(offsetof(pc_messaging_api_v1, recipients_as) == 200, "unexpected messaging v1 prefix size");
static_assert(offsetof(pc_messaging_api_v1, attachments) == 224, "unexpected messaging v1 prefix size");
static_assert(offsetof(pc_messaging_api_v1, set_edit_sealer) == 240, "unexpected messaging v1 prefix size");
static_assert(sizeof(pc_messaging_api_v1) == 248, "unexpected pc_messaging_api_v1 layout");
static_assert(sizeof(pc_translation_api_v1) == 40, "unexpected pc_translation_api_v1 layout");
static_assert(offsetof(pc_quests_api_v1, account) == 24, "unexpected quests v1 prefix size");
static_assert(sizeof(pc_quests_api_v1) == 64, "unexpected pc_quests_api_v1 layout");
static_assert(sizeof(pc_spotify_api_v1) == 24, "unexpected pc_spotify_api_v1 layout");
static_assert(sizeof(pc_blocked_messages_api_v1) == 24, "unexpected pc_blocked_messages_api_v1 layout");
static_assert(sizeof(pc_secrets_api_v1) == 32, "unexpected pc_secrets_api_v1 layout");
static_assert(sizeof(pc_net_request_v1) == 80, "unexpected pc_net_request_v1 layout");
static_assert(sizeof(pc_net_api_v1) == 24, "unexpected pc_net_api_v1 layout");
static_assert(sizeof(pc_desktop_dialog_v1) == 88, "unexpected pc_desktop_dialog_v1 layout");
static_assert(sizeof(pc_run_request_v1) == 96, "unexpected pc_run_request_v1 layout");
static_assert(offsetof(pc_desktop_api_v1, ask_permission) == 136, "unexpected desktop v1 prefix size");
static_assert(sizeof(pc_desktop_api_v1) == 152, "unexpected pc_desktop_api_v1 layout");
static_assert(sizeof(pc_security_key_request_v1) == 88, "unexpected pc_security_key_request_v1 layout");
static_assert(sizeof(pc_security_key_result_v1) == 72, "unexpected pc_security_key_result_v1 layout");
static_assert(sizeof(pc_usb_device_v1) == 32, "unexpected pc_usb_device_v1 layout");
static_assert(sizeof(pc_usb_interface_v1) == 72, "unexpected pc_usb_interface_v1 layout");
static_assert(sizeof(pc_devices_api_v1) == 72, "unexpected pc_devices_api_v1 layout");
static_assert(sizeof(pc_request_rule_v1) == 24, "unexpected pc_request_rule_v1 layout");
static_assert(sizeof(pc_requests_api_v1) == 32, "unexpected pc_requests_api_v1 layout");
static_assert(sizeof(pc_send_api_v1) == 40, "unexpected pc_send_api_v1 layout");
static_assert(sizeof(pc_client_api_v1) == 32, "unexpected pc_client_api_v1 layout");
static_assert(sizeof(pc_render_api_v1) == 32, "unexpected pc_render_api_v1 layout");
static_assert(sizeof(pc_theme_api_v1) == 48, "unexpected pc_theme_api_v1 layout");
static_assert(sizeof(pc_menu_item_v1) == 48, "unexpected pc_menu_item_v1 layout");
static_assert(sizeof(pc_menus_api_v1) == 32, "unexpected pc_menus_api_v1 layout");
static_assert(sizeof(pc_event_v1) == 104, "unexpected pc_event_v1 layout");
static_assert(sizeof(pc_events_api_v1) == 56, "unexpected pc_events_api_v1 layout");
static_assert(sizeof(pc_command_option_v1) == 40, "unexpected pc_command_option_v1 layout");
static_assert(sizeof(pc_command_v1) == 56, "unexpected pc_command_v1 layout");
static_assert(sizeof(pc_commands_api_v1) == 24, "unexpected pc_commands_api_v1 layout");
static_assert(sizeof(pc_expressions_api_v1) == 48, "unexpected pc_expressions_api_v1 layout");
static_assert(sizeof(pc_header_api_v1) == 32, "unexpected pc_header_api_v1 layout");
static_assert(sizeof(pc_member_list_api_v1) == 32, "unexpected pc_member_list_api_v1 layout");
static_assert(sizeof(pc_profiles_api_v1) == 32, "unexpected pc_profiles_api_v1 layout");
static_assert(sizeof(pc_navigation_api_v1) == 40, "unexpected pc_navigation_api_v1 layout");
static_assert(sizeof(pc_presence_api_v1) == 40, "unexpected pc_presence_api_v1 layout");
static_assert(sizeof(pc_chat_api_v1) == 72, "unexpected pc_chat_api_v1 layout");
static_assert(sizeof(pc_actions_api_v1) == 64, "unexpected pc_actions_api_v1 layout");
static_assert(sizeof(pc_audio_api_v1) == 40, "unexpected pc_audio_api_v1 layout");
static_assert(sizeof(pc_sound_api_v1) == 48, "unexpected pc_sound_api_v1 layout");
static_assert(sizeof(pc_channels_api_v1) == 48, "unexpected pc_channels_api_v1 layout");
static_assert(sizeof(pc_account_api_v1) == 24, "unexpected pc_account_api_v1 layout");
static_assert(sizeof(pc_lists_api_v1) == 32, "unexpected pc_lists_api_v1 layout");
static_assert(sizeof(pc_overlay_api_v1) == 72, "unexpected pc_overlay_api_v1 layout");
static_assert(sizeof(pc_shortcuts_api_v1) == 32, "unexpected pc_shortcuts_api_v1 layout");
static_assert(sizeof(pc_composer_api_v1) == 48, "unexpected pc_composer_api_v1 layout");
static_assert(sizeof(pc_file_v1) == 56, "unexpected pc_file_v1 layout");
static_assert(sizeof(pc_uploads_api_v1) == 24, "unexpected pc_uploads_api_v1 layout");
static_assert(sizeof(pc_plugin_descriptor_v1) == 104, "unexpected descriptor layout");
#elif defined(_WIN64)
_Static_assert(sizeof(pc_str) == 16, "unexpected pc_str layout");
_Static_assert(sizeof(pc_bytes) == 16, "unexpected pc_bytes layout");
_Static_assert(sizeof(pc_host_api_v1) == 40, "unexpected pc_host_api_v1 layout");
_Static_assert(sizeof(pc_window_api_v1) == 32, "unexpected pc_window_api_v1 layout");
_Static_assert(sizeof(pc_settings_api_v1) == 72, "unexpected pc_settings_api_v1 layout");
_Static_assert(sizeof(pc_settings_item_v1) == 80, "unexpected pc_settings_item_v1 layout");
_Static_assert(sizeof(pc_feature_info_v1) == 56, "unexpected pc_feature_info_v1 layout");
_Static_assert(sizeof(pc_features_api_v1) == 32, "unexpected pc_features_api_v1 layout");
_Static_assert(sizeof(pc_timer_spec_v1) == 32, "unexpected pc_timer_spec_v1 layout");
_Static_assert(sizeof(pc_tasks_api_v1) == 40, "unexpected pc_tasks_api_v1 layout");
_Static_assert(sizeof(pc_storage_api_v1) == 72, "unexpected pc_storage_api_v1 layout");
_Static_assert(sizeof(pc_text_sink_v1) == 16, "unexpected pc_text_sink_v1 layout");
_Static_assert(sizeof(pc_bytes_sink_v1) == 16, "unexpected pc_bytes_sink_v1 layout");
_Static_assert(offsetof(pc_messaging_api_v1, set_notification_preview) == 192, "unexpected messaging v1 prefix size");
_Static_assert(offsetof(pc_messaging_api_v1, recipients_as) == 200, "unexpected messaging v1 prefix size");
_Static_assert(offsetof(pc_messaging_api_v1, attachments) == 224, "unexpected messaging v1 prefix size");
_Static_assert(offsetof(pc_messaging_api_v1, set_edit_sealer) == 240, "unexpected messaging v1 prefix size");
_Static_assert(sizeof(pc_messaging_api_v1) == 248, "unexpected pc_messaging_api_v1 layout");
_Static_assert(sizeof(pc_translation_api_v1) == 40, "unexpected pc_translation_api_v1 layout");
_Static_assert(offsetof(pc_quests_api_v1, account) == 24, "unexpected quests v1 prefix size");
_Static_assert(sizeof(pc_quests_api_v1) == 64, "unexpected pc_quests_api_v1 layout");
_Static_assert(sizeof(pc_spotify_api_v1) == 24, "unexpected pc_spotify_api_v1 layout");
_Static_assert(sizeof(pc_blocked_messages_api_v1) == 24, "unexpected pc_blocked_messages_api_v1 layout");
_Static_assert(sizeof(pc_secrets_api_v1) == 32, "unexpected pc_secrets_api_v1 layout");
_Static_assert(sizeof(pc_net_request_v1) == 80, "unexpected pc_net_request_v1 layout");
_Static_assert(sizeof(pc_net_api_v1) == 24, "unexpected pc_net_api_v1 layout");
_Static_assert(sizeof(pc_desktop_dialog_v1) == 88, "unexpected pc_desktop_dialog_v1 layout");
_Static_assert(sizeof(pc_run_request_v1) == 96, "unexpected pc_run_request_v1 layout");
_Static_assert(sizeof(pc_desktop_api_v1) == 136, "unexpected pc_desktop_api_v1 layout");
_Static_assert(sizeof(pc_security_key_request_v1) == 88, "unexpected pc_security_key_request_v1 layout");
_Static_assert(sizeof(pc_security_key_result_v1) == 72, "unexpected pc_security_key_result_v1 layout");
_Static_assert(sizeof(pc_usb_device_v1) == 32, "unexpected pc_usb_device_v1 layout");
_Static_assert(sizeof(pc_usb_interface_v1) == 72, "unexpected pc_usb_interface_v1 layout");
_Static_assert(sizeof(pc_devices_api_v1) == 72, "unexpected pc_devices_api_v1 layout");
_Static_assert(sizeof(pc_request_rule_v1) == 24, "unexpected pc_request_rule_v1 layout");
_Static_assert(sizeof(pc_requests_api_v1) == 32, "unexpected pc_requests_api_v1 layout");
_Static_assert(sizeof(pc_send_api_v1) == 40, "unexpected pc_send_api_v1 layout");
_Static_assert(sizeof(pc_client_api_v1) == 32, "unexpected pc_client_api_v1 layout");
_Static_assert(sizeof(pc_render_api_v1) == 32, "unexpected pc_render_api_v1 layout");
_Static_assert(sizeof(pc_theme_api_v1) == 48, "unexpected pc_theme_api_v1 layout");
_Static_assert(sizeof(pc_menu_item_v1) == 48, "unexpected pc_menu_item_v1 layout");
_Static_assert(sizeof(pc_menus_api_v1) == 32, "unexpected pc_menus_api_v1 layout");
_Static_assert(sizeof(pc_event_v1) == 104, "unexpected pc_event_v1 layout");
_Static_assert(sizeof(pc_events_api_v1) == 56, "unexpected pc_events_api_v1 layout");
_Static_assert(sizeof(pc_command_option_v1) == 40, "unexpected pc_command_option_v1 layout");
_Static_assert(sizeof(pc_command_v1) == 56, "unexpected pc_command_v1 layout");
_Static_assert(sizeof(pc_commands_api_v1) == 24, "unexpected pc_commands_api_v1 layout");
_Static_assert(sizeof(pc_expressions_api_v1) == 48, "unexpected pc_expressions_api_v1 layout");
_Static_assert(sizeof(pc_header_api_v1) == 32, "unexpected pc_header_api_v1 layout");
_Static_assert(sizeof(pc_member_list_api_v1) == 32, "unexpected pc_member_list_api_v1 layout");
_Static_assert(sizeof(pc_profiles_api_v1) == 32, "unexpected pc_profiles_api_v1 layout");
_Static_assert(sizeof(pc_navigation_api_v1) == 40, "unexpected pc_navigation_api_v1 layout");
_Static_assert(sizeof(pc_presence_api_v1) == 40, "unexpected pc_presence_api_v1 layout");
_Static_assert(sizeof(pc_chat_api_v1) == 72, "unexpected pc_chat_api_v1 layout");
_Static_assert(sizeof(pc_actions_api_v1) == 64, "unexpected pc_actions_api_v1 layout");
_Static_assert(sizeof(pc_audio_api_v1) == 40, "unexpected pc_audio_api_v1 layout");
_Static_assert(sizeof(pc_sound_api_v1) == 48, "unexpected pc_sound_api_v1 layout");
_Static_assert(sizeof(pc_channels_api_v1) == 48, "unexpected pc_channels_api_v1 layout");
_Static_assert(sizeof(pc_account_api_v1) == 24, "unexpected pc_account_api_v1 layout");
_Static_assert(sizeof(pc_lists_api_v1) == 32, "unexpected pc_lists_api_v1 layout");
_Static_assert(sizeof(pc_overlay_api_v1) == 72, "unexpected pc_overlay_api_v1 layout");
_Static_assert(sizeof(pc_shortcuts_api_v1) == 32, "unexpected pc_shortcuts_api_v1 layout");
_Static_assert(sizeof(pc_composer_api_v1) == 48, "unexpected pc_composer_api_v1 layout");
_Static_assert(sizeof(pc_file_v1) == 56, "unexpected pc_file_v1 layout");
_Static_assert(sizeof(pc_uploads_api_v1) == 24, "unexpected pc_uploads_api_v1 layout");
_Static_assert(sizeof(pc_plugin_descriptor_v1) == 104, "unexpected descriptor layout");
#endif

#endif
